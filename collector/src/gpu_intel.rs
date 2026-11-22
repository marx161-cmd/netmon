//! Intel i915 iGPU: per-engine busy % from the i915 PMU, computed like
//! intel_gpu_top: busy = d(<engine>-busy ns) / dt * 100 (logic of the homelab
//! btop patch `src/linux/intel_media.hpp`, Apache-2.0 like btop). Several
//! instances of one class (vcs0, vcs1, ...) -> the busiest one.
//! Needs cap_perfmon on the collector binary.

use crate::perf::Counter;
use crate::util::*;
use netmon_proto::Gpu;

pub struct IntelGpu {
    card: String, // /sys/class/drm/cardN
    pub info: Gpu,
    /// (label, counters) -- label "3D" is the overall use.
    engines: Vec<(&'static str, Vec<Counter>)>,
    energy: Option<Counter>,
    pub pmu_ok: bool,
}

impl IntelGpu {
    pub fn probe(card: &str, pci: &str) -> Self {
        let devid = read_string(&format!("{card}/device/device")).unwrap_or_default();
        let name = match devid.trim() {
            "0x3e92" | "0x3e91" | "0x3e98" | "0x9bc5" | "0x9bc8" => "UHD 630",
            "0x3e93" | "0x3e90" => "UHD 610",
            "0x4680" | "0x4692" => "UHD 770",
            _ => "Intel iGPU",
        };
        let mut engines: Vec<(&'static str, Vec<Counter>)> = Vec::new();
        let evs = std::fs::read_dir("/sys/bus/event_source/devices/i915/events")
            .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>())
            .unwrap_or_default();
        for (label, prefix) in [("3D", "rcs"), ("VID", "vcs"), ("VE", "vecs"), ("BLT", "bcs"), ("CCS", "ccs")] {
            let mut cs = Vec::new();
            for ev in evs.iter().filter(|e| e.starts_with(prefix) && e.ends_with("-busy")) {
                // "vcs0-busy" but not "vecs0-busy" for prefix "vcs"
                let inst = &ev[prefix.len()..ev.len() - 5];
                if !inst.chars().all(|c| c.is_ascii_digit()) {
                    continue;
                }
                if let Some(c) = Counter::open("i915", ev) {
                    cs.push(c);
                }
            }
            if !cs.is_empty() {
                engines.push((label, cs));
            }
        }
        let pmu_ok = !engines.is_empty();
        IntelGpu {
            card: card.into(),
            info: Gpu {
                name: name.into(),
                kind: "iGPU".into(),
                vendor: "intel".into(),
                pci: pci.into(),
                ..Default::default()
            },
            engines,
            energy: Counter::open("power", "energy-gpu"),
            pmu_ok,
        }
    }

    pub fn sample(&mut self) -> Gpu {
        let mut g = self.info.clone();
        g.sclk = read_u64(&format!("{}/gt_act_freq_mhz", self.card)).map(|v| v as u32);
        for (label, cs) in self.engines.iter_mut() {
            let mut best: Option<f32> = None;
            for c in cs.iter_mut() {
                // busy counter is in ns -> ns per second / 1e9 * 100 = percent
                if let Some(r) = c.rate() {
                    let p = (r / 1e7).clamp(0.0, 100.0) as f32;
                    best = Some(best.map_or(p, |b: f32| b.max(p)));
                }
            }
            if let Some(p) = best {
                if *label == "3D" {
                    g.use_ = Some(p);
                } else {
                    g.eng.push((label.to_string(), p));
                }
            }
        }
        if let Some(e) = self.energy.as_mut() {
            g.pw = e.rate().map(|w| w as f32); // J/s
        }
        g
    }
}
