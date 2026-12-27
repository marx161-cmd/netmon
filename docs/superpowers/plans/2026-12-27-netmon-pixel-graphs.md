# netmon pixel graphs Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every history graph in the netmon viewer is drawn as a real image through the kitty graphics protocol, with today's braille as the fallback, plus the viewer's own chrome-less window.

**Architecture:** A new `gfx` module in the viewer. A pure rasteriser turns samples into RGBA; a pure encoder turns RGBA into kitty escape sequences; a small cache decides what has to be (re)sent. Drawing code writes kitty placeholder cells into ratatui's buffer where the braille went and queues image data, which the main loop writes to the terminal right after each ratatui draw. Main-view strips are cut into tiles of 8 cells that scroll by re-pointing cells, so only the newest tile is resent each second.

**Tech Stack:** Rust (`cargo +1.98.1`), ratatui 0.30, crossterm 0.29, `miniz_oxide` (zlib), `base64`.

**Spec:** `docs/superpowers/specs/2026-12-27-netmon-revival-design.md`, part 1 ("Pixel graphs") and part 5 ("Its own window"). Parts 2-4 get their own plans. The look to reproduce is `spike/graphtest.py` panel 4 (`image()` and the placeholder lines in `main()`).

## Global Constraints

- Build and test from the repo root with `cargo +1.98.1`; the viewer is package `bottom`, built `--no-default-features`.
- Test command for everything in this plan: `cargo +1.98.1 test -p bottom --no-default-features --lib netmon`
- Clippy denies `unwrap_used`, `todo`, `unimplemented` in the viewer. No `unwrap()` outside tests.
- The layout does not change: strips keep their heights (1 or 2 rows, per-core 1) and widths.
- Memory, VRAM, zram and swap rows stay text fill bars.
- A terminal without kitty graphics must look exactly like today (braille). Never garbage.
- Traffic target: main view at 140x30 under 30 KiB/s. Look wins on the desktop; over ssh the per-core strips may drop to braille.
- No sixel, no iTerm2 protocol, no Konsole support for images.
- The collector, the wire format and the Dell's viewer are not touched.
- The owner's i3 config is not edited.
- Commit only if the owner has said to commit; otherwise leave the work uncommitted and say so. Commit messages end with `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`.

## Review Focus

1. Terminal resized or font size changed while running: cell pixel size changes, every cached image is the wrong size. Expected: graphs redraw sharp at the new size, no stale stretched tiles. (Task 4 test `cell_px_change_drops_everything`.)
2. More than 255 images wanted at once (huge terminal, three machines): ids run out. Expected: the graphs that got no id draw as braille, nothing breaks. (Task 4 test `out_of_ids_falls_back`.)
3. Viewer killed or panics with images on screen. Expected: images are removed and the tmux pane option is put back. (Task 6 step 6, by hand.)
4. A machine goes offline and comes back: gap in history, colour goes grey. Expected: strips grey out and return, popups show a gap rather than a line drawn across it. (Task 2 test `nan_breaks_the_line`; Task 5 test `offline_uses_dim_colour`.)
5. A graph area wider or taller than the 297-entry placeholder table, or 0 wide. Expected: braille for that graph, no panic. (Task 3 test `cell_symbol_out_of_table`; Task 4 test `zero_area_is_noop`.)

---

## File Structure

| File | Responsibility |
|---|---|
| `viewer/src/netmon/gfx/raster.rs` (new) | Pure: samples to RGBA. No terminal knowledge. |
| `viewer/src/netmon/gfx/kitty.rs` (new) | Pure: kitty escape sequences, placeholder cells, tmux wrapping. |
| `viewer/src/netmon/gfx/tiles.rs` (new) | Pure: which tile and tile column each strip cell shows. |
| `viewer/src/netmon/gfx/mod.rs` (new) | `Gfx`: mode, id allocator, image cache, queued output. |
| `viewer/src/netmon/gfx/detect.rs` (new) | Choosing text or kitty: flag, environment, terminal probe. |
| `viewer/src/netmon/model.rs` | `History` learns absolute sample numbers. |
| `viewer/src/netmon/draw.rs` | `strip` and `tgraph` use `Gfx`, braille stays as the fallback path. |
| `viewer/src/netmon/mod.rs` | `--graphics`, probe, flush image data after each draw, resize, cleanup. |
| `deploy/bin/netmon-window` (new), `deploy/deploy.sh` | Launcher; deploy stops touching the Dell's viewer. |

---

### Task 1: Absolute sample numbers in `History`

Tiles need a sample's position to stay fixed while the ring drops old samples.

**Files:**
- Modify: `viewer/src/netmon/model.rs`

**Interfaces:**
- Produces: `History::popped: u64` (samples dropped from the front so far) and `pub fn total(&self) -> u64` (`popped + times.len()`). Sample `i` of any series has absolute number `popped + i`.

- [ ] **Step 1: Write the failing test** (new `#[cfg(test)] mod tests` at the end of `model.rs`)

```rust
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
```

- [ ] **Step 2: Run** the test command. Expected: FAIL, no field `popped`.
- [ ] **Step 3: Add `popped` and `total()`**; increment `popped` where `push` pops `times`.
- [ ] **Step 4: Run.** Expected: PASS.
- [ ] **Step 5: Commit** (see Global Constraints) `viewer: History keeps absolute sample numbers`.

---

### Task 2: Rasteriser

**Files:**
- Create: `viewer/src/netmon/gfx/raster.rs`, `viewer/src/netmon/gfx/mod.rs` (only `pub mod raster;` for now)
- Modify: `viewer/src/netmon/mod.rs` (`mod gfx;`)

**Interfaces:**
- Produces:

```rust
pub struct Series {
    /// (x in pixels, value 0..=1). Sorted by x; x may lie outside 0..w. A NaN value breaks the line.
    pub pts: Vec<(f32, f32)>,
    pub rgb: (u8, u8, u8),
    pub filled: bool,
    pub bold: bool,
}
/// RGBA, straight alpha, row-major, top row first, len w*h*4. Later series are composited over earlier ones.
pub fn plot(w: usize, h: usize, series: &[Series], guide: bool) -> Vec<u8>;
```

Rules the tests do not fully determine (they are the spike's `image()`):
- Per pixel column the value is the straight-line interpolation between the neighbouring points; no value left of the first point, right of the last, or across a NaN.
- Curve height in pixels: `hp = 1 + v * (h - 2)`. For a pixel whose distance from the bottom is `up` (1..=h):
  `cov = clamp(hp - (up - 1), 0, 1)`, `edge = max(0, 1 - |hp - up + 0.5| / 1.6)`.
- Filled: alpha `min(1, cov * (0.30 + 0.45 * up / h) + edge * 0.6)`, colour `rgb * (0.75 + 0.25 * edge)`.
- Lines (`filled == false`): thickness 1.5 px, bold 2.5 px, soft ends; in a column the line covers the whole span between the curve's height at `x - 0.5` and `x + 0.5`, so steep parts stay connected. Colour `rgb`, alpha = coverage.
- `guide`: a 1 px horizontal line at half height, white, alpha 0.12, under the series.

- [ ] **Step 1: Write the failing tests**

```rust
fn px(img: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] { let o = (y * w + x) * 4; [img[o], img[o + 1], img[o + 2], img[o + 3]] }
fn flat(v: f32, filled: bool) -> Series { Series { pts: vec![(-5.0, v), (50.0, v)], rgb: (100, 200, 40), filled, bold: false } }

#[test] fn empty_is_transparent() { assert!(plot(8, 40, &[], false).iter().all(|b| *b == 0)); assert_eq!(plot(8, 40, &[], false).len(), 8 * 40 * 4); }
#[test] fn zero_size_is_empty() { assert!(plot(0, 40, &[flat(0.5, true)], false).is_empty()); assert!(plot(8, 0, &[flat(0.5, true)], false).is_empty()); }
#[test] fn filled_gradient_matches_spike() {
    let img = plot(8, 40, &[flat(0.5, true)], false);          // hp = 20
    assert_eq!(px(&img, 8, 4, 0)[3], 0);                        // top row: above the curve
    let p = px(&img, 8, 4, 30);                                 // up = 10: cov 1, edge 0 -> alpha 0.4125
    assert!((p[3] as i32 - 105).abs() <= 1);
    assert_eq!([p[0], p[1], p[2]], [75, 150, 30]);
    assert!(px(&img, 8, 4, 20)[3] > 200);                       // up = 20: on the bright edge
}
#[test] fn zero_value_keeps_a_baseline() { assert!(px(&plot(8, 40, &[flat(0.0, true)], false), 8, 4, 39)[3] > 0); }
#[test] fn line_is_thin() {
    let img = plot(8, 40, &[flat(0.5, false)], false);
    assert!(px(&img, 8, 4, 20)[3] >= 200);
    assert_eq!(px(&img, 8, 4, 30)[3], 0);
    assert_eq!(px(&img, 8, 4, 10)[3], 0);
}
#[test] fn nan_breaks_the_line() {
    let s = Series { pts: vec![(0.0, 0.5), (10.0, 0.5), (20.0, f32::NAN), (30.0, 0.5), (40.0, 0.5)], rgb: (1, 2, 3), filled: true, bold: false };
    let img = plot(40, 20, &[s], false);
    assert!(px(&img, 40, 5, 19)[3] > 0);
    assert_eq!(px(&img, 40, 20, 19)[3], 0);
    assert!(px(&img, 40, 35, 19)[3] > 0);
}
#[test] fn nothing_outside_the_points() {
    let s = Series { pts: vec![(10.0, 0.5), (20.0, 0.5)], rgb: (1, 2, 3), filled: true, bold: false };
    let img = plot(40, 20, &[s], false);
    assert_eq!(px(&img, 40, 5, 19)[3], 0);
    assert_eq!(px(&img, 40, 30, 19)[3], 0);
}
#[test] fn later_series_is_on_top() {
    let a = Series { rgb: (255, 0, 0), ..flat(0.9, true) };
    let b = Series { rgb: (0, 0, 255), ..flat(0.5, false) };
    let p = px(&plot(8, 40, &[a, b], false), 8, 4, 20);
    assert!(p[2] > p[0]);
}
```

- [ ] **Step 2: Run.** Expected: FAIL, `plot` not found.
- [ ] **Step 3: Implement `plot`** in `raster.rs`.
- [ ] **Step 4: Run.** Expected: PASS.
- [ ] **Step 5: Commit** `viewer: gfx rasteriser (filled and line graphs to RGBA)`.

---

### Task 3: Kitty encoder and tile layout

**Files:**
- Create: `viewer/src/netmon/gfx/kitty.rs`, `viewer/src/netmon/gfx/tiles.rs`
- Modify: `viewer/src/netmon/gfx/mod.rs`, `viewer/Cargo.toml` (add `base64 = "0.22.1"`, `miniz_oxide = "0.8.9"`, each with a `# netmon fork` comment)

**Interfaces:**
- Produces, `kitty.rs`:

```rust
pub const PLACEHOLDER: char = '\u{10EEEE}';
pub const TABLE_LEN: usize = 297;
/// kitty's row/column diacritics. Copy the 297 code points, in order, from
/// ~/builds/android/termux_build/termux-app/terminal-emulator/src/main/java/com/termux/terminal/TerminalKittyDiacritics.java
pub fn diacritic(n: usize) -> Option<char>;
/// PLACEHOLDER + diacritic(row) + diacritic(col); None when either is outside the table.
pub fn cell_symbol(row: usize, col: usize) -> Option<String>;
pub fn tmux_wrap(seq: &[u8]) -> Vec<u8>;            // ESC P tmux; <seq, every ESC doubled> ESC \
/// zlib + base64, 4096-char chunks. First chunk:
///   ESC _G a=T,U=1,f=32,o=z,q=2,i={id},s={w},v={h},c={cols},r={rows},m={1 if more else 0};{chunk} ESC \
/// following chunks: ESC _G m={1|0};{chunk} ESC \      Each chunk is wrapped on its own when `tmux`.
pub fn transmit(id: u8, w: u32, h: u32, cols: u16, rows: u16, rgba: &[u8], tmux: bool) -> Vec<u8>;
pub fn delete(id: u8, tmux: bool) -> Vec<u8>;       // ESC _G a=d,d=I,i={id},q=2 ESC \
pub fn delete_all(tmux: bool) -> Vec<u8>;           // ESC _G a=d,d=A,q=2 ESC \
pub const QUERY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";
pub fn query_ok(reply: &[u8]) -> bool;              // reply contains b"_Gi=31;OK"
```

- Produces, `tiles.rs`:

```rust
pub const TILE_CELLS: u64 = 8;
pub const SAMPLES_PER_CELL: u64 = 2;
/// Cell `cx` (0 = left) of a strip `width` cells wide, when `total` samples exist.
/// Cell numbering is absolute: cell = sample / 2; the right edge shows cell (total - 1) / 2.
/// Returns (tile number, column inside the tile), None where there is no data yet.
pub fn cell_at(total: u64, width: u16, cx: u16) -> Option<(u64, u16)>;
pub fn tile_samples(tile: u64) -> std::ops::Range<u64>;   // 16*tile .. 16*tile + 16
/// True once sample 16*tile + 16 exists: the tile's right edge will not change any more.
pub fn tile_final(tile: u64, total: u64) -> bool;
/// Points for one tile image `cell_w` px per cell: every available sample from one before the tile to one
/// after it, at x = (s - 16*tile + 0.5) * cell_w / 2, value / max clamped to 0..=1.
/// `get(s)` returns the sample with absolute number s, None if not held.
pub fn tile_points(tile: u64, cell_w: u16, max: f32, get: &dyn Fn(u64) -> Option<f32>) -> Vec<(f32, f32)>;
```

- [ ] **Step 1: Write the failing tests**

```rust
// kitty.rs
#[test] fn diacritics_table() {
    assert_eq!(diacritic(0), Some('\u{0305}')); assert_eq!(diacritic(1), Some('\u{030D}'));
    assert_eq!(diacritic(2), Some('\u{030E}')); assert_eq!(diacritic(3), Some('\u{0310}'));
    assert!(diacritic(TABLE_LEN - 1).is_some()); assert_eq!(diacritic(TABLE_LEN), None);
    let all: Vec<char> = (0..TABLE_LEN).filter_map(diacritic).collect();
    assert!(all.windows(2).all(|w| w[0] < w[1]));               // the table is sorted and has no repeats
}
#[test] fn cell_symbol_shape() { assert_eq!(cell_symbol(1, 0).as_deref(), Some("\u{10EEEE}\u{030D}\u{0305}")); }
#[test] fn cell_symbol_out_of_table() { assert_eq!(cell_symbol(TABLE_LEN, 0), None); assert_eq!(cell_symbol(0, TABLE_LEN), None); }
#[test] fn tmux_wrap_doubles_esc() { assert_eq!(tmux_wrap(b"\x1b_Gq=2\x1b\\"), b"\x1bPtmux;\x1b\x1b_Gq=2\x1b\x1b\\\x1b\\".to_vec()); }
#[test] fn transmit_small_is_one_chunk() {
    let out = String::from_utf8(transmit(7, 2, 1, 3, 4, &[0u8; 8], false)).unwrap();
    assert!(out.starts_with("\x1b_Ga=T,U=1,f=32,o=z,q=2,i=7,s=2,v=1,c=3,r=4,m=0;"));
    assert!(out.ends_with("\x1b\\"));
    assert_eq!(out.matches("\x1b_G").count(), 1);
}
#[test] fn transmit_round_trips_and_chunks() {
    let rgba: Vec<u8> = (0..40_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();   // does not compress
    let out = String::from_utf8(transmit(1, 100, 100, 10, 5, &rgba, false)).unwrap();
    let chunks: Vec<&str> = out.split("\x1b\\").filter(|c| !c.is_empty()).collect();
    assert!(chunks.len() > 1);
    assert!(chunks[0].contains(",m=1;")); assert!(chunks[1].starts_with("\x1b_Gm="));
    assert!(chunks.last().unwrap().starts_with("\x1b_Gm=0;"));
    let b64: String = chunks.iter().map(|c| c.split_once(';').unwrap().1).collect();
    assert!(chunks.iter().all(|c| c.split_once(';').unwrap().1.len() <= 4096));
    let z = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64).unwrap();
    assert_eq!(miniz_oxide::inflate::decompress_to_vec_zlib(&z).unwrap(), rgba);
}
#[test] fn delete_sequences() {
    assert_eq!(delete(9, false), b"\x1b_Ga=d,d=I,i=9,q=2\x1b\\".to_vec());
    assert_eq!(delete_all(true), tmux_wrap(b"\x1b_Ga=d,d=A,q=2\x1b\\"));
}
#[test] fn query_reply() { assert!(query_ok(b"\x1b_Gi=31;OK\x1b\\\x1b[?62c")); assert!(!query_ok(b"\x1b[?62c")); }

// tiles.rs
#[test] fn right_edge_is_newest_cell() {
    assert_eq!(cell_at(0, 10, 9), None);
    assert_eq!(cell_at(1, 10, 9), Some((0, 0)));    // sample 0 -> cell 0
    assert_eq!(cell_at(2, 10, 9), Some((0, 0)));    // samples 0,1 share cell 0: no scroll
    assert_eq!(cell_at(3, 10, 9), Some((0, 1)));
    assert_eq!(cell_at(3, 10, 8), Some((0, 0)));
    assert_eq!(cell_at(3, 10, 7), None);
    assert_eq!(cell_at(17, 10, 9), Some((1, 0)));   // sample 16 opens tile 1
    assert_eq!(cell_at(17, 10, 8), Some((0, 7)));
}
#[test] fn tile_ranges() { assert_eq!(tile_samples(2), 32..48); assert!(!tile_final(0, 16)); assert!(tile_final(0, 17)); }
#[test] fn points_include_neighbours_and_join_up() {
    let get = |s: u64| if s < 40 { Some(50.0) } else { None };
    let a = tile_points(1, 16, 100.0, &get);                      // samples 15..=32, 8 px per sample
    assert_eq!(a.len(), 18);
    assert_eq!(a[0], (-4.0, 0.5)); assert_eq!(a[17], (132.0, 0.5));
    let b = tile_points(2, 16, 100.0, &get);                      // samples 31..=39 held
    assert_eq!(b.len(), 9); assert_eq!(b[0], (-4.0, 0.5));
    assert_eq!(tile_points(0, 16, 100.0, &|s| Some(s as f32 * 1000.0))[2].1, 1.0);   // clamped
}
```

- [ ] **Step 2: Run.** Expected: FAIL, items not found.
- [ ] **Step 3: Implement `kitty.rs` and `tiles.rs`.**
- [ ] **Step 4: Run.** Expected: PASS.
- [ ] **Step 5: Commit** `viewer: kitty graphics encoder, placeholder cells, strip tile layout`.

---

### Task 4: `Gfx`: ids, cache, queued output

**Files:**
- Modify: `viewer/src/netmon/gfx/mod.rs`

**Interfaces:**
- Consumes: `raster::plot`, `raster::Series`, everything in `kitty` and `tiles`.
- Produces:

```rust
pub struct Gfx { /* private */ }
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct StripKey { pub machine: usize, pub series: String }
impl Gfx {
    pub fn text() -> Self;                                   // never draws images
    pub fn kitty(cell_px: (u16, u16), tmux: bool) -> Self;
    pub fn on(&self) -> bool;
    pub fn begin_frame(&mut self);
    /// Draw a scrolling strip. `total` = History::total(); `data` is the ring (sample i has number total - len + i).
    /// Returns false when the caller must draw braille itself (text mode, zero area, no ids left).
    pub fn strip(&mut self, buf: &mut Buffer, area: Rect, key: &StripKey, data: &VecDeque<f32>, total: u64, max: f32, rgb: (u8, u8, u8)) -> bool;
    /// Draw one image over the whole of `area`, re-rendered on every call. `render(w_px, h_px)` returns RGBA.
    /// Returns false as for `strip`, and when area is wider or taller than kitty::TABLE_LEN.
    pub fn image(&mut self, buf: &mut Buffer, area: Rect, key: u64, render: &mut dyn FnMut(usize, usize) -> Vec<u8>) -> bool;
    /// Bytes to write to the terminal after ratatui's draw: uploads queued this frame, then deletes of
    /// every image not used this frame.
    pub fn end_frame(&mut self) -> Vec<u8>;
    pub fn set_cell_px(&mut self, cell_px: (u16, u16));     // changed size: forget everything, queue delete_all
    pub fn shutdown(&mut self) -> Vec<u8>;                  // delete_all
}
```

Decisions:
- Image ids are `1..=255` (the id travels as a 256-colour foreground, which tmux always passes unchanged); freed ids are reused, lowest first.
- A placeholder cell is `kitty::cell_symbol(row, col)` with style `fg = Color::Indexed(id)`.
- A strip tile is cached by (key, tile number, rows, rgb, max, cell size). It is uploaded when first seen, and again whenever `total` has changed since its last upload and it was not final then. A final tile is never uploaded twice.
- A tile image is `TILE_CELLS * cell_w` by `rows * cell_h` pixels, one filled `raster::Series` from `tiles::tile_points`, no guide.
- `image()` uploads on every call (its id is kept across frames by `key`).

- [ ] **Step 1: Write the failing tests** (ratatui `Buffer::empty(Rect::new(0, 0, 40, 4))`; helper `ring(n)` = `VecDeque` of `n` samples of 50.0; helper `count(bytes, pat)` counts occurrences)

```rust
#[test] fn text_mode_draws_nothing() {
    let mut g = Gfx::text(); let mut b = buf();
    g.begin_frame();
    assert!(!g.strip(&mut b, Rect::new(0, 0, 20, 1), &key("cpu"), &ring(40), 40, 100.0, (1, 2, 3)));
    assert!(g.end_frame().is_empty());
    assert_eq!(b, buf());
}
#[test] fn strip_writes_placeholders_and_uploads_tiles() {
    let mut g = Gfx::kitty((10, 20), false); let mut b = buf();
    g.begin_frame();
    assert!(g.strip(&mut b, Rect::new(2, 1, 20, 1), &key("cpu"), &ring(40), 40, 100.0, (1, 2, 3)));
    // 40 samples = cells 0..=19 = tiles 0, 1, 2; the right edge (x = 21) is cell 19 = tile 2 col 3
    assert_eq!(b[(21, 1)].symbol(), kitty::cell_symbol(0, 3).unwrap());
    assert_eq!(b[(2, 1)].symbol(), kitty::cell_symbol(0, 0).unwrap());
    assert_ne!(b[(2, 1)].fg, b[(21, 1)].fg);
    assert_eq!(count(&g.end_frame(), b"a=T,U=1"), 3);
}
#[test] fn only_the_newest_tile_is_resent() {
    let mut g = Gfx::kitty((10, 20), false); let mut b = buf();
    g.begin_frame(); g.strip(&mut b, Rect::new(0, 0, 20, 1), &key("cpu"), &ring(40), 40, 100.0, (1, 2, 3)); g.end_frame();
    g.begin_frame(); g.strip(&mut b, Rect::new(0, 0, 20, 1), &key("cpu"), &ring(41), 41, 100.0, (1, 2, 3));
    let out = g.end_frame();
    assert_eq!(count(&out, b"a=T,U=1"), 1);
    assert_eq!(count(&out, b"a=d"), 0);
}
#[test] fn unchanged_frame_sends_nothing() { /* same call twice -> second end_frame() is empty */ }
#[test] fn scrolled_out_tiles_are_deleted() { /* width 4, totals 40 then 80 -> end_frame contains a=d,d=I for the ids used first */ }
#[test] fn unused_strip_is_deleted_next_frame() { /* strip in frame 1, nothing in frame 2 -> a=d,d=I once per tile */ }
#[test] fn colour_change_rerenders() { /* same key, rgb (1,2,3) then (9,9,9) -> uploads again, old ids deleted */ }
#[test] fn cell_px_change_drops_everything() {
    /* after a frame: set_cell_px((12, 24)); next frame's end_frame starts with kitty::delete_all(false) and re-uploads 3 tiles */
}
#[test] fn out_of_ids_falls_back() {
    /* 300 strips with distinct keys, each 1 tile: the first 255 return true, the rest false; the false ones leave the buffer untouched */
}
#[test] fn zero_area_is_noop() { /* Rect width 0 or height 0 -> false, nothing queued */ }
#[test] fn image_uploads_every_call_with_one_id() {
    /* image() on a 10x3 area in two frames: 1 upload each, render called with (100, 60), same fg id both times, no delete */
}
#[test] fn image_too_big_for_table() { /* area 300 wide -> false */ }
#[test] fn tmux_mode_wraps() { /* Gfx::kitty(.., true): end_frame starts with b"\x1bPtmux;" */ }
#[test] fn two_row_strip_uses_two_placeholder_rows() { /* height 2: row 1 cells carry cell_symbol(1, col) */ }
```

Write each commented test out in full in the same style as the first three.

- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement `Gfx`.**
- [ ] **Step 4: Run.** Expected: PASS.
- [ ] **Step 5: Commit** `viewer: Gfx image cache (tiles, ids, deletes)`.

---

### Task 5: Draw the graphs through `Gfx`

**Files:**
- Modify: `viewer/src/netmon/draw.rs`

**Interfaces:**
- Consumes: `Gfx`, `StripKey`, `raster::{plot, Series}`, `History::total()`.
- Produces: `Ui::gfx: Gfx` (public field; `Ui::default()` gives `Gfx::text()`). `draw()` calls `ui.gfx.begin_frame()` first. `draw()` does not call `end_frame()`; the main loop does (Task 6).

Changes:
- `strip(...)` gains `g: &mut Gfx, key: &StripKey, total: u64`. It calls `g.strip(...)` with `p.main` as rgb when `p.online`, `p.dim` when not, and runs today's braille body only when that returns false. Its three callers (`viz_line`, `core_grid`, and through them `draw_group`) pass `ui.gfx`, a key made of the machine index and the series name already used for `hist.get(...)`, and `hist.total()`.
- `tgraph(...)` gains `g: &mut Gfx, key: u64`. The plot rectangle (the part where braille dots are drawn today, without the y labels and legend) goes through `g.image(...)`; the closure builds one `raster::Series` per `GSeries` in the same order, `filled` from `GKind`, `bold` from `GSeries::bold`, `guide = true`. Points: every sample within `window`, `x = (window - age) / window * w_px`, `y = value / ymax` clamped; a NaN point is inserted between two samples more than 2.5 s apart. The braille body runs only when `g.image` returns false. `key` is a hash of the `Target` and the graph's index within the popup. All 8 call sites in `draw_expanded` pass it; `draw_expanded` gains `g: &mut Gfx`.

- [ ] **Step 1: Write the failing tests** (new `#[cfg(test)] mod tests` in `draw.rs`; build a `Machine` with `Machine::new` and feed it `Snapshot`s via `ingest`; the snapshot helper builds the smallest valid `netmon_proto::Snapshot` with 2 cores, no GPU)

```rust
#[test] fn text_mode_is_unchanged_braille() {
    // strip() with Gfx::text(): the buffer holds braille (U+2800..U+28FF) and no placeholder
}
#[test] fn kitty_mode_strip_has_placeholders_not_braille() {
    // strip() with Gfx::kitty((10, 20), false): every data cell's symbol starts with kitty::PLACEHOLDER
}
#[test] fn offline_uses_dim_colour() {
    // same strip drawn with p.online = true then false: the second frame's end_frame() re-uploads (count of a=T,U=1 > 0)
}
#[test] fn main_view_draws_with_images() {
    // TestBackend 140x30, two machines with 60 samples each, ui.gfx = Gfx::kitty((10, 20), false):
    // draw() succeeds; the buffer contains placeholders; fill bars (█) are still there; end_frame() is non-empty
}
#[test] fn second_identical_frame_is_cheap() {
    // main view as above, drawn twice without new samples: second end_frame() is empty
}
#[test] fn steady_state_traffic_under_target() {
    // main view 140x30 with full history; add one sample per machine, draw, measure end_frame().len(); repeat 10 times.
    // Samples vary (i % 7 * 13 as cpu %). Assert the mean is under 30 * 1024 bytes.
}
#[test] fn popup_draws_with_images() {
    // ui.expanded = Some(Target::Cpu(0)): draw() succeeds, popup area contains placeholders, end_frame() has uploads
}
#[test] fn popup_gap_is_not_bridged() {
    // history with a 10 s hole: the Series built for the popup contains a NaN point (test the point-building helper directly)
}
```

Write each out in full. If `steady_state_traffic_under_target` fails, do not raise the limit: report the measured figure; the fallback the spec allows is per-core strips in braille when the viewer runs over ssh (`SSH_CONNECTION` set), added as `Ui::cores_as_text: bool`.

- [ ] **Step 2: Run.** Expected: FAIL (signatures).
- [ ] **Step 3: Implement the changes above.**
- [ ] **Step 4: Run.** Expected: PASS, all earlier tests too.
- [ ] **Step 5: Headless check that text mode is today's look**

Run (viewer not yet wired to choose kitty, so this is the text path):
`cargo +1.98.1 build --release -p bottom --bin netmon --no-default-features && tmux new-session -d -s nm-t -x 200 -y 60 target/release/netmon && sleep 4 && tmux capture-pane -p -t nm-t | head -20; tmux kill-session -t nm-t`
Expected: the same braille main view as `~/.local/bin/netmon` shows at that size.

- [ ] **Step 6: Commit** `viewer: strips and big graphs draw through Gfx`.

---

### Task 6: Choosing the mode, flushing, cleanup

**Files:**
- Create: `viewer/src/netmon/gfx/detect.rs`
- Modify: `viewer/src/netmon/mod.rs`, `viewer/src/netmon/gfx/mod.rs`

**Interfaces:**
- Produces:

```rust
#[derive(Clone, Copy, PartialEq, Debug)] pub enum Choice { Auto, Kitty, Text }
pub fn parse_choice(s: &str) -> Option<Choice>;             // "auto" | "kitty" | "text"
/// flag: --graphics; env: NETMON_GRAPHICS; in_tmux: TMUX is set; probe: asks the terminal (only called when needed).
/// Text flag -> false. Kitty flag -> true. Auto: env "kitty"/"text" decides; else in tmux -> false; else probe().
pub fn use_kitty(flag: Choice, env: Option<&str>, in_tmux: bool, probe: &mut dyn FnMut() -> bool) -> bool;
```

Behaviour in `mod.rs`:
- `--graphics auto|kitty|text` (default `auto`); add it to the `--help` text.
- The probe runs after `enable_raw_mode()`: write `kitty::QUERY`, read stdin for up to 300 ms, `kitty::query_ok`. Whatever was read is discarded.
- Cell size from `crossterm::terminal::window_size()` (`width / columns`, `height / rows`). If either is 0, use text mode whatever was asked, and say why on stderr after the alternate screen is left.
- In kitty mode inside tmux: remember `tmux show -pv -t "$TMUX_PANE" allow-passthrough`, then `tmux set -p -t "$TMUX_PANE" allow-passthrough on`; `restore()` puts the old value back (`set -pu` if it was empty).
- After every `term.draw(...)`: write `ui.gfx.end_frame()` to stdout and flush.
- `Event::Resize`: recompute the cell size, `ui.gfx.set_cell_px(...)`, mark dirty.
- `restore()` and the panic hook write `kitty::delete_all(in_tmux)` before leaving the alternate screen.

- [ ] **Step 1: Write the failing tests** (`detect.rs`)

```rust
#[test] fn flag_wins() {
    let mut called = false; let mut p = || { called = true; true };
    assert!(!use_kitty(Choice::Text, Some("kitty"), false, &mut p));
    assert!(use_kitty(Choice::Kitty, Some("text"), true, &mut p));
    assert!(!called);
}
#[test] fn auto_follows_env_then_tmux_then_probe() {
    assert!(use_kitty(Choice::Auto, Some("kitty"), true, &mut || false));
    assert!(!use_kitty(Choice::Auto, Some("text"), false, &mut || true));
    assert!(!use_kitty(Choice::Auto, None, true, &mut || true));
    assert!(use_kitty(Choice::Auto, None, false, &mut || true));
    assert!(!use_kitty(Choice::Auto, None, false, &mut || false));
}
#[test] fn parse() { assert_eq!(parse_choice("kitty"), Some(Choice::Kitty)); assert_eq!(parse_choice("sixel"), None); }
```

- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement `detect.rs` and the `mod.rs` behaviour above.**
- [ ] **Step 4: Run.** Expected: PASS.
- [ ] **Step 5: Headless checks**

`--graphics text` in tmux 200x60, 120x50, 80x60: main view as before; SGR click `ESC[<0;10;3M` opens the CPU popup, any key closes.
`--graphics kitty` in tmux 200x60: `tmux capture-pane -p` shows placeholder characters where the strips are and no braille; `tmux show -pv -t nm-t allow-passthrough` prints `on` while it runs.

- [ ] **Step 6: Cleanup check**

In that tmux session: `tmux send-keys q`, then `tmux show -pv allow-passthrough` for the pane prints its old value. Then start again and `kill -TERM` the viewer: the pane option is restored as well (add a SIGTERM path through `restore()` if it is not; `ctrlc` with the `termination` feature is already a dependency).

- [ ] **Step 7: Commit** `viewer: --graphics, terminal probe, image flush and cleanup`.

---

### Task 7: Glance fixes: red temperatures, folded zombies

**Files:**
- Modify: `viewer/src/netmon/draw.rs`

**Interfaces:**
- Produces: `const RED: Color = Color::Rgb(0xff, 0x3b, 0x30)`. `hot(v, warn, s, p)` colours `v >= 95.0` in `RED` (bold), `v >= warn` in `AMBER` as today.
- `fn zombies(procs: &[Proc]) -> Option<(usize, String)>`: the number of processes with `flag::ZOMBIE` and their distinct names, most frequent first, joined by `", "`. `None` when there are none.
- `sorted()` no longer returns zombies. `proc_table` draws, as the first row when `zombies` is `Some`, one row in the zombie style: `Z` in the marker column and `N zombies: names` across the command column, truncated to the width.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn temperature_colours() {
    let p = test_pal();
    assert_eq!(hot(84.0, 85.0, "84°C".into(), p).1.fg, Some(p.main));
    assert_eq!(hot(85.0, 85.0, "85°C".into(), p).1.fg, Some(AMBER));
    assert_eq!(hot(95.0, 85.0, "95°C".into(), p).1.fg, Some(RED));
}
#[test] fn zombies_fold_into_one_row() {
    let procs = vec![zombie("bwrap"), zombie("bwrap"), zombie("sh"), normal("python3")];
    assert_eq!(zombies(&procs), Some((3, "bwrap, sh".to_string())));
    assert!(sorted(&procs).iter().all(|p| p.flags & flag::ZOMBIE == 0));
    assert_eq!(zombies(&[normal("python3")]), None);
}
#[test] fn zombie_row_is_first_in_the_table() {
    // proc_table into a 100x10 buffer: row 1 (under the header) contains "3 zombies: bwrap, sh"; "python3" is on row 2
}
```

`hot` returns `main_val` styling below `warn` today; if its "cool" colour is not `p.main`, assert what it is today instead of changing it.

- [ ] **Step 2: Run.** Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run.** Expected: PASS.
- [ ] **Step 5: Commit** `viewer: red from 95 °C, zombies fold into one row`.

---

### Task 8: Its own window, deploy, docs

**Files:**
- Create: `deploy/bin/netmon-window`
- Modify: `deploy/deploy.sh`, `DESIGN.md`, `README.md`

**Interfaces:** none.

- [ ] **Step 1: Write `deploy/bin/netmon-window`**

```bash
#!/bin/bash
# DESC: open netmon in its own Ghostty window without title bar or other chrome (pixel graphs on)
# TAGS: netmon monitor ghostty window
# ARGS: [netmon arguments...]
exec ghostty --title=netmon --window-decoration=none --gtk-titlebar=false --confirm-close-surface=false \
    -e "$HOME/.local/bin/netmon" --graphics kitty "$@"
```

Check the option names against this Ghostty: `ghostty +show-config --default --docs | rg '^(title|window-decoration|gtk-titlebar|confirm-close-surface) '` prints all four.

- [ ] **Step 2: `deploy/deploy.sh`**: install `deploy/bin/netmon-window` to `~/bin/netmon-window` (mode 755). In the Dell section remove the viewer: no `scp` of `target/release/netmon`, no `netmon-viewer.service` copy, enable or restart, no `tmux kill-session`. The Dell's collector lines stay. Update the `DESC` line. `bash -n deploy/deploy.sh` passes.

- [ ] **Step 3: `DESIGN.md`**: add "As built (v3, pixel graphs)": the `gfx` module, tiles of 8 cells, ids 1..=255 as 256-colour foreground, `--graphics` and `NETMON_GRAPHICS`, tmux passthrough per pane, the measured traffic from `steady_state_traffic_under_target`, the launcher, the i3 line the owner can add (`for_window [title="^netmon$"] border none`), and that the Dell keeps the v2 viewer. `README.md`: one line on pixel graphs and the kitty requirement.

- [ ] **Step 4: Do not run `deploy.sh`.** It replaces the owner's running binaries. Report that the build is ready and give the command: `~/builds/crossplatform/netmon/deploy/deploy.sh`.

- [ ] **Step 5: Owner's check** (cannot be done headless): after the owner deploys, `netmon-window` on the desktop and `~/.local/bin/netmon --graphics kitty` over ssh from Termux. Ask: strips and popups drawn, scrolling without flicker, nothing garbled, folding back to text with `--graphics text`.

- [ ] **Step 6: Commit** `deploy: netmon-window launcher, Dell keeps its viewer; design as built (v3)`.
