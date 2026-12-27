//! Per-machine state and history rings.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime};

use netmon_proto::Snapshot;
use ratatui::style::Color;

/// One hour at one sample a second.
pub const HIST: usize = 3600;

pub struct MachineCfg {
    pub name: String,
    pub addr: String,
    pub color: Color,
    /// Saturation of this machine's load colours (0..=1): what tells machines apart.
    pub sat: f32,
    /// `user@host[:port]` for process actions on this machine, when it is not one of the known ones.
    pub ssh: Option<String>,
    /// Some(command): this machine has no collector service. The viewer runs this command on it (over ssh)
    /// while its panel is open and reads the samples from the command's output. The Pixel.
    pub on_demand: Option<String>,
    /// Some(local shell command, exit 0 = that machine is at home): while it says so, an on-demand
    /// machine's collector is kept running also with its panel folded.
    pub home_check: Option<String>,
}

#[derive(Default)]
pub struct History {
    pub times: VecDeque<Instant>,
    pub series: HashMap<String, VecDeque<f32>>,
    /// Samples dropped from the front so far: sample `i` of a series has the absolute number `popped + i`.
    pub popped: u64,
}

impl History {
    /// Push one sample row; series missing from `row` get a 0 to stay aligned.
    pub fn push(&mut self, at: Instant, row: Vec<(String, f32)>) {
        self.times.push_back(at);
        let n = self.times.len();
        for (k, v) in row {
            let s = self.series.entry(k).or_default();
            while s.len() + 1 < n {
                s.push_back(0.0);
            }
            s.push_back(v);
        }
        for s in self.series.values_mut() {
            while s.len() < n {
                s.push_back(0.0);
            }
        }
        if self.times.len() > HIST {
            self.times.pop_front();
            self.popped += 1;
            for s in self.series.values_mut() {
                while s.len() > self.times.len() {
                    s.pop_front();
                }
            }
        }
    }

    /// Samples ever pushed (the absolute number of the next one).
    pub fn total(&self) -> u64 {
        self.popped + self.times.len() as u64
    }

    /// Seconds from the oldest to the newest sample held.
    pub fn span(&self) -> f32 {
        match (self.times.front(), self.times.back()) {
            (Some(a), Some(b)) => b.saturating_duration_since(*a).as_secs_f32(),
            _ => 0.0,
        }
    }

    pub fn get(&self, k: &str) -> Option<&VecDeque<f32>> {
        self.series.get(k)
    }
}

pub struct Machine {
    pub cfg: MachineCfg,
    pub snap: Option<Snapshot>,
    pub last_seen: Option<Instant>,
    pub last_seen_wall: Option<SystemTime>,
    pub err: Option<String>,
    pub hist: History,
    /// Collector time (`t`, ms) of the newest sample in `hist` (dedups a backlog after a reconnect).
    pub last_t: u64,
    /// Its on-demand collector is kept running although the panel may be folded (the machine is at home).
    pub kept: bool,
}

pub fn pct(used: u64, total: u64) -> f32 {
    if total == 0 { 0.0 } else { (used as f64 * 100.0 / total as f64) as f32 }
}

impl Machine {
    pub fn new(cfg: MachineCfg) -> Self {
        Self { cfg, snap: None, last_seen: None, last_seen_wall: None, err: None, hist: History::default(), last_t: 0, kept: false }
    }

    /// Back to "never seen": an on-demand machine whose panel was folded. Its history starts again on opening.
    pub fn reset(&mut self) {
        self.snap = None;
        self.last_seen = None;
        self.last_seen_wall = None;
        self.err = None;
        self.hist = History::default();
        self.last_t = 0;
    }

    /// Fresh = a snapshot within the last 3.5 s.
    pub fn online(&self) -> bool {
        self.last_seen.is_some_and(|t| t.elapsed().as_secs_f32() < 3.5)
    }

    /// History values of one snapshot (all in the units the graphs use).
    fn row(s: &Snapshot) -> Vec<(String, f32)> {
        let mut row: Vec<(String, f32)> = Vec::with_capacity(32 + s.cpu.cores.len());
        row.push(("cpu".into(), s.cpu.tot));
        for (i, c) in s.cpu.cores.iter().enumerate() {
            row.push((format!("core{i}"), *c));
        }
        if let Some(t) = s.cpu.temp {
            row.push(("cpu.temp".into(), t));
        }
        let m = &s.mem;
        row.push(("mem.ram".into(), pct(m.used, m.total)));
        row.push(("mem.cache".into(), pct(m.cached, m.total)));
        if m.swap_total > 0 {
            row.push(("mem.swap".into(), pct(m.swap_used, m.swap_total)));
        }
        if let Some(z) = &m.zram {
            // fill of the zram device: data stored / disksize
            row.push(("mem.zram".into(), pct(z.orig, z.size)));
            row.push(("mem.zram.used".into(), z.used as f32));
        }
        if let Some((pool, _)) = m.zswap {
            row.push(("mem.zswap".into(), pct(pool, m.total)));
        }
        for (i, g) in s.gpus.iter().enumerate() {
            row.push((format!("gpu{i}"), g.use_.unwrap_or(0.0)));
            for (e, v) in &g.eng {
                row.push((format!("gpu{i}.{e}"), *v));
            }
            if let (Some(u), Some(t)) = (g.vram_used, g.vram_total) {
                row.push((format!("gpu{i}.vram"), pct(u, t)));
            } else if let Some(u) = g.sys_used {
                row.push((format!("gpu{i}.vram"), pct(u, m.total)));
            }
            if let Some(u) = g.vram_used.or(g.sys_used) {
                row.push((format!("gpu{i}.vram_kib"), u as f32));
            }
            if let (Some(u), Some(t)) = (g.gtt_used, g.gtt_total) {
                row.push((format!("gpu{i}.gtt"), pct(u, t)));
            }
        }
        for x in &s.sens {
            if matches!(x.g.as_str(), "pw" | "psi" | "t" | "fan") {
                row.push((sens_key(&x.g, &x.n), x.v));
            }
        }
        row.push(("net.rx".into(), s.net.rx as f32));
        row.push(("net.tx".into(), s.net.tx as f32));
        row.push(("disk.rd".into(), s.disk.rd as f32));
        row.push(("disk.wr".into(), s.disk.wr as f32));
        row
    }

    /// Fill the rings from a collector backlog (oldest first). `live_t` is the
    /// collector time of the live snapshot that followed it, which is "now".
    pub fn ingest_backlog(&mut self, snaps: Vec<Snapshot>, live_t: u64) {
        let now = Instant::now();
        for s in snaps {
            if s.t <= self.last_t {
                continue;
            }
            let age = Duration::from_millis(live_t.saturating_sub(s.t));
            let at = now.checked_sub(age).unwrap_or(now);
            if self.hist.times.back().is_some_and(|b| *b >= at) {
                continue;
            }
            self.hist.push(at, Self::row(&s));
            self.last_t = s.t;
        }
    }

    pub fn ingest(&mut self, s: Snapshot) {
        let now = Instant::now();
        if s.t + 60_000 < self.last_t {
            self.last_t = 0; // the collector's clock went back
        }
        // the first live line after a backlog repeats its newest sample
        if s.t == 0 || s.t > self.last_t {
            self.hist.push(now, Self::row(&s));
            self.last_t = s.t;
        }
        self.last_seen = Some(now);
        self.last_seen_wall = Some(SystemTime::now());
        self.err = None;
        self.snap = Some(s);
    }
}

/// History series of a sensor reading.
pub fn sens_key(group: &str, name: &str) -> String {
    format!("s.{group}.{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_counts_dropped_samples() {
        let mut h = History::default();
        let t = Instant::now();
        for i in 0..(HIST + 5) {
            h.push(t, vec![("cpu".into(), i as f32)]);
        }
        assert_eq!(h.times.len(), HIST);
        assert_eq!(h.popped, 5);
        assert_eq!(h.total(), (HIST + 5) as u64);
        assert_eq!(h.get("cpu").and_then(|s| s.front().copied()), Some(5.0));
    }

    #[test]
    fn reset_forgets_the_machine() {
        let snap: Snapshot = serde_json::from_str(include_str!("testdata/snap.json")).expect("fixture parses");
        let mut m = Machine::new(MachineCfg { name: "pixel".into(), addr: "x:1".into(), color: Color::Rgb(1, 2, 3), sat: 1.0, ssh: None, home_check: None, on_demand: Some("cmd".into()) });
        m.ingest(snap);
        m.err = Some("gone".into());
        assert!(m.online() && m.hist.total() == 1);
        m.reset();
        assert!(m.snap.is_none() && m.last_seen.is_none() && m.err.is_none() && !m.online());
        assert_eq!(m.hist.times.len(), 0, "history starts again when the panel is opened again");
    }

    #[test]
    fn history_keeps_an_hour() {
        assert_eq!(HIST, 3600);
        let mut h = History::default();
        let t0 = Instant::now();
        assert_eq!(h.span(), 0.0);
        for i in 0..90u64 {
            h.push(t0 + Duration::from_secs(i), vec![("cpu".into(), 1.0)]);
        }
        assert!((h.span() - 89.0).abs() < 0.01, "{}", h.span());
    }
}
