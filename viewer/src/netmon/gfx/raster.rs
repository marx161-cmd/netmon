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

/// One series of a big graph, already reduced to the picture's pixel columns.
pub struct Band {
    /// Per pixel column (0 = left): (lowest, average, highest) as 0..=1; None where nothing was measured.
    pub cols: Vec<Option<(f32, f32, f32)>>,
    pub paint: Paint,
    /// Soft area under the average (the main series).
    pub fill: bool,
    pub bold: bool,
}

/// Big graph: faint grid lines at each quarter across the full width, then per series a faint band from the
/// lowest to the highest value and a clear line for the average. Later series are lines on top; nothing is
/// hidden by a fill. RGBA like `plot`.
pub fn bands(w: usize, h: usize, series: &[Band]) -> Vec<u8> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut img = vec![0u8; w * h * 4];
    let hf = h as f32;
    // curve height in pixels above the bottom edge (as in `plot`)
    let hp_of = |v: f32| 1.0 + v.clamp(0.0, 1.0) * (hf - 2.0);
    for (q, a) in [(0.25, 0.07), (0.5, 0.11), (0.75, 0.07)] {
        let y = ((hf - hp_of(q)) as usize).min(h - 1);
        for x in 0..w {
            let o = (y * w + x) * 4;
            over(&mut img[o..o + 4], (255.0, 255.0, 255.0), a);
        }
    }
    for s in series {
        let n = s.cols.len().min(w);
        for x in 0..n {
            let Some((lo, mean, hi)) = s.cols[x] else { continue };
            let (hp_lo, hp_mean, hp_hi) = (hp_of(lo), hp_of(mean), hp_of(hi));
            // the line joins the neighbouring columns' averages
            let left = if x > 0 { s.cols[x - 1].map(|c| hp_of(c.1)) } else { None }.unwrap_or(hp_mean);
            let right = if x + 1 < n { s.cols[x + 1].map(|c| hp_of(c.1)) } else { None }.unwrap_or(hp_mean);
            let t = if s.bold { 2.6 } else { 1.6 };
            let l_lo = hp_mean.min((hp_mean + left) / 2.0).min((hp_mean + right) / 2.0) - t / 2.0;
            let l_hi = hp_mean.max((hp_mean + left) / 2.0).max((hp_mean + right) / 2.0) + t / 2.0;
            for y in 0..h {
                let up = (h - y) as f32; // top edge of this pixel above the bottom
                let o = (y * w + x) * 4;
                let c = s.paint.at(up / hf);
                let (r, g, b) = (c.0 as f32, c.1 as f32, c.2 as f32);
                if s.fill {
                    let cov = (hp_mean - (up - 1.0)).clamp(0.0, 1.0);
                    over(&mut img[o..o + 4], (r * 0.8, g * 0.8, b * 0.8), cov * (0.10 + 0.26 * up / hf));
                }
                let cov = (hp_hi.min(up) - (hp_lo - 0.5).max(up - 1.0)).clamp(0.0, 1.0);
                if hi > lo {
                    over(&mut img[o..o + 4], (r, g, b), cov * if s.fill { 0.24 } else { 0.13 });
                }
                let cov = (l_hi.min(up) - l_lo.max(up - 1.0)).clamp(0.0, 1.0);
                over(&mut img[o..o + 4], (r, g, b), cov);
            }
        }
    }
    img
}

/// One thin row per entry (cores): time left to right, the load as colour and brightness. Rows are separated
/// by a dark gap. Values 0..=1; None = nothing measured (transparent). RGBA like `plot`.
pub fn heat_rows(w: usize, h: usize, rows: &[Vec<Option<f32>>], sat: f32) -> Vec<u8> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut img = vec![0u8; w * h * 4];
    if rows.is_empty() {
        return img;
    }
    let rh = h as f32 / rows.len() as f32;
    let gap = if rh >= 6.0 { 2 } else { 1 };
    for (ri, row) in rows.iter().enumerate() {
        let y0 = (ri as f32 * rh).round() as usize;
        let y1 = (((ri + 1) as f32 * rh).round() as usize).min(h);
        let y1 = if y1 > y0 + gap { y1 - gap } else { y1 };
        for (x, v) in row.iter().take(w).enumerate() {
            let Some(v) = v else { continue };
            let v = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
            let c = heat(v, sat);
            // idle is a dim trace, full load is solid
            let a = ((0.10 + 0.90 * v.powf(0.7)) * 255.0).round() as u8;
            for y in y0..y1 {
                let o = (y * w + x) * 4;
                img[o..o + 4].copy_from_slice(&[c.0, c.1, c.2, a]);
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

    // --- big graphs: average line over a min-max band, grid lines, heat rows ---

    fn band(lo: f32, mean: f32, hi: f32, fill: bool) -> Band {
        Band { cols: vec![Some((lo, mean, hi)); 40], paint: Paint::Flat((100, 200, 40)), fill, bold: true }
    }
    /// Row of the value `v` in an image `h` high.
    fn row_of(v: f32, h: usize) -> usize {
        (h as f32 - (1.0 + v * (h as f32 - 2.0))) as usize
    }
    #[test]
    fn band_average_is_a_strong_line_and_the_range_is_faint() {
        let img = bands(40, 100, &[band(0.2, 0.5, 0.8, false)]);
        assert_eq!(img.len(), 40 * 100 * 4);
        let line = px(&img, 40, 20, row_of(0.5, 100));
        assert!(line[3] >= 200, "average line: {line:?}");
        let inside = px(&img, 40, 20, row_of(0.7, 100));
        assert!(inside[3] > 20 && inside[3] < 130, "inside the range, faint: {inside:?}");
        assert_eq!(px(&img, 40, 20, row_of(0.9, 100))[3], 0, "above the maximum");
        assert_eq!(px(&img, 40, 20, row_of(0.1, 100))[3], 0, "below the minimum, no fill");
    }
    #[test]
    fn band_fill_reaches_down_to_the_bottom() {
        let img = bands(40, 100, &[band(0.4, 0.5, 0.6, true)]);
        assert!(px(&img, 40, 20, 97)[3] > 0);
        assert_eq!(px(&img, 40, 20, row_of(0.9, 100))[3], 0);
    }
    #[test]
    fn band_columns_without_data_stay_empty() {
        let mut b = band(0.2, 0.52, 0.8, true);
        for c in b.cols.iter_mut().take(20) {
            *c = None;
        }
        let img = bands(40, 100, &[b]);
        // (the row at 50 % holds a grid line, so look just beside it)
        assert_eq!(px(&img, 40, 5, row_of(0.52, 100))[3], 0);
        assert_eq!(px(&img, 40, 5, 97)[3], 0);
        assert!(px(&img, 40, 30, row_of(0.52, 100))[3] >= 200);
    }
    #[test]
    fn bands_have_grid_lines_at_each_quarter_across_the_full_width() {
        let img = bands(40, 101, &[]);
        for q in [0.25, 0.5, 0.75] {
            let y = row_of(q, 101);
            assert!(px(&img, 40, 0, y)[3] > 0 && px(&img, 40, 39, y)[3] > 0, "quarter {q}");
            assert!(px(&img, 40, 20, y)[3] < 60, "faint");
        }
        assert_eq!(px(&img, 40, 20, row_of(0.6, 101))[3], 0);
        assert!(bands(0, 10, &[]).is_empty());
    }
    #[test]
    fn a_later_band_does_not_hide_the_first() {
        let a = band(0.5, 0.5, 0.5, true);
        let b = Band { paint: Paint::Flat((0, 0, 255)), fill: false, bold: false, ..band(0.2, 0.2, 0.2, false) };
        let img = bands(40, 100, &[a, b]);
        let first = px(&img, 40, 20, row_of(0.5, 100));
        assert!(first[1] > first[2], "the first line is still its own colour: {first:?}");
        let second = px(&img, 40, 20, row_of(0.2, 100));
        assert!(second[2] > second[1], "the second is a line on top: {second:?}");
    }
    #[test]
    fn heat_rows_are_brighter_where_the_load_is_higher() {
        let rows = vec![vec![Some(0.05); 40], vec![Some(0.95); 40], vec![None; 40]];
        let img = heat_rows(40, 60, &rows, 1.0);
        assert_eq!(img.len(), 40 * 60 * 4);
        let (calm, busy, none) = (px(&img, 40, 20, 10), px(&img, 40, 20, 30), px(&img, 40, 20, 50));
        assert!(busy[3] > calm[3], "{calm:?} {busy:?}");
        assert!(calm[3] > 0, "an idle core still shows");
        assert!(busy[0] > busy[1], "full load is hot: {busy:?}");
        assert_eq!(none[3], 0);
        // a dark gap separates the rows
        assert_eq!(px(&img, 40, 20, 19)[3], 0);
        assert!(heat_rows(40, 0, &rows, 1.0).is_empty());
        assert!(heat_rows(40, 60, &[], 1.0).iter().all(|b| *b == 0));
    }
}
