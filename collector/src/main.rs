//! netmon-collector: one small daemon per machine. Samples the machine about
//! once per second and pushes one JSON line (netmon_proto::Snapshot) to every
//! connected TCP client. No auth: bind it to the Tailscale IP only.
//!
//! Usage: netmon-collector [--bind ADDR:PORT | --stdout] [--interval-ms N] [--proc-every N] [--mount PATH]... [--once]
//!
//! `--stdout`: no socket; every sample is written to stdout and the collector ends when nobody reads it any
//! more. That is how the viewer runs it on the Pixel: over ssh, only while the Pixel's panel is open.
//!
//! The process table (the expensive part: kernel time in /proc/<pid>/stat) is
//! refreshed every `--proc-every` samples (default 2, i.e. every 2 s); the last
//! table is resent in between. Everything else is sampled every interval.
//!
//! Collection logic follows btop's Linux collectors (Apache-2.0, aristocratos)
//! and the homelab btop patches (~/builds/btop-homelab, Apache-2.0).

mod relay;
mod sens;
mod cpu;
mod gpu_amd;
mod gpu_intel;
mod mem;
mod netdisk;
mod perf;
mod pixel;
mod procs;
mod util;

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use netmon_proto::{PROTO_VERSION, Snapshot};
use util::*;

enum GpuDev {
    Amd(gpu_amd::AmdGpu),
    Intel(gpu_intel::IntelGpu),
}

struct Shared {
    seq: u64,
    line: Arc<String>,
    /// History backlog: the last hour of samples (procs stripped, `bl: true`), oldest first.
    backlog: std::collections::VecDeque<Arc<String>>,
}

/// Backlog length in time; the sample count follows from the interval.
const BACKLOG_SECS: u64 = 3600;

fn find_gpus(cpu_model: &str) -> Vec<GpuDev> {
    let mut out = Vec::new();
    let mut cards: Vec<String> = std::fs::read_dir("/sys/class/drm")
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("card") && n[4..].chars().all(|c| c.is_ascii_digit()) && n.len() > 4)
                .collect()
        })
        .unwrap_or_default();
    cards.sort_by_key(|n| n[4..].parse::<u32>().unwrap_or(0));
    for c in cards {
        let card = format!("/sys/class/drm/{c}");
        let dev = format!("{card}/device");
        let Some(vendor) = read_string(&format!("{dev}/vendor")) else { continue }; // vkms / faux
        let pci = std::fs::read_link(&dev)
            .ok()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
            .unwrap_or_default();
        match vendor.trim() {
            "0x1002" => {
                if let Some(g) = gpu_amd::AmdGpu::probe(&dev, &pci, cpu_model) {
                    out.push(GpuDev::Amd(g));
                }
            }
            "0x8086" => {
                let g = gpu_intel::IntelGpu::probe(&card, &pci);
                if !g.pmu_ok {
                    eprintln!("netmon-collector: i915 PMU not readable (needs cap_perfmon); Intel GPU load disabled");
                }
                out.push(GpuDev::Intel(g));
            }
            _ => {}
        }
    }
    // dGPUs first, then iGPUs
    out.sort_by_key(|g| match g {
        GpuDev::Amd(a) => (a.info.kind != "dGPU") as u8,
        GpuDev::Intel(_) => 1,
    });
    out
}

/// Thread CPU time (for NETMON_PROFILE).
fn cpu_now() -> Duration {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

fn self_cost(prev: &mut (u64, Instant), hz: f64, pkb: u64) -> (f32, u64) {
    let s = read_string("/proc/self/stat").unwrap_or_default();
    let after = s.rsplit_once(')').map(|x| x.1).unwrap_or("");
    let f: Vec<&str> = after.split_whitespace().collect();
    let ticks = f.get(11).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0)
        + f.get(12).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let rss = f.get(21).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * pkb;
    let now = Instant::now();
    let dt = now.duration_since(prev.1).as_secs_f64().max(0.05);
    let cpu = (ticks.saturating_sub(prev.0) as f64 / hz / dt * 100.0) as f32;
    *prev = (ticks, now);
    (cpu, rss)
}

fn serve_client(mut s: TcpStream, shared: Arc<(Mutex<Shared>, Condvar)>) {
    let _ = s.set_nodelay(true);
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    // First the backlog (one write), then the current live line, then every new one.
    let (backlog, cur) = {
        let g = shared.0.lock().unwrap();
        (g.backlog.iter().cloned().collect::<Vec<_>>(), g.seq)
    };
    let mut seen = cur.saturating_sub(1);
    if !backlog.is_empty() {
        let mut buf = String::with_capacity(backlog.iter().map(|l| l.len()).sum());
        for l in &backlog {
            buf.push_str(l);
        }
        drop(backlog);
        let _ = s.set_write_timeout(Some(Duration::from_secs(15)));
        if s.write_all(buf.as_bytes()).is_err() {
            return;
        }
        let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    }
    loop {
        let line = {
            let (m, cv) = &*shared;
            let mut g = m.lock().unwrap();
            while g.seq == seen {
                g = cv.wait(g).unwrap();
            }
            seen = g.seq;
            g.line.clone()
        };
        if s.write_all(line.as_bytes()).is_err() {
            return;
        }
    }
}

fn main() {
    let mut bind = format!("127.0.0.1:{}", netmon_proto::DEFAULT_PORT);
    let mut interval_ms: u64 = 1000;
    let mut mounts: Vec<String> = Vec::new();
    let mut once = false;
    let mut to_stdout = false;
    let mut proc_every: u64 = 2;
    let mut relay_mode = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--relay" => relay_mode = true,
            "--tap" => relay::tap(&args.next().expect("--tap ADDR:PORT")),
            "--" if relay_mode => relay::relay(&bind, &args.collect::<Vec<_>>(), BACKLOG_SECS as usize),
            "--bind" => bind = args.next().expect("--bind ADDR:PORT"),
            "--interval-ms" => interval_ms = args.next().and_then(|v| v.parse().ok()).expect("--interval-ms N"),
            "--mount" => mounts.push(args.next().expect("--mount PATH")),
            "--once" => once = true,
            "--stdout" => to_stdout = true,
            "--proc-every" => proc_every = args.next().and_then(|v| v.parse::<u64>().ok()).expect("--proc-every N").max(1),
            "-h" | "--help" => {
                println!("netmon-collector [--bind ADDR:PORT | --stdout] [--interval-ms N] [--proc-every N] [--mount PATH]... [--once]\nnetmon-collector --relay --bind ADDR:PORT -- COMMAND...   one shared feed of a command's samples\nnetmon-collector --tap ADDR:PORT                         read a shared feed to stdout");
                return;
            }
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    if mounts.is_empty() {
        // Android's / is a small read-only image; the storage that fills up is /data
        mounts.push(if cfg!(target_os = "android") { "/data" } else { "/" }.into());
    }
    let host = read_string("/proc/sys/kernel/hostname").unwrap_or_default().trim().to_string();

    let mut cpu = cpu::CpuCollector::new();
    let cpu_model = read_string("/proc/cpuinfo")
        .and_then(|s| s.lines().find(|l| l.starts_with("model name")).map(|l| l.split(':').nth(1).unwrap_or("").trim().to_string()))
        .unwrap_or_default();
    let cpu_energy = perf::Counter::open("power", "energy-pkg");
    let mut cpu_energy = cpu_energy;
    let mut gpus = find_gpus(&cpu_model);
    let mut pixel = pixel::Pixel::probe();
    let mut sensors = sens::Sensors::new(cfg!(target_os = "android"));
    let mut procs = procs::ProcCollector::new();
    for (i, g) in gpus.iter().enumerate() {
        let pci = match g {
            GpuDev::Amd(a) => a.info.pci.clone(),
            GpuDev::Intel(x) => x.info.pci.clone(),
        };
        procs.gpu_index.insert(pci, i as u8);
    }
    let mut nd = netdisk::NetDisk::new(mounts);
    let mut membuf = Vec::with_capacity(4096);
    let hz = clk_tck();
    let pkb = page_kb();
    let mut selfprev = (0u64, Instant::now());

    let shared = Arc::new((Mutex::new(Shared { seq: 0, line: Arc::new(String::new()), backlog: Default::default() }), Condvar::new()));
    if !once && !to_stdout {
        let listener = TcpListener::bind(&bind).unwrap_or_else(|e| {
            eprintln!("netmon-collector: cannot bind {bind}: {e}");
            std::process::exit(1);
        });
        eprintln!("netmon-collector: serving on {bind}, {} GPU(s), every {interval_ms} ms", gpus.len());
        let sh = shared.clone();
        std::thread::Builder::new()
            .name("accept".into())
            .spawn(move || {
                let clients = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                for s in listener.incoming().flatten() {
                    if clients.load(std::sync::atomic::Ordering::Relaxed) >= 16 {
                        continue; // drops the stream
                    }
                    let sh = sh.clone();
                    let c = clients.clone();
                    c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let _ = std::thread::Builder::new().name("client".into()).stack_size(64 * 1024).spawn(move || {
                        serve_client(s, sh);
                        c.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                    });
                }
            })
            .expect("spawn accept thread");
    }

    let interval = Duration::from_millis(interval_ms.max(100));
    let mut next = Instant::now();
    let mut first = true;
    let mut tick: u64 = 0;
    let mut cached: (u32, Vec<netmon_proto::Proc>, std::collections::HashMap<String, u64>) = Default::default();
    let profile = std::env::var_os("NETMON_PROFILE").is_some();
    loop {
        let t0 = cpu_now();
        let (tot, cores, mhz, temp) = cpu.sample();
        let mem = mem::sample(&mut membuf);
        let t1 = cpu_now();
        if tick % proc_every == 0 || once {
            cached = procs.sample(mem.total);
        }
        tick += 1;
        let (np, plist, gpu_mem) = (cached.0, cached.1.clone(), &cached.2);
        let t2 = cpu_now();
        let mut glist = Vec::with_capacity(gpus.len());
        for g in gpus.iter_mut() {
            glist.push(match g {
                GpuDev::Amd(a) => a.sample(),
                GpuDev::Intel(x) => {
                    let mut s = x.sample();
                    s.sys_used = gpu_mem.get(&s.pci).copied();
                    s
                }
            });
        }
        let sens_now = sensors.sample();
        if let Some(p) = pixel.as_mut() {
            let mut pg = p.sample();
            // the Pixel's GPU and NPU: power from their supply rails, GPU memory from the driver's own count
            for g in &mut pg {
                let rail = if g.kind == "NPU" { "NPU" } else { "GPU" };
                g.pw = sens_now.iter().find(|s| s.g == "pw" && s.n == rail).map(|s| s.v);
                if g.kind == "GPU" {
                    g.sys_used = util::read_string("/proc/meminfo").and_then(|t| sens::meminfo_gpu_kb(&t));
                }
            }
            glist.extend(pg);
        }
        let t3 = cpu_now();
        let (net, disk) = nd.sample();
        if profile {
            eprintln!(
                "profile (thread CPU time): cpu+mem {:?} procs {:?} gpus {:?} net/disk {:?}",
                t1 - t0,
                t2 - t1,
                t3 - t2,
                cpu_now() - t3
            );
        }
        let load = read_string("/proc/loadavg")
            .map(|s| {
                let v: Vec<f32> = s.split_whitespace().take(3).filter_map(|x| x.parse().ok()).collect();
                [v.first().copied().unwrap_or(0.0), v.get(1).copied().unwrap_or(0.0), v.get(2).copied().unwrap_or(0.0)]
            })
            .unwrap_or_default();
        let up = read_string("/proc/uptime")
            .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
            .unwrap_or(0.0) as u64;
        let (self_cpu, self_rss) = self_cost(&mut selfprev, hz, pkb);
        let snap = Snapshot {
            v: PROTO_VERSION,
            host: host.clone(),
            t: now_ms(),
            iv: interval_ms as u32,
            up,
            load,
            cpu: netmon_proto::Cpu {
                name: cpu.name.clone(),
                tot,
                cores,
                mhz,
                temp,
                pw: cpu_energy.as_mut().and_then(|c| c.rate()).map(|w| w as f32),
            },
            mem,
            gpus: glist,
            net,
            disk,
            np,
            procs: plist,
            self_cpu,
            self_rss,
            bat: pixel::read_battery(),
            sens: sens_now,
            bl: false,
        };
        let mut line = serde_json::to_string(&snap).unwrap_or_default();
        line.push('\n');
        // the backlog copy: same sample without the process list (~1 KB instead of ~10)
        let snap = snap.history_copy();
        let mut bl_line = serde_json::to_string(&snap).unwrap_or_default();
        bl_line.push('\n');
        if once {
            if !first {
                print!("{line}");
                return;
            }
        } else if to_stdout {
            if !first {
                // a reader that went away (the ssh session ended) ends the collector
                let mut out = std::io::stdout().lock();
                if out.write_all(line.as_bytes()).is_err() || out.flush().is_err() {
                    return;
                }
            }
        } else if !first {
            // the first sample has no deltas yet (CPU 0 %, rates 0): only publish from the second on
            let (m, cv) = &*shared;
            let mut g = m.lock().unwrap();
            g.seq += 1;
            g.line = Arc::new(line);
            g.backlog.push_back(Arc::new(bl_line));
            let keep = (BACKLOG_SECS * 1000 / interval_ms.max(100)) as usize;
            while g.backlog.len() > keep {
                g.backlog.pop_front();
            }
            cv.notify_all();
        }
        first = false;
        next += interval;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}
