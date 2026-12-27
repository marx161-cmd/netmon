//! Google Pixel (Tensor) sources: PowerVR GPU load, EdgeTPU (NPU) load, battery, thermal zones, Android user
//! names. Same files and maths as the homelab btop's Pixel backend (`pixel-gpu-tpu-zram.patch`, btop 1.4.8-1,
//! see docs-consolidated/60-pixel-blazer.md "btop with GPU / TPU / zram"):
//!   GPU busy = growth of the summed `uid_time_in_state` rows (ms busy per UID and frequency step) / wall time
//!   NPU busy = growth of the summed `tpu_usage` rows (microseconds busy per UID and frequency) / wall time
//! Like that btop this wants root on the phone: without it /proc shows only the caller's own processes.

use std::collections::HashMap;
use std::time::Instant;

use netmon_proto::{Bat, Gpu};

use crate::util::*;

/// `uid_time_in_state`: a header line, then `<uid>: <ms busy per frequency step>...`. Returns ms busy per UID.
pub fn parse_uid_time(text: &str) -> HashMap<u32, u64> {
    let mut out = HashMap::new();
    for line in text.lines().skip(1) {
        let mut it = line.split_whitespace();
        let Some(uid) = it.next().and_then(|u| u.strip_suffix(':')).and_then(|u| u.parse::<u32>().ok()) else { continue };
        let sum: u64 = it.filter_map(|v| v.parse::<u64>().ok()).sum();
        *out.entry(uid).or_insert(0) += sum;
    }
    out
}

/// `tpu_usage`: header `uid: <kHz>...`, then `<uid>: <microseconds busy per frequency>...`. Returns the header
/// frequencies and, per frequency column, the time summed over all UIDs. Columns past the header are ignored.
pub fn parse_tpu(text: &str) -> (Vec<u64>, Vec<u64>) {
    let mut lines = text.lines();
    let freqs: Vec<u64> = lines.next().map(|h| h.split_whitespace().skip(1).filter_map(|v| v.parse().ok()).collect()).unwrap_or_default();
    let mut cols = vec![0u64; freqs.len()];
    for line in lines {
        for (c, v) in cols.iter_mut().zip(line.split_whitespace().skip(1)) {
            *c += v.parse::<u64>().unwrap_or(0);
        }
    }
    (freqs, cols)
}

/// Busy share in percent: `grown` units of busy time (`per_sec` of them make one second) over `dt` seconds.
pub fn busy_pct(grown: u64, per_sec: f64, dt: f64) -> f32 {
    if dt <= 0.05 {
        return 0.0;
    }
    (grown as f64 / per_sec / dt * 100.0).clamp(0.0, 100.0) as f32
}

/// The frequency (MHz) whose column grew most between two reads; None when nothing grew.
pub fn busiest_mhz(freqs_khz: &[u64], before: &[u64], now: &[u64]) -> Option<u32> {
    let mut best: Option<(u64, u64)> = None;
    for (i, f) in freqs_khz.iter().enumerate() {
        let d = now.get(i).copied().unwrap_or(0).saturating_sub(before.get(i).copied().unwrap_or(0));
        if d > 0 && best.is_none_or(|(bd, _)| d > bd) {
            best = Some((d, *f));
        }
    }
    best.map(|(_, f)| (f / 1000) as u32)
}

/// A thermal zone reading in millidegrees; a sensor that is switched off reads -274000.
pub fn zone_temp(milli: i64) -> Option<f32> {
    (milli > -40_000 && milli < 150_000).then(|| milli as f32 / 1000.0)
}

/// Android user name of a UID, as btop's Pixel backend names them; app UIDs get the last part of their
/// package name (`pkgs` = app id -> that name).
pub fn android_user(uid: u32, pkgs: &HashMap<u32, String>) -> String {
    let app = uid % 100_000;
    match app {
        0 => "root".into(),
        1000 => "system".into(),
        2000 => "shell".into(),
        a if a < 10_000 => format!("uid{a}"),
        a => pkgs.get(&a).cloned().unwrap_or_else(|| format!("u{}_a{}", uid / 100_000, a - 10_000)),
    }
}

/// `/data/system/packages.list`: `<package> <uid> ...` per line. First package of a UID wins.
pub fn parse_packages(text: &str) -> HashMap<u32, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let (Some(pkg), Some(uid)) = (it.next(), it.next().and_then(|u| u.parse::<u32>().ok())) else { continue };
        out.entry(uid).or_insert_with(|| pkg.rsplit('.').next().unwrap_or(pkg).to_string());
    }
    out
}

/// Battery from the values of `/sys/class/power_supply/battery`: capacity (%), status, temp (tenths of a
/// degree), current_now (microamps, negative while discharging), voltage_now (microvolts).
pub fn battery(capacity: Option<i64>, status: &str, temp: Option<i64>, ua: Option<i64>, uv: Option<i64>) -> Option<Bat> {
    let pct = capacity? as f32;
    let w = match (ua, uv) {
        (Some(a), Some(v)) => Some((a as f64 * v as f64 / 1e12) as f32),
        _ => None,
    };
    Some(Bat { pct, chg: matches!(status.trim(), "Charging" | "Full"), temp: temp.map(|t| t as f32 / 10.0), w })
}

/// Path of the `temp` file of the thermal zone with this type.
pub fn find_zone(kind: &str) -> Option<String> {
    for e in std::fs::read_dir("/sys/class/thermal").ok()?.filter_map(|e| e.ok()) {
        let p = e.path();
        if !e.file_name().to_string_lossy().starts_with("thermal_zone") {
            continue;
        }
        if read_string(&format!("{}/type", p.display())).is_some_and(|t| t.trim() == kind) {
            return Some(format!("{}/temp", p.display()));
        }
    }
    None
}

pub fn read_battery() -> Option<Bat> {
    let b = "/sys/class/power_supply/battery";
    let status = read_string(&format!("{b}/status"))?;
    battery(
        read_i64(&format!("{b}/capacity")),
        &status,
        read_i64(&format!("{b}/temp")),
        read_i64(&format!("{b}/current_now")),
        read_i64(&format!("{b}/voltage_now")),
    )
}

struct GpuSrc {
    devfreq: String,
    uid_time: String,
    thermal: Option<String>,
    last: Option<(u64, Instant)>,
    last_temp: Option<f32>,
}

struct TpuSrc {
    dev: String,
    last: Option<(Vec<u64>, u64, Instant)>, // columns, runtime-PM active ms
}

pub struct Pixel {
    gpu: Option<GpuSrc>,
    tpu: Option<TpuSrc>,
}

impl Pixel {
    /// None on a machine with neither device (every machine that is not a Pixel).
    pub fn probe() -> Option<Self> {
        let mut gpu = None;
        for e in std::fs::read_dir("/sys/class/devfreq").into_iter().flatten().filter_map(|e| e.ok()) {
            let d = e.path().display().to_string();
            let Ok(dev) = std::fs::canonicalize(format!("{d}/device")) else { continue };
            let uid_time = format!("{}/uid_time_in_state", dev.display());
            if read_string(&uid_time).is_some_and(|s| !s.is_empty()) && read_u64(&format!("{d}/cur_freq")).is_some() {
                gpu = Some(GpuSrc { devfreq: d, uid_time, thermal: find_zone("GPU"), last: None, last_temp: None });
                break;
            }
        }
        let mut tpu = None;
        for e in std::fs::read_dir("/sys/class/edgetpu").into_iter().flatten().filter_map(|e| e.ok()) {
            let Ok(dev) = std::fs::canonicalize(e.path().join("device")) else { continue };
            let dev = dev.display().to_string();
            if read_string(&format!("{dev}/tpu_usage")).is_some_and(|s| !parse_tpu(&s).0.is_empty()) {
                tpu = Some(TpuSrc { dev, last: None });
                break;
            }
        }
        (gpu.is_some() || tpu.is_some()).then_some(Self { gpu, tpu })
    }

    pub fn sample(&mut self) -> Vec<Gpu> {
        let mut out = Vec::new();
        let now = Instant::now();
        if let Some(g) = &mut self.gpu {
            let total: u64 = read_string(&g.uid_time).map(|s| parse_uid_time(&s).values().sum()).unwrap_or(0);
            let use_ = g.last.map(|(prev, at)| busy_pct(total.saturating_sub(prev), 1000.0, now.duration_since(at).as_secs_f64()));
            g.last = Some((total, now));
            // the zone reads -274000 while the GPU is power-gated: keep the last real value, as btop does
            if let Some(t) = g.thermal.as_deref().and_then(read_i64).and_then(zone_temp) {
                g.last_temp = Some(t);
            }
            out.push(Gpu {
                name: "PowerVR".into(),
                kind: "GPU".into(),
                vendor: "pixel".into(),
                use_,
                sclk: read_u64(&format!("{}/cur_freq", g.devfreq)).map(|hz| (hz / 1_000_000) as u32),
                temp: g.last_temp,
                ..Gpu::default()
            });
        }
        if let Some(t) = &mut self.tpu {
            let (freqs, cols) = read_string(&format!("{}/tpu_usage", t.dev)).map(|s| parse_tpu(&s)).unwrap_or_default();
            let on_ms = read_u64(&format!("{}/power/runtime_active_time", t.dev)).unwrap_or(0);
            let (mut use_, mut sclk, mut eng) = (None, None, Vec::new());
            if let Some((prev, prev_on, at)) = &t.last {
                let dt = now.duration_since(*at).as_secs_f64();
                let grown = cols.iter().sum::<u64>().saturating_sub(prev.iter().sum());
                use_ = Some(busy_pct(grown, 1e6, dt));
                sclk = busiest_mhz(&freqs, prev, &cols);
                // share of time the TPU power domain was on (includes the autosuspend tail)
                eng.push(("on".to_string(), busy_pct(on_ms.saturating_sub(*prev_on), 1000.0, dt)));
            }
            t.last = Some((cols, on_ms, now));
            out.push(Gpu { name: "Tensor TPU".into(), kind: "NPU".into(), vendor: "pixel".into(), use_, sclk, eng, ..Gpu::default() });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // first lines of the phone's own files, read 2026-12-27
    const UID_TIME: &str = "uid: 198000000 253000000 300000000\n10512: 0 0 51304\n1000: 10 20 30\n10512: 1 0 0\nbroken line\n";
    const TPU: &str = "uid: 883200 960000 691200\n0: 0 5 22336819\n1000: 1 0 1\n";

    #[test]
    fn uid_time_sums_each_uid_over_all_steps() {
        let m = parse_uid_time(UID_TIME);
        assert_eq!(m.get(&10512), Some(&51305), "a UID on two rows is added up");
        assert_eq!(m.get(&1000), Some(&60));
        assert_eq!(m.len(), 2, "the header and broken lines are no UIDs");
    }

    #[test]
    fn tpu_columns_are_summed_over_uids() {
        let (freqs, cols) = parse_tpu(TPU);
        assert_eq!(freqs, vec![883200, 960000, 691200]);
        assert_eq!(cols, vec![1, 5, 22336820]);
        assert_eq!(parse_tpu(""), (vec![], vec![]));
    }

    #[test]
    fn busy_is_time_grown_over_wall_time() {
        // 500 ms of GPU time in one second = 50 %
        assert_eq!(busy_pct(500, 1000.0, 1.0), 50.0);
        // 46 ms of TPU time (microseconds) in 30 s = 0.15 %, the planner measurement in the docs
        assert!((busy_pct(46_000, 1e6, 30.0) - 0.1533).abs() < 0.001);
        assert_eq!(busy_pct(5000, 1000.0, 1.0), 100.0, "UIDs can overlap: clamped");
        assert_eq!(busy_pct(500, 1000.0, 0.0), 0.0);
    }

    #[test]
    fn tpu_clock_is_the_column_that_grew_most() {
        let f = [883200, 960000, 1113600];
        assert_eq!(busiest_mhz(&f, &[0, 0, 10], &[0, 3, 5010]), Some(1113));
        assert_eq!(busiest_mhz(&f, &[1, 2, 3], &[1, 2, 3]), None, "no TPU work, no clock");
    }

    #[test]
    fn a_switched_off_sensor_has_no_temperature() {
        assert_eq!(zone_temp(-274000), None);
        assert_eq!(zone_temp(43000), Some(43.0));
    }

    #[test]
    fn android_uids_get_readable_names() {
        let pkgs = parse_packages("com.termux.shadereditor 10512 0 /data/x default:targetSdkVersion=34 none\nnot a line\n");
        assert_eq!(android_user(0, &pkgs), "root");
        assert_eq!(android_user(1000, &pkgs), "system");
        assert_eq!(android_user(2000, &pkgs), "shell");
        assert_eq!(android_user(1041, &pkgs), "uid1041");
        assert_eq!(android_user(10512, &pkgs), "shadereditor");
        assert_eq!(android_user(10300, &pkgs), "u0_a300", "an app missing from the list keeps Android's own name");
    }

    #[test]
    fn battery_power_is_signed_watts() {
        // the phone on 2026-12-27: 18 %, discharging, 34.4 C, -564843 uA at 3.673984 V
        let b = battery(Some(18), "Discharging\n", Some(344), Some(-564843), Some(3673984)).unwrap();
        assert_eq!(b.pct, 18.0);
        assert!(!b.chg);
        assert_eq!(b.temp, Some(34.4));
        assert!((b.w.unwrap() + 2.075).abs() < 0.01, "{:?}", b.w);
        assert!(battery(Some(80), "Charging", None, None, None).unwrap().chg);
        assert!(battery(None, "Charging", None, None, None).is_none());
    }
}
