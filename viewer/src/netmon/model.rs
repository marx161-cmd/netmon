//! Per-machine state and history rings.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime};

use netmon_proto::Snapshot;
use ratatui::style::Color;

/// Samples kept per series (~10 min at 1 Hz).
pub const HIST: usize = 600;

pub struct MachineCfg {
    pub name: String,
    pub addr: String,
    pub color: Color,
}

#[derive(Default)]
pub struct History {
    pub times: VecDeque<Instant>,
    pub series: HashMap<String, VecDeque<f32>>,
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
            for s in self.series.values_mut() {
                while s.len() > self.times.len() {
                    s.pop_front();
                }
            }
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
}

pub fn pct(used: u64, total: u64) -> f32 {
    if total == 0 { 0.0 } else { (used as f64 * 100.0 / total as f64) as f32 }
}

impl Machine {
    pub fn new(cfg: MachineCfg) -> Self {
        Self { cfg, snap: None, last_seen: None, last_seen_wall: None, err: None, hist: History::default(), last_t: 0 }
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
