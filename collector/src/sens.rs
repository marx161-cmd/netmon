//! Further readings beyond the fixed fields of a sample: power rails, temperatures, throttling, fans,
//! pressure. Everything is read-only from /sys and /proc. Fast-moving groups (power, pressure) are read
//! with every sample, the rest every `SLOW_EVERY` samples and repeated in between.

use netmon_proto::Sens;

use crate::util::{read_i64, read_string};

const SLOW_EVERY: u32 = 5;

fn sens(g: &str, n: impl Into<String>, v: f32, u: &str) -> Sens {
    Sens { g: g.into(), n: n.into(), v, u: u.into() }
}

/// `/proc/pressure/<what>`: (some avg10, full avg10). The cpu file has no meaningful "full" line.
pub fn parse_psi(text: &str) -> (Option<f32>, Option<f32>) {
    let get = |kind: &str| {
        text.lines()
            .find(|l| l.starts_with(kind))
            .and_then(|l| l.split_whitespace().find_map(|w| w.strip_prefix("avg10=")))
            .and_then(|v| v.parse::<f32>().ok())
    };
    (get("some"), get("full"))
}

/// A Pixel power-monitor file (`/sys/bus/iio/devices/iio:deviceN/energy_value`):
/// `t=<ms>` then lines `CH3(T=<ms>)[S4M_VDD_CPU], <microjoules since boot>`. Returns (ms, [(rail, µJ)]).
pub fn parse_energy(text: &str) -> (u64, Vec<(String, u64)>) {
    let mut t = 0;
    let mut out = Vec::new();
    for l in text.lines() {
        if let Some(v) = l.strip_prefix("t=") {
            t = v.trim().parse().unwrap_or(0);
        } else if let (Some(a), Some(b)) = (l.find('['), l.find(']')) {
            if let Some(uj) = l[b + 1..].trim_start_matches(',').trim().parse::<u64>().ok().filter(|_| a < b) {
                out.push((l[a + 1..b].to_string(), uj));
            }
        }
    }
    (t, out)
}

/// What a Pixel supply rail feeds, in plain words; rails of one consumer share a name and are added up.
pub fn rail_name(raw: &str) -> &'static str {
    let r = raw.trim_end_matches("_M"); // the memory supply of the same block
    match r {
        "S4M_VDD_CPU" | "S11M_VDD_CPU" => "CPU little",
        "S3M_VDD_CPU1" | "S12M_VDD_CPU1" => "CPU mid",
        "S2M_VDD_CPU2" => "CPU big",
        "S2S_VDD_GPU" | "S10S_VDD_INFRA_MM_GPU" => "GPU",
        "S7M_VDD_TPU" | "S9M_VDD_TPU" => "NPU",
        "S5M_VDD_AUR" => "DSP",
        "S10M_VDD_AOC" => "always-on",
        "S1M_VDD_AMB" => "ambient",
        "S1S_VDD_MM" => "multimedia",
        "S4S_VDD2H_MEM" | "S5S_VDDQ_MEM" => "memory",
        "S8S_VDD_GMC" => "memory ctrl",
        "S9S_VDD_INFRA" => "infra",
        "S11S_UFS_VCC" => "storage",
        "VSYS_PWR_DISP_G1" | "VSYS_PWR_DISP_G2" => "display",
        "VSYS_PWR_MODEM" => "modem",
        "VSYS_PWR_RFFE" => "radio",
        "VSYS_PWR_WLAN_BT" => "Wi-Fi/BT",
        "VSYS_PWR_CAM_G1" | "VSYS_PWR_CAM_G2" => "camera",
        // measured 2026-12-27: this rail tracks battery current x voltage, it is the phone's whole draw
        "VSYS_PWR_VBATT" => "whole phone",
        _ => "regulators",
    }
}

/// The whole-phone figure first, the consumers after it, biggest first.
pub fn order_watts(mut w: Vec<(&'static str, f32)>) -> Vec<(&'static str, f32)> {
    w.sort_by(|a, b| (b.0 == "whole phone").cmp(&(a.0 == "whole phone")).then(b.1.total_cmp(&a.1)));
    w
}

/// A Pixel thermal zone in plain words; None for zones that repeat another one.
pub fn zone_name(kind: &str) -> Option<String> {
    let fixed = match kind {
        "BIG" => "CPU big",
        "BIG_MID" => "CPU big-mid",
        "MID" => "CPU mid",
        "LITTLE" => "CPU little",
        "GPU" => "GPU",
        "TPU" => "NPU",
        "AUR" => "DSP",
        "ISP" => "camera ISP",
        "MEM" => "memory",
        "AOC" => "always-on",
        "soc_therm" => "SoC",
        "battery" => "battery",
        "charging_therm" => "charger",
        "usb_pwr_therm" => "USB port",
        "disp0_therm" => "display",
        "flash_therm" => "camera flash",
        "north_therm" => "board north",
        "quiet_therm" => "board quiet",
        "rf1_therm" => "radio 1",
        "rf2_therm" => "radio 2",
        "rfpa_therm" => "radio amplifier",
        "batt_vs" | "max77779fg" | "soc" | "dc-mains" | "cp-therm-adc" | "mdis_morepower" | "thb_hda" => return None,
        other => return Some(match other.strip_prefix("cp_on_chip_") {
            Some(n) => format!("modem chip {n}"),
            None => other.to_string(),
        }),
    };
    Some(fixed.to_string())
}

/// What a Pixel cooling device holds back, in plain words.
pub fn cooling_name(kind: &str) -> String {
    if let Some(n) = kind.strip_prefix("cpufreq-cpu") {
        return format!("CPU clock, cores {n}+");
    }
    if let Some(n) = kind.strip_prefix("thermal-uclamp-") {
        return format!("CPU load cap, cores {n}+");
    }
    if kind.starts_with("devfreq-") && kind.contains("gpu") {
        return "GPU clock".into();
    }
    match kind {
        "gpu-tj" => "GPU (junction)",
        "tpu_cooling" => "NPU",
        "gxp-cooling" => "DSP",
        "chg_mdis" => "charging",
        "dc_icl" => "charger input",
        "usbc-port" => "USB port",
        other => other,
    }
    .to_string()
}

/// Watts per consumer from two readings of the rails, biggest first. `dt_ms` from the files' own clocks.
pub fn rail_watts(before: &[(String, u64)], now: &[(String, u64)], dt_ms: u64) -> Vec<(&'static str, f32)> {
    let mut out: Vec<(&'static str, f32)> = Vec::new();
    if dt_ms == 0 {
        return out;
    }
    for (rail, uj) in now {
        let Some((_, prev)) = before.iter().find(|(r, _)| r == rail) else { continue };
        let w = uj.saturating_sub(*prev) as f32 / (dt_ms as f32 * 1000.0);
        let name = rail_name(rail);
        match out.iter_mut().find(|(n, _)| *n == name) {
            Some(e) => e.1 += w,
            None => out.push((name, w)),
        }
    }
    out.sort_by(|a, b| b.1.total_cmp(&a.1));
    out
}

/// A thermal zone's millidegrees as °C, None for the placeholders zones show while off (-274 °C, 0, raw ADC counts).
pub fn real_temp(milli: i64) -> Option<f32> {
    let c = milli as f32 / 1000.0;
    (5.0..=150.0).contains(&c).then_some(c)
}

pub struct Sensors {
    /// Power-monitor files (Pixel) with their previous reading.
    rails: Vec<(String, u64, Vec<(String, u64)>)>,
    android: bool,
    tick: u32,
    slow: Vec<Sens>,
}

impl Sensors {
    pub fn new(android: bool) -> Self {
        let mut rails = Vec::new();
        for e in std::fs::read_dir("/sys/bus/iio/devices").into_iter().flatten().filter_map(|e| e.ok()) {
            let f = format!("{}/energy_value", e.path().display());
            if read_string(&f).is_some_and(|s| !parse_energy(&s).1.is_empty()) {
                rails.push((f, 0, Vec::new()));
            }
        }
        rails.sort();
        Self { rails, android, tick: 0, slow: Vec::new() }
    }

    pub fn sample(&mut self) -> Vec<Sens> {
        let mut out = Vec::new();
        // power per consumer (Pixel)
        let mut watts: Vec<(&'static str, f32)> = Vec::new();
        for (file, t_prev, prev) in &mut self.rails {
            let Some((t, now)) = read_string(file).map(|s| parse_energy(&s)) else { continue };
            if *t_prev != 0 {
                for (n, w) in rail_watts(prev, &now, t.saturating_sub(*t_prev)) {
                    match watts.iter_mut().find(|(k, _)| *k == n) {
                        Some(e) => e.1 += w,
                        None => watts.push((n, w)),
                    }
                }
            }
            *t_prev = t;
            *prev = now;
        }
        out.extend(order_watts(watts).into_iter().map(|(n, w)| sens("pw", n, w, "W")));
        // pressure: share of the last 10 s in which work was stalled
        for (what, label) in [("cpu", "CPU"), ("memory", "memory"), ("io", "disk")] {
            if let Some((some, full)) = read_string(&format!("/proc/pressure/{what}")).map(|s| parse_psi(&s)) {
                if let Some(v) = some {
                    out.push(sens("psi", label, v, "%"));
                }
                if let Some(v) = full.filter(|_| what != "cpu") {
                    out.push(sens("psi", format!("{label} (all stalled)"), v, "%"));
                }
            }
        }
        if self.tick % SLOW_EVERY == 0 {
            self.slow = if self.android { android_slow() } else { hwmon_slow() };
        }
        self.tick = self.tick.wrapping_add(1);
        out.extend(self.slow.iter().cloned());
        out
    }
}

fn android_slow() -> Vec<Sens> {
    let mut out = Vec::new();
    let mut zones: Vec<(String, f32)> = Vec::new();
    let mut cool: Vec<Sens> = Vec::new();
    for e in std::fs::read_dir("/sys/class/thermal").into_iter().flatten().filter_map(|e| e.ok()) {
        let d = e.path().display().to_string();
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("thermal_zone") {
            if let (Some(kind), Some(t)) = (read_string(&format!("{d}/type")).and_then(|k| zone_name(k.trim())), read_i64(&format!("{d}/temp")).and_then(real_temp)) {
                zones.push((kind, t));
            }
        } else if name.starts_with("cooling_device") {
            let (Some(kind), Some(cur), Some(max)) = (read_string(&format!("{d}/type")), read_i64(&format!("{d}/cur_state")), read_i64(&format!("{d}/max_state"))) else { continue };
            if max > 0 {
                cool.push(sens("thr", cooling_name(kind.trim()), cur as f32 / max as f32 * 100.0, "%"));
            }
        }
    }
    zones.sort_by(|a, b| b.1.total_cmp(&a.1));
    out.extend(zones.into_iter().map(|(n, t)| sens("t", n, t, "°C")));
    cool.sort_by(|a, b| b.v.total_cmp(&a.v).then(a.n.cmp(&b.n)));
    out.extend(cool);
    let b = "/sys/class/power_supply/battery";
    if let Some(c) = read_i64(&format!("{b}/cycle_count")) {
        out.push(sens("misc", "battery cycles", c as f32, ""));
    }
    if let (Some(full), Some(design)) = (read_i64(&format!("{b}/charge_full")), read_i64(&format!("{b}/charge_full_design")).filter(|d| *d > 0)) {
        out.push(sens("misc", "battery capacity left", full as f32 / design as f32 * 100.0, "%"));
    }
    if let Some(uv) = read_i64(&format!("{b}/voltage_now")) {
        out.push(sens("misc", "battery voltage", uv as f32 / 1e6, "V"));
    }
    for e in std::fs::read_dir("/sys/class/backlight").into_iter().flatten().filter_map(|e| e.ok()).take(1) {
        let d = e.path().display().to_string();
        if let (Some(cur), Some(max)) = (read_i64(&format!("{d}/brightness")), read_i64(&format!("{d}/max_brightness")).filter(|m| *m > 0)) {
            out.push(sens("misc", "display brightness", cur as f32 / max as f32 * 100.0, "%"));
        }
    }
    out
}

/// What a hwmon chip is, in plain words (None: its readings are already in the fixed fields).
pub fn chip_name(hwmon: &str) -> &str {
    match hwmon {
        "nvme" => "NVMe",
        "k10temp" | "coretemp" => "CPU",
        "gigabyte_wmi" => "board",
        "acpitz" => "ACPI",
        "amdgpu" => "GPU",
        other => other,
    }
}

fn hwmon_slow() -> Vec<Sens> {
    let mut temps: Vec<(String, f32)> = Vec::new();
    let mut fans = Vec::new();
    let mut misc = Vec::new();
    let mut dirs: Vec<_> = std::fs::read_dir("/sys/class/hwmon").into_iter().flatten().filter_map(|e| e.ok()).map(|e| e.path().display().to_string()).collect();
    dirs.sort();
    let mut seen: std::collections::HashMap<String, u32> = Default::default();
    for d in dirs {
        let Some(chip) = read_string(&format!("{d}/name")).map(|s| s.trim().to_string()) else { continue };
        let nth = seen.entry(chip.clone()).or_insert(0);
        *nth += 1;
        let mut who = if *nth > 1 { format!("{} {}", chip_name(&chip), nth) } else { chip_name(&chip).to_string() };
        if chip == "amdgpu" {
            // the same files amd-smi reads (amd-smi itself crashes on this box, 2026-12-27)
            let dev = format!("{d}/device");
            let vram = read_i64(&format!("{dev}/mem_info_vram_total")).unwrap_or(0);
            who = gpu_kind(vram).to_string();
            if let Some(v) = read_i64(&format!("{dev}/mem_busy_percent")) {
                misc.push(sens("misc", format!("{who} memory controller busy"), v as f32, "%"));
            }
            if let (Some(sp), Some(w)) = (read_string(&format!("{dev}/current_link_speed")), read_i64(&format!("{dev}/current_link_width"))) {
                if let Some(gts) = sp.split_whitespace().next().and_then(|v| v.parse::<f32>().ok()) {
                    misc.push(sens("misc", format!("{who} PCIe link x{w}"), gts, "GT/s"));
                }
            }
            for i in 0..=2 {
                if let Some(mv) = read_i64(&format!("{d}/in{i}_input")) {
                    let label = read_string(&format!("{d}/in{i}_label")).map(|s| s.trim().to_string()).unwrap_or_else(|| i.to_string());
                    misc.push(sens("misc", format!("{who} voltage {label}"), mv as f32 / 1000.0, "V"));
                }
            }
            if let Some(uw) = read_i64(&format!("{d}/power1_cap")).filter(|v| *v > 0) {
                misc.push(sens("misc", format!("{who} power limit"), uw as f32 / 1e6, "W"));
            }
        }
        for i in 1..=8 {
            if let Some(t) = read_i64(&format!("{d}/temp{i}_input")).and_then(real_temp) {
                let label = read_string(&format!("{d}/temp{i}_label")).map(|s| s.trim().to_string()).unwrap_or_else(|| i.to_string());
                temps.push((format!("{who} {label}"), t));
            }
            if let Some(rpm) = read_i64(&format!("{d}/fan{i}_input")) {
                fans.push(sens("fan", format!("{who} fan"), rpm as f32, "rpm"));
            }
        }
    }
    temps.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut out: Vec<Sens> = temps.into_iter().map(|(n, t)| sens("t", n, t, "°C")).collect();
    out.extend(fans);
    out.extend(misc);
    out
}

/// "dGPU" for a card with its own memory (more than 4 GiB of VRAM), else "iGPU".
pub fn gpu_kind(vram_bytes: i64) -> &'static str {
    if vram_bytes > 4 << 30 { "dGPU" } else { "iGPU" }
}

/// `Gpu:` line of /proc/meminfo (Pixel: memory the GPU driver holds), in kB.
pub fn meminfo_gpu_kb(text: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix("Gpu:")).and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psi_some_and_full() {
        let t = "some avg10=28.49 avg60=19.35 avg300=17.44 total=1\nfull avg10=2.48 avg60=0.64 avg300=0.29 total=2\n";
        assert_eq!(parse_psi(t), (Some(28.49), Some(2.48)));
        assert_eq!(parse_psi("garbage"), (None, None));
    }

    #[test]
    fn energy_file_gives_time_and_rails() {
        let t = "t=238274682\nCH0(T=238274682)[S1M_VDD_AMB], 22253254123\nCH3(T=238274682)[S4M_VDD_CPU], 27723221018\n";
        let (ms, rails) = parse_energy(t);
        assert_eq!(ms, 238274682);
        assert_eq!(rails, vec![("S1M_VDD_AMB".to_string(), 22253254123), ("S4M_VDD_CPU".to_string(), 27723221018)]);
    }

    #[test]
    fn watts_are_energy_over_time_summed_per_consumer_biggest_first() {
        let r = |a: u64, b: u64, c: u64| vec![("S4M_VDD_CPU".to_string(), a), ("S11M_VDD_CPU_M".to_string(), b), ("VSYS_PWR_DISP_G1".to_string(), c)];
        // one second: 0.5 J + 0.25 J for the little cores, 2 J for the display
        let w = rail_watts(&r(1_000_000, 0, 0), &r(1_500_000, 250_000, 2_000_000), 1000);
        assert_eq!(w, vec![("display", 2.0), ("CPU little", 0.75)]);
        assert!(rail_watts(&r(0, 0, 0), &r(1, 1, 1), 0).is_empty(), "no time passed");
    }

    #[test]
    fn unknown_rails_are_regulators_and_memory_supplies_follow_their_block() {
        assert_eq!(rail_name("S7M_VDD_TPU"), "NPU");
        assert_eq!(rail_name("S9M_VDD_TPU_M"), "NPU");
        assert_eq!(rail_name("S6M_LLDO1"), "regulators");
    }

    #[test]
    fn gpu_memory_line_of_meminfo() {
        assert_eq!(meminfo_gpu_kb("MemTotal: 1 kB\nGpu:              840004 kB\n"), Some(840004));
        assert_eq!(meminfo_gpu_kb("MemTotal: 1 kB\n"), None);
        assert_eq!(gpu_kind(16 << 30), "dGPU");
        assert_eq!(gpu_kind(512 << 20), "iGPU");
    }

    #[test]
    fn the_battery_rail_is_the_whole_phone_and_comes_first() {
        assert_eq!(rail_name("VSYS_PWR_VBATT"), "whole phone");
        assert_eq!(rail_name("S8M_LLDO2"), "regulators");
        let r = |a: u64, b: u64| vec![("VSYS_PWR_DISP_G1".to_string(), a), ("VSYS_PWR_VBATT".to_string(), b)];
        let w = order_watts(rail_watts(&r(0, 0), &r(3_000_000, 2_000_000), 1000));
        assert_eq!(w[0].0, "whole phone", "first even when a part reads higher");
    }

    #[test]
    fn pixel_zone_and_throttle_names_in_plain_words() {
        assert_eq!(zone_name("BIG"), Some("CPU big".to_string()));
        assert_eq!(zone_name("cp_on_chip_3"), Some("modem chip 3".to_string()));
        assert_eq!(zone_name("usb_pwr_therm"), Some("USB port".to_string()));
        assert_eq!(zone_name("batt_vs"), None, "a second reading of the battery");
        assert_eq!(zone_name("mystery"), Some("mystery".to_string()));
        assert_eq!(cooling_name("cpufreq-cpu5"), "CPU clock, cores 5+");
        assert_eq!(cooling_name("thermal-uclamp-7"), "CPU load cap, cores 7+");
        assert_eq!(cooling_name("devfreq-34f00000.gpu0"), "GPU clock");
        assert_eq!(cooling_name("tpu_cooling"), "NPU");
        assert_eq!(cooling_name("chg_mdis"), "charging");
    }

    #[test]
    fn placeholder_temperatures_are_dropped() {
        assert_eq!(real_temp(43000), Some(43.0));
        assert_eq!(real_temp(-274000), None, "zone of a block that is off");
        assert_eq!(real_temp(0), None);
        assert_eq!(real_temp(960), None, "a raw ADC count, not a temperature");
    }

    #[test]
    fn the_history_copy_keeps_only_what_is_graphed() {
        let mut s = netmon_proto::Snapshot::default();
        s.procs = vec![netmon_proto::Proc::default()];
        s.sens = ["pw", "psi", "t", "fan", "thr", "misc"].iter().map(|g| sens(g, "x", 1.0, "")).collect();
        let h = s.history_copy();
        assert!(h.bl && h.procs.is_empty());
        assert_eq!(h.sens.iter().map(|x| x.g.as_str()).collect::<Vec<_>>(), ["pw", "psi", "t", "fan"]);
    }

    #[test]
    fn a_sample_without_sensors_is_written_as_before() {
        assert!(!serde_json::to_string(&netmon_proto::Snapshot::default()).unwrap().contains("sens"));
    }
}
