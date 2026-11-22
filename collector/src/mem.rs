//! RAM, disk swap, zram (mm_stat), zswap (/proc/meminfo Zswap/Zswapped).

use crate::util::*;
use netmon_proto::{Mem, Zram};

pub fn sample(buf: &mut Vec<u8>) -> Mem {
    let mut m = Mem::default();
    let (mut free, mut buffers, mut cached, mut sreclaim, mut shmem) = (0, 0, 0, 0, 0);
    let (mut zswap, mut zswapped, mut have_zswap) = (0, 0, false);
    if read_into("/proc/meminfo", buf) {
        for line in buf.split(|c| *c == b'\n') {
            let Some(colon) = line.iter().position(|c| *c == b':') else { continue };
            let v = parse_u64(&line[colon + 1..]);
            match &line[..colon] {
                b"MemTotal" => m.total = v,
                b"MemFree" => free = v,
                b"MemAvailable" => m.avail = v,
                b"Buffers" => buffers = v,
                b"Cached" => cached = v,
                b"SReclaimable" => sreclaim = v,
                b"Shmem" => shmem = v,
                b"Zswap" => {
                    zswap = v;
                    have_zswap = true
                }
                b"Zswapped" => zswapped = v,
                _ => {}
            }
        }
    }
    m.cached = (cached + sreclaim).saturating_sub(shmem);
    m.used = m.total.saturating_sub(free + buffers + m.cached);
    if have_zswap && (zswap > 0 || zswapped > 0) {
        m.zswap = Some((zswap, zswapped));
    }

    // /proc/swaps: Filename Type Size Used Priority (KiB); skip zram (reported below).
    if read_into("/proc/swaps", buf) {
        for line in buf.split(|c| *c == b'\n').skip(1) {
            let f: Vec<&[u8]> = line.split(|c| *c == b' ' || *c == b'\t').filter(|s| !s.is_empty()).collect();
            if f.len() < 4 || f[0].starts_with(b"/dev/zram") {
                continue;
            }
            m.swap_total += parse_u64(f[2]);
            m.swap_used += parse_u64(f[3]);
        }
    }

    // zram: mm_stat = orig_data_size compr_data_size mem_used_total ... (bytes)
    let mut z = Zram::default();
    let mut any = false;
    for i in 0..4 {
        let base = format!("/sys/block/zram{i}");
        let Some(size) = read_u64(&format!("{base}/disksize")) else { continue };
        if size == 0 {
            continue;
        }
        if read_into(&format!("{base}/mm_stat"), buf) {
            let f: Vec<u64> = buf
                .split(|c| *c == b' ' || *c == b'\n')
                .filter(|s| !s.is_empty())
                .take(3)
                .map(parse_u64)
                .collect();
            if f.len() == 3 {
                any = true;
                z.size += size / 1024;
                z.orig += f[0] / 1024;
                z.compr += f[1] / 1024;
                z.used += f[2] / 1024;
            }
        }
    }
    if any {
        m.zram = Some(z);
    }
    m
}
