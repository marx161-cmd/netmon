//! Pixel graphs through the kitty graphics protocol (Unicode placeholders), with braille as the fallback.

pub mod detect;
pub mod kitty;
pub mod raster;
pub mod tiles;

use std::collections::{BTreeSet, HashMap, VecDeque};

use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::Color,
};

/// Which strip a tile belongs to.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct StripKey {
    pub machine: usize,
    pub series: String,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct TileKey {
    key: StripKey,
    tile: u64,
    rows: u16,
    paint: u64,
    max_bits: u32,
}

struct Tile {
    id: u8,
    /// `total` when it was last uploaded, and whether it was final then.
    sent_total: u64,
    sent_final: bool,
    used: bool,
}

struct Image {
    id: u8,
    used: bool,
    /// Hash of what was last uploaded: an unchanged picture is not sent again.
    sent: Option<u64>,
}

/// Image state of the viewer: what the terminal holds, what has to be sent, which ids are free.
/// Ids are 1..=255: an id travels as a 256-colour foreground, which tmux passes on unchanged.
pub struct Gfx {
    /// Images were asked for (they are off while the cell size is unknown).
    wanted: bool,
    on: bool,
    cell: (u16, u16),
    tmux: bool,
    free: BTreeSet<u8>,
    tiles: HashMap<TileKey, Tile>,
    images: HashMap<u64, Image>,
    out: Vec<u8>,
}

impl Default for Gfx {
    fn default() -> Self {
        Self::text()
    }
}

fn all_ids() -> BTreeSet<u8> {
    (1..=255u8).collect()
}

fn put(buf: &mut Buffer, x: u16, y: u16, row: usize, col: usize, id: u8) {
    if let (Some(cell), Some(sym)) = (buf.cell_mut(Position::new(x, y)), kitty::cell_symbol(row, col)) {
        cell.set_symbol(&sym).set_fg(Color::Indexed(id));
    }
}

impl Gfx {
    /// Never draws images.
    pub fn text() -> Self {
        Self { wanted: false, on: false, cell: (0, 0), tmux: false, free: all_ids(), tiles: HashMap::new(), images: HashMap::new(), out: Vec::new() }
    }

    pub fn kitty(cell_px: (u16, u16), tmux: bool) -> Self {
        Self { wanted: true, on: cell_px.0 > 0 && cell_px.1 > 0, cell: cell_px, tmux, ..Self::text() }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn on(&self) -> bool {
        self.on
    }

    pub fn begin_frame(&mut self) {
        for t in self.tiles.values_mut() {
            t.used = false;
        }
        for i in self.images.values_mut() {
            i.used = false;
        }
    }

    /// Draw a scrolling strip. `total` = History::total(); `data` is the ring (sample i has the absolute
    /// number total - len + i). Returns false when the caller must draw braille itself (text mode, zero
    /// area, no ids left); the buffer is untouched then.
    #[allow(clippy::too_many_arguments)]
    pub fn strip(&mut self, buf: &mut Buffer, area: Rect, key: &StripKey, data: &VecDeque<f32>, total: u64, max: f32, paint: raster::Paint) -> bool {
        if !self.on || area.width == 0 || area.height == 0 || area.height as usize > kitty::TABLE_LEN {
            return false;
        }
        let cells: Vec<(u16, u64, u16)> =
            (0..area.width).filter_map(|cx| tiles::cell_at(total, area.width, cx).map(|(t, c)| (cx, t, c))).collect();
        let mut wanted: Vec<u64> = cells.iter().map(|c| c.1).collect();
        wanted.dedup();
        let tk = |tile: u64| TileKey { key: key.clone(), tile, rows: area.height, paint: paint.key(), max_bits: max.to_bits() };
        let missing = wanted.iter().filter(|t| !self.tiles.contains_key(&tk(**t))).count();
        if missing > self.free.len() {
            return false;
        }
        let first = total - (data.len() as u64).min(total);
        let get = |s: u64| s.checked_sub(first).and_then(|i| data.get(i as usize).copied());
        let (w_px, h_px) = (tiles::TILE_CELLS as usize * self.cell.0 as usize, area.height as usize * self.cell.1 as usize);
        let mut ids: HashMap<u64, u8> = HashMap::with_capacity(wanted.len());
        for tile in wanted {
            let k = tk(tile);
            let fin = tiles::tile_final(tile, total);
            let (id, send) = match self.tiles.get_mut(&k) {
                Some(t) => {
                    t.used = true;
                    (t.id, !t.sent_final && t.sent_total != total)
                }
                None => {
                    let Some(id) = self.free.pop_first() else { return false };
                    self.tiles.insert(k.clone(), Tile { id, sent_total: total, sent_final: fin, used: true });
                    (id, true)
                }
            };
            if send {
                let pts = tiles::tile_points(tile, self.cell.0, max, &get);
                let img = raster::plot(w_px, h_px, &[raster::Series { pts, paint, filled: true, bold: false }], false);
                self.out.extend_from_slice(&kitty::transmit(id, w_px as u32, h_px as u32, tiles::TILE_CELLS as u16, area.height, &img, self.tmux));
                if let Some(t) = self.tiles.get_mut(&k) {
                    t.sent_total = total;
                    t.sent_final = fin;
                }
            }
            ids.insert(tile, id);
        }
        for (cx, tile, col) in cells {
            let Some(id) = ids.get(&tile) else { continue };
            for row in 0..area.height {
                put(buf, area.x + cx, area.y + row, row as usize, col as usize, *id);
            }
        }
        true
    }

    /// Draw one image over the whole of `area`, rendered on every call and uploaded when it changed. `render(w_px, h_px)` returns
    /// RGBA. Returns false as for `strip`, and when the area is larger than the placeholder table.
    pub fn image(&mut self, buf: &mut Buffer, area: Rect, key: u64, render: &mut dyn FnMut(usize, usize) -> Vec<u8>) -> bool {
        if !self.on || area.width == 0 || area.height == 0 || area.width as usize > kitty::TABLE_LEN || area.height as usize > kitty::TABLE_LEN {
            return false;
        }
        let id = match self.images.get_mut(&key) {
            Some(i) => {
                i.used = true;
                i.id
            }
            None => {
                let Some(id) = self.free.pop_first() else { return false };
                self.images.insert(key, Image { id, used: true, sent: None });
                id
            }
        };
        let (w_px, h_px) = (area.width as usize * self.cell.0 as usize, area.height as usize * self.cell.1 as usize);
        let img = render(w_px, h_px);
        if img.len() != w_px * h_px * 4 {
            return false;
        }
        let hash = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (w_px, h_px, &img).hash(&mut h);
            h.finish()
        };
        if self.images.get(&key).and_then(|i| i.sent) != Some(hash) {
            self.out.extend_from_slice(&kitty::transmit(id, w_px as u32, h_px as u32, area.width, area.height, &img, self.tmux));
            if let Some(i) = self.images.get_mut(&key) {
                i.sent = Some(hash);
            }
        }
        for row in 0..area.height {
            for col in 0..area.width {
                put(buf, area.x + col, area.y + row, row as usize, col as usize, id);
            }
        }
        true
    }

    /// Bytes to write to the terminal after ratatui's draw: the uploads queued this frame, then the deletes
    /// of every image not used this frame.
    pub fn end_frame(&mut self) -> Vec<u8> {
        let mut gone: Vec<u8> = self.tiles.values().filter(|t| !t.used).map(|t| t.id).collect();
        gone.extend(self.images.values().filter(|i| !i.used).map(|i| i.id));
        gone.sort_unstable();
        self.tiles.retain(|_, t| t.used);
        self.images.retain(|_, i| i.used);
        for id in gone {
            self.out.extend_from_slice(&kitty::delete(id, self.tmux));
            self.free.insert(id);
        }
        std::mem::take(&mut self.out)
    }

    /// The terminal's cell size changed (resize, font size): every image is the wrong size now.
    pub fn set_cell_px(&mut self, cell_px: (u16, u16)) {
        if cell_px == self.cell {
            return;
        }
        let was_on = self.on;
        self.cell = cell_px;
        self.on = self.wanted && cell_px.0 > 0 && cell_px.1 > 0;
        self.drop_all(was_on);
    }

    /// Send every image again with the next frame: a terminal that joined the shared tmux session has none.
    pub fn forget(&mut self) {
        self.drop_all(self.on);
    }

    fn drop_all(&mut self, was_on: bool) {
        self.tiles.clear();
        self.images.clear();
        self.free = all_ids();
        if was_on {
            self.out = kitty::delete_all(self.tmux);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use ratatui::{buffer::Buffer, layout::Rect, style::Color};

    use super::raster::Paint;
    use super::*;

    fn buf() -> Buffer {
        Buffer::empty(Rect::new(0, 0, 40, 4))
    }
    fn key(s: &str) -> StripKey {
        StripKey { machine: 0, series: s.to_string() }
    }
    fn ring(n: usize) -> VecDeque<f32> {
        (0..n).map(|_| 50.0).collect()
    }
    fn count(hay: &[u8], pat: &[u8]) -> usize {
        hay.windows(pat.len()).filter(|w| *w == pat).count()
    }
    const UP: &[u8] = b"a=T,U=1";
    const DEL: &[u8] = b"a=d,d=I";
    /// One frame with one strip of `total` samples in a `w`-wide area; returns what end_frame sent.
    fn frame(g: &mut Gfx, w: u16, total: usize, rgb: (u8, u8, u8)) -> Vec<u8> {
        let mut b = buf();
        g.begin_frame();
        assert!(g.strip(&mut b, Rect::new(0, 0, w, 1), &key("cpu"), &ring(total), total as u64, 100.0, Paint::Flat(rgb)));
        g.end_frame()
    }

    #[test]
    fn text_mode_draws_nothing() {
        let mut g = Gfx::text();
        let mut b = buf();
        g.begin_frame();
        assert!(!g.on());
        assert!(!g.strip(&mut b, Rect::new(0, 0, 20, 1), &key("cpu"), &ring(40), 40, 100.0, Paint::Flat((1, 2, 3))));
        assert!(!g.image(&mut b, Rect::new(0, 0, 20, 2), 1, &mut |_, _| Vec::new()));
        assert!(g.end_frame().is_empty());
        assert_eq!(b, buf());
    }
    #[test]
    fn strip_writes_placeholders_and_uploads_tiles() {
        let mut g = Gfx::kitty((10, 20), false);
        let mut b = buf();
        g.begin_frame();
        assert!(g.strip(&mut b, Rect::new(2, 1, 20, 1), &key("cpu"), &ring(40), 40, 100.0, Paint::Flat((1, 2, 3))));
        assert_eq!(b[(21, 1)].symbol(), kitty::cell_symbol(0, 3).unwrap());
        assert_eq!(b[(2, 1)].symbol(), kitty::cell_symbol(0, 0).unwrap());
        assert!(matches!(b[(2, 1)].fg, Color::Indexed(_)));
        assert_ne!(b[(2, 1)].fg, b[(21, 1)].fg);
        assert_eq!(b[(1, 1)].symbol(), " ");
        assert_eq!(b[(22, 1)].symbol(), " ");
        assert_eq!(count(&g.end_frame(), UP), 3);
    }
    #[test]
    fn tile_image_has_the_tile_size() {
        let mut g = Gfx::kitty((10, 20), false);
        let out = String::from_utf8_lossy(&frame(&mut g, 20, 40, (1, 2, 3))).to_string();
        assert!(out.contains(",s=80,v=20,c=8,r=1,"), "{}", &out[..80.min(out.len())]);
    }
    #[test]
    fn only_the_newest_tile_is_resent() {
        let mut g = Gfx::kitty((10, 20), false);
        frame(&mut g, 20, 40, (1, 2, 3));
        let out = frame(&mut g, 20, 41, (1, 2, 3));
        assert_eq!(count(&out, UP), 1);
        assert_eq!(count(&out, b"a=d"), 0);
    }
    #[test]
    fn unchanged_frame_sends_nothing() {
        let mut g = Gfx::kitty((10, 20), false);
        frame(&mut g, 20, 40, (1, 2, 3));
        assert!(frame(&mut g, 20, 40, (1, 2, 3)).is_empty());
    }
    #[test]
    fn scrolled_out_tiles_are_deleted() {
        let mut g = Gfx::kitty((10, 20), false);
        assert_eq!(count(&frame(&mut g, 4, 40, (1, 2, 3)), UP), 1);
        let out = frame(&mut g, 4, 80, (1, 2, 3));
        assert_eq!(count(&out, UP), 1);
        assert_eq!(count(&out, DEL), 1);
    }
    #[test]
    fn unused_strip_is_deleted_next_frame() {
        let mut g = Gfx::kitty((10, 20), false);
        frame(&mut g, 20, 40, (1, 2, 3));
        g.begin_frame();
        let out = g.end_frame();
        assert_eq!(count(&out, DEL), 3);
        assert_eq!(count(&out, UP), 0);
        g.begin_frame();
        assert!(g.end_frame().is_empty());
    }
    #[test]
    fn colour_change_rerenders() {
        let mut g = Gfx::kitty((10, 20), false);
        frame(&mut g, 20, 40, (1, 2, 3));
        let out = frame(&mut g, 20, 40, (9, 9, 9));
        assert_eq!(count(&out, UP), 3);
        assert_eq!(count(&out, DEL), 3);
    }
    #[test]
    fn cell_px_change_drops_everything() {
        let mut g = Gfx::kitty((10, 20), false);
        frame(&mut g, 20, 40, (1, 2, 3));
        g.set_cell_px((10, 20));
        assert!(frame(&mut g, 20, 40, (1, 2, 3)).is_empty());
        g.set_cell_px((12, 24));
        let out = frame(&mut g, 20, 40, (1, 2, 3));
        assert!(out.starts_with(&kitty::delete_all(false)));
        assert_eq!(count(&out, UP), 3);
        assert!(String::from_utf8_lossy(&out).contains(",s=96,v=24,"));
    }
    #[test]
    fn forget_sends_every_image_again() {
        // a terminal that joins a shared tmux session later has none of the images
        let mut g = Gfx::kitty((10, 20), false);
        frame(&mut g, 20, 40, (1, 2, 3));
        assert!(frame(&mut g, 20, 40, (1, 2, 3)).is_empty());
        g.forget();
        let out = frame(&mut g, 20, 40, (1, 2, 3));
        assert!(out.starts_with(&kitty::delete_all(false)));
        assert_eq!(count(&out, UP), 3);
    }
    #[test]
    fn zero_cell_px_turns_images_off() {
        let mut g = Gfx::kitty((10, 20), false);
        g.set_cell_px((0, 0));
        assert!(!g.on());
        g.set_cell_px((10, 20));
        assert!(g.on());
        let mut t = Gfx::text();
        t.set_cell_px((10, 20));
        assert!(!t.on());
    }
    #[test]
    fn out_of_ids_falls_back() {
        let mut g = Gfx::kitty((10, 20), false);
        let mut b = Buffer::empty(Rect::new(0, 0, 4, 300));
        g.begin_frame();
        let mut ok = 0;
        for i in 0..300u16 {
            let k = StripKey { machine: 0, series: format!("s{i}") };
            if g.strip(&mut b, Rect::new(0, i, 1, 1), &k, &ring(1), 1, 100.0, Paint::Flat((1, 2, 3))) {
                ok += 1;
            } else {
                assert_eq!(b[(0, i)].symbol(), " ");
            }
        }
        assert_eq!(ok, 255);
        // ids come back when their strips go away
        g.end_frame();
        g.begin_frame();
        g.end_frame();
        g.begin_frame();
        assert!(g.strip(&mut b, Rect::new(0, 0, 1, 1), &key("again"), &ring(1), 1, 100.0, Paint::Flat((1, 2, 3))));
    }
    #[test]
    fn zero_area_is_noop() {
        let mut g = Gfx::kitty((10, 20), false);
        let mut b = buf();
        g.begin_frame();
        assert!(!g.strip(&mut b, Rect::new(0, 0, 0, 1), &key("cpu"), &ring(40), 40, 100.0, Paint::Flat((1, 2, 3))));
        assert!(!g.strip(&mut b, Rect::new(0, 0, 5, 0), &key("cpu"), &ring(40), 40, 100.0, Paint::Flat((1, 2, 3))));
        assert!(!g.image(&mut b, Rect::new(0, 0, 0, 3), 1, &mut |_, _| Vec::new()));
        assert!(g.end_frame().is_empty());
    }
    #[test]
    fn empty_history_draws_nothing_but_succeeds() {
        let mut g = Gfx::kitty((10, 20), false);
        let mut b = buf();
        g.begin_frame();
        assert!(g.strip(&mut b, Rect::new(0, 0, 20, 1), &key("cpu"), &VecDeque::new(), 0, 100.0, Paint::Flat((1, 2, 3))));
        assert!(g.end_frame().is_empty());
        assert_eq!(b, buf());
    }
    #[test]
    fn image_keeps_one_id_and_resends_only_when_it_changed() {
        let mut g = Gfx::kitty((10, 20), false);
        let mut sizes = Vec::new();
        let mut fgs = Vec::new();
        // same picture twice, then a different one
        for (shade, expect_upload) in [(0u8, 1), (0, 0), (9, 1)] {
            let mut b = buf();
            g.begin_frame();
            assert!(g.image(&mut b, Rect::new(3, 1, 10, 3), 77, &mut |w, h| {
                sizes.push((w, h));
                vec![shade; w * h * 4]
            }));
            assert_eq!(b[(3, 1)].symbol(), kitty::cell_symbol(0, 0).unwrap());
            assert_eq!(b[(12, 3)].symbol(), kitty::cell_symbol(2, 9).unwrap());
            fgs.push(b[(3, 1)].fg);
            let out = g.end_frame();
            assert_eq!(count(&out, UP), expect_upload, "shade {shade}");
            assert_eq!(count(&out, b"a=d"), 0);
        }
        assert_eq!(sizes, vec![(100, 60); 3]);
        assert!(fgs.iter().all(|f| *f == fgs[0]));
    }
    #[test]
    fn heat_and_flat_strips_are_different_tiles() {
        let mut g = Gfx::kitty((10, 20), false);
        let mut b = buf();
        g.begin_frame();
        assert!(g.strip(&mut b, Rect::new(0, 0, 20, 1), &key("cpu"), &ring(40), 40, 100.0, Paint::Heat(0.8)));
        g.end_frame();
        g.begin_frame();
        assert!(g.strip(&mut b, Rect::new(0, 0, 20, 1), &key("cpu"), &ring(40), 40, 100.0, Paint::Heat(0.45)));
        assert_eq!(count(&g.end_frame(), UP), 3);
    }
    #[test]
    fn image_too_big_for_table() {
        let mut g = Gfx::kitty((10, 20), false);
        let mut b = Buffer::empty(Rect::new(0, 0, 300, 2));
        g.begin_frame();
        assert!(!g.image(&mut b, Rect::new(0, 0, 300, 2), 1, &mut |w, h| vec![0u8; w * h * 4]));
    }
    #[test]
    fn tmux_mode_wraps() {
        let mut g = Gfx::kitty((10, 20), true);
        assert!(frame(&mut g, 20, 40, (1, 2, 3)).starts_with(b"\x1bPtmux;"));
    }
    #[test]
    fn two_row_strip_uses_two_placeholder_rows() {
        let mut g = Gfx::kitty((10, 20), false);
        let mut b = buf();
        g.begin_frame();
        assert!(g.strip(&mut b, Rect::new(0, 0, 20, 2), &key("cpu"), &ring(40), 40, 100.0, Paint::Flat((1, 2, 3))));
        assert_eq!(b[(19, 0)].symbol(), kitty::cell_symbol(0, 3).unwrap());
        assert_eq!(b[(19, 1)].symbol(), kitty::cell_symbol(1, 3).unwrap());
        assert!(String::from_utf8_lossy(&g.end_frame()).contains(",s=80,v=40,c=8,r=2,"));
    }
}
