//! Small, allocation-light helpers for reading procfs / sysfs.

use std::fs::File;
use std::io::Read;

/// Read a whole (small) file into `buf` (cleared first). Returns false on error.
pub fn read_into(path: &str, buf: &mut Vec<u8>) -> bool {
    buf.clear();
    match File::open(path) {
        Ok(mut f) => f.read_to_end(buf).is_ok(),
        Err(_) => false,
    }
}

pub fn read_string(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

pub fn read_u64(path: &str) -> Option<u64> {
    read_string(path)?.trim().parse().ok()
}

pub fn read_i64(path: &str) -> Option<i64> {
    read_string(path)?.trim().parse().ok()
}

/// Parse an unsigned integer at the start of `s` (after leading spaces).
pub fn parse_u64(s: &[u8]) -> u64 {
    let mut v = 0u64;
    for &c in s.iter().skip_while(|c| **c == b' ' || **c == b'\t') {
        if c.is_ascii_digit() {
            v = v.wrapping_mul(10).wrapping_add((c - b'0') as u64);
        } else {
            break;
        }
    }
    v
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Clock ticks per second (USER_HZ).
pub fn clk_tck() -> f64 {
    let v = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if v > 0 { v as f64 } else { 100.0 }
}

pub fn page_kb() -> u64 {
    let v = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if v > 0 { v as u64 / 1024 } else { 4 }
}
