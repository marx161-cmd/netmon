//! netmon wire format.
//!
//! The collector pushes one JSON object per line (newline-delimited JSON), about
//! once per second, to every connected TCP client. Field names are short to keep
//! a line small (a few KB). All sizes are KiB, rates are bytes/second, clocks MHz,
//! temperatures degrees C, power W, loads percent (0..100, per core for processes).
//! Missing / unsupported values are `null` (Option::None) or an empty list.
//!
//! History backlog (v2): right after a client connects, the collector first sends
//! its last hour of snapshots, oldest first, each with `"bl":true` and an empty
//! `procs` list, then the live stream (lines without `bl`). Readers that do not
//! know `bl` just see older snapshots first; the field is omitted on live lines,
//! so a live line is byte-for-byte the v1 format.

use serde::{Deserialize, Serialize};

pub const PROTO_VERSION: u32 = 2;
pub const DEFAULT_PORT: u16 = 9851;

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Snapshot {
    pub v: u32,
    pub host: String,
    /// Unix time of this sample, milliseconds.
    pub t: u64,
    /// Collection interval, milliseconds.
    pub iv: u32,
    pub up: u64,
    pub load: [f32; 3],
    pub cpu: Cpu,
    pub mem: Mem,
    pub gpus: Vec<Gpu>,
    pub net: Net,
    pub disk: Disk,
    /// Number of processes on the machine (the list below is a selection).
    pub np: u32,
    pub procs: Vec<Proc>,
    /// The collector's own cost: CPU percent of one core, RSS KiB.
    pub self_cpu: f32,
    pub self_rss: u64,
    /// Battery, on machines that have one (omitted elsewhere, so their lines stay as they were).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bat: Option<Bat>,
    /// Further readings the machine offers (power rails, temperatures, throttling, fans, pressure): shown
    /// in the sensors view, each one also kept as a history series.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sens: Vec<Sens>,
    /// Part of the history backlog sent on connect (not a live sample).
    #[serde(default, skip_serializing_if = "is_false")]
    pub bl: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Snapshot {
    /// The copy kept as history: no process list, and of the sensors only the groups that are graphed.
    pub fn history_copy(mut self) -> Self {
        self.procs = Vec::new();
        self.sens.retain(|x| matches!(x.g.as_str(), "pw" | "psi" | "t" | "fan"));
        self.bl = true;
        self
    }
}

/// One sensor reading. `g` groups them: "pw" power (W), "t" temperature (°C), "thr" throttling (% of the
/// deepest step), "fan" (rpm), "psi" pressure (% of time stalled, 10 s average), "misc".
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct Sens {
    pub g: String,
    pub n: String,
    pub v: f32,
    /// Unit as shown: "W", "°C", "%", "rpm", ...
    pub u: String,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct Bat {
    /// Charge, percent.
    pub pct: f32,
    /// Charging (or full on the charger).
    pub chg: bool,
    pub temp: Option<f32>,
    /// Power into the battery, W (negative while discharging).
    pub w: Option<f32>,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Cpu {
    pub name: String,
    /// Total busy percent over all cores.
    pub tot: f32,
    /// Busy percent per logical core.
    pub cores: Vec<f32>,
    /// Current MHz per logical core.
    pub mhz: Vec<u32>,
    pub temp: Option<f32>,
    /// Package power (RAPL via perf, needs cap_perfmon).
    pub pw: Option<f32>,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Mem {
    pub total: u64,
    pub used: u64,
    pub avail: u64,
    pub cached: u64,
    /// Disk-backed swap only (zram is reported in `zram`).
    pub swap_total: u64,
    pub swap_used: u64,
    pub zram: Option<Zram>,
    /// zswap pool (compressed size) and stored (original size).
    pub zswap: Option<(u64, u64)>,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Zram {
    /// Configured size.
    pub size: u64,
    /// Uncompressed data stored.
    pub orig: u64,
    /// Compressed size.
    pub compr: u64,
    /// RAM actually used incl. overhead.
    pub used: u64,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Gpu {
    /// Short marketing name, e.g. "RX 9060 XT".
    pub name: String,
    /// "dGPU", "iGPU", or on a Pixel "GPU" / "NPU".
    pub kind: String,
    /// "amd" | "intel" | "pixel".
    pub vendor: String,
    pub pci: String,
    pub use_: Option<f32>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub gtt_used: Option<u64>,
    pub gtt_total: Option<u64>,
    /// Memory held by GPU clients in system RAM (Intel iGPU, from DRM fdinfo).
    pub sys_used: Option<u64>,
    pub sclk: Option<u32>,
    pub mclk: Option<u32>,
    pub temp: Option<f32>,
    pub temp_hot: Option<f32>,
    pub pw: Option<f32>,
    /// Media / other engines: ("VCN", 3.0), ("JPEG", 0.0), ("VID", ..), ("VE", ..), ("BLT", ..).
    pub eng: Vec<(String, f32)>,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Net {
    pub rx: u64,
    pub tx: u64,
    /// Tailscale interface alone.
    pub ts_rx: u64,
    pub ts_tx: u64,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Disk {
    pub rd: u64,
    pub wr: u64,
    /// (mount point, used KiB, total KiB)
    pub mounts: Vec<(String, u64, u64)>,
}

pub mod flag {
    /// Over ~one full core.
    pub const CPU_HOG: u32 = 1;
    /// Large share of RAM.
    pub const MEM_HOG: u32 = 2;
    /// RSS growing fast and steadily.
    pub const GROWING: u32 = 4;
    /// Uses a GPU's 3D / compute engines.
    pub const GPU: u32 = 8;
    /// Uses a media engine (VCN / VID / VE).
    pub const MEDIA: u32 = 16;
    /// Uninterruptible sleep for several samples.
    pub const DSTATE: u32 = 32;
    pub const ZOMBIE: u32 = 64;
    /// Suddenly much heavier than its own recent average.
    pub const SPIKE: u32 = 128;
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Proc {
    pub pid: u32,
    pub name: String,
    /// Short command line (argv joined, argv0 basename, truncated).
    pub cmd: String,
    pub user: String,
    /// State letter from /proc/<pid>/stat (R, S, D, Z, T, I ...).
    pub st: char,
    /// CPU percent of one core.
    pub cpu: f32,
    pub rss: u64,
    /// RSS growth, KiB per minute (over the last ~2 min).
    pub grow: f32,
    pub thr: u32,
    pub gpu: Vec<ProcGpu>,
    pub flags: u32,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct ProcGpu {
    /// Index into Snapshot::gpus.
    pub dev: u8,
    /// 3D / compute percent.
    pub gfx: f32,
    /// Video codec engine percent (AMD VCN enc+dec, Intel VID).
    pub media: f32,
    /// Other media (AMD JPEG, Intel VE).
    pub ve: f32,
    /// GPU memory KiB (VRAM, or system for an Intel iGPU).
    pub mem: u64,
}
