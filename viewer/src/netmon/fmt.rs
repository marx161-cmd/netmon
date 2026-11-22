//! Number formatting for narrow columns.

use unicode_width::UnicodeWidthChar;

pub fn kib(k: u64) -> String {
    let k = k as f64;
    if k < 1024.0 {
        format!("{k:.0}K")
    } else if k < 1024.0 * 1024.0 {
        format!("{:.0}M", k / 1024.0)
    } else if k < 1024.0 * 1024.0 * 1024.0 {
        let g = k / 1024.0 / 1024.0;
        if g >= 100.0 { format!("{g:.0}G") } else { format!("{g:.1}G") }
    } else {
        format!("{:.1}T", k / 1024.0 / 1024.0 / 1024.0)
    }
}

pub fn rate(b: u64) -> String {
    let b = b as f64;
    if b < 1000.0 {
        format!("{b:.0}B")
    } else if b < 1e6 {
        format!("{:.0}K", b / 1024.0)
    } else if b < 1e9 {
        let m = b / 1024.0 / 1024.0;
        if m >= 10.0 { format!("{m:.0}M") } else { format!("{m:.1}M") }
    } else {
        format!("{:.1}G", b / 1024.0 / 1024.0 / 1024.0)
    }
}

pub fn mhz(m: u32) -> String {
    if m >= 1000 { format!("{:.2}GHz", m as f32 / 1000.0) } else { format!("{m}MHz") }
}

pub fn pct(p: f32) -> String {
    if p >= 9.95 { format!("{p:.0}%") } else { format!("{p:.1}%") }
}

pub fn uptime(s: u64) -> String {
    let (d, h, m) = (s / 86400, (s % 86400) / 3600, (s % 3600) / 60);
    if d > 0 { format!("{d}d{h}h") } else if h > 0 { format!("{h}h{m}m") } else { format!("{m}m") }
}

pub fn ago(secs: u64) -> String {
    if secs < 90 {
        format!("{secs}s")
    } else if secs < 5400 {
        format!("{}m", secs / 60)
    } else if secs < 172800 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86400)
    }
}

/// Truncate to a display width (no ellipsis; columns are tight).
pub fn trunc(s: &str, w: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw > w {
            break;
        }
        used += cw;
        out.push(c);
    }
    out
}

pub fn width(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}
