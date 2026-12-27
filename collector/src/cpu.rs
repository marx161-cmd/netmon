//! CPU: /proc/stat deltas (logic as in btop's Linux collector, Apache-2.0,
//! aristocratos), per-core cpufreq, hwmon package temperature.

use crate::util::*;

#[derive(Default, Clone, Copy)]
struct Times {
    busy: u64,
    total: u64,
}

pub struct CpuCollector {
    prev: Vec<Times>, // [0] = aggregate, then per core
    freq_paths: Vec<String>,
    temp_path: Option<String>,
    pub name: String,
    buf: Vec<u8>,
}

impl CpuCollector {
    pub fn new() -> Self {
        let ncpu = std::fs::read_dir("/sys/devices/system/cpu")
            .map(|d| {
                d.filter_map(|e| e.ok())
                    .filter(|e| {
                        let n = e.file_name();
                        let n = n.to_string_lossy();
                        n.starts_with("cpu") && n[3..].chars().all(|c| c.is_ascii_digit()) && n.len() > 3
                    })
                    .count()
            })
            .unwrap_or(1);
        let freq_paths = (0..ncpu)
            .map(|i| format!("/sys/devices/system/cpu/cpu{i}/cpufreq/scaling_cur_freq"))
            .collect();
        Self {
            prev: Vec::new(),
            freq_paths,
            // a phone has no hwmon CPU sensor: its big-core thermal zone instead
            temp_path: find_cpu_temp().or_else(|| crate::pixel::find_zone("BIG")),
            name: cpu_name(),
            buf: Vec::with_capacity(4096),
        }
    }

    /// Returns (total %, per core %, MHz per core, temp).
    pub fn sample(&mut self) -> (f32, Vec<f32>, Vec<u32>, Option<f32>) {
        let mut cur: Vec<Times> = Vec::with_capacity(self.prev.len().max(17));
        if read_into("/proc/stat", &mut self.buf) {
            for line in self.buf.split(|c| *c == b'\n') {
                if !line.starts_with(b"cpu") {
                    break;
                }
                // cpu  user nice system idle iowait irq softirq steal guest guest_nice
                let mut it = line.split(|c| *c == b' ').filter(|s| !s.is_empty()).skip(1);
                let mut f = [0u64; 8];
                for v in f.iter_mut() {
                    *v = it.next().map(parse_u64).unwrap_or(0);
                }
                let total: u64 = f.iter().sum();
                let idle = f[3] + f[4];
                cur.push(Times { busy: total - idle, total });
            }
        }
        let pct = |a: Times, b: Times| -> f32 {
            let dt = a.total.saturating_sub(b.total);
            if dt == 0 {
                0.0
            } else {
                (a.busy.saturating_sub(b.busy) as f64 * 100.0 / dt as f64).clamp(0.0, 100.0) as f32
            }
        };
        let (tot, cores) = if self.prev.len() == cur.len() && !cur.is_empty() {
            (
                pct(cur[0], self.prev[0]),
                cur.iter().zip(self.prev.iter()).skip(1).map(|(a, b)| pct(*a, *b)).collect(),
            )
        } else {
            (0.0, vec![0.0; cur.len().saturating_sub(1)])
        };
        self.prev = cur;
        let mhz = self
            .freq_paths
            .iter()
            .map(|p| read_u64(p).map(|k| (k / 1000) as u32).unwrap_or(0))
            .collect();
        let temp = self
            .temp_path
            .as_deref()
            .and_then(read_i64)
            .map(|m| m as f32 / 1000.0);
        (tot, cores, mhz, temp)
    }
}

/// k10temp Tctl / coretemp Package / zenpower: the first label that looks like a package temp.
fn find_cpu_temp() -> Option<String> {
    let dir = std::fs::read_dir("/sys/class/hwmon").ok()?;
    let mut fallback = None;
    for e in dir.filter_map(|e| e.ok()) {
        let p = e.path();
        let name = read_string(&format!("{}/name", p.display())).unwrap_or_default();
        let name = name.trim();
        if !matches!(name, "k10temp" | "coretemp" | "zenpower" | "cpu_thermal") {
            continue;
        }
        for i in 1..=8 {
            let input = format!("{}/temp{i}_input", p.display());
            if std::fs::metadata(&input).is_err() {
                continue;
            }
            let label = read_string(&format!("{}/temp{i}_label", p.display())).unwrap_or_default();
            let label = label.trim();
            if label == "Tctl" || label == "Tdie" || label.starts_with("Package") {
                return Some(input);
            }
            if fallback.is_none() {
                fallback = Some(input);
            }
        }
    }
    fallback
}

fn cpu_name() -> String {
    let s = read_string("/proc/cpuinfo").unwrap_or_default();
    let raw = s
        .lines()
        .find(|l| l.starts_with("model name"))
        .and_then(|l| l.split(':').nth(1))
        .map(|v| v.trim().to_string())
        // ARM kernels print no model name; Android knows the SoC's ("Tensor G5")
        .or_else(|| {
            let out = std::process::Command::new("/system/bin/getprop").arg("ro.soc.model").output().ok()?;
            Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|v| !v.is_empty())
        })
        .unwrap_or_else(|| "CPU".into());
    // "AMD Ryzen 5 8600G w/ Radeon 760M Graphics" -> "Ryzen 5 8600G";
    // "Intel(R) Core(TM) i5-9500 CPU @ 3.00GHz" -> "i5-9500"
    let cleaned = raw
        .replace("(R)", "")
        .replace("(TM)", "")
        .replace("AMD ", "")
        .replace("Intel ", "")
        .replace("Core ", "");
    let cleaned = cleaned.split(" w/").next().unwrap_or(&cleaned);
    let cleaned = cleaned.split(" CPU").next().unwrap_or(cleaned);
    let cleaned = cleaned.split(" @").next().unwrap_or(cleaned);
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}
