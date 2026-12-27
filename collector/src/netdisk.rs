//! Network (/proc/net/dev) and disk (/proc/diskstats, statvfs) rates.

use crate::util::*;
use netmon_proto::{Disk, Net};
use std::collections::HashSet;
use std::time::Instant;

pub struct NetDisk {
    prev_net: Option<(u64, u64, u64, u64, Instant)>,
    prev_disk: Option<(u64, u64, Instant)>,
    disks: HashSet<String>,
    mounts: Vec<String>,
    buf: Vec<u8>,
}

fn virtual_if(name: &str) -> bool {
    name == "lo"
        || ["veth", "docker", "br-", "virbr", "vnet", "tailscale", "podman", "cni", "flannel"]
            .iter()
            .any(|p| name.starts_with(p))
}

impl NetDisk {
    pub fn new(mounts: Vec<String>) -> Self {
        let disks = std::fs::read_dir("/sys/block")
            .map(|d| {
                d.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| !["loop", "ram", "zram", "dm-", "md", "sr", "fd"].iter().any(|p| n.starts_with(p)))
                    .collect()
            })
            .unwrap_or_default();
        Self { prev_net: None, prev_disk: None, disks, mounts, buf: Vec::with_capacity(8192) }
    }

    pub fn sample(&mut self) -> (Net, Disk) {
        let now = Instant::now();
        let (mut rx, mut tx, mut trx, mut ttx) = (0u64, 0u64, 0u64, 0u64);
        if read_into("/proc/net/dev", &mut self.buf) {
            for line in self.buf.split(|c| *c == b'\n').skip(2) {
                let Some(colon) = line.iter().position(|c| *c == b':') else { continue };
                let name = String::from_utf8_lossy(&line[..colon]);
                let name = name.trim();
                let f: Vec<u64> = line[colon + 1..]
                    .split(|c| *c == b' ')
                    .filter(|s| !s.is_empty())
                    .map(parse_u64)
                    .collect();
                if f.len() < 9 {
                    continue;
                }
                // Android has no interface names of its own choosing: Tailscale's VPN there is a tun device
                if name.starts_with("tailscale") || (cfg!(target_os = "android") && name.starts_with("tun")) {
                    trx += f[0];
                    ttx += f[8];
                } else if !virtual_if(name) {
                    rx += f[0];
                    tx += f[8];
                }
            }
        }
        let mut net = Net::default();
        if let Some((prx, ptx, ptrx, pttx, pt)) = self.prev_net {
            let dt = now.duration_since(pt).as_secs_f64().max(0.05);
            let r = |a: u64, b: u64| (a.saturating_sub(b) as f64 / dt) as u64;
            net = Net { rx: r(rx, prx), tx: r(tx, ptx), ts_rx: r(trx, ptrx), ts_tx: r(ttx, pttx) };
        }
        self.prev_net = Some((rx, tx, trx, ttx, now));

        let (mut rd, mut wr) = (0u64, 0u64);
        if read_into("/proc/diskstats", &mut self.buf) {
            for line in self.buf.split(|c| *c == b'\n') {
                let f: Vec<&[u8]> = line.split(|c| *c == b' ').filter(|s| !s.is_empty()).collect();
                if f.len() < 10 {
                    continue;
                }
                let name = String::from_utf8_lossy(f[2]);
                if !self.disks.contains(name.as_ref()) {
                    continue;
                }
                rd += parse_u64(f[5]) * 512;
                wr += parse_u64(f[9]) * 512;
            }
        }
        let mut disk = Disk::default();
        if let Some((prd, pwr, pt)) = self.prev_disk {
            let dt = now.duration_since(pt).as_secs_f64().max(0.05);
            disk.rd = (rd.saturating_sub(prd) as f64 / dt) as u64;
            disk.wr = (wr.saturating_sub(pwr) as f64 / dt) as u64;
        }
        self.prev_disk = Some((rd, wr, now));
        for m in &self.mounts {
            if let Some((used, total)) = statvfs_kb(m) {
                disk.mounts.push((m.clone(), used, total));
            }
        }
        (net, disk)
    }
}

fn statvfs_kb(path: &str) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let bs = s.f_frsize as u64;
    let total = s.f_blocks as u64 * bs / 1024;
    let free = s.f_bfree as u64 * bs / 1024;
    Some((total.saturating_sub(free), total))
}
