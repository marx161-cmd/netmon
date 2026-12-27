//! Which tile, and which column of it, each cell of a scrolling strip shows. Pure.

pub const TILE_CELLS: u64 = 8;
pub const SAMPLES_PER_CELL: u64 = 2;
const TILE_SAMPLES: u64 = TILE_CELLS * SAMPLES_PER_CELL;

/// Cell `cx` (0 = left) of a strip `width` cells wide, when `total` samples exist.
/// Cells are numbered absolutely (cell = sample / 2); the right edge shows cell (total - 1) / 2.
/// Returns (tile number, column inside the tile), None where there is no data yet.
pub fn cell_at(total: u64, width: u16, cx: u16) -> Option<(u64, u16)> {
    if total == 0 || cx >= width {
        return None;
    }
    let last = (total - 1) / SAMPLES_PER_CELL;
    let back = (width - 1 - cx) as u64;
    let abs = last.checked_sub(back)?;
    Some((abs / TILE_CELLS, (abs % TILE_CELLS) as u16))
}

pub fn tile_samples(tile: u64) -> std::ops::Range<u64> {
    tile * TILE_SAMPLES..tile * TILE_SAMPLES + TILE_SAMPLES
}

/// True once the sample after the tile exists: its right edge will not change any more.
pub fn tile_final(tile: u64, total: u64) -> bool {
    total > tile_samples(tile).end
}

/// Points for one tile image at `cell_w` px per cell: every held sample from one before the tile to one after
/// it (so neighbouring tiles join up), x = (s - first + 0.5) * cell_w / 2, value / max clamped to 0..=1.
pub fn tile_points(tile: u64, cell_w: u16, max: f32, get: &dyn Fn(u64) -> Option<f32>) -> Vec<(f32, f32)> {
    let r = tile_samples(tile);
    let step = cell_w as f32 / SAMPLES_PER_CELL as f32;
    let mut out = Vec::with_capacity(TILE_SAMPLES as usize + 2);
    for s in r.start.saturating_sub(1)..=r.end {
        let Some(v) = get(s) else { continue };
        let x = (s as f32 - r.start as f32 + 0.5) * step;
        let y = if max > 0.0 { (v / max).clamp(0.0, 1.0) } else { 0.0 };
        out.push((x, y));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_edge_is_newest_cell() {
        assert_eq!(cell_at(0, 10, 9), None);
        assert_eq!(cell_at(1, 10, 9), Some((0, 0)));
        assert_eq!(cell_at(2, 10, 9), Some((0, 0)));
        assert_eq!(cell_at(3, 10, 9), Some((0, 1)));
        assert_eq!(cell_at(3, 10, 8), Some((0, 0)));
        assert_eq!(cell_at(3, 10, 7), None);
        assert_eq!(cell_at(17, 10, 9), Some((1, 0)));
        assert_eq!(cell_at(17, 10, 8), Some((0, 7)));
    }
    #[test]
    fn cell_outside_the_strip() {
        assert_eq!(cell_at(40, 10, 10), None);
        assert_eq!(cell_at(40, 0, 0), None);
    }
    #[test]
    fn tile_ranges() {
        assert_eq!(tile_samples(2), 32..48);
        assert!(!tile_final(0, 16));
        assert!(tile_final(0, 17));
    }
    #[test]
    fn points_include_neighbours_and_join_up() {
        let get = |s: u64| if s < 40 { Some(50.0) } else { None };
        let a = tile_points(1, 16, 100.0, &get);
        assert_eq!(a.len(), 18);
        assert_eq!(a[0], (-4.0, 0.5));
        assert_eq!(a[17], (132.0, 0.5));
        let b = tile_points(2, 16, 100.0, &get);
        assert_eq!(b.len(), 9);
        assert_eq!(b[0], (-4.0, 0.5));
        assert_eq!(tile_points(0, 16, 100.0, &|s| Some(s as f32 * 1000.0))[2].1, 1.0);
    }
    #[test]
    fn zero_max_gives_zero() {
        assert_eq!(tile_points(0, 16, 0.0, &|_| Some(5.0))[0].1, 0.0);
    }
}
