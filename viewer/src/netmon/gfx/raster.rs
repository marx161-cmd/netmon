//! Samples to RGBA. Pure; knows nothing about terminals.

/// Colours of the load scale: calm at the bottom, amber, then hot at the top.
pub const COOL: (u8, u8, u8) = (0x66, 0xFF, 0xE8);
pub const WARM: (u8, u8, u8) = (0xFF, 0xD2, 0x3F);
pub const HOT: (u8, u8, u8) = (0xFF, 0x1A, 0x55);

fn lerp(a: (u8, u8, u8), b: (u8, u8, u8), f: f32) -> (f32, f32, f32) {
    let m = |x: u8, y: u8| x as f32 + (y as f32 - x as f32) * f;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// Colour for a load of `t` (0 = idle, 1 = full). `sat` (0..=1) pulls it toward grey: every machine uses the
/// same scale and is told apart by how strong its colours are.
pub fn heat(t: f32, sat: f32) -> (u8, u8, u8) {
    let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
    let c = if t <= 0.45 {
        lerp(COOL, COOL, 0.0)
    } else if t <= 0.72 {
        lerp(COOL, WARM, ((t - 0.45) / 0.27).min(1.0))
    } else if t <= 0.95 {
        lerp(WARM, HOT, ((t - 0.72) / 0.23).min(1.0))
    } else {
        lerp(HOT, HOT, 0.0)
    };
    let grey = 0.299 * c.0 + 0.587 * c.1 + 0.114 * c.2;
    let s = sat.clamp(0.0, 1.0);
    let d = |v: f32| (grey + (v - grey) * s).round().clamp(0.0, 255.0) as u8;
    (d(c.0), d(c.1), d(c.2))
}

/// How a series is coloured.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Paint {
    /// One colour.
    Flat((u8, u8, u8)),
    /// The load scale by height, at this saturation.
    Heat(f32),
}

impl Paint {
    /// Colour at height `t` (0 = bottom, 1 = top of the graph).
    pub fn at(self, t: f32) -> (u8, u8, u8) {
        match self {
            Paint::Flat(c) => c,
            Paint::Heat(sat) => heat(t, sat),
        }
    }

    /// Distinct per paint, for cache keys.
    pub fn key(self) -> u64 {
        match self {
            Paint::Flat((r, g, b)) => (r as u64) << 16 | (g as u64) << 8 | b as u64,
            Paint::Heat(sat) => 1 << 32 | sat.to_bits() as u64,
        }
    }
}

/// A horizontal fill bar: thin, centred in its row, on a faint track. RGBA like `plot`.
pub fn bar(w: usize, h: usize, frac: f32, fill: (u8, u8, u8), track: (u8, u8, u8)) -> Vec<u8> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut img = vec![0u8; w * h * 4];
    let frac = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
    // any value above zero shows at least a sliver
    let fw = if frac > 0.0 { (frac * w as f32).max(2.0).min(w as f32) } else { 0.0 };
    let th = ((h as f32 * 0.4).round() as usize).clamp(2.min(h), h);
    let y0 = (h - th) / 2;
    for y in y0..y0 + th {
        for x in 0..w {
            let o = (y * w + x) * 4;
            over(&mut img[o..o + 4], (track.0 as f32, track.1 as f32, track.2 as f32), 0.22);
            let cov = (fw - x as f32).clamp(0.0, 1.0);
            if cov >= 1.0 {
                img[o..o + 4].copy_from_slice(&[fill.0, fill.1, fill.2, 255]);
            } else {
                over(&mut img[o..o + 4], (fill.0 as f32, fill.1 as f32, fill.2 as f32), cov);
            }
        }
    }
    img
}

pub struct Series {
    /// (x in pixels, value 0..=1). Sorted by x; x may lie outside 0..w. A NaN value breaks the line.
    pub pts: Vec<(f32, f32)>,
    pub paint: Paint,
    /// Area under the line (gradient, bright top edge) instead of a bare line.
    pub filled: bool,
    pub bold: bool,
}

/// Value of the polyline at `x`: straight between neighbours, nothing outside the points or next to a NaN.
fn value_at(pts: &[(f32, f32)], x: f32) -> Option<f32> {
    let i = pts.partition_point(|p| p.0 <= x);
    if i == 0 {
        return None;
    }
    let a = pts[i - 1];
    if i == pts.len() {
        return if a.0 == x && !a.1.is_nan() { Some(a.1) } else { None };
    }
    let b = pts[i];
    if a.1.is_nan() || b.1.is_nan() {
        return None;
    }
    let span = b.0 - a.0;
    let f = if span > 0.0 { (x - a.0) / span } else { 0.0 };
    Some((a.1 + (b.1 - a.1) * f).clamp(0.0, 1.0))
}

/// Source-over with straight alpha.
fn over(dst: &mut [u8], rgb: (f32, f32, f32), sa: f32) {
    if sa <= 0.0 {
        return;
    }
    let da = dst[3] as f32 / 255.0;
    let oa = sa + da * (1.0 - sa);
    let mix = |s: f32, d: u8| ((s * sa + d as f32 * da * (1.0 - sa)) / oa).round().clamp(0.0, 255.0) as u8;
    dst[0] = mix(rgb.0, dst[0]);
    dst[1] = mix(rgb.1, dst[1]);
    dst[2] = mix(rgb.2, dst[2]);
    dst[3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// RGBA, straight alpha, row-major, top row first, len w*h*4. Later series are composited over earlier ones.
pub fn plot(w: usize, h: usize, series: &[Series], guide: bool) -> Vec<u8> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut img = vec![0u8; w * h * 4];
    let hf = h as f32;
    if guide {
        let y = h / 2;
        for x in 0..w {
            let o = (y * w + x) * 4;
            over(&mut img[o..o + 4], (255.0, 255.0, 255.0), 0.12);
        }
    }
    // curve height in pixels above the bottom edge
    let hp_of = |v: f32| 1.0 + v * (hf - 2.0);
    for s in series {
        for x in 0..w {
            let Some(v) = value_at(&s.pts, x as f32 + 0.5) else { continue };
            if s.filled {
                let hp = hp_of(v);
                for y in 0..h {
                    let up = (h - y) as f32;
                    let cov = (hp - (up - 1.0)).clamp(0.0, 1.0);
                    if cov <= 0.0 {
                        continue;
                    }
                    let edge = (1.0 - (hp - up + 0.5).abs() / 1.6).max(0.0);
                    let a = (cov * (0.30 + 0.45 * up / hf) + edge * 0.6).min(1.0);
                    let k = 0.75 + 0.25 * edge;
                    let c = s.paint.at(up / hf);
                    let (r, g, b) = (c.0 as f32, c.1 as f32, c.2 as f32);
                    let o = (y * w + x) * 4;
                    over(&mut img[o..o + 4], (r * k, g * k, b * k), a);
                }
            } else {
                // the line runs through the middle of the topmost pixel a filled graph would paint
                let yc = |v: f32| hf - hp_of(v) + 0.5;
                let l = value_at(&s.pts, x as f32).unwrap_or(v);
                let rr = value_at(&s.pts, x as f32 + 1.0).unwrap_or(v);
                let c = s.paint.at(v);
                let (r, g, b) = (c.0 as f32, c.1 as f32, c.2 as f32);
                let t = if s.bold { 2.5 } else { 1.5 };
                let lo = yc(l).min(yc(rr)).min(yc(v)) - t / 2.0;
                let hi = yc(l).max(yc(rr)).max(yc(v)) + t / 2.0;
                let y0 = lo.floor().max(0.0) as usize;
                let y1 = (hi.ceil().max(0.0) as usize).min(h);
                for y in y0..y1 {
                    let cov = (hi.min(y as f32 + 1.0) - lo.max(y as f32)).clamp(0.0, 1.0);
                    let o = (y * w + x) * 4;
                    over(&mut img[o..o + 4], (r, g, b), cov);
                }
            }
        }
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(img: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
        let o = (y * w + x) * 4;
        [img[o], img[o + 1], img[o + 2], img[o + 3]]
    }
    fn flat(v: f32, filled: bool) -> Series {
        Series { pts: vec![(-5.0, v), (50.0, v)], paint: Paint::Flat((100, 200, 40)), filled, bold: false }
    }

    #[test]
    fn empty_is_transparent() {
        assert!(plot(8, 40, &[], false).iter().all(|b| *b == 0));
        assert_eq!(plot(8, 40, &[], false).len(), 8 * 40 * 4);
    }
    #[test]
    fn zero_size_is_empty() {
        assert!(plot(0, 40, &[flat(0.5, true)], false).is_empty());
        assert!(plot(8, 0, &[flat(0.5, true)], false).is_empty());
    }
    #[test]
    fn filled_gradient_matches_spike() {
        let img = plot(8, 40, &[flat(0.5, true)], false); // hp = 20
        assert_eq!(px(&img, 8, 4, 0)[3], 0);
        let p = px(&img, 8, 4, 30); // up = 10
        assert!((p[3] as i32 - 105).abs() <= 1, "alpha {}", p[3]);
        assert_eq!([p[0], p[1], p[2]], [75, 150, 30]);
        assert!(px(&img, 8, 4, 20)[3] > 200);
    }
    #[test]
    fn zero_value_keeps_a_baseline() {
        assert!(px(&plot(8, 40, &[flat(0.0, true)], false), 8, 4, 39)[3] > 0);
    }
    #[test]
    fn line_is_thin() {
        let img = plot(8, 40, &[flat(0.5, false)], false);
        assert!(px(&img, 8, 4, 20)[3] >= 200, "alpha {}", px(&img, 8, 4, 20)[3]);
        assert_eq!(px(&img, 8, 4, 30)[3], 0);
        assert_eq!(px(&img, 8, 4, 10)[3], 0);
    }
    #[test]
    fn nan_breaks_the_line() {
        let s = Series {
            pts: vec![(0.0, 0.5), (10.0, 0.5), (20.0, f32::NAN), (30.0, 0.5), (40.0, 0.5)],
            paint: Paint::Flat((1, 2, 3)),
            filled: true,
            bold: false,
        };
        let img = plot(40, 20, &[s], false);
        assert!(px(&img, 40, 5, 19)[3] > 0);
        assert_eq!(px(&img, 40, 20, 19)[3], 0);
        assert!(px(&img, 40, 35, 19)[3] > 0);
    }
    #[test]
    fn nothing_outside_the_points() {
        let s = Series { pts: vec![(10.0, 0.5), (20.0, 0.5)], paint: Paint::Flat((1, 2, 3)), filled: true, bold: false };
        let img = plot(40, 20, &[s], false);
        assert_eq!(px(&img, 40, 5, 19)[3], 0);
        assert_eq!(px(&img, 40, 30, 19)[3], 0);
    }
    #[test]
    fn later_series_is_on_top() {
        let a = Series { paint: Paint::Flat((255, 0, 0)), ..flat(0.9, true) };
        let b = Series { paint: Paint::Flat((0, 0, 255)), ..flat(0.5, false) };
        let p = px(&plot(8, 40, &[a, b], false), 8, 4, 20);
        assert!(p[2] > p[0]);
    }
    #[test]
    fn guide_draws_a_faint_midline() {
        let img = plot(8, 40, &[], true);
        assert!(px(&img, 8, 4, 20)[3] > 0);
        assert_eq!(px(&img, 8, 4, 5)[3], 0);
    }

    fn chroma(c: (u8, u8, u8)) -> i32 {
        let v = [c.0 as i32, c.1 as i32, c.2 as i32];
        v.iter().max().unwrap() - v.iter().min().unwrap()
    }
    #[test]
    fn heat_runs_cool_to_amber_to_hot() {
        assert_eq!(heat(0.0, 1.0), COOL);
        assert_eq!(heat(0.4, 1.0), COOL);
        assert_eq!(heat(0.72, 1.0), WARM);
        assert_eq!(heat(1.0, 1.0), HOT);
        assert_eq!(heat(7.0, 1.0), HOT);
        assert_eq!(heat(f32::NAN, 1.0), COOL);
        let mid = heat(0.85, 1.0);
        assert!(mid.1 < WARM.1 && mid.1 > HOT.1, "between amber and hot: {mid:?}");
    }
    #[test]
    fn saturation_tells_machines_apart() {
        for t in [0.1, 0.72, 1.0] {
            assert!(chroma(heat(t, 0.45)) < chroma(heat(t, 0.8)), "t {t}");
            assert!(chroma(heat(t, 0.8)) < chroma(heat(t, 1.0)), "t {t}");
        }
        assert_eq!(chroma(heat(0.1, 0.0)), 0);
    }
    #[test]
    fn heat_fill_is_cool_low_and_hot_high() {
        let s = Series { paint: Paint::Heat(1.0), ..flat(1.0, true) };
        let img = plot(8, 40, &[s], false);
        let low = px(&img, 8, 4, 36);
        let high = px(&img, 8, 4, 3);
        assert!(low[1] > low[0], "teal at the bottom: {low:?}");
        assert!(high[0] > high[1], "red at the top: {high:?}");
        // a low value never reaches the hot colours
        let img = plot(8, 40, &[Series { paint: Paint::Heat(1.0), ..flat(0.2, true) }], false);
        let top_of_it = px(&img, 8, 4, 32);
        assert!(top_of_it[1] > top_of_it[0], "{top_of_it:?}");
    }
    #[test]
    fn paint_keys_differ() {
        assert_ne!(Paint::Flat((1, 2, 3)).key(), Paint::Flat((1, 2, 4)).key());
        assert_ne!(Paint::Heat(0.8).key(), Paint::Heat(0.45).key());
        assert_ne!(Paint::Heat(0.0).key(), Paint::Flat((0, 0, 0)).key());
    }
    #[test]
    fn bar_is_thin_with_a_faint_track() {
        let img = bar(100, 20, 0.5, (10, 200, 30), (90, 90, 90));
        assert_eq!(img.len(), 100 * 20 * 4);
        assert_eq!(px(&img, 100, 10, 0)[3], 0, "air above");
        assert_eq!(px(&img, 100, 10, 19)[3], 0, "air below");
        assert_eq!(px(&img, 100, 10, 10), [10, 200, 30, 255]);
        let track = px(&img, 100, 80, 10);
        assert_eq!([track[0], track[1], track[2]], [90, 90, 90]);
        assert!(track[3] > 0 && track[3] < 255);
    }
    #[test]
    fn bar_extremes() {
        assert_eq!(px(&bar(100, 20, 0.0, (10, 200, 30), (90, 90, 90)), 100, 1, 10)[1], 90, "empty: only track");
        assert_eq!(px(&bar(100, 20, 0.001, (10, 200, 30), (90, 90, 90)), 100, 0, 10)[1], 200, "a sliver for any value");
        assert_eq!(px(&bar(100, 20, 5.0, (10, 200, 30), (90, 90, 90)), 100, 99, 10)[1], 200, "clamped to full");
        assert_eq!(px(&bar(100, 20, f32::NAN, (10, 200, 30), (90, 90, 90)), 100, 50, 10)[1], 90);
        assert!(bar(0, 20, 0.5, (1, 1, 1), (2, 2, 2)).is_empty());
    }
}
