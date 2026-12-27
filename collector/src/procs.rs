//! Processes: /proc/<pid>/stat at every sample (logic as in btop's Linux
//! collector, Apache-2.0, aristocratos), plus per-process GPU use from DRM
//! fdinfo (drm-engine-*, drm-pdev, drm-client-id; Documentation/gpu/drm-usage-stats.rst)
//! and "off" detection (hogs, fast growth, D-state, zombies, sudden spikes).
//!
//! Cheapness: the fd walk (readlink of every fd) to find DRM clients runs for new
//! processes every FD_RESCAN_NEW samples and for all every FD_RESCAN_ALL samples;
//! otherwise only the known DRM fdinfo files are read. Most of the remaining cost
//! is kernel time in /proc/<pid>/stat (same as top / btop).
//! fd / fdinfo of other users' processes are not readable without CAP_SYS_PTRACE,
//! so GPU use is visible for this user's processes.

use std::collections::{HashMap, HashSet};

use crate::util::*;
use netmon_proto::{Proc, ProcGpu, flag};

const FD_RESCAN_NEW: u32 = 5; // scan fds of processes that appeared since the last scan
const FD_RESCAN_ALL: u32 = 30; // full fd walk (catches late DRM opens in old processes)
const GROW_SLOT_SECS: u64 = 10; // RSS history slot spacing
const GROW_SLOTS: usize = 13; // ~2 min of history

struct PState {
    start: u64,
    ticks: u64,
    cpu_avg: f32,
    samples: u32,
    rss_hist: Vec<u64>, // one per GROW_SLOT_SECS, newest last
    last_slot: u64,
    dstate_run: u32,
    zombie_run: u32,
    cmd: Option<String>,
    user: Option<String>,
    // DRM: (pdev, client id) -> engine ns totals at the previous sample
    drm_prev: HashMap<(String, u64), DrmTotals>,
    seen: bool,
}

#[derive(Clone, Default)]
struct DrmTotals {
    gfx: u64,
    media: u64,
    ve: u64,
    cap_gfx: u64,
    cap_media: u64,
    cap_ve: u64,
    mem: u64,
}

pub struct ProcCollector {
    states: HashMap<u32, PState>,
    drm_fds: HashMap<u32, Vec<u32>>, // pid -> fds that point at /dev/dri/*
    fd_scanned: HashSet<u32>,
    tick: u32,
    hz: f64,
    page_kb: u64,
    users: HashMap<u32, String>,
    /// Android only: app id -> short package name.
    pkgs: Option<HashMap<u32, String>>,
    buf: Vec<u8>,
    path: String,
    last: std::time::Instant,
    pub gpu_index: HashMap<String, u8>, // pci -> Snapshot::gpus index
}

struct Raw {
    pid: u32,
    name: String,
    st: char,
    ticks: u64,
    rss: u64,
    thr: u32,
    start: u64,
}

impl ProcCollector {
    pub fn new() -> Self {
        let mut p = Self {
            states: HashMap::new(),
            drm_fds: HashMap::new(),
            fd_scanned: HashSet::new(),
            tick: 0,
            hz: clk_tck(),
            page_kb: page_kb(),
            users: HashMap::new(),
            pkgs: None,
            buf: Vec::with_capacity(8192),
            path: String::with_capacity(64),
            last: std::time::Instant::now(),
            gpu_index: HashMap::new(),
        };
        p.load_users();
        p
    }

    fn load_users(&mut self) {
        self.users.clear();
        self.pkgs = read_string("/data/system/packages.list").map(|s| crate::pixel::parse_packages(&s));
        if let Some(s) = read_string("/etc/passwd") {
            for l in s.lines() {
                let f: Vec<&str> = l.split(':').collect();
                if f.len() > 2 {
                    if let Ok(uid) = f[2].parse() {
                        self.users.insert(uid, f[0].to_string());
                    }
                }
            }
        }
    }

    fn read_stat(&mut self, pid: u32) -> Option<Raw> {
        use std::fmt::Write;
        self.path.clear();
        let _ = write!(self.path, "/proc/{pid}/stat");
        if !read_into(&self.path, &mut self.buf) {
            return None;
        }
        let b = &self.buf;
        let l = b.iter().position(|c| *c == b'(')?;
        let r = b.iter().rposition(|c| *c == b')')?;
        let name = String::from_utf8_lossy(&b[l + 1..r]).into_owned();
        // fields after ')' start at field 3 (state)
        let f: Vec<&[u8]> = b[r + 2..].split(|c| *c == b' ').collect();
        if f.len() < 22 {
            return None;
        }
        Some(Raw {
            pid,
            name,
            st: f[0].first().copied().unwrap_or(b'?') as char,
            ticks: parse_u64(f[11]) + parse_u64(f[12]), // utime + stime
            thr: parse_u64(f[17]) as u32,
            start: parse_u64(f[19]),
            rss: parse_u64(f[21]) * self.page_kb,
        })
    }

    fn rescan_drm_fds(&mut self, pids: &[u32], all: bool) {
        if all {
            self.drm_fds.clear();
            self.fd_scanned.clear();
        }
        for &pid in pids {
            if !self.fd_scanned.insert(pid) {
                continue;
            }
            let Ok(dir) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
            let mut fds = Vec::new();
            for e in dir.filter_map(|e| e.ok()) {
                if let Ok(t) = std::fs::read_link(e.path()) {
                    if t.as_os_str().as_encoded_bytes().starts_with(b"/dev/dri/") {
                        if let Ok(fd) = e.file_name().to_string_lossy().parse() {
                            fds.push(fd);
                        }
                    }
                }
            }
            if !fds.is_empty() {
                self.drm_fds.insert(pid, fds);
            }
        }
    }

    /// Per-client totals for one pid. Clients already claimed (shared fds) are skipped.
    fn read_drm(&mut self, pid: u32, claimed: &mut HashSet<(String, u64)>) -> HashMap<(String, u64), DrmTotals> {
        let mut out = HashMap::new();
        let Some(fds) = self.drm_fds.get(&pid).cloned() else { return out };
        for fd in fds {
            if !read_into(&format!("/proc/{pid}/fdinfo/{fd}"), &mut self.buf) {
                continue;
            }
            let text = String::from_utf8_lossy(&self.buf);
            let (mut pdev, mut id) = (None, None);
            let mut t = DrmTotals { cap_gfx: 1, cap_media: 1, cap_ve: 1, ..Default::default() };
            let mut vram = None;
            let mut sysmem = None;
            for line in text.lines() {
                let Some((k, v)) = line.split_once(':') else { continue };
                let v = v.trim();
                if k == "drm-pdev" {
                    pdev = Some(v.to_string());
                } else if k == "drm-client-id" {
                    id = v.parse::<u64>().ok();
                } else if let Some(eng) = k.strip_prefix("drm-engine-capacity-") {
                    let c = v.parse().unwrap_or(1).max(1);
                    match eng {
                        "render" => t.cap_gfx = c,
                        "video" => t.cap_media = c,
                        "video-enhance" => t.cap_ve = c,
                        _ => {}
                    }
                } else if let Some(eng) = k.strip_prefix("drm-engine-") {
                    let ns = parse_u64(v.as_bytes());
                    match eng {
                        "gfx" | "compute" | "render" => t.gfx += ns,
                        "dec" | "enc" | "enc_1" | "video" => t.media += ns,
                        "jpeg" | "video-enhance" => t.ve += ns,
                        _ => {}
                    }
                } else if k.starts_with("drm-memory-") || k.starts_with("drm-resident-") || k.starts_with("drm-total-") {
                    let kib = parse_mem_kib(v);
                    if k.contains("vram") {
                        if k.starts_with("drm-memory-") || k.starts_with("drm-resident-") {
                            vram = Some(vram.unwrap_or(0).max(kib));
                        }
                    } else if k == "drm-resident-system0" || (k == "drm-total-system0" && sysmem.is_none()) {
                        sysmem = Some(kib);
                    }
                }
            }
            t.mem = vram.or(sysmem).unwrap_or(0);
            let (Some(pdev), Some(id)) = (pdev, id) else { continue };
            let key = (pdev, id);
            if claimed.contains(&key) || out.contains_key(&key) {
                continue;
            }
            claimed.insert(key.clone());
            out.insert(key, t);
        }
        out
    }

    fn cmdline(pid: u32, buf: &mut Vec<u8>) -> String {
        if !read_into(&format!("/proc/{pid}/cmdline"), buf) || buf.is_empty() {
            return String::new();
        }
        let mut args = buf.split(|c| *c == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a));
        let Some(a0) = args.next() else { return String::new() };
        let a0 = a0.rsplit('/').next().unwrap_or(&a0).to_string();
        let mut s = a0;
        for a in args {
            if s.len() > 150 {
                break;
            }
            s.push(' ');
            // shorten long paths to their last component
            if a.starts_with('/') && a.len() > 24 {
                s.push_str(a.rsplit('/').next().unwrap_or(&a));
            } else {
                s.push_str(&a);
            }
        }
        if s.len() > 160 {
            let mut cut = 160;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            s.truncate(cut);
        }
        s
    }

    /// Returns (process count, selected processes, per-GPU client memory KiB by pci).
    pub fn sample(&mut self, mem_total_kb: u64) -> (u32, Vec<Proc>, HashMap<String, u64>) {
        let now = std::time::Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64().max(0.05);
        self.last = now;
        let uptime_s = read_string("/proc/uptime")
            .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
            .unwrap_or(0.0);
        let slot = (uptime_s as u64) / GROW_SLOT_SECS;

        let mut pids: Vec<u32> = Vec::with_capacity(self.states.len() + 32);
        if let Ok(d) = std::fs::read_dir("/proc") {
            for e in d.filter_map(|e| e.ok()) {
                if let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() {
                    pids.push(pid);
                }
            }
        }
        if self.tick % FD_RESCAN_ALL == 0 {
            self.rescan_drm_fds(&pids, true);
        } else if self.tick % FD_RESCAN_NEW == 0 {
            self.rescan_drm_fds(&pids, false);
        }
        if self.tick % 300 == 0 {
            self.load_users();
        }
        self.tick = self.tick.wrapping_add(1);

        for s in self.states.values_mut() {
            s.seen = false;
        }
        let mut all: Vec<Proc> = Vec::with_capacity(pids.len());
        let mut claimed: HashSet<(String, u64)> = HashSet::new();
        let mut gpu_mem: HashMap<String, u64> = HashMap::new();
        let hz = self.hz;
        for &pid in &pids {
            let Some(raw) = self.read_stat(pid) else { continue };
            let drm_now = if self.drm_fds.contains_key(&pid) {
                self.read_drm(pid, &mut claimed)
            } else {
                HashMap::new()
            };
            let st = self.states.entry(pid).or_insert_with(|| PState {
                start: raw.start,
                ticks: raw.ticks,
                cpu_avg: 0.0,
                samples: 0,
                rss_hist: Vec::new(),
                last_slot: 0,
                dstate_run: 0,
                zombie_run: 0,
                cmd: None,
                user: None,
                drm_prev: HashMap::new(),
                seen: true,
            });
            if st.start != raw.start {
                // pid reused
                *st = PState {
                    start: raw.start,
                    ticks: raw.ticks,
                    cpu_avg: 0.0,
                    samples: 0,
                    rss_hist: Vec::new(),
                    last_slot: 0,
                    dstate_run: 0,
                    zombie_run: 0,
                    cmd: None,
                    user: None,
                    drm_prev: HashMap::new(),
                    seen: true,
                };
            }
            st.seen = true;
            let cpu = if st.samples > 0 {
                (raw.ticks.saturating_sub(st.ticks) as f64 / hz / dt * 100.0) as f32
            } else {
                0.0
            };
            st.ticks = raw.ticks;
            let prev_avg = st.cpu_avg;
            st.cpu_avg = if st.samples == 0 { cpu } else { prev_avg + (cpu - prev_avg) / 30.0 };
            st.samples = st.samples.saturating_add(1);
            if slot != st.last_slot || st.rss_hist.is_empty() {
                st.last_slot = slot;
                st.rss_hist.push(raw.rss);
                if st.rss_hist.len() > GROW_SLOTS {
                    st.rss_hist.remove(0);
                }
            }
            st.dstate_run = if raw.st == 'D' { st.dstate_run + 1 } else { 0 };
            st.zombie_run = if raw.st == 'Z' { st.zombie_run + 1 } else { 0 };

            // GPU deltas per device
            let mut gpus: Vec<ProcGpu> = Vec::new();
            for (key, t) in &drm_now {
                *gpu_mem.entry(key.0.clone()).or_insert(0) += t.mem;
                let Some(&dev) = self.gpu_index.get(&key.0) else { continue };
                let (dg, dm, dv) = match st.drm_prev.get(key) {
                    Some(p) => (
                        t.gfx.saturating_sub(p.gfx),
                        t.media.saturating_sub(p.media),
                        t.ve.saturating_sub(p.ve),
                    ),
                    None => (0, 0, 0),
                };
                let ns = dt * 1e9;
                let pct = |d: u64, cap: u64| ((d as f64 / ns / cap as f64) * 100.0).clamp(0.0, 100.0) as f32;
                let e = match gpus.iter_mut().position(|g| g.dev == dev) {
                    Some(i) => &mut gpus[i],
                    None => {
                        gpus.push(ProcGpu { dev, ..Default::default() });
                        gpus.last_mut().unwrap()
                    }
                };
                e.gfx = (e.gfx + pct(dg, t.cap_gfx)).min(100.0);
                e.media = (e.media + pct(dm, t.cap_media)).min(100.0);
                e.ve = (e.ve + pct(dv, t.cap_ve)).min(100.0);
                e.mem += t.mem;
            }
            st.drm_prev = drm_now;

            let grow = if st.rss_hist.len() >= 4 {
                let old = st.rss_hist[0];
                let mins = (st.rss_hist.len() - 1) as f32 * GROW_SLOT_SECS as f32 / 60.0;
                (raw.rss as f32 - old as f32) / mins
            } else {
                0.0
            };
            let monotone = st.rss_hist.windows(2).filter(|w| w[1] >= w[0]).count() + 2 >= st.rss_hist.len();

            let mut flags = 0;
            if cpu >= 90.0 {
                flags |= flag::CPU_HOG;
            }
            if mem_total_kb > 0 && raw.rss * 100 / mem_total_kb >= 15 {
                flags |= flag::MEM_HOG;
            }
            if grow >= 30.0 * 1024.0 && monotone && st.rss_hist.len() >= 6 {
                flags |= flag::GROWING;
            }
            if gpus.iter().any(|g| g.gfx >= 1.0) {
                flags |= flag::GPU;
            }
            if gpus.iter().any(|g| g.media >= 0.5 || g.ve >= 0.5) {
                flags |= flag::MEDIA;
            }
            if st.dstate_run >= 3 {
                flags |= flag::DSTATE;
            }
            if st.zombie_run >= 5 {
                flags |= flag::ZOMBIE;
            }
            if st.samples > 30 && cpu >= 50.0 && cpu > 4.0 * prev_avg + 10.0 {
                flags |= flag::SPIKE;
            }
            all.push(Proc {
                pid: raw.pid,
                name: raw.name,
                cmd: String::new(),
                user: String::new(),
                st: raw.st,
                cpu,
                rss: raw.rss,
                grow,
                thr: raw.thr,
                gpu: gpus,
                flags,
            });
        }
        self.states.retain(|_, s| s.seen);
        let n = all.len() as u32;

        // Selection: flagged + GPU clients + top 30 CPU + top 20 RSS (deduplicated, max 80).
        let mut keep: HashSet<u32> = all.iter().filter(|p| p.flags != 0 || !p.gpu.is_empty()).map(|p| p.pid).collect();
        all.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
        keep.extend(all.iter().take(30).map(|p| p.pid));
        all.sort_by(|a, b| b.rss.cmp(&a.rss));
        keep.extend(all.iter().take(20).map(|p| p.pid));
        let mut sel: Vec<Proc> = all.into_iter().filter(|p| keep.contains(&p.pid)).collect();
        sel.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
        sel.truncate(80);
        for p in sel.iter_mut() {
            let st = self.states.get_mut(&p.pid).unwrap();
            if st.cmd.is_none() {
                st.cmd = Some(Self::cmdline(p.pid, &mut self.buf));
            }
            if st.user.is_none() {
                use std::os::unix::fs::MetadataExt;
                let uid = std::fs::metadata(format!("/proc/{}", p.pid)).map(|m| m.uid()).unwrap_or(u32::MAX);
                st.user = Some(match (self.users.get(&uid), &self.pkgs) {
                    (Some(u), _) => u.clone(),
                    // Android: no passwd file, UIDs are apps
                    (None, Some(pkgs)) if uid != u32::MAX => crate::pixel::android_user(uid, pkgs),
                    _ => uid.to_string(),
                });
            }
            p.cmd = st.cmd.clone().unwrap_or_default();
            p.user = st.user.clone().unwrap_or_default();
        }
        (n, sel, gpu_mem)
    }
}

/// "12345 KiB" / "12 MiB" / "123" (bytes) -> KiB
fn parse_mem_kib(v: &str) -> u64 {
    let mut it = v.split_whitespace();
    let n: u64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    match it.next() {
        Some("KiB") => n,
        Some("MiB") => n * 1024,
        Some("GiB") => n * 1024 * 1024,
        _ => n / 1024,
    }
}
