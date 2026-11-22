//! Minimal perf_event_open wrapper for system-wide uncore PMUs (i915 engine
//! busy counters, RAPL energy). These need CAP_PERFMON (or
//! perf_event_paranoid <= 0): `sudo setcap cap_perfmon=ep netmon-collector`.

use crate::util::read_string;

#[repr(C)]
#[derive(Default)]
struct PerfEventAttr {
    type_: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    config1: u64,
    config2: u64,
    branch_sample_type: u64,
    sample_regs_user: u64,
    sample_stack_user: u32,
    clockid: i32,
    sample_regs_intr: u64,
    aux_watermark: u32,
    sample_max_stack: u16,
    reserved: u16,
}

pub struct Counter {
    fd: i32,
    pub scale: f64,
    last: Option<(u64, std::time::Instant)>,
}

impl Drop for Counter {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

/// PMU type number, e.g. pmu_type("i915").
pub fn pmu_type(pmu: &str) -> Option<u32> {
    read_string(&format!("/sys/bus/event_source/devices/{pmu}/type"))?.trim().parse().ok()
}

/// Parse an events/<name> file: "config=0x123" or "event=0x02" (possibly comma-separated terms).
fn event_config(pmu: &str, event: &str) -> Option<u64> {
    let s = read_string(&format!("/sys/bus/event_source/devices/{pmu}/events/{event}"))?;
    let mut cfg = None;
    for term in s.trim().split(',') {
        let (k, v) = term.split_once('=')?;
        if k == "config" || k == "event" {
            let v = v.trim_start_matches("0x");
            cfg = u64::from_str_radix(v, 16).ok();
        }
    }
    cfg
}

impl Counter {
    pub fn open(pmu: &str, event: &str) -> Option<Self> {
        let ty = pmu_type(pmu)?;
        let config = event_config(pmu, event)?;
        let cpu: i32 = read_string(&format!("/sys/bus/event_source/devices/{pmu}/cpumask"))
            .and_then(|s| s.trim().split([',', '-']).next().and_then(|c| c.parse().ok()))
            .unwrap_or(0);
        let scale = read_string(&format!("/sys/bus/event_source/devices/{pmu}/events/{event}.scale"))
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(1.0);
        let attr = PerfEventAttr {
            type_: ty,
            size: std::mem::size_of::<PerfEventAttr>() as u32,
            config,
            ..Default::default()
        };
        let fd = unsafe {
            libc::syscall(
                libc::SYS_perf_event_open,
                &attr as *const PerfEventAttr,
                -1i32,
                cpu,
                -1i32,
                8u64, // PERF_FLAG_FD_CLOEXEC
            )
        } as i32;
        if fd < 0 {
            return None;
        }
        let mut c = Counter { fd, scale, last: None };
        c.rate(); // prime
        Some(c)
    }

    fn read(&self) -> Option<u64> {
        let mut v = 0u64;
        let n = unsafe { libc::read(self.fd, &mut v as *mut u64 as *mut libc::c_void, 8) };
        if n == 8 { Some(v) } else { None }
    }

    /// Scaled counter increase per second since the previous call.
    pub fn rate(&mut self) -> Option<f64> {
        let v = self.read()?;
        let now = std::time::Instant::now();
        let out = self.last.and_then(|(pv, pt)| {
            let dt = now.duration_since(pt).as_secs_f64();
            if dt > 0.0 { Some(v.wrapping_sub(pv) as f64 * self.scale / dt) } else { None }
        });
        self.last = Some((v, now));
        out
    }
}

const _: () = assert!(std::mem::size_of::<PerfEventAttr>() == 112);
