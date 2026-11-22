//! AMD GPUs via amdgpu sysfs + hwmon.
//!
//! Media-engine (VCN / JPEG) load from the binary `gpu_metrics` blob: a Rust
//! port of the homelab btop patch `src/linux/amdgpu_media.hpp`
//! (~/builds/btop-homelab, Apache-2.0 like btop). Field offsets are those of the
//! kernel's kgd_pp_interface.h structs (vendored there as amdgpu_gpu_metrics.h),
//! computed with offsetof(). Units, matching amdgpu_top:
//!   v1.x (dGPU): percent, v2.x (APU): centi-percent, v3.0 (APU): percent.
//! 0xFFFF marks a field the firmware does not fill. Fallback when gpu_metrics is
//! unusable: <device>/vcn_busy_percent.

use crate::util::*;
use netmon_proto::Gpu;

#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub struct MediaReading {
    pub vcn: Option<f32>,
    pub jpeg: Option<f32>,
}

const NUM_VCN: usize = 4;
const NUM_JPEG: usize = 32;

fn rd16(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn field(b: &[u8], off: usize, div: u16) -> Option<f32> {
    let v = rd16(b, off)?;
    if v == 0xFFFF { None } else { Some(((v / div) as f32).clamp(0.0, 100.0)) }
}

fn avg_array(b: &[u8], off: usize, n: usize) -> Option<f32> {
    let (mut sum, mut cnt) = (0u32, 0u32);
    for i in 0..n {
        let Some(v) = rd16(b, off + 2 * i) else { break };
        if v == 0xFFFF {
            continue;
        }
        sum += v.min(100) as u32;
        cnt += 1;
    }
    if cnt > 0 { Some(((sum + cnt / 2) / cnt) as f32) } else { None }
}

pub fn parse_media(blob: &[u8]) -> MediaReading {
    let mut r = MediaReading::default();
    if blob.len() < 4 {
        return r;
    }
    let size = u16::from_le_bytes([blob[0], blob[1]]) as usize;
    let (fmt, content) = (blob[2], blob[3]);
    // Never read past what the driver says it filled.
    let b = if size >= 4 && size < blob.len() { &blob[..size] } else { blob };
    match (fmt, content) {
        // average_mm_activity: v1_0 @32, v1_1..v1_3 @20
        (1, 0) => r.vcn = field(b, 32, 1),
        (1, 1..=3) => r.vcn = field(b, 20, 1),
        (1, 4) => r.vcn = avg_array(b, 16, NUM_VCN),
        (1, 5) => {
            r.vcn = avg_array(b, 16, NUM_VCN);
            r.jpeg = avg_array(b, 24, NUM_JPEG);
        }
        // v2_0 @42, v2_1..v2_4 @30, centi-percent
        (2, 0) => r.vcn = field(b, 42, 100),
        (2, 1..=4) => r.vcn = field(b, 30, 100),
        (3, 0) => r.vcn = field(b, 44, 1),
        _ => {} // v1.6+ = partitioned (MI300) layouts, not handled
    }
    r
}

pub struct AmdGpu {
    dev: String,   // /sys/class/drm/cardN/device
    hwmon: Option<String>,
    metrics_ok: bool,
    has_vcn_busy: bool,
    pub info: Gpu,
    buf: Vec<u8>,
}

impl AmdGpu {
    pub fn probe(card_dev: &str, pci: &str, cpu_model: &str) -> Option<Self> {
        let hwmon = std::fs::read_dir(format!("{card_dev}/hwmon"))
            .ok()
            .and_then(|mut d| d.next())
            .and_then(|e| e.ok())
            .map(|e| e.path().display().to_string());
        let devid = read_string(&format!("{card_dev}/device")).unwrap_or_default();
        let vram_total = read_u64(&format!("{card_dev}/mem_info_vram_total")).unwrap_or(0);
        // gpu_metrics format 2.x / 3.x = APU layouts; else guess by the VRAM carve-out size.
        let mut hdr = Vec::new();
        let fmt = if read_into(&format!("{card_dev}/gpu_metrics"), &mut hdr) && hdr.len() >= 4 { hdr[2] } else { 0 };
        let igpu = if fmt != 0 { fmt >= 2 } else { vram_total <= 4 << 30 };
        let name = amd_name(devid.trim(), igpu, cpu_model);
        let mut g = AmdGpu {
            dev: card_dev.to_string(),
            hwmon,
            metrics_ok: false,
            has_vcn_busy: std::fs::metadata(format!("{card_dev}/vcn_busy_percent")).is_ok(),
            info: Gpu {
                name,
                kind: if igpu { "iGPU" } else { "dGPU" }.into(),
                vendor: "amd".into(),
                pci: pci.into(),
                ..Default::default()
            },
            buf: Vec::with_capacity(4096),
        };
        if read_into(&format!("{card_dev}/gpu_metrics"), &mut g.buf) {
            let r = parse_media(&g.buf);
            g.metrics_ok = r.vcn.is_some() || r.jpeg.is_some();
        }
        Some(g)
    }

    pub fn sample(&mut self) -> Gpu {
        let d = &self.dev;
        let mut g = self.info.clone();
        let kb = |f: &str| read_u64(&format!("{d}/{f}")).map(|b| b / 1024);
        g.use_ = read_u64(&format!("{d}/gpu_busy_percent")).map(|v| v as f32);
        g.vram_used = kb("mem_info_vram_used");
        g.vram_total = kb("mem_info_vram_total");
        g.gtt_used = kb("mem_info_gtt_used");
        g.gtt_total = kb("mem_info_gtt_total");
        if let Some(h) = &self.hwmon {
            g.sclk = read_u64(&format!("{h}/freq1_input")).map(|hz| (hz / 1_000_000) as u32);
            g.mclk = read_u64(&format!("{h}/freq2_input")).map(|hz| (hz / 1_000_000) as u32);
            g.temp = read_i64(&format!("{h}/temp1_input")).map(|m| m as f32 / 1000.0);
            g.temp_hot = read_i64(&format!("{h}/temp2_input")).map(|m| m as f32 / 1000.0);
            g.pw = read_u64(&format!("{h}/power1_average"))
                .or_else(|| read_u64(&format!("{h}/power1_input")))
                .map(|uw| uw as f32 / 1e6);
        }
        let mut media = MediaReading::default();
        if self.metrics_ok && read_into(&format!("{d}/gpu_metrics"), &mut self.buf) {
            media = parse_media(&self.buf);
        }
        if media.vcn.is_none() && self.has_vcn_busy {
            media.vcn = read_u64(&format!("{d}/vcn_busy_percent")).map(|v| (v as f32).min(100.0));
        }
        if let Some(v) = media.vcn {
            g.eng.push(("VCN".into(), v));
        }
        if let Some(v) = media.jpeg {
            g.eng.push(("JPEG".into(), v));
        }
        g
    }
}

fn amd_name(devid: &str, igpu: bool, cpu_model: &str) -> String {
    let known = match devid {
        "0x7590" => Some("RX 9060 XT"),
        "0x7550" => Some("RX 9070"),
        "0x744c" => Some("RX 7900"),
        "0x7480" => Some("RX 7600"),
        _ => None,
    };
    if let Some(k) = known {
        return k.into();
    }
    if igpu {
        // "AMD Ryzen 5 8600G w/ Radeon 760M Graphics" -> "Radeon 760M"
        if let Some(rest) = cpu_model.split("w/ ").nth(1) {
            return rest.trim_end_matches(" Graphics").trim().to_string();
        }
        return "AMD iGPU".into();
    }
    format!("AMD {devid}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blob(size: u16, fmt: u8, content: u8, len: usize) -> Vec<u8> {
        let mut b = vec![0u8; len];
        b[0..2].copy_from_slice(&size.to_le_bytes());
        b[2] = fmt;
        b[3] = content;
        b
    }

    #[test]
    fn v1_3_percent() {
        let mut b = blob(120, 1, 3, 120);
        b[20..22].copy_from_slice(&37u16.to_le_bytes());
        assert_eq!(parse_media(&b).vcn, Some(37.0));
    }

    #[test]
    fn v2_1_centipercent() {
        let mut b = blob(120, 2, 1, 120);
        b[30..32].copy_from_slice(&5400u16.to_le_bytes());
        assert_eq!(parse_media(&b).vcn, Some(54.0));
    }

    #[test]
    fn unfilled_is_none() {
        let mut b = blob(120, 1, 3, 120);
        b[20..22].copy_from_slice(&0xFFFFu16.to_le_bytes());
        assert_eq!(parse_media(&b).vcn, None);
    }

    #[test]
    fn v1_5_arrays() {
        let mut b = blob(200, 1, 5, 200);
        for i in 0..4 {
            b[16 + 2 * i..18 + 2 * i].copy_from_slice(&0xFFFFu16.to_le_bytes());
        }
        b[16..18].copy_from_slice(&10u16.to_le_bytes());
        b[18..20].copy_from_slice(&20u16.to_le_bytes());
        for i in 0..32 {
            b[24 + 2 * i..26 + 2 * i].copy_from_slice(&0xFFFFu16.to_le_bytes());
        }
        let r = parse_media(&b);
        assert_eq!(r.vcn, Some(15.0));
        assert_eq!(r.jpeg, None);
    }
}
