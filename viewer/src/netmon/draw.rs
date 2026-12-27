//! netmon layout (v2): per machine a colour-coded group with one block per
//! device -- CPU (total history strip + a per-core grid of mini strips), each
//! GPU ("load" strip + "VRAM" fill bar), memory (fill bars), a net/disk line --
//! and its own process panel. Clicking a block opens its big graphs as a popup
//! (netmon's own braille graphs: filled, or lines for the per-core CPU graph).

use std::collections::VecDeque;
use std::time::Instant;

use netmon_proto::{Gpu, Proc, Snapshot, flag};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, BorderType, Borders, Clear, Widget},
};

use super::fmt;
use super::gfx::{Gfx, StripKey, raster};
use super::model::{History, Machine, pct};
use super::procs;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Cpu(usize),
    Gpu(usize, usize),
    Mem(usize),
    NetDisk(usize),
    Procs(usize),
    /// The sensors line: power, pressure, temperatures, throttling, fans.
    Sens(usize),
    /// A machine's title: folds the machine to one line, or opens it again.
    Fold(usize),
}

impl Target {
    pub fn machine(&self) -> usize {
        match self {
            Target::Cpu(m) | Target::Gpu(m, _) | Target::Mem(m) | Target::NetDisk(m) | Target::Procs(m) | Target::Sens(m) | Target::Fold(m) => *m,
        }
    }
}

/// Graph windows for +/- zoom, seconds (the history ring is one hour).
pub const WINDOWS: [f32; 7] = [30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0];

/// The window a big graph picks by itself from how much history (`span_s` seconds) its machine has: one
/// minute while it collects, 5 min once 3 min are in, 10 min once 8 min are in. It stays at 10 min; the
/// longer windows are for + and -.
pub fn auto_window(span_s: f32) -> f32 {
    if span_s < 180.0 {
        60.0
    } else if span_s < 480.0 {
        300.0
    } else {
        600.0
    }
}

#[derive(Default)]
pub struct Ui {
    pub expanded: Option<Target>,
    /// Keyboard focus (Tab cycles through the clickable targets).
    pub focus: Option<Target>,
    pub hits: Vec<(Rect, Target)>,
    /// The window chosen with + / - (index into WINDOWS); None = automatic (`auto_window`).
    pub zoom: Option<usize>,
    /// The window the open big graph was last drawn with (+ and - step from it).
    pub shown_window: f32,
    /// Pixel graphs (text mode by default: braille).
    pub gfx: Gfx,
    /// Keep the per-core strips braille even with pixel graphs on (over ssh: they are most of the traffic).
    pub cores_as_text: bool,
    /// Machines folded to one line (by index).
    pub folded: std::collections::BTreeSet<usize>,
    /// Process panels: selection, sort, filter (by machine).
    pub panels: procs::Panels,
    /// The open process dialog, if any.
    pub modal: Option<procs::Modal>,
    /// Where clicks on process rows and column heads go (filled while drawing).
    pub proc_hits: procs::Hits,
    /// Rows left empty at the top (`--top-rows`; the phone's status bar covers them).
    pub top_rows: u16,
}

/// `area` without its first `top` rows.
pub fn below(area: Rect, top: u16) -> Rect {
    let t = top.min(area.height);
    Rect::new(area.x, area.y + t, area.width, area.height - t)
}

impl Ui {
    pub fn is_folded(&self, mi: usize) -> bool {
        self.folded.contains(&mi)
    }

    pub fn toggle_fold(&mut self, mi: usize) {
        if !self.folded.remove(&mi) {
            self.folded.insert(mi);
            // focus on something that is no longer drawn moves to the folded line
            if self.focus.as_ref().is_some_and(|f| f.machine() == mi) {
                self.focus = Some(Target::Fold(mi));
            }
        }
    }

    /// A click or Enter on `t`: closes an open graph; else a title folds its machine and a block opens its
    /// graph. True when the fold state changed (and has to be saved).
    pub fn activate(&mut self, t: Option<Target>) -> bool {
        if self.expanded.take().is_some() {
            return false;
        }
        match t {
            Some(Target::Fold(mi)) => {
                self.toggle_fold(mi);
                true
            }
            other => {
                self.expanded = other;
                false
            }
        }
    }

    pub fn hit(&self, x: u16, y: u16) -> Option<Target> {
        self.hits.iter().find(|(r, _)| r.contains(Position::new(x, y))).map(|(_, t)| t.clone())
    }

    pub fn is_auto(&self) -> bool {
        self.zoom.is_none()
    }

    /// The window for a machine with `span_s` seconds of history.
    pub fn window_for(&self, span_s: f32) -> f32 {
        match self.zoom {
            Some(i) => WINDOWS[i.min(WINDOWS.len() - 1)],
            None => auto_window(span_s),
        }
    }

    /// + (inward) or -: one step from the window on screen; the window stops following the history.
    pub fn zoom(&mut self, inward: bool) {
        let cur = self.zoom.unwrap_or_else(|| {
            let shown = if self.shown_window > 0.0 { self.shown_window } else { 600.0 };
            WINDOWS.iter().position(|w| *w >= shown).unwrap_or(WINDOWS.len() - 1)
        });
        self.zoom = Some(if inward { cur.saturating_sub(1) } else { (cur + 1).min(WINDOWS.len() - 1) });
    }

    /// Back to the window that grows with the history.
    pub fn auto_zoom(&mut self) {
        self.zoom = None;
    }
}

const GREY: Color = Color::Rgb(0x5a, 0x5a, 0x5a);
const TEXT: Color = Color::Rgb(0xc8, 0xc8, 0xc8);
const SOFT: Color = Color::Rgb(0x8a, 0x8a, 0x8a);
const AMBER: Color = Color::Rgb(0xff, 0xd2, 0x3f);
const ORANGE: Color = Color::Rgb(0xff, 0x9f, 0x1a);
const VIOLET: Color = Color::Rgb(0xb4, 0x8c, 0xff);
const PINK: Color = Color::Rgb(0xff, 0x4f, 0xd8);
const RED: Color = Color::Rgb(0xff, 0x3b, 0x30);
/// The backdrop: true black (not the terminal's own background colour), for OLED screens.
const BLACK: Color = Color::Rgb(0, 0, 0);
/// Labels: the same on every machine, readable on black.
const LABEL: Color = Color::Rgb(0x86, 0x86, 0x86);
/// Process rows that are doing nothing.
const IDLE: Color = Color::Rgb(0x6e, 0x6e, 0x6e);
/// Behind the selected process row.
const SEL: Color = Color::Rgb(0x30, 0x30, 0x30);

fn rgb(c: Color) -> (f32, f32, f32) {
    match c {
        Color::Rgb(r, g, b) => (r as f32, g as f32, b as f32),
        _ => (200.0, 200.0, 200.0),
    }
}

fn rgb8(c: Color) -> (u8, u8, u8) {
    let (r, g, b) = rgb(c);
    (r.round().clamp(0.0, 255.0) as u8, g.round().clamp(0.0, 255.0) as u8, b.round().clamp(0.0, 255.0) as u8)
}

fn scale(c: Color, k: f32) -> Color {
    let (r, g, b) = rgb(c);
    Color::Rgb((r * k).min(255.0) as u8, (g * k).min(255.0) as u8, (b * k).min(255.0) as u8)
}

/// Colours of one machine group (greyed when its collector is gone).
#[derive(Clone, Copy)]
struct Pal {
    main: Color,
    dim: Color,
    faint: Color,
    text: Color,
    soft: Color,
    online: bool,
    /// Saturation of this machine's load colours.
    sat: f32,
}

fn pal(m: &Machine) -> Pal {
    if m.online() {
        // the machine colour is for the title and the frame only; labels are neutral, values white
        Pal { main: m.cfg.color, dim: LABEL, faint: scale(m.cfg.color, 0.38), text: TEXT, soft: SOFT, online: true, sat: m.cfg.sat }
    } else {
        Pal { main: GREY, dim: scale(GREY, 0.8), faint: scale(GREY, 0.55), text: GREY, soft: scale(GREY, 0.8), online: false, sat: m.cfg.sat }
    }
}

// ---------------------------------------------------------------------------
// Strips: btop-style low braille history graphs that fill upward and scroll.

/// Braille dots filled from the bottom: left column, right column (rows bottom -> top).
const LEFT: [u8; 4] = [0x40, 0x04, 0x02, 0x01];
const RIGHT: [u8; 4] = [0x80, 0x20, 0x10, 0x08];

fn level(v: f32, max: f32, levels: usize) -> usize {
    if !(v > 0.0) || max <= 0.0 {
        return 0;
    }
    ((v / max * levels as f32).round() as usize).clamp(1, levels)
}

/// Draw `data` (newest sample at the right edge, two samples per cell) into `area`.
fn heat_c(t: f32, sat: f32) -> Color {
    let (r, g, b) = raster::heat(t, sat);
    Color::Rgb(r, g, b)
}

/// History strips are coloured by load (calm low, hot high) at the machine's saturation; grey when offline.
fn strip_paint(p: Pal) -> raster::Paint {
    if p.online { raster::Paint::Heat(p.sat) } else { raster::Paint::Flat(rgb8(p.dim)) }
}

/// A load figure (per-core %) in the colour of the load scale.
fn load_style(v: f32, p: Pal) -> Style {
    if !p.online {
        return Style::default().fg(p.dim);
    }
    let st = Style::default().fg(heat_c(v / 100.0, p.sat));
    if v >= 90.0 { st.add_modifier(Modifier::BOLD) } else { st }
}

/// With pixel graphs on, the strip is an image (`g`), and the braille below is only the fallback.
#[allow(clippy::too_many_arguments)]
fn strip(buf: &mut Buffer, area: Rect, data: Option<&VecDeque<f32>>, max: f32, p: Pal, g: &mut Gfx, key: &StripKey, total: u64) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if let Some(d) = data {
        if g.strip(buf, area, key, d, total, max, strip_paint(p)) {
            return;
        }
    }
    let h = area.height as usize;
    let levels = 4 * h;
    let empty = VecDeque::new();
    let data = data.unwrap_or(&empty);
    let n = data.len();
    let w = area.width as usize;
    for cx in 0..w {
        // samples for this cell: left = n - 2*(w-cx), right = left + 1
        let back = 2 * (w - cx);
        let li = n as isize - back as isize;
        let sample = |i: isize| if i >= 0 && (i as usize) < n { Some(data[i as usize]) } else { None };
        let (l, r) = (sample(li), sample(li + 1));
        let ll = l.map_or(0, |v| level(v, max, levels));
        let rl = r.map_or(0, |v| level(v, max, levels));
        for row in 0..h {
            // row 0 = bottom
            let base = row * 4;
            let mut bits = 0u8;
            for d in 0..4 {
                if ll > base + d {
                    bits |= LEFT[d];
                }
                if rl > base + d {
                    bits |= RIGHT[d];
                }
            }
            let y = area.y + (h - 1 - row) as u16;
            let x = area.x + cx as u16;
            if let Some(cell) = buf.cell_mut(Position::new(x, y)) {
                if bits == 0 {
                    cell.set_char(' ');
                } else {
                    // load colour of the highest dot in this cell
                    let top = ll.max(rl).min(base + 4);
                    let c = if p.online { heat_c(top as f32 / levels as f32, p.sat) } else { p.dim };
                    cell.set_char(char::from_u32(0x2800 + bits as u32).unwrap_or(' ')).set_fg(c);
                }
            }
        }
    }
}

/// Horizontal fill bar, left to right: empty = 0, full = 1 (eighth-cell resolution).
fn bar(buf: &mut Buffer, area: Rect, frac: f32, p: Pal, g: &mut Gfx, key: u64) {
    const EIGHTHS: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let w = area.width as usize;
    if w == 0 || area.height == 0 {
        return;
    }
    // one flat colour, so bars read as bars and not as more graph; amber when nearly full
    let fill = if !p.online {
        p.dim
    } else if frac >= 0.9 {
        AMBER
    } else {
        scale(p.main, 0.8)
    };
    if g.image(buf, Rect::new(area.x, area.y, area.width, 1), key, &mut |pw, ph| raster::bar(pw, ph, frac, rgb8(fill), rgb8(p.faint))) {
        return;
    }
    let f = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 } * w as f32;
    let mut full = f.floor() as usize;
    let mut rem = ((f - full as f32) * 8.0).round() as usize;
    if rem == 8 {
        full += 1;
        rem = 0;
    }
    // a non-zero value always shows at least a sliver
    if full == 0 && rem == 0 && frac > 0.0 {
        rem = 1;
    }
    for i in 0..w {
        let Some(cell) = buf.cell_mut(Position::new(area.x + i as u16, area.y)) else { continue };
        let on = fill;
        if i < full {
            cell.set_char('█').set_fg(on);
        } else if i == full && rem > 0 {
            cell.set_char(EIGHTHS[rem]).set_fg(on);
        } else {
            cell.set_char('─').set_fg(p.faint);
        }
    }
}

/// Text pieces right of a strip; dropped from the end until they fit.
#[derive(Clone, Default)]
struct Parts(Vec<(String, Style)>);

impl Parts {
    fn width(&self) -> usize {
        self.0.iter().map(|(s, _)| fmt::width(s) + 1).sum::<usize>()
    }

    fn fit(mut self, w: usize) -> Self {
        while self.0.len() > 1 && self.width() > w {
            self.0.pop();
        }
        self
    }

    fn draw(&self, buf: &mut Buffer, x: u16, y: u16, w: u16) {
        let mut cx = x;
        let end = x + w;
        for (s, st) in &self.0 {
            if cx >= end {
                break;
            }
            let (nx, _) = buf.set_stringn(cx, y, s, (end - cx) as usize, *st);
            cx = nx + 1;
        }
    }
}

/// What sits in the graph column of a labelled line.
enum Viz<'a> {
    /// History strip of a series with its full-scale value.
    Strip(Option<&'a VecDeque<f32>>, f32, StripKey, u64),
    /// Fill bar, fraction 0..1, and its image key.
    Bar(f32, u64),
}

/// Image key of a fill bar.
fn bkey(mi: usize, label: &str, popup: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ("bar", mi, label, popup).hash(&mut h);
    h.finish()
}

const LABEL_W: u16 = 5;

/// One labelled line (strip or bar, height h) with its value text. Returns its rect.
#[allow(clippy::too_many_arguments)]
fn viz_line(buf: &mut Buffer, area: Rect, label: &str, viz: Viz<'_>, rows: Vec<Parts>, p: Pal, focused: bool, vw_fixed: u16, g: &mut Gfx) -> Rect {
    let lw = LABEL_W.min(area.width);
    let lstyle = if focused {
        Style::default().fg(p.main).add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else {
        Style::default().fg(p.dim)
    };
    buf.set_stringn(area.x, area.y, fmt::trunc(label, lw as usize), lw as usize, lstyle);
    // value column: widest row, at most ~55% of the line
    let maxv = (area.width as usize * 55 / 100).max(8);
    let rows: Vec<Parts> = rows.into_iter().map(|r| r.fit(maxv)).collect();
    let vw = if vw_fixed > 0 { vw_fixed.min(maxv as u16) } else { rows.iter().map(|r| r.width()).max().unwrap_or(0).min(maxv) as u16 };
    let rows: Vec<Parts> = rows.into_iter().map(|r| r.fit(vw as usize)).collect();
    let gx = area.x + lw + 1;
    let gw = area.width.saturating_sub(lw + 1 + vw + 1);
    match viz {
        Viz::Strip(data, max, key, total) => strip(buf, Rect::new(gx, area.y, gw, area.height), data, max, p, g, &key, total),
        Viz::Bar(frac, key) => bar(buf, Rect::new(gx, area.y, gw, 1), frac, p, g, key),
    }
    let vx = gx + gw + 1;
    for (i, r) in rows.iter().enumerate().take(area.height as usize) {
        r.draw(buf, vx, area.y + i as u16, vw);
    }
    area
}

/// Common value-column width for a set of lines, so their graphs line up.
fn value_width(rows: &[&Vec<Parts>], line_w: u16) -> u16 {
    let maxv = (line_w as usize * 55 / 100).max(8);
    rows.iter().flat_map(|r| r.iter()).map(|p| p.width().min(maxv)).max().unwrap_or(0) as u16
}

fn main_val(s: String, p: Pal) -> (String, Style) {
    (s, Style::default().fg(p.text).add_modifier(Modifier::BOLD))
}

fn extra(s: String, p: Pal) -> (String, Style) {
    (s, Style::default().fg(p.soft))
}

fn hot(v: f32, warn: f32, s: String, p: Pal) -> (String, Style) {
    if p.online && v >= 95.0 {
        (s, Style::default().fg(RED).add_modifier(Modifier::BOLD))
    } else if p.online && v >= warn {
        (s, Style::default().fg(AMBER))
    } else {
        extra(s, p)
    }
}

/// Main value of a fill bar: amber when the pool is nearly full.
fn fill_val(frac_pct: f32, s: String, p: Pal) -> (String, Style) {
    if p.online && frac_pct >= 90.0 { (s, Style::default().fg(AMBER).add_modifier(Modifier::BOLD)) } else { main_val(s, p) }
}

// ---------------------------------------------------------------------------
// Machine group

fn avg_mhz(s: &Snapshot) -> u32 {
    if s.cpu.mhz.is_empty() { 0 } else { (s.cpu.mhz.iter().map(|m| *m as u64).sum::<u64>() / s.cpu.mhz.len() as u64) as u32 }
}

fn cpu_rows(s: &Snapshot, p: Pal, h: u16) -> Vec<Parts> {
    let mut a = vec![main_val(fmt::pct(s.cpu.tot), p)];
    let mut b = Vec::new();
    let mhz = avg_mhz(s);
    if mhz > 0 {
        a.push(extra(fmt::mhz(mhz), p));
    }
    if let Some(t) = s.cpu.temp {
        a.push(hot(t, 85.0, format!("{t:.0}°C"), p));
    }
    if let Some(w) = s.cpu.pw {
        a.push(extra(format!("{w:.0}W"), p));
    }
    let ld = extra(format!("load {:.1} {:.1} {:.1}", s.load[0], s.load[1], s.load[2]), p);
    if h >= 2 {
        b.push(ld);
        vec![Parts(a), Parts(b)]
    } else {
        a.push(ld);
        vec![Parts(a)]
    }
}

fn eng_parts(g: &Gpu, p: Pal) -> Vec<(String, Style)> {
    g.eng
        .iter()
        .map(|(e, v)| {
            let st = if p.online && *v >= 1.0 { Style::default().fg(VIOLET).add_modifier(Modifier::BOLD) } else { Style::default().fg(p.soft) };
            (format!("{e} {}", fmt::pct(*v)), st)
        })
        .collect()
}

fn gpu_rows(g: &Gpu, p: Pal, h: u16) -> Vec<Parts> {
    let mut a = vec![main_val(g.use_.map_or("--".into(), fmt::pct), p)];
    let eng = eng_parts(g, p);
    let mut info = Vec::new();
    if let Some(c) = g.sclk {
        info.push(extra(fmt::mhz(c), p));
    }
    if let Some(t) = g.temp {
        info.push(hot(t, 85.0, format!("{t:.0}°C"), p));
    }
    if let Some(w) = g.pw {
        info.push(extra(if w >= 10.0 { format!("{w:.0}W") } else { format!("{w:.1}W") }, p));
    }
    if h >= 2 {
        a.extend(info);
        vec![Parts(a), Parts(eng)]
    } else {
        a.extend(eng);
        a.extend(info);
        vec![Parts(a)]
    }
}

/// The VRAM fill of a GPU: (fraction 0..1, value text). Intel iGPU: client memory in shared RAM.
fn vram(g: &Gpu, ram_total: u64, p: Pal) -> Option<(f32, Parts)> {
    if let (Some(u), Some(t)) = (g.vram_used, g.vram_total) {
        let pc = pct(u, t);
        let mut parts = vec![fill_val(pc, fmt::pct(pc), p), extra(format!("{}/{}", fmt::kib(u), fmt::kib(t)), p)];
        if let Some(gu) = g.gtt_used {
            parts.push(extra(format!("gtt {}", fmt::kib(gu)), p));
        }
        Some((pc / 100.0, Parts(parts)))
    } else {
        g.sys_used.map(|u| (pct(u, ram_total) / 100.0, Parts(vec![main_val(fmt::kib(u), p), extra("shared RAM".into(), p)])))
    }
}

struct MemItem {
    label: String,
    key: String,
    /// Fill 0..1 of the pool.
    frac: f32,
    parts: Parts,
}

fn mem_items(s: &Snapshot, p: Pal) -> Vec<MemItem> {
    let m = &s.mem;
    let mut v = Vec::new();
    let ram = pct(m.used, m.total);
    v.push(MemItem {
        label: "RAM".into(),
        key: "mem.ram".into(),
        frac: ram / 100.0,
        parts: Parts(vec![
            fill_val(ram, fmt::pct(ram), p),
            extra(format!("{}/{}", fmt::kib(m.used), fmt::kib(m.total)), p),
            extra(format!("avail {}", fmt::kib(m.avail)), p),
        ]),
    });
    if let Some(z) = &m.zram {
        let ratio = if z.compr > 0 { z.orig as f32 / z.compr as f32 } else { 0.0 };
        let fill = pct(z.orig, z.size);
        v.push(MemItem {
            label: "zram".into(),
            key: "mem.zram".into(),
            frac: fill / 100.0,
            parts: Parts(vec![
                fill_val(fill, fmt::kib(z.used), p),
                extra(format!("{}→{}", fmt::kib(z.orig), fmt::kib(z.compr)), p),
                extra(if ratio > 0.0 { format!("x{ratio:.1}") } else { String::new() }, p),
            ]),
        });
    }
    if let Some((pool, stored)) = m.zswap {
        v.push(MemItem {
            label: "zswp".into(),
            key: "mem.zswap".into(),
            frac: pct(pool, m.total) / 100.0,
            parts: Parts(vec![main_val(fmt::kib(pool), p), extra(format!("{}→{}", fmt::kib(stored), fmt::kib(pool)), p)]),
        });
    }
    if m.swap_total > 0 {
        let sw = pct(m.swap_used, m.swap_total);
        v.push(MemItem {
            label: "swap".into(),
            key: "mem.swap".into(),
            frac: sw / 100.0,
            parts: Parts(vec![fill_val(sw, fmt::pct(sw), p), extra(format!("{}/{}", fmt::kib(m.swap_used), fmt::kib(m.swap_total)), p)]),
        });
    }
    v
}

fn netdisk_parts(s: &Snapshot, p: Pal) -> Parts {
    let mut v = vec![
        (" net".into(), Style::default().fg(p.dim)),
        extra(format!("↓{} ↑{}", fmt::rate(s.net.rx), fmt::rate(s.net.tx)), p),
        (" ts".into(), Style::default().fg(p.dim)),
        extra(format!("↓{} ↑{}", fmt::rate(s.net.ts_rx), fmt::rate(s.net.ts_tx)), p),
        (" disk".into(), Style::default().fg(p.dim)),
        extra(format!("r{} w{}", fmt::rate(s.disk.rd), fmt::rate(s.disk.wr)), p),
    ];
    for (mnt, used, total) in &s.disk.mounts {
        let pc = pct(*used, *total);
        v.push(hot(pc, 90.0, format!("{mnt} {:.0}% of {}", pc, fmt::kib(*total)), p));
    }
    Parts(v)
}

fn watts(w: f32) -> String {
    if w >= 10.0 { format!("{w:.0}W") } else { format!("{w:.1}W") }
}

/// A sensor value as the sensors view shows it.
fn sens_val(x: &netmon_proto::Sens) -> String {
    match x.u.as_str() {
        "W" | "V" => format!("{:.2} {}", x.v, x.u),
        "°C" => format!("{:.1} °C", x.v),
        "" => format!("{:.0}", x.v),
        u => format!("{:.0} {u}", x.v),
    }
}

/// The sensors line of a machine: power, stalled work, the hottest sensor, what is throttled, fans.
fn sens_parts(s: &Snapshot, p: Pal) -> Parts {
    let of = |g: &'static str| s.sens.iter().filter(move |x| x.g == g);
    let label = |t: &str| (format!(" {t}"), Style::default().fg(p.dim));
    let mut v = Vec::new();
    let mut pw = of("pw");
    if let Some(first) = pw.next() {
        v.push(label("power"));
        v.push(main_val(watts(first.v), p));
        for x in pw.filter(|x| x.n != "regulators").take(2) {
            v.push(extra(format!("{} {}", x.n, watts(x.v)), p));
        }
    }
    let thr: Vec<_> = of("thr").filter(|x| x.v > 0.0).collect();
    if !thr.is_empty() {
        v.push((" throttled".into(), Style::default().fg(AMBER)));
        v.extend(thr.into_iter().map(|x| (format!("{} {:.0}%", x.n, x.v), Style::default().fg(AMBER))));
    }
    if let Some(x) = of("t").max_by(|a, b| a.v.total_cmp(&b.v)) {
        v.push(label("hottest"));
        v.push(hot(x.v, 85.0, format!("{} {:.0}°C", x.n, x.v), p));
    }
    let stalled: Vec<_> = of("psi").filter(|x| x.v >= 1.0 && !x.n.contains('(')).collect();
    if !stalled.is_empty() {
        v.push(label("stalled"));
        v.extend(stalled.into_iter().map(|x| hot(x.v, 50.0, format!("{} {:.0}%", x.n, x.v), p)));
    }
    for x in of("fan") {
        v.push(label("fan"));
        v.push(extra(format!("{:.0} rpm", x.v), p));
    }
    Parts(v)
}

const SENS_GROUPS: [(&str, &str); 6] = [("pw", "power"), ("psi", "stalled"), ("t", "temperatures"), ("thr", "throttling"), ("fan", "fans"), ("misc", "other")];

/// Minimum width of one per-core cell ("c11 <strip> 100").
const CORE_CELL_MIN: usize = 22;

/// Cores per row of the main-view grid for `n` cores in an inner width `w`:
/// as few rows as fit, then the cores spread evenly over them.
fn core_cols(n: usize, w: u16) -> usize {
    if n == 0 {
        return 1;
    }
    let fit = ((w as usize + 1) / (CORE_CELL_MIN + 1)).clamp(1, n);
    let rows = n.div_ceil(fit);
    n.div_ceil(rows)
}

fn core_rows(n: usize, w: u16) -> u16 {
    if n == 0 { 0 } else { n.div_ceil(core_cols(n, w)) as u16 }
}

/// Rows a machine's top group needs with strip height `sh` at outer width `w`.
fn group_rows(s: Option<&Snapshot>, sh: u16, w: u16) -> u16 {
    let Some(s) = s else { return 4 };
    let mem = 1 + s.mem.zram.is_some() as u16 + s.mem.zswap.is_some() as u16 + (s.mem.swap_total > 0) as u16;
    let gpus: u16 = s.gpus.iter().map(|g| 1 + sh + (g.vram_total.is_some() || g.sys_used.is_some()) as u16).sum();
    // borders + CPU strip + core grid + GPU blocks + "memory" divider + mem bars + divider + net/disk line
    2 + sh + core_rows(s.cpu.cores.len(), w.saturating_sub(2)) + gpus + 1 + mem + 1 + 1 + !s.sens.is_empty() as u16
}

fn title_line(m: &Machine, p: Pal, focused: bool) -> (Line<'static>, Line<'static>) {
    let name = m.cfg.name.clone();
    let rev = if focused { Modifier::REVERSED } else { Modifier::empty() };
    let mut spans = vec![ratatui::text::Span::styled(
        format!(" ▾ {name} "),
        Style::default().fg(if p.online { p.main } else { GREY }).add_modifier(Modifier::BOLD | rev),
    )];
    let mut right = Vec::new();
    if p.online {
        if let Some(s) = &m.snap {
            spans.push(ratatui::text::Span::styled(
                format!("{} · up {} ", s.cpu.name, fmt::uptime(s.up)),
                Style::default().fg(p.dim),
            ));
            if let Some(b) = &s.bat {
                let (text, st) = bat_part(b, p);
                spans.push(ratatui::text::Span::styled("· ", Style::default().fg(p.dim)));
                spans.push(ratatui::text::Span::styled(format!("{text} "), st));
            }
            right.push(ratatui::text::Span::styled(
                format!(" collector {} {} ", fmt::pct(s.self_cpu), fmt::kib(s.self_rss)),
                Style::default().fg(p.faint),
            ));
        }
    } else {
        spans.push(ratatui::text::Span::styled(offline_text(m), Style::default().fg(GREY)));
        if let Some(e) = &m.err {
            right.push(ratatui::text::Span::styled(format!(" {} ", fmt::trunc(e, 40)), Style::default().fg(scale(GREY, 0.8))));
        }
    }
    (Line::from(spans), Line::from(right).right_aligned())
}

/// Battery: charge, and the power going in (+) or out (-). Amber at 15 % and below unless charging.
fn bat_part(b: &netmon_proto::Bat, p: Pal) -> (String, Style) {
    let mut text = format!("bat {:.0}%", b.pct);
    if let Some(w) = b.w.filter(|w| w.abs() >= 0.05) {
        text.push_str(&if w.abs() >= 10.0 { format!(" {w:+.0}W") } else { format!(" {w:+.1}W") });
    } else if b.chg {
        text.push_str(" charging");
    }
    let st = if b.pct <= 15.0 && !b.chg { Style::default().fg(AMBER).add_modifier(Modifier::BOLD) } else { Style::default().fg(p.dim) };
    (text, st)
}

fn offline_text(m: &Machine) -> String {
    if m.cfg.on_demand.is_some() && m.last_seen.is_none() {
        return if m.kept {
            "at home · starting the collector there · it stays on while the machine is at home ".into()
        } else {
            "starting the collector there · it runs only while this panel is open ".into()
        };
    }
    match (m.last_seen, m.last_seen_wall) {
        (Some(t), Some(w)) => format!("last seen {} ({} ago) · reconnecting ", wall_hm(w), fmt::ago(t.elapsed().as_secs())),
        _ => "never seen · connecting ".into(),
    }
}

/// Hottest sensor of the machine (CPU and GPUs).
fn hottest(s: &Snapshot) -> Option<f32> {
    s.cpu.temp.into_iter().chain(s.gpus.iter().filter_map(|g| g.temp)).reduce(f32::max)
}

/// Processes that are off: hogs, growing, spiking, stuck, zombies. Plain GPU or media use is not trouble.
fn flagged(s: &Snapshot) -> usize {
    s.procs.iter().filter(|p| p.flags & (ABNORMAL | flag::CPU_HOG) != 0).count()
}

/// A folded machine: its name and vitals on one line. Click (or Enter on it) opens it again.
fn draw_folded(f: &mut Frame<'_>, area: Rect, mi: usize, m: &Machine, ui: &mut Ui) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let p = pal(m);
    let t = Target::Fold(mi);
    let rev = if ui.focus.as_ref() == Some(&t) { Modifier::REVERSED } else { Modifier::empty() };
    let buf = f.buffer_mut();
    let end = area.x + area.width;
    let mut x = area.x;
    let mut put = |text: &str, st: Style| {
        if x < end {
            x = buf.set_stringn(x, area.y, text, (end - x) as usize, st).0;
        }
    };
    put(&format!("▸ {}", m.cfg.name), Style::default().fg(if p.online { p.main } else { GREY }).add_modifier(Modifier::BOLD | rev));
    let label = Style::default().fg(p.dim);
    match (&m.snap, p.online) {
        (Some(s), true) => {
            put("  CPU ", label);
            put(&fmt::pct(s.cpu.tot), load_style(s.cpu.tot, p));
            put("  RAM ", label);
            let ram = pct(s.mem.used, s.mem.total);
            let (text, st) = fill_val(ram, fmt::pct(ram), p);
            put(&text, st);
            if let Some(temp) = hottest(s) {
                let (text, st) = hot(temp, 85.0, format!("{temp:.0}°C"), p);
                put("  ", label);
                put(&text, st);
            }
            if let Some(b) = &s.bat {
                let (text, st) = bat_part(b, p);
                put("  ", label);
                put(&text, st);
            }
            let n = flagged(s);
            if n > 0 {
                put("  ", label);
                put(&format!("{n} flagged"), Style::default().fg(AMBER).add_modifier(Modifier::BOLD));
            }
        }
        // folded and not at home = its collector is not running at all
        _ if m.cfg.on_demand.is_some() && !m.kept => {
            put("  ", label);
            put("not running · open it to start its collector", Style::default().fg(GREY));
        }
        _ => {
            put("  ", label);
            put(&offline_text(m), Style::default().fg(GREY));
        }
    }
    ui.hits.push((area, t));
}

fn wall_hm(t: std::time::SystemTime) -> String {
    let secs = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let tt = secs as libc::time_t;
    unsafe { libc::localtime_r(&tt, &mut tm) };
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

fn block(m: &Machine, p: Pal, width: u16, focused: bool) -> Block<'static> {
    let (l, r) = title_line(m, p, focused);
    let b = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(p.faint))
        .title_top(l.clone());
    // the right title only when both fit
    if (l.width() + r.width() + 4) as u16 <= width { b.title_top(r) } else { b }
}

fn divider(buf: &mut Buffer, x: u16, y: u16, w: u16, label: &str, p: Pal, focused: bool) {
    let line: String = "╌".repeat(w as usize);
    buf.set_stringn(x, y, &line, w as usize, Style::default().fg(p.faint));
    if !label.is_empty() {
        let st = if focused { Style::default().fg(p.main).add_modifier(Modifier::BOLD | Modifier::REVERSED) } else { Style::default().fg(p.dim) };
        buf.set_stringn(x + 1, y, format!(" {label} "), w.saturating_sub(1) as usize, st);
    }
}

/// The per-core grid: "cN <strip> NN" cells, `cols` per row.
#[allow(clippy::too_many_arguments)]
fn core_grid(buf: &mut Buffer, x: u16, y: u16, w: u16, rows_avail: u16, s: &Snapshot, hist: &History, p: Pal, g: &mut Gfx, mi: usize, as_text: bool) -> u16 {
    let mut text_only = Gfx::text();
    let g = if as_text { &mut text_only } else { g };
    let n = s.cpu.cores.len();
    if n == 0 {
        return 0;
    }
    let cols = core_cols(n, w);
    let rows = n.div_ceil(cols) as u16;
    // cell + 1 gap; the remainder goes one column each to the leftmost cells
    let (cw, extra) = ((w + 1) / cols as u16, (w + 1) % cols as u16);
    let lw = if n > 10 { 3 } else { 2 };
    for (i, c) in s.cpu.cores.iter().enumerate() {
        let (row, col) = ((i / cols) as u16, (i % cols) as u16);
        if row >= rows_avail {
            break;
        }
        let cx = x + col * cw + col.min(extra);
        let this_w = cw - 1 + (col < extra) as u16;
        let yy = y + row;
        buf.set_stringn(cx, yy, format!("c{i}"), lw, Style::default().fg(p.dim));
        let gw = this_w.saturating_sub(lw as u16 + 1 + 1 + 3);
        let series = format!("core{i}");
        strip(buf, Rect::new(cx + lw as u16 + 1, yy, gw, 1), hist.get(&series), 100.0, p, g, &StripKey { machine: mi, series: series.clone() }, hist.total());
        let st = load_style(*c, p);
        buf.set_stringn(cx + lw as u16 + 1 + gw + 1, yy, format!("{:>3.0}", c), 3, st);
    }
    rows.min(rows_avail)
}

fn draw_group(f: &mut Frame<'_>, area: Rect, mi: usize, m: &Machine, sh: u16, ui: &mut Ui) {
    let p = pal(m);
    let fold = Target::Fold(mi);
    let b = block(m, p, area.width, ui.focus.as_ref() == Some(&fold));
    let inner = b.inner(area);
    f.render_widget(b, area);
    // the title row folds the machine
    ui.hits.push((Rect::new(area.x, area.y, area.width, area.height.min(1)), fold));
    let buf = f.buffer_mut();
    let Some(s) = &m.snap else {
        buf.set_stringn(inner.x + 1, inner.y, format!("connecting to {} …", m.cfg.addr), inner.width as usize, Style::default().fg(GREY));
        return;
    };
    let mut y = inner.y;
    let bottom = inner.y + inner.height;
    let w = inner.width;
    let x = inner.x;
    let focus = ui.focus.clone();
    let mut hits: Vec<(Rect, Target)> = Vec::new();
    let crow = cpu_rows(s, p, sh);
    let grows: Vec<Vec<Parts>> = s.gpus.iter().map(|g| gpu_rows(g, p, sh)).collect();
    let vrows: Vec<Option<(f32, Parts)>> = s.gpus.iter().map(|g| vram(g, s.mem.total, p)).collect();
    let vparts: Vec<Vec<Parts>> = vrows.iter().flatten().map(|(_, pt)| vec![pt.clone()]).collect();
    let items = mem_items(s, p);
    let item_rows: Vec<Vec<Parts>> = items.iter().map(|it| vec![it.parts.clone()]).collect();
    let mut all: Vec<&Vec<Parts>> = vec![&crow];
    all.extend(grows.iter());
    all.extend(vparts.iter());
    all.extend(item_rows.iter());
    let vw = value_width(&all, w);
    // 1. CPU: total strip + per-core grid
    let cpu_top = y;
    let t = Target::Cpu(mi);
    if y + sh <= bottom {
        viz_line(buf, Rect::new(x, y, w, sh), "CPU", Viz::Strip(m.hist.get("cpu"), 100.0, StripKey { machine: mi, series: "cpu".into() }, m.hist.total()), crow, p, focus.as_ref() == Some(&t), vw, &mut ui.gfx);
        y += sh;
        y += core_grid(buf, x, y, w, bottom.saturating_sub(y), s, &m.hist, p, &mut ui.gfx, mi, ui.cores_as_text);
        hits.push((Rect::new(x, cpu_top, w, y - cpu_top), t));
    }
    // 2./3. one block per GPU (dGPUs first, as the collector orders them)
    let mut grows = grows.into_iter();
    let mut vrows = vrows.into_iter();
    for (gi, g) in s.gpus.iter().enumerate() {
        let rows = grows.next().unwrap_or_default();
        let vr = vrows.next().flatten();
        if y + 1 + sh > bottom {
            break;
        }
        let t = Target::Gpu(mi, gi);
        let top = y;
        divider(buf, x, y, w, &format!("{} · {}", g.kind, g.name), p, focus.as_ref() == Some(&t));
        y += 1;
        viz_line(buf, Rect::new(x, y, w, sh), "load", Viz::Strip(m.hist.get(&format!("gpu{gi}")), 100.0, StripKey { machine: mi, series: format!("gpu{gi}") }, m.hist.total()), rows, p, false, vw, &mut ui.gfx);
        y += sh;
        if let Some((frac, parts)) = vr {
            if y < bottom {
                viz_line(buf, Rect::new(x, y, w, 1), "VRAM", Viz::Bar(frac, bkey(mi, &format!("vram{gi}"), false)), vec![parts], p, false, vw, &mut ui.gfx);
                y += 1;
            }
        }
        hits.push((Rect::new(x, top, w, y - top), t));
    }
    // 4. memory
    let t = Target::Mem(mi);
    let mem_top = y;
    if y < bottom {
        divider(buf, x, y, w, "memory", p, focus.as_ref() == Some(&t));
        y += 1;
    }
    for it in items {
        if y >= bottom {
            break;
        }
        viz_line(buf, Rect::new(x, y, w, 1), &it.label, Viz::Bar(it.frac, bkey(mi, &it.label, false)), vec![it.parts], p, false, vw, &mut ui.gfx);
        y += 1;
    }
    if y > mem_top {
        hits.push((Rect::new(x, mem_top, w, y - mem_top), t));
    }
    // 5. net / disk
    if y < bottom {
        divider(buf, x, y, w, "", p, false);
        y += 1;
    }
    if y < bottom {
        let t = Target::NetDisk(mi);
        let st = if focus.as_ref() == Some(&t) { Modifier::REVERSED } else { Modifier::empty() };
        let parts = netdisk_parts(s, p).fit(w as usize);
        parts.draw(buf, x, y, w);
        if !st.is_empty() {
            buf.set_style(Rect::new(x, y, 4, 1), Style::default().add_modifier(st));
        }
        hits.push((Rect::new(x, y, w, 1), t));
        y += 1;
    }
    // 6. sensors
    if y < bottom && !s.sens.is_empty() {
        let t = Target::Sens(mi);
        sens_parts(s, p).fit(w as usize).draw(buf, x, y, w);
        if focus.as_ref() == Some(&t) {
            buf.set_style(Rect::new(x, y, 6, 1), Style::default().add_modifier(Modifier::REVERSED));
        }
        hits.push((Rect::new(x, y, w, 1), t));
    }
    ui.hits.extend(hits);
}

// ---------------------------------------------------------------------------
// Processes

pub(super) fn gpu_sum(p: &Proc) -> (f32, f32) {
    p.gpu.iter().fold((0.0, 0.0), |(g, m), x| (g + x.gfx, m + x.media + x.ve))
}

const ABNORMAL: u32 = flag::DSTATE | flag::ZOMBIE | flag::GROWING | flag::SPIKE | flag::MEM_HOG;

/// Zombies are not listed one by one: how many there are and whose (most frequent name first).
fn zombies(procs: &[Proc]) -> Option<(usize, String)> {
    let mut names: Vec<(&str, usize)> = Vec::new();
    let mut n = 0;
    for p in procs.iter().filter(|p| p.flags & flag::ZOMBIE != 0) {
        n += 1;
        match names.iter_mut().find(|(name, _)| *name == p.name.as_str()) {
            Some(e) => e.1 += 1,
            None => names.push((p.name.as_str(), 1)),
        }
    }
    if n == 0 {
        return None;
    }
    names.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    Some((n, names.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(", ")))
}

/// Everything but zombies (see `zombies`), abnormal ones first.
pub(super) fn sorted(procs: &[Proc]) -> Vec<&Proc> {
    let mut v: Vec<&Proc> = procs.iter().filter(|p| p.flags & flag::ZOMBIE == 0).collect();
    let key = |p: &Proc| {
        let (g, md) = gpu_sum(p);
        let pinned = (p.flags & ABNORMAL != 0) as u8;
        (pinned, p.cpu.max(g).max(md * 2.0))
    };
    v.sort_by(|a, b| {
        let (pa, sa) = key(a);
        let (pb, sb) = key(b);
        pb.cmp(&pa).then(sb.total_cmp(&sa))
    });
    v
}

/// Marker + colour for an "off" process.
fn proc_style(pr: &Proc, p: Pal) -> (String, Style) {
    let f = pr.flags;
    let (g, md) = gpu_sum(pr);
    if !p.online {
        return ("  ".into(), Style::default().fg(GREY));
    }
    if f & flag::ZOMBIE != 0 {
        return ("Z ".into(), Style::default().fg(Color::Black).bg(PINK));
    }
    if f & flag::DSTATE != 0 {
        return ("D ".into(), Style::default().fg(Color::Black).bg(PINK));
    }
    if f & flag::GROWING != 0 {
        return ("▲ ".into(), Style::default().fg(ORANGE).add_modifier(Modifier::BOLD));
    }
    if f & flag::SPIKE != 0 {
        return ("↑ ".into(), Style::default().fg(AMBER).add_modifier(Modifier::BOLD));
    }
    if f & flag::MEM_HOG != 0 {
        return ("M ".into(), Style::default().fg(ORANGE));
    }
    if f & flag::MEDIA != 0 || md >= 0.5 {
        return ("◆ ".into(), Style::default().fg(VIOLET).add_modifier(Modifier::BOLD));
    }
    if f & flag::GPU != 0 || g >= 1.0 {
        return ("● ".into(), Style::default().fg(p.main).add_modifier(Modifier::BOLD));
    }
    if f & flag::CPU_HOG != 0 {
        return ("! ".into(), Style::default().fg(AMBER));
    }
    ("  ".into(), Style::default().fg(p.text))
}

fn draw_procs(f: &mut Frame<'_>, area: Rect, mi: usize, m: &Machine, big: bool, ui: &mut Ui, hint: bool) {
    let p = pal(m);
    let n = m.snap.as_ref().map_or(0, |s| s.np);
    let focus = ui.focus.clone();
    let t = Target::Procs(mi);
    let mut title_style = Style::default().fg(if p.online { p.main } else { GREY }).add_modifier(Modifier::BOLD);
    if focus.as_ref() == Some(&t) {
        title_style = title_style.add_modifier(Modifier::REVERSED);
    }
    let mut b = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(p.faint))
        .title_top(Line::styled(format!(" {} processes ", m.cfg.name), title_style))
        .title_top(Line::styled(format!(" {n} ", ), Style::default().fg(p.dim)).right_aligned());
    if focus.as_ref() == Some(&t) {
        b = b.title_bottom(Line::styled(" ↑↓ select · enter: detail · k: signal · /: filter · s: sort ", Style::default().fg(scale(SOFT, 0.7))).right_aligned());
    } else if hint {
        b = b.title_bottom(Line::styled(" title: fold · block: graph · +/- zoom · q quit ", Style::default().fg(scale(SOFT, 0.7))).right_aligned());
    }
    let inner = b.inner(area);
    f.render_widget(b, area);
    ui.hits.push((area, t));
    let Some(s) = &m.snap else { return };
    proc_table_in(f.buffer_mut(), inner, s, p, big, ui.panels.entry(mi).or_default(), &mut ui.proc_hits, mi);
}

#[cfg(test)]
fn proc_table(buf: &mut Buffer, inner: Rect, s: &Snapshot, p: Pal, big: bool) {
    proc_table_in(buf, inner, s, p, big, &mut procs::Panel::default(), &mut Vec::new(), 0);
}

#[allow(clippy::too_many_arguments)]
fn proc_table_in(buf: &mut Buffer, inner: Rect, s: &Snapshot, p: Pal, big: bool, panel: &mut procs::Panel, hits: &mut procs::Hits, mi: usize) {
    use procs::SortBy;
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = inner.width as usize;
    let show_user = w >= 96;
    let show_grow = w >= 70;
    let show_thr = big && w >= 110;
    let show_pid = w >= 52;
    let pid_w = if show_pid { 8 } else { 0 };
    // fixed columns: mark 2, pid 8, st 2, cpu 6, mem 7, gpu 5, med 5, [grow 8], [user 9], [thr 5]
    let fixed = 2 + pid_w + 2 + 6 + 7 + 5 + 5 + if show_grow { 8 } else { 0 } + if show_user { 9 } else { 0 } + if show_thr { 5 } else { 0 };
    let name_w = w.saturating_sub(fixed).max(6);
    let user_w = if show_user { 9 } else { 0 };
    // the column the list is sorted by carries a mark; column heads are click targets
    let lab = |name: &str, by: SortBy| if panel.sort == by { format!("{name}▾") } else { name.to_string() };
    let head = {
        let (pid, cmd) = (lab("pid", SortBy::Pid), lab("command", SortBy::Name));
        let mut h = if show_pid { format!("  {pid:>7} {cmd:<nw$}", nw = name_w) } else { format!("  {cmd:<nw$}", nw = name_w) };
        if show_user {
            h.push_str(&format!(" {:<8}", "user"));
        }
        h.push_str(&format!(" s {:>5} {:>6} {:>4} {:>4}", lab("cpu", SortBy::Cpu), lab("mem", SortBy::Mem), lab("gpu", SortBy::Gpu), "med"));
        if show_grow {
            h.push_str(&format!(" {:>7}", "grow/m"));
        }
        if show_thr {
            h.push_str(&format!(" {:>4}", "thr"));
        }
        h
    };
    buf.set_stringn(inner.x, inner.y, &head, w, Style::default().fg(p.dim));
    {
        let nums = 2 + pid_w + name_w + user_w + 2;
        let cols = [(2, pid_w, SortBy::Pid), (2 + pid_w, name_w, SortBy::Name), (nums, 6, SortBy::Cpu), (nums + 6, 7, SortBy::Mem), (nums + 13, 5, SortBy::Gpu)];
        for (off, cw, by) in cols {
            if cw > 0 && off < w {
                hits.push((Rect::new(inner.x + off as u16, inner.y, cw.min(w - off) as u16, 1), mi, procs::Hit::Col(by)));
            }
        }
    }
    let mut rows = inner.height.saturating_sub(1) as usize;
    let all = procs::rows(&s.procs, panel.sort, "").len();
    let list = procs::rows(&s.procs, panel.sort, &panel.filter);
    // the filter gets the last line
    if (panel.typing || !panel.filter.is_empty()) && rows > 1 {
        rows -= 1;
        let y = inner.y + inner.height - 1;
        let text = format!("/{}{}", panel.filter, if panel.typing { "▏" } else { "" });
        let x = buf.set_stringn(inner.x, y, &text, w, Style::default().fg(if panel.typing { AMBER } else { p.text })).0;
        if x < inner.x + inner.width {
            buf.set_stringn(x, y, format!("  {} of {all}", list.len()), (inner.x + inner.width - x) as usize, Style::default().fg(p.dim));
        }
    }
    let mut top = inner.y + 1;
    if let (Some((n, names)), true) = (zombies(&s.procs), rows > 0) {
        let st = Style::default().fg(if p.online { PINK } else { GREY });
        buf.set_stringn(inner.x, top, "Z", 1, st.add_modifier(Modifier::REVERSED));
        buf.set_stringn(inner.x + 2, top, fmt::trunc(&format!("{n} zombies: {names}"), w.saturating_sub(2)), w.saturating_sub(2), st);
        top += 1;
        rows -= 1;
    }
    panel.sync(&list);
    panel.keep_visible(rows, list.len());
    for (i, pr) in list.iter().copied().skip(panel.scroll).take(rows).enumerate() {
        let y = top + i as u16;
        let (mark, st) = proc_style(pr, p);
        let (g, md) = gpu_sum(pr);
        let cmd = if pr.cmd.is_empty() { format!("[{}]", pr.name) } else { pr.cmd.clone() };
        let cmd = fmt::trunc(&cmd, name_w);
        let pad = name_w.saturating_sub(fmt::width(&cmd));
        let mut line = if show_pid { format!("{mark}{:>7} {cmd}{}", pr.pid, " ".repeat(pad)) } else { format!("{mark}{cmd}{}", " ".repeat(pad)) };
        if show_user {
            line.push_str(&format!(" {:<8}", fmt::trunc(&pr.user, 8)));
        }
        let cpu = if pr.cpu >= 9.95 { format!("{:.0}", pr.cpu) } else { format!("{:.1}", pr.cpu) };
        let gs = if pr.gpu.is_empty() { String::new() } else { format!("{g:.0}") };
        let ms = if md >= 0.05 { format!("{md:.0}") } else { String::new() };
        line.push_str(&format!(" {} {:>5} {:>6} {:>4} {:>4}", pr.st, cpu, fmt::kib(pr.rss), gs, ms));
        if show_grow {
            let gr = if pr.grow.abs() >= 1024.0 { format!("{}{}", if pr.grow > 0.0 { "+" } else { "-" }, fmt::kib(pr.grow.abs() as u64)) } else { String::new() };
            line.push_str(&format!(" {gr:>7}"));
        }
        if show_thr {
            line.push_str(&format!(" {:>4}", pr.thr));
        }
        // whole row in the poke-out style; normal rows: text, with cpu-heavy numbers in the machine colour
        let idle = pr.cpu < 1.0 && pr.gpu.is_empty();
        let plain = if !p.online {
            GREY
        } else if idle {
            IDLE
        } else {
            p.text
        };
        let row_style = if mark.trim().is_empty() { Style::default().fg(plain) } else { st };
        buf.set_stringn(inner.x, y, &line, w, row_style);
        if mark.trim().is_empty() && p.online && pr.cpu >= 25.0 {
            // tint the cpu column
            let off = 2 + pid_w + name_w + if show_user { 9 } else { 0 } + 3;
            buf.set_stringn(inner.x + off as u16, y, format!("{:>5}", cpu), 6, Style::default().fg(p.main));
        }
        let row = Rect::new(inner.x, y, inner.width, 1);
        if panel.sel == Some(pr.pid) {
            buf.set_style(row, Style::default().bg(SEL).add_modifier(Modifier::BOLD));
        }
        hits.push((row, mi, procs::Hit::Row(pr.pid)));
    }
}

// ---------------------------------------------------------------------------
// Big graphs (popups): braille, time on x over the zoom window, filled (btop
// style, area under the line) or lines (per-core CPU), legend with live values.

struct GSeries<'a> {
    name: String,
    data: Option<&'a VecDeque<f32>>,
    color: Color,
    bold: bool,
    /// Live value shown in the legend.
    val: String,
    /// Colour it by height with the load scale (percent and temperature), like the small graphs.
    heat: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum GKind {
    Filled,
    Lines,
}

/// A big graph's series reduced to `w_px` pixel columns over the window (now = right edge): per column the
/// lowest and highest sample and the average of the samples within `smooth_s` seconds around it, as 0..=1 of
/// `ymax`. One-second noise becomes a readable line while the peaks stay visible as the range. None where
/// nothing was measured; the newest sample is held up to "now" while it is fresh.
fn band_cols(times: &VecDeque<Instant>, data: &VecDeque<f32>, now: Instant, window: f32, ymax: f32, w_px: usize, smooth_s: f32) -> Vec<Option<(f32, f32, f32)>> {
    let mut out = vec![None; w_px];
    let n = times.len().min(data.len());
    if w_px == 0 || n == 0 || window <= 0.0 {
        return out;
    }
    let (ot, od) = (times.len() - n, data.len() - n);
    let ages: Vec<f32> = (0..n).map(|i| now.saturating_duration_since(times[ot + i]).as_secs_f32()).collect();
    let val = |i: usize| if ymax > 0.0 { (data[od + i] / ymax).clamp(0.0, 1.0) } else { 0.0 };
    let colw = window / w_px as f32;
    // the range: at least a good half second each way, so one-second samples leave no holes between them
    let half = (smooth_s / 2.0).max(colw / 2.0).max(0.6);
    // the average: nearer samples count more, which joins the samples with a line instead of steps
    let reach = smooth_s.max(colw).max(1.0);
    let newest = ages[n - 1];
    // ages fall as i grows: the samples of a column are a run [a, b)
    let (mut a, mut b) = (0usize, 0usize);
    for (x, o) in out.iter_mut().enumerate() {
        let age = window - (x as f32 + 0.5) * colw;
        while a < n && ages[a] > age + reach {
            a += 1;
        }
        while b < n && ages[b] >= age - reach {
            b += 1;
        }
        let (mut lo, mut hi, mut sum, mut wsum) = (f32::MAX, f32::MIN, 0.0, 0.0);
        for i in a..b {
            let (v, d) = (val(i), (ages[i] - age).abs());
            let w = (1.0 - d / reach).max(0.02);
            sum += v * w;
            wsum += w;
            if d <= half {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        if lo <= hi {
            let mean = sum / wsum;
            *o = Some((lo.min(mean), mean, hi.max(mean)));
        } else if age < newest && newest <= 2.5 {
            let v = val(n - 1);
            *o = Some((v, v, v));
        }
    }
    // soften the edges of the range: without this every sample is a hard-edged box
    let r = ((half / colw / 2.0) as usize).min(w_px / 8);
    if r >= 1 {
        let src = out.clone();
        for (x, o) in out.iter_mut().enumerate() {
            let Some((_, mean, _)) = *o else { continue };
            let (mut lo, mut hi, mut k) = (0.0, 0.0, 0.0);
            for c in src.iter().take((x + r + 1).min(w_px)).skip(x.saturating_sub(r)).flatten() {
                lo += c.0;
                hi += c.2;
                k += 1.0;
            }
            *o = Some(((lo / k).min(mean), mean, (hi / k).max(mean)));
        }
    }
    out
}

/// Per dot column (oldest left, now right): the max sample that falls into it.
/// Zoomed in (a sample spans several columns) the value is held across the gap.
fn columns(times: &VecDeque<Instant>, data: &VecDeque<f32>, now: Instant, window: f32, cols: usize) -> Vec<Option<f32>> {
    let mut out: Vec<Option<f32>> = vec![None; cols];
    if cols == 0 {
        return out;
    }
    let n = times.len().min(data.len());
    let (ot, od) = (times.len() - n, data.len() - n);
    let colw = window / cols as f32;
    let mut newest: Option<usize> = None;
    for i in (0..n).rev() {
        let age = now.saturating_duration_since(times[ot + i]).as_secs_f32();
        if age > window {
            break;
        }
        let c = (((window - age) / colw) as usize).min(cols - 1);
        let v = data[od + i];
        out[c] = Some(out[c].map_or(v, |o| o.max(v)));
        newest.get_or_insert(c);
    }
    let Some(newest) = newest else { return out };
    let hold = (2.5 / colw).ceil() as usize;
    let mut last: Option<(usize, f32)> = None;
    for c in 0..=newest {
        match out[c] {
            Some(v) => last = Some((c, v)),
            None => {
                if let Some((lc, v)) = last {
                    if c - lc <= hold {
                        out[c] = Some(v);
                    }
                }
            }
        }
    }
    // the newest sample stays visible up to the right edge (it is < 1 interval old)
    if let Some((lc, v)) = last {
        for o in out.iter_mut().take(cols).skip(lc + 1) {
            if (cols - 1 - lc) as f32 * colw <= 2.5 {
                *o = Some(v);
            }
        }
    }
    out
}

fn window_label(secs: f32) -> String {
    if secs < 60.0 { format!("{secs:.0}s") } else { format!("{:.0}m", secs / 60.0) }
}

/// What the top right of a big graph says: the window, whether it follows the history, and the keys.
fn zoom_hint(window: f32, auto: bool, wide: bool) -> String {
    let l = window_label(window);
    match (auto, wide) {
        (true, true) => format!(" {l} auto · +/- zoom · esc close "),
        (true, false) => format!(" {l} auto · +/- · esc "),
        (false, true) => format!(" {l} · +/- zoom · esc close · a auto "),
        (false, false) => format!(" {l} · +/- · esc · a "),
    }
}

/// One big graph. `right` is the text at the top right; `gutter` = least width of the label column on the
/// left (graphs stacked in one popup line up when they share it).
#[allow(clippy::too_many_arguments)]
fn tgraph(
    buf: &mut Buffer, area: Rect, title: String, right: String, hist: &History, series: &[GSeries<'_>], ymax: f32, yfmt: &dyn Fn(f32) -> String,
    window: f32, gutter: u16, p: Pal, g: &mut Gfx, key: u64,
) {
    // the title gives way to the text on the right (window and keys)
    let room = (area.width as usize).saturating_sub(2 + fmt::width(&right) + 1);
    let title = if fmt::width(&title) > room { format!("{} ", fmt::trunc(title.trim_end(), room.saturating_sub(1))) } else { title };
    let b = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(p.dim))
        .title_top(Line::styled(title, Style::default().fg(p.main).add_modifier(Modifier::BOLD)))
        .title_top(Line::styled(right, Style::default().fg(p.dim)).right_aligned());
    let inner = b.inner(area);
    b.render(area, buf);
    if inner.width < 12 || inner.height < 3 {
        return;
    }
    let ymax = if ymax > 0.0 { ymax } else { 1.0 };
    let ylabels = [yfmt(ymax), yfmt(ymax / 2.0), yfmt(0.0)];
    let ylw = (ylabels.iter().map(|s| fmt::width(s)).max().unwrap_or(0) as u16 + 1).max(gutter).min(inner.width - 8);
    // legend: a line under the title (more when it does not fit), so the graph keeps the full width
    let item_w = |s: &GSeries<'_>| (2 + fmt::width(&s.name) + 1 + fmt::width(&s.val)) as u16;
    let mut lines: Vec<Vec<usize>> = vec![Vec::new()];
    let mut used = 0u16;
    for (k, s) in series.iter().enumerate() {
        let w = item_w(s);
        if used > 0 && used + 3 + w > inner.width - ylw {
            lines.push(Vec::new());
            used = 0;
        }
        used += if used > 0 { 3 } else { 0 } + w;
        if let Some(l) = lines.last_mut() {
            l.push(k);
        }
    }
    let lh = (lines.len() as u16).min(inner.height.saturating_sub(3) / 2);
    for (row, l) in lines.iter().take(lh as usize).enumerate() {
        let (mut x, y) = (inner.x + ylw, inner.y + row as u16);
        let end = inner.x + inner.width;
        for k in l {
            let s = &series[*k];
            let c = if p.online { s.color } else { p.dim };
            let mut name_st = Style::default().fg(p.soft);
            let mut val_st = Style::default().fg(if p.online { p.text } else { p.dim });
            if s.bold {
                name_st = Style::default().fg(c).add_modifier(Modifier::BOLD);
                val_st = val_st.add_modifier(Modifier::BOLD);
            }
            buf.set_stringn(x, y, "━", end.saturating_sub(x) as usize, Style::default().fg(c));
            let (nx, _) = buf.set_stringn(x + 2, y, &s.name, end.saturating_sub(x + 2) as usize, name_st);
            let (vx, _) = buf.set_stringn(nx + 1, y, &s.val, end.saturating_sub(nx + 1) as usize, val_st);
            x = vx + 3;
        }
    }
    let plot = Rect::new(inner.x + ylw, inner.y + lh, inner.width - ylw, inner.height - 1 - lh);
    let (pw, ph) = (plot.width as usize, plot.height as usize);
    if ph == 0 {
        return;
    }
    // y labels (top, middle, bottom) + a faint guide at 50 %
    let mid = (ph - 1) / 2;
    for (row, s) in [(0usize, &ylabels[0]), (mid, &ylabels[1]), (ph - 1, &ylabels[2])] {
        let lx = inner.x + ylw - 1 - (fmt::width(s) as u16).min(ylw - 1);
        buf.set_stringn(lx, plot.y + row as u16, s, (ylw - 1) as usize, Style::default().fg(p.dim));
    }
    if ph >= 5 {
        buf.set_stringn(plot.x, plot.y + mid as u16, "┈".repeat(pw), pw, Style::default().fg(scale(p.faint, 0.7)));
    }
    // x labels
    let xl_y = plot.y + plot.height;
    let st = Style::default().fg(p.dim);
    buf.set_stringn(plot.x, xl_y, format!("-{}", window_label(window)), pw, st);
    let ml = format!("-{}", window_label(window / 2.0));
    buf.set_stringn(plot.x + (pw as u16 / 2).saturating_sub(fmt::width(&ml) as u16 / 2), xl_y, &ml, pw, st);
    buf.set_stringn(plot.x + pw as u16 - 3, xl_y, "now", 3, st);
    // pixel graph: one image over the plot area; the braille below is the fallback
    let drawn = {
        let now = Instant::now();
        let empty = VecDeque::new();
        g.image(buf, plot, key, &mut |w, h| {
            let ss: Vec<raster::Band> = series
                .iter()
                .enumerate()
                .map(|(si, s)| raster::Band {
                    cols: band_cols(&hist.times, s.data.unwrap_or(&empty), now, window, ymax, w, smooth_s(window)),
                    paint: if !p.online {
                        raster::Paint::Flat(rgb8(p.dim))
                    } else if s.heat {
                        strip_paint(p)
                    } else {
                        raster::Paint::Flat(rgb8(s.color))
                    },
                    fill: si == 0,
                    bold: s.bold,
                })
                .collect();
            raster::bands(w, h, &ss)
        })
    };
    if !drawn {
        // braille grid: (bits, colour, bold) per cell, row 0 = top
        let mut grid: Vec<(u8, Color, bool)> = vec![(0, Color::Reset, false); pw * ph];
        let levels = ph * 4;
        let now = Instant::now();
        let dcols = pw * 2;
        let empty = VecDeque::new();
        // the first series is an area, the others are lines on top of it
        for (si, s) in series.iter().enumerate() {
            let kind = if si == 0 { GKind::Filled } else { GKind::Lines };
            let col = columns(&hist.times, s.data.unwrap_or(&empty), now, window, dcols);
            let mut cell_bits: Vec<u8> = vec![0; pw * ph];
            match kind {
                GKind::Filled => {
                    for (c, v) in col.iter().enumerate() {
                        let Some(v) = v else { continue };
                        let lv = level(*v, ymax, levels);
                        let bits = if c % 2 == 0 { &LEFT } else { &RIGHT };
                        for d in 0..lv {
                            let (row_b, k) = (d / 4, d % 4);
                            cell_bits[(ph - 1 - row_b) * pw + c / 2] |= bits[k];
                        }
                    }
                }
                GKind::Lines => {
                    let mut prev: Option<usize> = None;
                    for (c, v) in col.iter().enumerate() {
                        let Some(v) = v else {
                            prev = None;
                            continue;
                        };
                        let r = ((v.max(0.0) / ymax * (levels - 1) as f32).round() as usize).min(levels - 1);
                        let (lo, hi) = match prev {
                            Some(pr) if pr < r => (pr + 1, r),
                            Some(pr) if pr > r => (r, pr - 1),
                            _ => (r, r),
                        };
                        let bits = if c % 2 == 0 { &LEFT } else { &RIGHT };
                        for d in lo..=hi {
                            cell_bits[(ph - 1 - d / 4) * pw + c / 2] |= bits[d % 4];
                        }
                        prev = Some(r);
                    }
                }
            }
            for (i, b) in cell_bits.iter().enumerate() {
                if *b == 0 {
                    continue;
                }
                let row_from_bottom = ph - 1 - i / pw;
                let color = if !p.online {
                    p.dim
                } else if kind == GKind::Filled {
                    scale(s.color, 0.5 + 0.5 * row_from_bottom as f32 / (ph.max(2) - 1) as f32)
                } else {
                    s.color
                };
                let g = &mut grid[i];
                g.0 |= b;
                g.1 = color;
                g.2 = s.bold;
            }
        }
        for (i, (bits, color, bold)) in grid.iter().enumerate() {
            if *bits == 0 {
                continue;
            }
            let (x, y) = (plot.x + (i % pw) as u16, plot.y + (i / pw) as u16);
            if let Some(cell) = buf.cell_mut(Position::new(x, y)) {
                cell.set_char(char::from_u32(0x2800 + *bits as u32).unwrap_or(' ')).set_fg(*color);
                if *bold {
                    cell.modifier.insert(Modifier::BOLD);
                }
            }
        }
    }
}

/// Seconds the average line of a big graph is smoothed over: next to nothing in the one-minute window (every
/// sample shows), 5 s from the 10-minute window on.
fn smooth_s(window: f32) -> f32 {
    (window / 120.0).clamp(1.0, 5.0)
}

const PALETTE2: [Color; 6] = [VIOLET, AMBER, ORANGE, Color::Rgb(0x7f, 0xd8, 0xff), Color::Rgb(0xa0, 0xa0, 0xa0), PINK];

/// Width of the label column of the core rows ("c11 100% ").
const CORE_LABEL_W: u16 = 9;

/// One row per core: its name and load now, then its history as a strip where brighter and hotter means
/// busier. Lined up with the graph above (same left column, same window).
#[allow(clippy::too_many_arguments)]
fn core_heat(buf: &mut Buffer, area: Rect, s: &Snapshot, hist: &History, window: f32, p: Pal, g: &mut Gfx, key: u64) {
    let b = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(p.faint))
        .title_top(Line::styled(" cores ", Style::default().fg(p.dim)))
        .title_top(Line::styled(" brighter = busier ", Style::default().fg(scale(p.dim, 0.8))).right_aligned());
    let inner = b.inner(area);
    b.render(area, buf);
    if inner.width <= CORE_LABEL_W + 4 || inner.height == 0 {
        return;
    }
    let rows = s.cpu.cores.len().min(inner.height as usize);
    for (i, c) in s.cpu.cores.iter().take(rows).enumerate() {
        let y = inner.y + i as u16;
        let (nx, _) = buf.set_stringn(inner.x, y, format!("c{i:<3}"), 4, Style::default().fg(p.dim));
        buf.set_stringn(nx, y, format!("{c:>3.0}%"), (CORE_LABEL_W - 4) as usize, Style::default().fg(p.text));
    }
    let strip = Rect::new(inner.x + CORE_LABEL_W, inner.y, inner.width - CORE_LABEL_W, rows as u16);
    let now = Instant::now();
    let empty = VecDeque::new();
    let row_vals = |w: usize| -> Vec<Vec<Option<f32>>> {
        (0..rows)
            .map(|i| {
                let data = hist.get(&format!("core{i}")).unwrap_or(&empty);
                band_cols(&hist.times, data, now, window, 100.0, w, 0.0).into_iter().map(|c| c.map(|c| c.2)).collect()
            })
            .collect()
    };
    let sat = if p.online { p.sat } else { 0.0 };
    if g.image(buf, strip, key, &mut |w, h| raster::heat_rows(w, h, &row_vals(w), sat)) {
        return;
    }
    // text: one block character per cell, taller and hotter with the load
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    for (i, row) in row_vals(strip.width as usize).into_iter().enumerate() {
        for (x, v) in row.into_iter().enumerate() {
            let Some(v) = v else { continue };
            let c = raster::heat(v, sat);
            if let Some(cell) = buf.cell_mut(Position::new(strip.x + x as u16, strip.y + i as u16)) {
                cell.set_char(BLOCKS[((v * 7.0).round() as usize).min(7)]).set_fg(Color::Rgb(c.0, c.1, c.2));
            }
        }
    }
}

fn pct_fmt(v: f32) -> String {
    format!("{v:.0}%")
}

fn max_of(d: Option<&VecDeque<f32>>) -> f32 {
    d.map_or(0.0, |d| d.iter().copied().fold(0.0, f32::max))
}

/// The big graphs take the whole screen: nothing of the view behind them shows at the edges.
fn popup_area(full: Rect) -> Rect {
    full
}

/// Split off `bottom_h` rows at the bottom.
fn split(area: Rect, bottom_h: u16) -> (Rect, Rect) {
    let gh = area.height.saturating_sub(bottom_h);
    (Rect::new(area.x, area.y, area.width, gh), Rect::new(area.x, area.y + gh, area.width, area.height - gh))
}

#[allow(clippy::too_many_arguments)]
pub fn draw_expanded(f: &mut Frame<'_>, screen: Rect, ms: &[Machine], t: &Target, window: f32, auto: bool, gfx: &mut Gfx, panels: &mut procs::Panels, hits: &mut procs::Hits) {
    // one image per graph of the popup
    let gkey = |n: u64| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (t, n).hash(&mut h);
        h.finish()
    };
    let area = popup_area(screen);
    f.render_widget(Clear, area);
    f.buffer_mut().set_style(area, Style::default().bg(BLACK));
    let mi = t.machine();
    let m = &ms[mi];
    let p = pal(m);
    let Some(s) = &m.snap else { return };
    let h = &m.hist;
    let name = &m.cfg.name;
    let detail_h = |want: u16| want.min(area.height / 3);
    // the first graph says how to zoom and close; the ones under it only name the window
    let hint = zoom_hint(window, auto, area.width >= 100);
    let wl = format!(" {} ", window_label(window));
    match t {
        Target::Cpu(_) => {
            let n = s.cpu.cores.len();
            let has_temp = h.get("cpu.temp").is_some();
            let th = if has_temp { (area.height / 5).clamp(5, 9).min(area.height / 3) } else { 0 };
            let (upper, ta) = split(area, th);
            // one row per core under the total: which core was busy when
            let ch = (n as u16 + 2).min(upper.height / 2);
            let (ga, ca) = split(upper, ch);
            // the three parts share the left column, so their time axes line up
            let gutter = CORE_LABEL_W;
            let series = [GSeries { name: "total".into(), data: h.get("cpu"), color: p.main, bold: true, val: fmt::pct(s.cpu.tot), heat: true }];
            let mut title = format!(" {name} CPU · {} · {n} threads", s.cpu.name);
            let mhz = avg_mhz(s);
            if mhz > 0 {
                title.push_str(&format!(" · {} avg", fmt::mhz(mhz)));
            }
            if let Some(w) = s.cpu.pw {
                title.push_str(&format!(" · {w:.0}W"));
            }
            title.push_str(&format!(" · load {:.1} {:.1} {:.1} ", s.load[0], s.load[1], s.load[2]));
            tgraph(f.buffer_mut(), ga, title, hint, h, &series, 100.0, &pct_fmt, window, gutter, p, gfx, gkey(0));
            core_heat(f.buffer_mut(), ca, s, h, window, p, gfx, gkey(7));
            if has_temp {
                let tmax = max_of(h.get("cpu.temp")).max(100.0);
                let tv = s.cpu.temp.map_or("--".into(), |t| format!("{t:.0}°C"));
                let ts = [GSeries { name: "temp".into(), data: h.get("cpu.temp"), color: AMBER, bold: false, val: tv, heat: true }];
                tgraph(f.buffer_mut(), ta, " CPU temperature ".into(), wl, h, &ts, tmax, &|v| format!("{v:.0}°C"), window, gutter, p, gfx, gkey(1));
            }
        }
        Target::Gpu(_, gi) => {
            let Some(g) = s.gpus.get(*gi) else { return };
            let users: Vec<&Proc> = {
                let mut u: Vec<&Proc> = s.procs.iter().filter(|pr| pr.gpu.iter().any(|x| x.dev as usize == *gi)).collect();
                let k = |pr: &Proc| pr.gpu.iter().filter(|x| x.dev as usize == *gi).map(|x| x.gfx + x.media + x.ve + x.mem as f32 / 1e6).sum::<f32>();
                u.sort_by(|a, b| k(b).total_cmp(&k(a)));
                u
            };
            let dh = detail_h(4 + users.len().min(10) as u16 + 1);
            let (gall, da) = split(area, dh);
            let vh = gall.height * 2 / 5;
            let (ga, va) = split(gall, vh);
            // load + engines (filled)
            let mut series = vec![GSeries { name: "load".into(), data: h.get(&format!("gpu{gi}")), color: p.main, bold: true, val: g.use_.map_or("--".into(), fmt::pct), heat: true }];
            for (k, (e, v)) in g.eng.iter().enumerate() {
                series.push(GSeries { name: e.clone(), data: h.get(&format!("gpu{gi}.{e}")), color: PALETTE2[k % PALETTE2.len()], bold: false, val: fmt::pct(*v), heat: false });
            }
            let title = format!(" {name} {} · {} · {} ", g.kind, g.name, g.pci);
            tgraph(f.buffer_mut(), ga, title, hint, h, &series, 100.0, &pct_fmt, window, 0, p, gfx, gkey(2));
            // VRAM (own graph)
            if let (Some(u), Some(tot)) = (g.vram_used, g.vram_total) {
                let mut vs = vec![GSeries {
                    name: "VRAM".into(),
                    data: h.get(&format!("gpu{gi}.vram")),
                    color: p.main,
                    bold: true,
                    val: format!("{} {}/{}", fmt::pct(pct(u, tot)), fmt::kib(u), fmt::kib(tot)),
                    heat: true,
                }];
                if let (Some(gu), Some(gt)) = (g.gtt_used, g.gtt_total) {
                    vs.push(GSeries { name: "GTT".into(), data: h.get(&format!("gpu{gi}.gtt")), color: VIOLET, bold: false, val: format!("{} {}/{}", fmt::pct(pct(gu, gt)), fmt::kib(gu), fmt::kib(gt)), heat: false });
                }
                tgraph(f.buffer_mut(), va, " VRAM ".into(), wl, h, &vs, 100.0, &pct_fmt, window, 0, p, gfx, gkey(3));
            } else if let Some(u) = g.sys_used {
                let key = format!("gpu{gi}.vram_kib");
                let ymax = (max_of(h.get(&key)) * 1.25).max(64.0 * 1024.0);
                let vs = [GSeries { name: "client mem".into(), data: h.get(&key), color: p.main, bold: true, val: format!("{} (shared RAM)", fmt::kib(u)), heat: false }];
                tgraph(f.buffer_mut(), va, " VRAM · client memory in shared RAM ".into(), wl, h, &vs, ymax, &|v| fmt::kib(v as u64), window, 0, p, gfx, gkey(4));
            }
            let b = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(Style::default().fg(p.faint)).title_top(Line::styled(" details · GPU clients (DRM fdinfo) ", Style::default().fg(p.dim)));
            let inner = b.inner(da);
            f.render_widget(b, da);
            let buf = f.buffer_mut();
            let mut info = vec![main_val(g.use_.map_or("--".into(), fmt::pct), p)];
            for (e, v) in &g.eng {
                info.push(extra(format!("{e} {}", fmt::pct(*v)), p));
            }
            if let Some(c) = g.sclk {
                info.push(extra(format!("core {}", fmt::mhz(c)), p));
            }
            if let Some(c) = g.mclk {
                info.push(extra(format!("mem {}", fmt::mhz(c)), p));
            }
            if let Some(t) = g.temp {
                info.push(extra(format!("edge {t:.0}°C"), p));
            }
            if let Some(t) = g.temp_hot {
                info.push(extra(format!("hotspot {t:.0}°C"), p));
            }
            if let Some(w) = g.pw {
                info.push(extra(format!("{w:.1}W"), p));
            }
            Parts(info).draw(buf, inner.x, inner.y, inner.width);
            let mut mem = Vec::new();
            if let (Some(u), Some(t)) = (g.vram_used, g.vram_total) {
                mem.push(extra(format!("VRAM {}/{}", fmt::kib(u), fmt::kib(t)), p));
            }
            if let (Some(u), Some(t)) = (g.gtt_used, g.gtt_total) {
                mem.push(extra(format!("GTT {}/{}", fmt::kib(u), fmt::kib(t)), p));
            }
            if let Some(u) = g.sys_used {
                mem.push(extra(format!("client memory {}", fmt::kib(u)), p));
            }
            if inner.height > 1 {
                Parts(mem).draw(buf, inner.x, inner.y + 1, inner.width);
            }
            if inner.height > 3 {
                let hdr = format!("{:>8} {:<30} {:>5} {:>5} {:>5} {:>7}", "pid", "client", "3D", "media", "other", "mem");
                buf.set_stringn(inner.x, inner.y + 3, hdr, inner.width as usize, Style::default().fg(p.dim));
                for (k, pr) in users.iter().enumerate() {
                    let y = inner.y + 4 + k as u16;
                    if y >= inner.y + inner.height {
                        break;
                    }
                    let x = pr.gpu.iter().filter(|x| x.dev as usize == *gi).fold((0.0f32, 0.0f32, 0.0f32, 0u64), |a, x| (a.0 + x.gfx, a.1 + x.media, a.2 + x.ve, a.3 + x.mem));
                    let cmd = if pr.cmd.is_empty() { pr.name.clone() } else { pr.cmd.clone() };
                    let line = format!("{:>8} {:<30} {:>5.1} {:>5.1} {:>5.1} {:>7}", pr.pid, fmt::trunc(&cmd, 30), x.0, x.1, x.2, fmt::kib(x.3));
                    let st = if x.1 + x.2 >= 0.5 { Style::default().fg(VIOLET) } else if x.0 >= 1.0 { Style::default().fg(p.main) } else { Style::default().fg(p.text) };
                    buf.set_stringn(inner.x, y, line, inner.width as usize, st);
                }
            }
        }
        Target::Mem(_) => {
            let items = mem_items(s, p);
            let dh = detail_h(items.len() as u16 + 2);
            let (ga, da) = split(area, dh);
            let series: Vec<GSeries<'_>> = items
                .iter()
                .enumerate()
                .map(|(k, it)| GSeries {
                    name: it.label.clone(),
                    data: h.get(&it.key),
                    color: if k == 0 { p.main } else { PALETTE2[(k - 1) % PALETTE2.len()] },
                    bold: k == 0,
                    val: it.parts.0.first().map(|x| x.0.clone()).unwrap_or_default(),
                    heat: k == 0,
                })
                .collect();
            tgraph(f.buffer_mut(), ga, format!(" {name} memory (% of each pool; zram = stored / disksize, zswap = % of RAM) "), hint, h, &series, 100.0, &pct_fmt, window, 0, p, gfx, gkey(5));
            let b = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(Style::default().fg(p.faint));
            let inner = b.inner(da);
            f.render_widget(b, da);
            let buf = f.buffer_mut();
            for (k, it) in items.into_iter().enumerate() {
                if k as u16 >= inner.height {
                    break;
                }
                viz_line(buf, Rect::new(inner.x, inner.y + k as u16, inner.width, 1), &it.label, Viz::Bar(it.frac, bkey(mi, &it.label, true)), vec![it.parts], p, false, 0, gfx);
            }
        }
        Target::NetDisk(_) => {
            let keys = [("net ↓", "net.rx", s.net.rx), ("net ↑", "net.tx", s.net.tx), ("disk r", "disk.rd", s.disk.rd), ("disk w", "disk.wr", s.disk.wr)];
            let maxv = keys.iter().map(|(_, k, _)| max_of(h.get(k))).fold(1.0f32, f32::max) * 1.1;
            let (ga, da) = split(area, detail_h(3));
            let series: Vec<GSeries<'_>> = keys
                .iter()
                .enumerate()
                .map(|(k, (lbl, key, now))| GSeries {
                    name: lbl.to_string(),
                    data: h.get(key),
                    color: if k == 0 { p.main } else { PALETTE2[(k - 1) % PALETTE2.len()] },
                    bold: k == 0,
                    val: format!("{}/s", fmt::rate(*now)),
                    heat: false,
                })
                .collect();
            tgraph(f.buffer_mut(), ga, format!(" {name} network + disks "), hint, h, &series, maxv, &|v| format!("{}/s", fmt::rate(v as u64)), window, 0, p, gfx, gkey(6));
            let b = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(Style::default().fg(p.faint));
            let inner = b.inner(da);
            f.render_widget(b, da);
            let buf = f.buffer_mut();
            netdisk_parts(s, p).fit(inner.width as usize).draw(buf, inner.x, inner.y, inner.width);
        }
        Target::Sens(_) => {
            use super::model::sens_key;
            let of = |g: &'static str| s.sens.iter().filter(move |x| x.g == g);
            // the table: every reading, a head per group, flowing through as many columns as fit
            let mut lines: Vec<(String, String, Style)> = Vec::new();
            for (g, title) in SENS_GROUPS {
                if of(g).next().is_none() {
                    continue;
                }
                if !lines.is_empty() {
                    lines.push((String::new(), String::new(), Style::default()));
                }
                lines.push((title.to_string(), String::new(), Style::default().fg(p.main).add_modifier(Modifier::BOLD)));
                // what is not throttled is only counted
                let idle = if g == "thr" { of(g).filter(|x| x.v <= 0.0).count() } else { 0 };
                for x in of(g).filter(|x| g != "thr" || x.v > 0.0) {
                    let st = match g {
                        "t" => hot(x.v, 85.0, String::new(), p).1,
                        "thr" if x.v > 0.0 => Style::default().fg(AMBER),
                        "psi" => hot(x.v, 50.0, String::new(), p).1,
                        _ => Style::default().fg(p.text),
                    };
                    lines.push((x.n.clone(), sens_val(x), st));
                }
                if idle > 0 {
                    let all = idle == of(g).count();
                    lines.push((if all { format!("nothing throttled ({idle} watched)") } else { format!("{idle} more at 0 %") }, " ".into(), Style::default().fg(p.dim)));
                }
            }
            const COL_W: u16 = 30;
            let cols = (area.width.saturating_sub(2) / COL_W).max(1);
            let need = (lines.len() as u16).div_ceil(cols);
            let (upper, da) = split(area, (need + 2).min(area.height * 3 / 5));
            // the graphs: power where the machine measures it, else stalled work; beside it the temperatures
            let top_of = |g: &'static str, n: usize| {
                let mut v: Vec<&netmon_proto::Sens> = of(g).filter(|x| !x.n.contains('(') && x.n != "regulators").collect();
                // by the highest value in the history, so the choice and the colours do not jump every second
                let first = v.first().map(|x| x.n.clone());
                v.sort_by(|a, b| (Some(&b.n) == first.as_ref() && g == "pw").cmp(&(Some(&a.n) == first.as_ref() && g == "pw")).then(max_of(h.get(&sens_key(g, &b.n))).total_cmp(&max_of(h.get(&sens_key(g, &a.n))))));
                v.truncate(n);
                v
            };
            let keys = |g: &'static str, n: usize| top_of(g, n).into_iter().map(|x| (x, sens_key(g, &x.n))).collect::<Vec<_>>();
            let series = |ks: &'_ [(&netmon_proto::Sens, String)], val: &dyn Fn(f32) -> String| -> Vec<(String, String, Color, bool, String)> {
                ks.iter().enumerate().map(|(k, (x, key))| (x.n.clone(), key.clone(), if k == 0 { p.main } else { PALETTE2[(k - 1) % PALETTE2.len()] }, k == 0, val(x.v))).collect()
            };
            let has_pw = of("pw").next().is_some();
            let (g1, title1) = if has_pw { ("pw", format!(" {name} power (W) ")) } else { ("psi", format!(" {name} stalled work (% of time) ")) };
            let k1 = keys(g1, 6);
            let k2 = keys("t", 6);
            let (a1, a2) = if k2.is_empty() || k1.is_empty() {
                (upper, Rect::default())
            } else if upper.width >= 120 {
                let half = upper.width / 2;
                (Rect::new(upper.x, upper.y, half, upper.height), Rect::new(upper.x + half, upper.y, upper.width - half, upper.height))
            } else {
                let half = upper.height / 2;
                (Rect::new(upper.x, upper.y, upper.width, half), Rect::new(upper.x, upper.y + half, upper.width, upper.height - half))
            };
            let hint1 = zoom_hint(window, auto, a1.width >= 100);
            let mut graph = |buf: &mut Buffer, a: Rect, title: String, right: String, ks: &[(&netmon_proto::Sens, String)], val: &dyn Fn(f32) -> String, fixed: f32, key: u64| {
                let rows = series(ks, val);
                let gs: Vec<GSeries<'_>> = rows.iter().map(|(n, key, c, bold, v)| GSeries { name: n.clone(), data: h.get(key), color: *c, bold: *bold, val: v.clone(), heat: false }).collect();
                let ymax = if fixed > 0.0 { fixed } else { rows.iter().map(|r| max_of(h.get(&r.1))).fold(0.1f32, f32::max) * 1.1 };
                tgraph(buf, a, title, right, h, &gs, ymax, val, window, 0, p, gfx, key);
            };
            if !k1.is_empty() {
                if has_pw {
                    graph(f.buffer_mut(), a1, title1, hint1.clone(), &k1, &|v| format!("{v:.1}W"), 0.0, gkey(7));
                } else {
                    graph(f.buffer_mut(), a1, title1, hint1.clone(), &k1, &pct_fmt, 100.0, gkey(7));
                }
            }
            if !k2.is_empty() {
                let (a, right) = if k1.is_empty() { (a1, hint1) } else { (a2, wl.clone()) };
                graph(f.buffer_mut(), a, format!(" {name} temperatures "), right, &k2, &|v| format!("{v:.0}°C"), 100.0, gkey(8));
            }
            let b = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(Style::default().fg(p.faint));
            let inner = b.inner(da);
            f.render_widget(b, da);
            let buf = f.buffer_mut();
            let per_col = inner.height.max(1) as usize;
            let cw = inner.width / cols;
            let shown = (per_col * cols as usize).min(lines.len());
            for (k, (n, v, st)) in lines.iter().take(shown).enumerate() {
                let (cx, cy) = (inner.x + (k / per_col) as u16 * cw, inner.y + (k % per_col) as u16);
                let w = cw.saturating_sub(2) as usize;
                if v.is_empty() {
                    buf.set_stringn(cx, cy, n, w, *st);
                } else {
                    let vw = fmt::width(v);
                    buf.set_stringn(cx, cy, fmt::trunc(n, w.saturating_sub(vw + 1)), w, Style::default().fg(p.dim));
                    buf.set_stringn(cx + (w.saturating_sub(vw)) as u16, cy, v, vw, *st);
                }
            }
            if shown < lines.len() && inner.height > 0 {
                let more = format!(" … {} more: make the window taller ", lines.len() - shown);
                buf.set_stringn(da.x + 2, da.y + da.height - 1, more, da.width.saturating_sub(4) as usize, Style::default().fg(p.dim));
            }
        }
        Target::Fold(_) => {}
        Target::Procs(_) => {
            let b = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(p.dim))
                .title_top(Line::styled(format!(" {name} processes · {} total · top {} sent ", s.np, s.procs.len()), Style::default().fg(p.main).add_modifier(Modifier::BOLD)))
                .title_top(Line::styled(" Esc to go back ", Style::default().fg(p.main)).right_aligned())
                .title_bottom(Line::styled(" ! cpu hog  M mem hog  ▲ growing  ↑ spike  ● GPU  ◆ media  D/Z ", Style::default().fg(p.dim)))
                .title_bottom(Line::styled(" ↑↓ select · enter: detail · k: signal · /: filter · s: sort ", Style::default().fg(p.dim)).right_aligned());
            let inner = b.inner(area);
            f.render_widget(b, area);
            proc_table_in(f.buffer_mut(), inner, s, p, true, panels.entry(mi).or_default(), hits, mi);
        }
    }
}

// ---------------------------------------------------------------------------

pub fn draw(f: &mut Frame<'_>, ms: &[Machine], ui: &mut Ui) {
    ui.hits.clear();
    ui.proc_hits.clear();
    ui.gfx.begin_frame();
    // true black behind everything; images have a transparent background, so it shows through them too
    let whole = f.area();
    f.buffer_mut().set_style(whole, Style::default().bg(BLACK));
    let screen = below(whole, ui.top_rows);
    // folded machines: one line each at the top; the open ones share the rest
    let mut top = screen.y;
    for (i, m) in ms.iter().enumerate() {
        if ui.is_folded(i) && top < screen.y + screen.height {
            draw_folded(f, Rect::new(screen.x, top, screen.width, 1), i, m, ui);
            top += 1;
        }
    }
    let full = Rect::new(screen.x, top, screen.width, (screen.y + screen.height).saturating_sub(top));
    let open: Vec<usize> = (0..ms.len()).filter(|i| !ui.is_folded(*i)).collect();
    if !open.is_empty() && full.height > 0 && full.width > 0 {
        draw_open(f, full, ms, &open, ui);
    }
    if let Some(t) = ui.expanded.clone() {
        // only the popup's own rows can be clicked while it is open
        ui.proc_hits.clear();
        let window = ui.window_for(ms[t.machine()].hist.span());
        ui.shown_window = window;
        draw_expanded(f, screen, ms, &t, window, ui.is_auto(), &mut ui.gfx, &mut ui.panels, &mut ui.proc_hits);
    }
    draw_modal(f, ms, ui);
}

/// The open machines (`open` = their indices) in `full`: side by side when wide, stacked when narrow. The
/// first open machine gets the big process panel.
fn draw_open(f: &mut Frame<'_>, full: Rect, ms: &[Machine], open: &[usize], ui: &mut Ui) {
    let n = open.len() as u16;
    let last = open.len() - 1;
    // Side by side when wide, or when stacking would leave too few process rows.
    let stacked_need: u16 = open.iter().map(|i| group_rows(ms[*i].snap.as_ref(), 1, full.width)).sum();
    let wide = n > 1 && (full.width >= 100 || (full.width >= 72 && full.height < stacked_need + 14));
    if wide {
        // columns: the first machine (big) gets 3 parts, the others 2
        let total_w = 3 + 2 * (n - 1);
        let mut widths = Vec::with_capacity(open.len());
        let mut used = 0;
        for k in 0..open.len() {
            let w = if k == last { full.width - used } else { full.width * if k == 0 { 3 } else { 2 } / total_w };
            widths.push(w);
            used += w;
        }
        let rows2: u16 = open.iter().zip(&widths).map(|(i, w)| group_rows(ms[*i].snap.as_ref(), 2, *w)).max().unwrap_or(4);
        let sh = if full.height >= rows2 + 12 { 2 } else { 1 };
        let top_h = open.iter().zip(&widths).map(|(i, w)| group_rows(ms[*i].snap.as_ref(), sh, *w)).max().unwrap_or(4).min(full.height);
        let mut x = full.x;
        for (k, &i) in open.iter().enumerate() {
            let w = widths[k];
            let col = Rect::new(x, full.y, w, full.height);
            draw_group(f, Rect::new(col.x, col.y, col.width, top_h), i, &ms[i], sh, ui);
            let pr = Rect::new(col.x, col.y + top_h, col.width, col.height.saturating_sub(top_h));
            if pr.height >= 3 {
                draw_procs(f, pr, i, &ms[i], k == 0, ui, k == last);
            }
            x += w;
        }
    } else {
        // stacked: all groups, then process panels (the first open machine gets 2/3 of the rest)
        let need2: u16 = open.iter().map(|i| group_rows(ms[*i].snap.as_ref(), 2, full.width)).sum();
        let sh = if full.height >= need2 + 16 { 2 } else { 1 };
        let mut y = full.y;
        for &i in open {
            let h = group_rows(ms[i].snap.as_ref(), sh, full.width).min((full.y + full.height).saturating_sub(y));
            if h == 0 {
                break;
            }
            draw_group(f, Rect::new(full.x, y, full.width, h), i, &ms[i], sh, ui);
            y += h;
        }
        let rest = (full.y + full.height).saturating_sub(y);
        if rest >= 3 {
            let big = if open.len() > 1 { (rest * 2 / 3).max(3) } else { rest };
            draw_procs(f, Rect::new(full.x, y, full.width, big), open[0], &ms[open[0]], true, ui, open.len() == 1);
            let mut yy = y + big;
            let others = (open.len() - 1) as u16;
            for (k, &i) in open.iter().enumerate().skip(1) {
                let h = if k == last { (full.y + full.height).saturating_sub(yy) } else { (rest - big) / others };
                if h >= 3 {
                    draw_procs(f, Rect::new(full.x, yy, full.width, h), i, &ms[i], false, ui, k == last);
                }
                yy += h;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Process dialogs

/// A box of at most `w` x `h` in the middle of `screen`.
fn centered(screen: Rect, w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(screen.width), h.min(screen.height));
    Rect::new(screen.x + (screen.width - w) / 2, screen.y + (screen.height - h) / 2, w, h)
}

fn state_name(st: char) -> &'static str {
    match st {
        'R' => "running",
        'S' => "sleeping",
        'D' => "uninterruptible (waiting on I/O)",
        'Z' => "zombie",
        'T' | 't' => "stopped",
        'I' => "idle",
        _ => "",
    }
}

fn flag_names(f: u32) -> String {
    let all = [
        (flag::CPU_HOG, "cpu hog"),
        (flag::MEM_HOG, "mem hog"),
        (flag::GROWING, "growing"),
        (flag::SPIKE, "spike"),
        (flag::GPU, "GPU"),
        (flag::MEDIA, "media"),
        (flag::DSTATE, "stuck"),
        (flag::ZOMBIE, "zombie"),
    ];
    all.iter().filter(|(bit, _)| f & bit != 0).map(|(_, n)| *n).collect::<Vec<_>>().join(", ")
}

fn draw_modal(f: &mut Frame<'_>, ms: &[Machine], ui: &Ui) {
    let Some(modal) = &ui.modal else { return };
    let screen = below(f.area(), ui.top_rows);
    let (mi, pid) = match modal {
        procs::Modal::Detail { mi, pid, .. } | procs::Modal::Kill { mi, pid, .. } => (*mi, *pid),
    };
    let Some(m) = ms.get(mi) else { return };
    let p = pal(m);
    let pr = m.snap.as_ref().and_then(|s| s.procs.iter().find(|x| x.pid == pid));
    let label = Style::default().fg(p.dim);
    let value = Style::default().fg(p.text);
    // (text, style) lines, the title, and the key line
    let mut lines: Vec<(String, Style)> = Vec::new();
    let (title, keys, width) = match modal {
        procs::Modal::Kill { name, sig, stage, .. } => {
            let signame = procs::SIGNALS.get(*sig).map_or("?", |s| s.0);
            let keys = match stage {
                procs::Stage::Choose => {
                    for (i, (n, num)) in procs::SIGNALS.iter().enumerate() {
                        let st = if i == *sig { Style::default().fg(p.main).add_modifier(Modifier::REVERSED | Modifier::BOLD) } else { value };
                        lines.push((format!(" {n:<5}{num:>3} "), st));
                    }
                    " ↑↓ choose · enter · esc "
                }
                procs::Stage::Confirm => {
                    lines.push((format!("send {signame} to {name} ({pid})?  y: send · n: cancel"), Style::default().fg(AMBER).add_modifier(Modifier::BOLD)));
                    ""
                }
                procs::Stage::Sending => {
                    lines.push((format!("sending {signame} …"), value));
                    " esc: stop waiting "
                }
                procs::Stage::Done(Ok(())) => {
                    lines.push((format!("{signame} sent"), Style::default().fg(p.main).add_modifier(Modifier::BOLD)));
                    " any key "
                }
                procs::Stage::Done(Err(e)) => {
                    lines.push((format!("not sent: {e}"), Style::default().fg(RED).add_modifier(Modifier::BOLD)));
                    " any key "
                }
            };
            (format!(" signal {name} ({pid}) on {} ", m.cfg.name), keys, 60)
        }
        procs::Modal::Detail { full, .. } => {
            let name = pr.map_or("?", |x| x.name.as_str());
            match pr {
                None => lines.push(("no longer in the list".into(), Style::default().fg(AMBER))),
                Some(x) => {
                    let (g, md) = gpu_sum(x);
                    let mut row = |k: &str, v: String| lines.push((format!("{k:<8} {v}"), value));
                    row("user", x.user.clone());
                    row("state", format!("{} {}", x.st, state_name(x.st)));
                    row("threads", x.thr.to_string());
                    row("cpu", format!("{:.1}% of one core", x.cpu));
                    let grow = if x.grow.abs() >= 1024.0 { format!(" · {}{}/min", if x.grow > 0.0 { "+" } else { "-" }, fmt::kib(x.grow.abs() as u64)) } else { String::new() };
                    row("memory", format!("{}{grow}", fmt::kib(x.rss)));
                    if !x.gpu.is_empty() {
                        let mem: u64 = x.gpu.iter().map(|d| d.mem).sum();
                        row("gpu", format!("{g:.0}% · media {md:.0}% · {}", fmt::kib(mem)));
                    }
                    if x.flags != 0 {
                        row("flags", flag_names(x.flags));
                    }
                    let cmd = match full {
                        Some(Ok(c)) if !c.is_empty() => c.clone(),
                        Some(Err(e)) => format!("{}  (full command line: {e})", x.cmd),
                        _ => x.cmd.clone(),
                    };
                    lines.push((String::new(), value));
                    lines.push((cmd, Style::default().fg(p.main)));
                }
            }
            (format!(" {name} ({pid}) on {} ", m.cfg.name), " k: signal · esc: close ", 100)
        }
    };
    let width = width.min(screen.width.saturating_sub(4).max(screen.width.min(20)));
    let inner_w = width.saturating_sub(4).max(1) as usize;
    // wrap long lines (the full command line) by characters
    let mut wrapped: Vec<(String, Style)> = Vec::new();
    for (text, st) in lines {
        let chars: Vec<char> = text.chars().collect();
        if chars.is_empty() {
            wrapped.push((String::new(), st));
        }
        for chunk in chars.chunks(inner_w) {
            wrapped.push((chunk.iter().collect(), st));
        }
    }
    let area = centered(screen, width, wrapped.len() as u16 + 2);
    if area.width < 3 || area.height < 3 {
        return;
    }
    f.render_widget(Clear, area);
    f.buffer_mut().set_style(area, Style::default().bg(BLACK));
    let b = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(p.main))
        .title_top(Line::styled(title, Style::default().fg(p.main).add_modifier(Modifier::BOLD)))
        .title_bottom(Line::styled(keys, label).right_aligned());
    let inner = b.inner(area);
    f.render_widget(b, area);
    let buf = f.buffer_mut();
    for (i, (text, st)) in wrapped.iter().take(inner.height as usize).enumerate() {
        if inner.width > 1 {
            buf.set_stringn(inner.x + 1, inner.y + i as u16, text, inner.width as usize - 1, *st);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::{Terminal, backend::TestBackend};

    use super::super::gfx::raster::{self, Paint};
    use super::super::gfx::{Gfx, StripKey, kitty};
    use super::super::model::MachineCfg;
    use super::*;

    const UP: &[u8] = b"a=T,U=1";

    fn count(hay: &[u8], pat: &[u8]) -> usize {
        hay.windows(pat.len()).filter(|w| *w == pat).count()
    }
    fn snap() -> Snapshot {
        serde_json::from_str(include_str!("testdata/snap.json")).expect("fixture parses")
    }
    fn noise(i: usize, k: usize) -> f32 {
        (((i * 31 + k * 17) as u32).wrapping_mul(2_654_435_761) >> 24) as f32 * 100.0 / 255.0
    }
    fn feed(m: &mut Machine, i: usize) {
        let mut s = snap();
        s.t = 1_000 + i as u64 * 1_000;
        s.cpu.tot = noise(i, 0);
        for (k, c) in s.cpu.cores.iter_mut().enumerate() {
            *c = noise(i, k + 1);
        }
        for (k, g) in s.gpus.iter_mut().enumerate() {
            g.use_ = Some(noise(i, k + 40));
        }
        m.ingest(s);
    }
    fn machine(name: &str, n: usize) -> Machine {
        let mut m = Machine::new(MachineCfg { name: name.into(), addr: "test:1".into(), color: Color::Rgb(0x66, 0xff, 0xe8), sat: 0.8, ssh: None, home_check: None, on_demand: None });
        for i in 0..n {
            feed(&mut m, i);
        }
        m
    }
    fn placeholders(buf: &Buffer) -> usize {
        buf.content().iter().filter(|c| c.symbol().starts_with(kitty::PLACEHOLDER)).count()
    }
    fn braille(buf: &Buffer) -> usize {
        buf.content().iter().filter(|c| c.symbol().chars().next().is_some_and(|ch| ('\u{2801}'..='\u{28FF}').contains(&ch))).count()
    }
    fn text(buf: &Buffer) -> String {
        let w = buf.area.width as usize;
        buf.content().chunks(w).map(|r| r.iter().map(|c| c.symbol()).collect::<String>()).collect::<Vec<_>>().join("\n")
    }
    fn key() -> StripKey {
        StripKey { machine: 0, series: "cpu".into() }
    }
    /// One frame of the whole view; returns the screen and what would be sent to the terminal for images.
    fn view(ms: &[Machine], ui: &mut Ui, w: u16, h: u16) -> (Buffer, Vec<u8>) {
        let mut t = Terminal::new(TestBackend::new(w, h)).expect("test terminal");
        t.draw(|f| draw(f, ms, ui)).expect("draw");
        (t.backend().buffer().clone(), ui.gfx.end_frame())
    }
    fn kitty_ui() -> Ui {
        Ui { gfx: Gfx::kitty((10, 20), false), ..Ui::default() }
    }

    #[test]
    fn text_mode_is_unchanged_braille() {
        let m = machine("a", 60);
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 2));
        let mut g = Gfx::text();
        g.begin_frame();
        strip(&mut buf, Rect::new(0, 0, 30, 1), m.hist.get("cpu"), 100.0, pal(&m), &mut g, &key(), m.hist.total());
        assert!(braille(&buf) > 10);
        assert_eq!(placeholders(&buf), 0);
        assert!(g.end_frame().is_empty());
    }
    #[test]
    fn kitty_mode_strip_has_placeholders_not_braille() {
        let m = machine("a", 60);
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 2));
        let mut g = Gfx::kitty((10, 20), false);
        g.begin_frame();
        strip(&mut buf, Rect::new(0, 0, 30, 1), m.hist.get("cpu"), 100.0, pal(&m), &mut g, &key(), m.hist.total());
        assert_eq!(placeholders(&buf), 30);
        assert_eq!(braille(&buf), 0);
    }
    #[test]
    fn offline_uses_dim_colour() {
        let m = machine("a", 60);
        let on = pal(&m);
        let off = Pal { main: GREY, dim: scale(GREY, 0.8), online: false, ..on };
        let mut g = Gfx::kitty((10, 20), false);
        for (p, expect_upload) in [(on, true), (on, false), (off, true)] {
            let mut buf = Buffer::empty(Rect::new(0, 0, 40, 2));
            g.begin_frame();
            strip(&mut buf, Rect::new(0, 0, 30, 1), m.hist.get("cpu"), 100.0, p, &mut g, &key(), m.hist.total());
            assert_eq!(count(&g.end_frame(), UP) > 0, expect_upload);
        }
    }
    #[test]
    fn main_view_draws_with_images() {
        let ms = [machine("a", 60), machine("b", 60)];
        let mut ui = kitty_ui();
        let (buf, out) = view(&ms, &mut ui, 140, 30);
        assert!(placeholders(&buf) > 50);
        assert_eq!(braille(&buf), 0);
        assert!(!text(&buf).contains('█'), "fill bars are images too");
        assert!(count(&out, UP) > 0);
    }
    #[test]
    fn main_view_in_text_mode_has_no_images() {
        let ms = [machine("a", 60), machine("b", 60)];
        let mut ui = Ui::default();
        let (buf, out) = view(&ms, &mut ui, 140, 30);
        assert_eq!(placeholders(&buf), 0);
        assert!(braille(&buf) > 50);
        assert!(text(&buf).contains('█'), "text fill bars");
        assert!(out.is_empty());
    }
    #[test]
    fn second_identical_frame_is_cheap() {
        let ms = [machine("a", 60), machine("b", 60)];
        let mut ui = kitty_ui();
        view(&ms, &mut ui, 140, 30);
        assert!(view(&ms, &mut ui, 140, 30).1.is_empty());
    }
    /// Mean image bytes per second in the 140x30 main view with full history and noisy data (the worst case).
    fn steady_traffic(ui: &mut Ui) -> usize {
        let mut ms = [machine("a", 600), machine("b", 600)];
        view(&ms, ui, 140, 30);
        let mut sent = 0;
        for i in 600..610 {
            for m in ms.iter_mut() {
                feed(m, i);
            }
            sent += view(&ms, ui, 140, 30).1.len();
        }
        sent / 10
    }
    #[test]
    fn steady_state_traffic_under_target_over_ssh() {
        // over ssh the per-core strips stay braille (spec: they are the first to drop back)
        let mean = steady_traffic(&mut Ui { cores_as_text: true, ..kitty_ui() });
        eprintln!("steady-state image traffic at 140x30, per-core strips as text: {mean} bytes/s");
        assert!(mean < 30 * 1024, "{mean} bytes/s");
    }
    #[test]
    fn steady_state_traffic_all_images_is_bounded() {
        let mean = steady_traffic(&mut kitty_ui());
        eprintln!("steady-state image traffic at 140x30, everything as images: {mean} bytes/s");
        assert!(mean < 48 * 1024, "{mean} bytes/s");
    }
    #[test]
    fn cores_as_text_keeps_core_strips_braille() {
        let ms = [machine("a", 60), machine("b", 60)];
        let (all, _) = view(&ms, &mut kitty_ui(), 140, 30);
        let (some, _) = view(&ms, &mut Ui { cores_as_text: true, ..kitty_ui() }, 140, 30);
        assert_eq!(braille(&all), 0);
        assert!(braille(&some) > 50);
        assert!(placeholders(&some) > 20 && placeholders(&some) < placeholders(&all));
    }
    #[test]
    fn popup_draws_with_images() {
        let ms = [machine("a", 60), machine("b", 60)];
        let mut ui = kitty_ui();
        view(&ms, &mut ui, 140, 40);
        ui.expanded = Some(Target::Cpu(0));
        let (buf, out) = view(&ms, &mut ui, 140, 40);
        let area = popup_area(Rect::new(0, 0, 140, 40));
        let inside = (area.y..area.y + area.height)
            .flat_map(|y| (area.x..area.x + area.width).map(move |x| (x, y)))
            .filter(|(x, y)| buf[(*x, *y)].symbol().starts_with(kitty::PLACEHOLDER))
            .count();
        assert!(inside > 200, "{inside}");
        assert!(count(&out, UP) >= 1);
        // closing it removes its images
        ui.expanded = None;
        assert!(count(&view(&ms, &mut ui, 140, 40).1, b"a=d,d=I") >= 1);
    }
    // --- glance fixes ---

    fn test_pal() -> Pal {
        pal(&machine("a", 1))
    }
    fn zombie(name: &str) -> Proc {
        Proc { name: name.into(), cmd: format!("[{name}]"), st: 'Z', flags: flag::ZOMBIE, ..Proc::default() }
    }
    fn normal(name: &str) -> Proc {
        Proc { name: name.into(), cmd: name.into(), st: 'S', cpu: 5.0, ..Proc::default() }
    }

    #[test]
    fn temperature_colours() {
        let p = test_pal();
        assert_eq!(hot(84.0, 85.0, "84°C".into(), p).1.fg, Some(p.soft));
        assert_eq!(hot(85.0, 85.0, "85°C".into(), p).1.fg, Some(AMBER));
        assert_eq!(hot(95.0, 85.0, "95°C".into(), p).1.fg, Some(RED));
        let off = Pal { online: false, ..p };
        assert_eq!(hot(99.0, 85.0, "99°C".into(), off).1.fg, Some(off.soft));
    }
    #[test]
    fn zombies_fold_into_one_row() {
        let procs = vec![zombie("sh"), zombie("bwrap"), zombie("bwrap"), normal("python3")];
        assert_eq!(zombies(&procs), Some((3, "bwrap, sh".to_string())));
        assert!(sorted(&procs).iter().all(|p| p.flags & flag::ZOMBIE == 0));
        assert_eq!(sorted(&procs).len(), 1);
        assert_eq!(zombies(&[normal("python3")]), None);
    }
    #[test]
    fn zombie_row_is_first_in_the_table() {
        let mut s = snap();
        s.procs = vec![normal("python3"), zombie("bwrap"), zombie("bwrap"), zombie("sh")];
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, 10));
        proc_table(&mut buf, Rect::new(0, 0, 100, 10), &s, test_pal(), true);
        let t = text(&buf);
        let rows: Vec<&str> = t.lines().collect();
        assert!(rows[1].contains("3 zombies: bwrap, sh"), "{}", rows[1]);
        assert!(rows[1].trim_start().starts_with('Z'));
        assert!(rows[2].contains("python3"), "{}", rows[2]);
        assert!(!t.contains("[bwrap]"));
    }
    #[test]
    fn no_zombies_no_extra_row() {
        let mut s = snap();
        s.procs = vec![normal("python3")];
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, 10));
        proc_table(&mut buf, Rect::new(0, 0, 100, 10), &s, test_pal(), true);
        assert!(text(&buf).lines().nth(1).is_some_and(|r| r.contains("python3")));
    }

    // --- colours (owner 2026-12-27: same load colours on every machine, told apart by saturation) ---

    fn with_sat(sat: f32) -> Machine {
        let mut m = machine("x", 3);
        m.cfg.sat = sat;
        m
    }
    fn grey(c: Color) -> bool {
        matches!(c, Color::Rgb(r, g, b) if r == g && g == b)
    }

    #[test]
    fn labels_are_the_same_neutral_grey_on_every_machine() {
        let (a, b) = (pal(&with_sat(0.8)), pal(&with_sat(0.45)));
        assert_eq!(a.dim, b.dim);
        assert!(grey(a.dim), "{:?}", a.dim);
        assert_eq!(a.sat, 0.8);
        assert_eq!(b.sat, 0.45);
    }
    #[test]
    fn main_values_are_white_not_machine_coloured() {
        let p = pal(&with_sat(0.8));
        assert_eq!(main_val("66%".into(), p).1.fg, Some(p.text));
    }
    #[test]
    fn core_numbers_follow_the_load() {
        let p = pal(&with_sat(0.8));
        let c = |v: f32| load_style(v, p).fg;
        let rgb = |t: f32| {
            let (r, g, b) = raster::heat(t, 0.8);
            Some(Color::Rgb(r, g, b))
        };
        assert_eq!(c(10.0), rgb(0.1));
        assert_eq!(c(100.0), rgb(1.0));
        assert_ne!(c(10.0), c(100.0));
        assert_eq!(load_style(100.0, Pal { online: false, ..p }).fg, Some(p.dim));
    }
    #[test]
    fn strips_are_painted_by_load_at_the_machine_saturation() {
        assert_eq!(strip_paint(pal(&with_sat(0.45))), Paint::Heat(0.45));
        let off = Pal { online: false, ..pal(&with_sat(0.45)) };
        assert!(matches!(strip_paint(off), Paint::Flat(_)));
    }
    #[test]
    fn idle_process_rows_are_dimmed() {
        let mut s = snap();
        s.procs = vec![normal("busy"), Proc { name: "idle".into(), cmd: "idle".into(), st: 'S', cpu: 0.5, rss: 4096, ..Proc::default() }];
        let p = test_pal();
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, 10));
        proc_table(&mut buf, Rect::new(0, 0, 100, 10), &s, p, true);
        let t = text(&buf);
        let row = |name: &str| t.lines().position(|l| l.contains(name)).expect("row") as u16;
        let col = |name: &str| t.lines().find(|l| l.contains(name)).and_then(|l| l.find(name)).expect("col") as u16;
        assert_eq!(buf[(col("busy"), row("busy"))].fg, p.text);
        assert_eq!(buf[(col("idle"), row("idle"))].fg, IDLE);
    }
    #[test]
    fn text_bar_is_one_flat_colour_and_amber_when_nearly_full() {
        let p = test_pal();
        let mut g = Gfx::text();
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 1));
        bar(&mut buf, Rect::new(0, 0, 20, 1), 0.5, p, &mut g, 1);
        assert_eq!(buf[(0, 0)].symbol(), "█");
        assert_eq!(buf[(0, 0)].fg, buf[(9, 0)].fg, "no gradient along the bar");
        assert_ne!(buf[(0, 0)].fg, AMBER);
        bar(&mut buf, Rect::new(0, 0, 20, 1), 0.95, p, &mut g, 1);
        assert_eq!(buf[(0, 0)].fg, AMBER);
    }
    #[test]
    fn bars_are_images_with_pixel_graphs_on() {
        let p = test_pal();
        let mut g = Gfx::kitty((10, 20), false);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 1));
        g.begin_frame();
        bar(&mut buf, Rect::new(0, 0, 20, 1), 0.5, p, &mut g, 1);
        assert_eq!(placeholders(&buf), 20);
        assert_eq!(count(&g.end_frame(), UP), 1);
        // an unchanged bar costs nothing
        g.begin_frame();
        bar(&mut buf, Rect::new(0, 0, 20, 1), 0.5, p, &mut g, 1);
        assert!(g.end_frame().is_empty());
    }

    #[test]
    fn backdrop_is_true_black_everywhere() {
        let ms = [machine("a", 60), machine("b", 60)];
        for expanded in [None, Some(Target::Cpu(0)), Some(Target::Procs(1))] {
            for mut ui in [Ui::default(), kitty_ui()] {
                ui.expanded = expanded.clone();
                let (buf, _) = view(&ms, &mut ui, 140, 40);
                let other = buf.content().iter().filter(|c| c.bg != BLACK && c.bg != PINK).count();
                assert_eq!(other, 0, "popup {expanded:?}");
            }
        }
        assert_eq!(BLACK, Color::Rgb(0, 0, 0));
    }

    // --- folding (spec part 2) ---

    fn folded_ui(which: &[usize], kitty: bool) -> Ui {
        let mut ui = if kitty { kitty_ui() } else { Ui::default() };
        for i in which {
            ui.toggle_fold(*i);
        }
        ui
    }
    fn row_with<'a>(t: &'a str, needle: &str) -> (u16, &'a str) {
        t.lines().enumerate().find(|(_, l)| l.contains(needle)).map(|(i, l)| (i as u16, l)).unwrap_or_else(|| panic!("no row with {needle:?}"))
    }

    #[test]
    fn toggle_fold_flips() {
        let mut ui = Ui::default();
        assert!(!ui.is_folded(1));
        ui.toggle_fold(1);
        assert!(ui.is_folded(1) && !ui.is_folded(0));
        ui.toggle_fold(1);
        assert!(!ui.is_folded(1));
    }
    #[test]
    fn folded_machine_is_one_line_with_its_vitals() {
        let ms = [machine("alpha", 60), machine("beta", 60)];
        let (buf, _) = view(&ms, &mut folded_ui(&[1], false), 140, 40);
        let t = text(&buf);
        let (_, line) = row_with(&t, "▸ beta");
        assert!(line.contains("CPU") && line.contains("RAM") && line.contains("°C"), "{line}");
        assert_eq!(t.matches("beta").count(), 1, "nothing else of it is drawn");
        assert!(!t.contains("beta processes"));
        assert!(t.contains("▾ alpha") && t.contains("alpha processes"));
    }
    #[test]
    fn open_machines_take_the_freed_space() {
        let ms = [machine("alpha", 60), machine("beta", 60)];
        let (buf, _) = view(&ms, &mut folded_ui(&[1], false), 140, 40);
        let t = text(&buf);
        let (y, line) = row_with(&t, "▾ alpha");
        assert!(line.starts_with('╭') && line.ends_with('╮'), "full width: {line}");
        // the folded line sits above, and costs exactly one row
        assert_eq!(row_with(&t, "▸ beta").0, 0);
        assert_eq!(y, 1);
        assert!(t.lines().last().is_some_and(|l| l.starts_with('╰')), "the rest is used to the bottom");
    }
    #[test]
    fn folding_the_first_machine_makes_the_second_the_big_one() {
        let ms = [machine("alpha", 60), machine("beta", 60)];
        let (buf, _) = view(&ms, &mut folded_ui(&[0], false), 140, 40);
        let t = text(&buf);
        assert!(t.contains("▸ alpha") && !t.contains("alpha processes"));
        let (_, head) = row_with(&t, "command");
        assert!(head.contains("thr"), "the remaining machine gets the big process table: {head}");
    }
    #[test]
    fn titles_are_fold_targets() {
        let ms = [machine("alpha", 60), machine("beta", 60)];
        let mut ui = folded_ui(&[1], false);
        let (buf, _) = view(&ms, &mut ui, 140, 40);
        let t = text(&buf);
        assert_eq!(ui.hit(5, row_with(&t, "▸ beta").0), Some(Target::Fold(1)));
        assert_eq!(ui.hit(5, row_with(&t, "▾ alpha").0), Some(Target::Fold(0)));
        // inside the block it is still the block that is hit
        assert_eq!(ui.hit(5, row_with(&t, "▾ alpha").0 + 1), Some(Target::Cpu(0)));
    }
    #[test]
    fn everything_folded_and_narrow_screens_do_not_break() {
        let ms = [machine("alpha", 60), machine("beta", 60)];
        for (w, h) in [(140, 40), (80, 60), (60, 20), (20, 3), (140, 1)] {
            for which in [&[0usize, 1][..], &[0], &[1], &[]] {
                let (buf, _) = view(&ms, &mut folded_ui(which, true), w, h);
                let t = text(&buf);
                if h >= 3 && w >= 60 {
                    for i in which {
                        assert!(t.contains(["▸ alpha", "▸ beta"][*i]), "{w}x{h} {which:?}");
                    }
                }
            }
        }
    }
    #[test]
    fn folded_line_shows_trouble() {
        let mut m = machine("alpha", 3);
        let mut s = snap();
        s.t = 99_000;
        s.cpu.temp = Some(60.0);
        for g in s.gpus.iter_mut() {
            g.temp = Some(40.0);
        }
        if let Some(g) = s.gpus.first_mut() {
            g.temp = Some(97.0);
        }
        s.procs = vec![normal("ok"), zombie("z"), Proc { flags: flag::GROWING, ..normal("leak") }, Proc { flags: flag::GPU, ..normal("game") }];
        assert_eq!(hottest(&s), Some(97.0));
        assert_eq!(flagged(&s), 2, "zombie and growing count; plain GPU use does not");
        m.ingest(s);
        let (buf, _) = view(&[m], &mut folded_ui(&[0], false), 100, 10);
        let t = text(&buf);
        let (y, line) = row_with(&t, "▸ alpha");
        assert!(line.contains("97°C") && line.contains("2 flagged"), "{line}");
        let x = line[..line.find("97°C").expect("temp")].chars().count() as u16;
        assert_eq!(buf[(x, y)].fg, RED);
    }
    #[test]
    fn folded_offline_machine_says_so() {
        let m = Machine::new(MachineCfg { name: "gone".into(), addr: "test:1".into(), color: Color::Rgb(1, 2, 3), sat: 0.8, ssh: None, home_check: None, on_demand: None });
        let (buf, _) = view(&[m], &mut folded_ui(&[0], false), 100, 10);
        let t = text(&buf);
        assert!(row_with(&t, "▸ gone").1.contains("connecting"), "{t}");
    }
    #[test]
    fn folding_removes_the_machines_images() {
        let ms = [machine("alpha", 60), machine("beta", 60)];
        let mut ui = kitty_ui();
        view(&ms, &mut ui, 140, 40);
        ui.toggle_fold(1);
        let (_, out) = view(&ms, &mut ui, 140, 40);
        assert!(count(&out, b"a=d,d=I") > 5);
    }
    #[test]
    fn hint_mentions_folding() {
        let ms = [machine("alpha", 60), machine("beta", 60)];
        let (buf, _) = view(&ms, &mut Ui::default(), 140, 40);
        assert!(text(&buf).contains("title: fold · block: graph"));
    }

    #[test]
    fn activating_a_title_folds_and_a_block_opens_its_graph() {
        let mut ui = Ui::default();
        assert!(ui.activate(Some(Target::Fold(1))), "fold state changed");
        assert!(ui.is_folded(1) && ui.expanded.is_none());
        assert!(ui.activate(Some(Target::Fold(1))));
        assert!(!ui.is_folded(1));
        assert!(!ui.activate(Some(Target::Cpu(0))));
        assert_eq!(ui.expanded, Some(Target::Cpu(0)));
        // anything closes an open graph first
        assert!(!ui.activate(Some(Target::Fold(1))));
        assert!(ui.expanded.is_none() && !ui.is_folded(1));
        assert!(!ui.activate(None));
    }
    #[test]
    fn folding_drops_focus_inside_that_machine() {
        let mut ui = Ui { focus: Some(Target::Mem(1)), ..Ui::default() };
        ui.toggle_fold(1);
        assert_eq!(ui.focus, Some(Target::Fold(1)));
        let mut ui = Ui { focus: Some(Target::Mem(0)), ..Ui::default() };
        ui.toggle_fold(1);
        assert_eq!(ui.focus, Some(Target::Mem(0)));
    }

    // --- process actions (spec part 3) ---

    fn many(n: u32) -> Machine {
        let mut m = machine("alpha", 3);
        let mut s = snap();
        s.t = 99_000;
        s.procs = (0..n).map(|i| Proc { pid: 100 + i, rss: 1000, cpu: 90.0 - i as f32, ..normal(&format!("job{i:02}")) }).collect();
        m.ingest(s);
        m
    }
    fn line_of(t: &str, needle: &str) -> u16 {
        t.lines().position(|l| l.contains(needle)).unwrap_or_else(|| panic!("no line with {needle:?} in\n{t}")) as u16
    }

    #[test]
    fn the_selected_row_is_highlighted() {
        let ms = [many(5)];
        let mut ui = Ui::default();
        ui.panel(0).sel = Some(102);
        let (buf, _) = view(&ms, &mut ui, 120, 40);
        let t = text(&buf);
        assert_eq!(buf[(10, line_of(&t, "job02"))].bg, SEL);
        assert_eq!(buf[(10, line_of(&t, "job01"))].bg, BLACK);
    }
    #[test]
    fn rows_and_column_heads_are_click_targets() {
        let ms = [many(5)];
        let mut ui = Ui::default();
        let (buf, _) = view(&ms, &mut ui, 120, 40);
        let t = text(&buf);
        let at = |x: u16, y: u16| ui.proc_hits.iter().find(|(r, _, _)| r.contains(Position::new(x, y))).map(|h| h.2);
        assert_eq!(at(10, line_of(&t, "job03")), Some(procs::Hit::Row(103)));
        let head = line_of(&t, "command");
        let col = |name: &str| t.lines().nth(head as usize).and_then(|l| l.find(name)).map(|b| t.lines().nth(head as usize).unwrap()[..b].chars().count() as u16).expect("column");
        assert_eq!(at(col("cpu") + 1, head), Some(procs::Hit::Col(procs::SortBy::Cpu)));
        assert_eq!(at(col("mem") + 1, head), Some(procs::Hit::Col(procs::SortBy::Mem)));
        assert_eq!(at(col("pid") + 1, head), Some(procs::Hit::Col(procs::SortBy::Pid)));
        assert_eq!(at(col("command") + 1, head), Some(procs::Hit::Col(procs::SortBy::Name)));
    }
    #[test]
    fn the_sorted_column_is_marked_and_rows_follow() {
        let ms = [many(5)];
        let mut ui = Ui::default();
        ui.panel(0).sort = procs::SortBy::Pid;
        let (buf, _) = view(&ms, &mut ui, 120, 40);
        let t = text(&buf);
        assert!(t.contains("pid▾"), "{t}");
        assert!(!t.contains("cpu▾"));
        ui.panel(0).sort = procs::SortBy::Name;
        let (buf, _) = view(&ms, &mut ui, 120, 40);
        assert!(text(&buf).contains("command▾"));
    }
    #[test]
    fn a_filter_is_shown_and_applied() {
        let ms = [many(12)];
        let mut ui = Ui::default();
        ui.panel(0).filter = "job1".into();
        ui.panel(0).typing = true;
        let (buf, _) = view(&ms, &mut ui, 120, 40);
        let t = text(&buf);
        assert!(t.contains("/job1▏"), "{t}");
        assert!(t.contains("job10") && t.contains("job11") && !t.contains("job02"));
        assert!(t.contains("2 of 12"));
    }
    #[test]
    fn the_list_scrolls_to_the_selection() {
        let ms = [many(60)];
        let mut ui = Ui::default();
        let (buf, _) = view(&ms, &mut ui, 120, 30);
        assert!(!text(&buf).contains("job59"));
        ui.panel(0).sel = Some(159);
        ui.panel(0).sel_row = 59;
        let (buf, _) = view(&ms, &mut ui, 120, 30);
        let t = text(&buf);
        assert!(t.contains("job59") && !t.contains("job00"), "{t}");
    }
    #[test]
    fn kill_dialog_lists_signals_then_asks() {
        let ms = [many(5)];
        let mut ui = Ui::default();
        ui.modal = Some(procs::Modal::Kill { mi: 0, pid: 102, name: "job02".into(), sig: 1, stage: procs::Stage::Choose });
        let (buf, _) = view(&ms, &mut ui, 120, 40);
        let t = text(&buf);
        assert!(t.contains("signal job02 (102) on alpha"), "{t}");
        assert!(t.contains("TERM") && t.contains("KILL") && t.contains("USR2"));
        let y = line_of(&t, "KILL");
        let x = t.lines().nth(y as usize).unwrap().split("KILL").next().unwrap().chars().count() as u16;
        assert!(buf[(x, y)].modifier.contains(Modifier::REVERSED), "the chosen signal stands out");
        ui.modal = Some(procs::Modal::Kill { mi: 0, pid: 102, name: "job02".into(), sig: 1, stage: procs::Stage::Confirm });
        let (buf, _) = view(&ms, &mut ui, 120, 40);
        assert!(text(&buf).contains("send KILL to job02 (102)?  y: send · n: cancel"));
        ui.modal = Some(procs::Modal::Kill { mi: 0, pid: 102, name: "job02".into(), sig: 1, stage: procs::Stage::Done(Err("Operation not permitted".into())) });
        let (buf, _) = view(&ms, &mut ui, 120, 40);
        assert!(text(&buf).contains("not sent: Operation not permitted"));
        ui.modal = Some(procs::Modal::Kill { mi: 0, pid: 102, name: "job02".into(), sig: 1, stage: procs::Stage::Done(Ok(())) });
        let (buf, _) = view(&ms, &mut ui, 120, 40);
        assert!(text(&buf).contains("KILL sent"));
    }
    #[test]
    fn detail_shows_the_process_in_full() {
        let ms = [many(5)];
        let mut ui = Ui::default();
        ui.modal = Some(procs::Modal::Detail { mi: 0, pid: 102, full: Some(Ok("job02 --with every --argument it --was started --with".into())) });
        let (buf, _) = view(&ms, &mut ui, 120, 40);
        let t = text(&buf);
        assert!(t.contains("job02 (102) on alpha"), "{t}");
        assert!(t.contains("--was started --with"));
        for label in ["user", "state", "threads", "memory", "cpu"] {
            assert!(t.contains(label), "{label}");
        }
        assert!(t.contains("k: signal"));
        // gone meanwhile
        ui.modal = Some(procs::Modal::Detail { mi: 0, pid: 999, full: None });
        let (buf, _) = view(&ms, &mut ui, 120, 40);
        assert!(text(&buf).contains("no longer in the list"));
    }
    #[test]
    fn dialogs_fit_small_screens() {
        let ms = [many(5)];
        for (w, h) in [(40, 12), (20, 5), (8, 2)] {
            let mut ui = Ui::default();
            ui.modal = Some(procs::Modal::Kill { mi: 0, pid: 102, name: "job02".into(), sig: 0, stage: procs::Stage::Choose });
            view(&ms, &mut ui, w, h);
            ui.modal = Some(procs::Modal::Detail { mi: 0, pid: 102, full: None });
            view(&ms, &mut ui, w, h);
        }
    }
    #[test]
    fn hint_names_the_process_keys() {
        let ms = [many(5)];
        let mut ui = Ui { focus: Some(Target::Procs(0)), ..Ui::default() };
        let (buf, _) = view(&ms, &mut ui, 140, 40);
        assert!(text(&buf).contains("↑↓ select · enter: detail · k: signal · /: filter · s: sort"));
    }

    fn on_demand(name: &str) -> Machine {
        Machine::new(MachineCfg { name: name.into(), addr: "test:1".into(), color: Color::Rgb(0x66, 0xff, 0xe8), sat: 1.0, ssh: None, home_check: None, on_demand: Some("cmd".into()) })
    }

    fn sens(g: &str, n: &str, v: f32, u: &str) -> netmon_proto::Sens {
        netmon_proto::Sens { g: g.into(), n: n.into(), v, u: u.into() }
    }
    fn with_sensors(name: &str) -> Machine {
        let mut m = machine(name, 3);
        let mut s = snap();
        s.t = 9_000;
        s.sens = vec![
            sens("pw", "whole phone", 2.31, "W"),
            sens("pw", "regulators", 0.9, "W"),
            sens("pw", "display", 0.84, "W"),
            sens("pw", "CPU big", 0.4, "W"),
            sens("pw", "modem", 0.05, "W"),
            sens("psi", "CPU", 12.7, "%"),
            sens("psi", "disk", 0.2, "%"),
            sens("t", "CPU mid", 47.0, "°C"),
            sens("t", "battery", 33.2, "°C"),
            sens("thr", "GPU clock", 0.0, "%"),
            sens("thr", "charging", 25.0, "%"),
            sens("fan", "dGPU fan", 626.0, "rpm"),
            sens("misc", "battery cycles", 557.0, ""),
        ];
        m.ingest(s);
        m
    }

    #[test]
    fn the_sensors_line_sums_up_power_stalls_heat_and_throttling() {
        let ms = [with_sensors("a")];
        let mut ui = Ui::default();
        let (buf, _) = view(&ms, &mut ui, 160, 50);
        let t = text(&buf);
        let (_, line) = row_with(&t, "power");
        assert!(line.contains("2.3W") && line.contains("display 0.8W"), "{line}");
        assert!(!line.contains("regulators"), "not a consumer anyone looks for: {line}");
        assert!(line.find("throttled") < line.find("stalled"), "what is throttled survives a narrow panel: {line}");
        assert!(line.contains("stalled") && line.contains("CPU 13%"), "{line}");
        assert!(!line.contains("disk 0%"), "a pressure under 1 % is not worth a word: {line}");
        assert!(line.contains("CPU mid 47°C"), "the hottest sensor: {line}");
        assert!(line.contains("throttled") && line.contains("charging 25%") && !line.contains("GPU clock"), "{line}");
        assert!(line.contains("626 rpm"), "{line}");
        assert!(ui.hits.iter().any(|(_, t)| *t == Target::Sens(0)), "the line opens the sensors view");
    }

    #[test]
    fn a_machine_without_sensors_has_no_sensors_line() {
        let ms = [machine("a", 3)];
        let mut ui = Ui::default();
        let (buf, _) = view(&ms, &mut ui, 160, 50);
        assert!(!text(&buf).contains("stalled"));
        assert!(!ui.hits.iter().any(|(_, t)| matches!(t, Target::Sens(_))));
    }

    #[test]
    fn the_sensors_view_graphs_power_and_lists_every_reading_by_group() {
        let ms = [with_sensors("a")];
        let mut ui = Ui::default();
        ui.expanded = Some(Target::Sens(0));
        let (buf, _) = view(&ms, &mut ui, 160, 50);
        let t = text(&buf);
        assert!(t.contains("a power (W)"), "{t}");
        assert!(t.contains("a temperatures"), "{t}");
        for needle in ["power", "stalled", "temperatures", "throttling", "fans", "other", "whole phone", "modem", "0.05 W", "CPU mid", "47.0 °C", "charging", "25 %", "1 more at 0 %", "626 rpm", "battery cycles", "557"] {
            assert!(t.contains(needle), "missing {needle:?} in\n{t}");
        }
        assert!(!t.contains("GPU clock"), "what is not throttled is only counted");
        assert!(!t.contains("━ regulators"), "regulators are not graphed");
        // two columns at phone width
        let (buf, _) = view(&ms, &mut ui, 64, 60);
        let t = text(&buf);
        let (_, line) = row_with(&t, "whole phone");
        assert!(line.contains("W") && line.matches("  ").count() > 0 && fmt::width(line.trim_matches('│').trim_end()) > 34, "a second column beside it: {line}");
    }

    #[test]
    fn the_sensors_view_graphs_pressure_where_there_is_no_power() {
        let mut m = machine("a", 3);
        let mut s = snap();
        s.t = 9_000;
        s.sens = vec![sens("psi", "CPU", 12.7, "%"), sens("t", "NVMe", 55.0, "°C")];
        m.ingest(s);
        let mut ui = Ui::default();
        ui.expanded = Some(Target::Sens(0));
        let (buf, _) = view(&[m], &mut ui, 160, 50);
        let t = text(&buf);
        assert!(t.contains("a stalled work (% of time)") && !t.contains("power (W)"), "{t}");
    }

    #[test]
    fn top_rows_stay_empty_also_under_a_big_graph() {
        // on the phone the status bar covers the first rows of the terminal
        let ms = [machine("a", 5), machine("b", 5)];
        let mut ui = folded_ui(&[1], false);
        ui.top_rows = 2;
        let (buf, _) = view(&ms, &mut ui, 120, 30);
        let t = text(&buf);
        let lines: Vec<&str> = t.lines().collect();
        assert!(lines[0].trim().is_empty() && lines[1].trim().is_empty(), "{:?}", &lines[..3]);
        assert!(lines[2].contains("▸ b"), "the folded line comes right below: {}", lines[2]);
        ui.expanded = Some(Target::Cpu(0));
        let (buf, _) = view(&ms, &mut ui, 120, 30);
        let t = text(&buf);
        let lines: Vec<&str> = t.lines().collect();
        assert!(lines[0].trim().is_empty() && lines[1].trim().is_empty(), "{:?}", &lines[..3]);
        assert!(!lines[2].trim().is_empty());
    }

    #[test]
    fn folded_on_demand_machine_says_nothing_runs() {
        let ms = [machine("a", 5), on_demand("pixel")];
        let (buf, _) = view(&ms, &mut folded_ui(&[1], false), 120, 30);
        let t = text(&buf);
        let line = t.lines().find(|l| l.contains("▸ pixel")).expect("folded line");
        assert!(line.contains("not running"), "{line}");
        assert!(!line.contains("connecting") && !line.contains("never seen"), "{line}");
    }

    #[test]
    fn opened_on_demand_machine_says_it_is_starting() {
        let ms = [machine("a", 5), on_demand("pixel")];
        let (buf, _) = view(&ms, &mut folded_ui(&[], false), 140, 40);
        let t = text(&buf);
        assert!(t.contains("starting the collector"), "{t}");
    }

    #[test]
    fn battery_is_in_the_title_and_on_the_folded_line() {
        let mut m = on_demand("pixel");
        let mut s = snap();
        s.bat = Some(netmon_proto::Bat { pct: 17.0, chg: false, temp: Some(34.0), w: Some(-1.63) });
        m.ingest(s);
        let (buf, _) = view(std::slice::from_ref(&m), &mut folded_ui(&[], false), 140, 40);
        let t = text(&buf);
        assert!(t.lines().next().is_some_and(|l| l.contains("bat 17%") && l.contains("-1.6W")), "{}", t.lines().next().unwrap_or(""));
        let (buf, _) = view(std::slice::from_ref(&m), &mut folded_ui(&[0], false), 140, 40);
        assert!(text(&buf).lines().next().is_some_and(|l| l.contains("bat 17%")));
        // charging shows as such
        m.snap.as_mut().unwrap().bat = Some(netmon_proto::Bat { pct: 80.0, chg: true, temp: None, w: Some(12.4) });
        let (buf, _) = view(std::slice::from_ref(&m), &mut folded_ui(&[], false), 140, 40);
        assert!(text(&buf).lines().next().is_some_and(|l| l.contains("bat 80%") && l.contains("+12W")), "{}", text(&buf).lines().next().unwrap_or(""));
    }

    // --- big graphs: growing window, an hour of history, average + range, core heat rows ---

    #[test]
    fn the_window_grows_with_the_history() {
        assert_eq!(auto_window(0.0), 60.0);
        assert_eq!(auto_window(179.0), 60.0);
        assert_eq!(auto_window(180.0), 300.0);
        assert_eq!(auto_window(479.0), 300.0);
        assert_eq!(auto_window(480.0), 600.0);
        assert_eq!(auto_window(3600.0), 600.0, "it stays at 10 min by itself");
    }
    #[test]
    fn zoom_goes_out_to_an_hour_and_back_to_automatic() {
        assert_eq!(WINDOWS[WINDOWS.len() - 1], 3600.0);
        let mut ui = Ui::default();
        assert!(ui.is_auto());
        assert_eq!(ui.window_for(100.0), 60.0);
        assert_eq!(ui.window_for(1000.0), 600.0);
        // + and - step from what is on screen
        ui.shown_window = 600.0;
        ui.zoom(false);
        assert!(!ui.is_auto());
        assert_eq!(ui.window_for(1000.0), 1800.0);
        ui.shown_window = 1800.0;
        ui.zoom(false);
        ui.shown_window = 3600.0;
        ui.zoom(false);
        assert_eq!(ui.window_for(10.0), 3600.0, "a chosen window does not follow the history");
        ui.zoom(true);
        assert_eq!(ui.window_for(10.0), 1800.0);
        ui.auto_zoom();
        assert_eq!(ui.window_for(10.0), 60.0);
        ui.shown_window = 60.0;
        ui.zoom(true);
        assert_eq!(ui.window_for(10.0), 30.0);
        assert_eq!(window_label(3600.0), "60m");
    }
    #[test]
    fn band_columns_average_and_keep_the_peaks() {
        let now = Instant::now();
        let times: VecDeque<Instant> = (0..=60u64).rev().map(|s| now - Duration::from_secs(s)).collect();
        // flat 20 %, one spike to 100 % thirty seconds ago
        let data: VecDeque<f32> = (0..=60u64).rev().map(|s| if s == 30 { 100.0 } else { 20.0 }).collect();
        let cols = band_cols(&times, &data, now, 60.0, 100.0, 600, 5.0);
        assert_eq!(cols.len(), 600);
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        let (lo, mean, hi) = cols[300].expect("data at the spike");
        assert!(near(lo, 0.2), "{lo}");
        assert!(near(hi, 1.0), "the peak stays visible: {hi}");
        assert!(mean > 0.25 && mean < 0.5, "the average is smoothed: {mean}");
        let (lo, mean, hi) = cols[100].expect("data");
        assert!(near(lo, 0.2) && near(mean, 0.2) && near(hi, 0.2), "{lo} {mean} {hi}");
        // between two samples the line is on the way from one to the other, not a step
        let ramp: VecDeque<f32> = (0..=60u64).rev().map(|s| if s >= 30 { 0.0 } else { 100.0 }).collect();
        let cols = band_cols(&times, &ramp, now, 60.0, 100.0, 600, 0.0);
        let m = |x: usize| cols[x].expect("data").1;
        assert!(m(302) > 0.05 && m(302) < m(305) && m(305) < 0.95, "{} {}", m(302), m(305));
        assert!(cols[599].is_some(), "the newest sample reaches the right edge");
    }
    #[test]
    fn band_columns_keep_holes_and_empty_history() {
        let now = Instant::now();
        let times: VecDeque<Instant> = [50u64, 49, 48, 10, 9, 8].into_iter().map(|s| now - Duration::from_secs(s)).collect();
        let data: VecDeque<f32> = std::iter::repeat_n(50.0, 6).collect();
        let cols = band_cols(&times, &data, now, 60.0, 100.0, 600, 5.0);
        assert!(cols[110].is_some(), "at -49 s");
        assert!(cols[300].is_none(), "nothing was measured at -30 s");
        assert!(cols[0].is_none(), "nor at -60 s");
        assert!(cols[599].is_none(), "the newest sample is 8 s old: no line up to now");
        assert!(band_cols(&VecDeque::new(), &VecDeque::new(), now, 60.0, 100.0, 600, 5.0).iter().all(|c| c.is_none()));
        assert!(band_cols(&times, &data, now, 60.0, 100.0, 0, 5.0).is_empty());
    }
    #[test]
    fn the_popup_covers_the_whole_screen() {
        let ms = [machine("a", 60), machine("b", 60)];
        for mut ui in [Ui::default(), kitty_ui()] {
            ui.expanded = Some(Target::Gpu(0, 0));
            let (buf, _) = view(&ms, &mut ui, 140, 40);
            let t = text(&buf);
            assert!(!t.contains("b processes") && !t.contains("a processes"), "nothing of the main view shows:\n{t}");
            assert_eq!(popup_area(Rect::new(0, 0, 140, 40)), Rect::new(0, 0, 140, 40));
        }
    }
    #[test]
    fn the_cpu_popup_has_one_row_per_core_instead_of_twelve_lines() {
        let ms = [machine("a", 60)];
        let n = ms[0].snap.as_ref().expect("snap").cpu.cores.len();
        for kitty in [false, true] {
            let mut ui = if kitty { kitty_ui() } else { Ui::default() };
            ui.expanded = Some(Target::Cpu(0));
            let (buf, _) = view(&ms, &mut ui, 120, 50);
            let t = text(&buf);
            assert!(t.contains(" cores "), "{t}");
            let rows = t.lines().filter(|l| (0..n).any(|i| l.starts_with(&format!("│ c{i} ")) || l.starts_with(&format!("│c{i} ")))).count();
            assert_eq!(rows, n, "kitty {kitty}:\n{t}");
            assert!(t.contains("━ total"), "{t}");
            assert!(!t.contains("━ c1"), "no legend entry per core:\n{t}");
        }
    }
    #[test]
    fn the_legend_is_a_line_above_the_graph_and_the_graph_is_full_width() {
        let ms = [machine("a", 60)];
        let mut ui = kitty_ui();
        ui.expanded = Some(Target::Gpu(0, 0));
        let (buf, _) = view(&ms, &mut ui, 120, 50);
        let t = text(&buf);
        let legend = t.lines().position(|l| l.contains("━ load")).expect("legend line");
        assert!(legend <= 2, "under the title: line {legend}\n{t}");
        // the picture reaches the last column before the frame
        let row = legend as u16 + 3;
        assert!(buf[(118, row)].symbol().starts_with(kitty::PLACEHOLDER), "{:?}", buf[(118, row)].symbol());
    }
    #[test]
    fn the_popup_says_how_to_zoom_and_close() {
        let ms = [machine("a", 60)];
        let mut ui = Ui::default();
        ui.expanded = Some(Target::Mem(0));
        let t = text(&view(&ms, &mut ui, 120, 40).0);
        assert!(t.contains("1m auto"), "{t}");
        assert!(t.contains("esc"), "{t}");
        assert_eq!(ui.shown_window, 60.0);
        ui.zoom(false);
        let t = text(&view(&ms, &mut ui, 120, 40).0);
        assert!(t.contains(" 2m ") && !t.contains("auto ·"), "{t}");
    }

    /// Not a check: writes the big-graph pictures for real samples so a person can look at them.
    /// NETMON_DUMP=<dir with in.ndjson> cargo test ... dump_big_graphs -- --ignored
    #[test]
    #[ignore]
    fn dump_big_graphs() {
        let Ok(dir) = std::env::var("NETMON_DUMP") else { return };
        let text = std::fs::read_to_string(format!("{dir}/in.ndjson")).expect("in.ndjson");
        let snaps: Vec<Snapshot> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let live_t = snaps.last().expect("samples").t;
        let last = snaps.last().expect("samples").clone();
        let mut m = machine("a", 0);
        m.ingest_backlog(snaps, live_t);
        m.ingest(last);
        let p = pal(&m);
        let now = Instant::now();
        let h = &m.hist;
        for window in [60.0f32, 600.0, 3600.0] {
            let band = |k: &str, paint, fill, bold| raster::Band { cols: band_cols(&h.times, h.get(k).expect(k), now, window, 100.0, 860, smooth_s(window)), paint, fill, bold };
            let cpu = raster::bands(860, 420, &[band("cpu", strip_paint(p), true, true)]);
            std::fs::write(format!("{dir}/cpu-{window}-860x420.rgba"), cpu).expect("write");
            let rows: Vec<Vec<Option<f32>>> = (0..12).map(|i| band_cols(&h.times, h.get(&format!("core{i}")).expect("core"), now, window, 100.0, 860, 0.0).into_iter().map(|c| c.map(|c| c.2)).collect()).collect();
            std::fs::write(format!("{dir}/cores-{window}-860x240.rgba"), raster::heat_rows(860, 240, &rows, p.sat)).expect("write");
            let gpu = raster::bands(860, 420, &[band("gpu0", strip_paint(p), true, true), band("gpu0.VCN", raster::Paint::Flat(rgb8(VIOLET)), false, false)]);
            std::fs::write(format!("{dir}/gpu-{window}-860x420.rgba"), gpu).expect("write");
        }
    }

    #[test]
    fn short_windows_are_smoothed_less() {
        assert_eq!(smooth_s(60.0), 1.0);
        assert_eq!(smooth_s(300.0), 2.5);
        assert_eq!(smooth_s(600.0), 5.0);
        assert_eq!(smooth_s(3600.0), 5.0);
    }

    #[test]
    fn a_long_title_leaves_the_zoom_hint_readable() {
        let ms = [machine("a-machine-with-a-long-name", 60)];
        let mut ui = Ui::default();
        ui.expanded = Some(Target::Cpu(0));
        let t = text(&view(&ms, &mut ui, 100, 46).0);
        let top = t.lines().next().expect("a line");
        assert!(top.contains("─ 1m auto · +/- zoom · esc close "), "{top}");
    }

    #[test]
    fn folded_on_demand_machine_at_home_says_it_is_kept_running() {
        let mut pixel = on_demand("pixel");
        pixel.kept = true;
        let ms = [machine("a", 5), pixel];
        let (buf, _) = view(&ms, &mut folded_ui(&[1], false), 120, 30);
        let t = text(&buf);
        let line = t.lines().find(|l| l.contains("▸ pixel")).expect("folded line");
        assert!(line.contains("at home") && line.contains("starting"), "{line}");
        assert!(!line.contains("not running"), "{line}");
    }

    #[test]
    fn open_on_demand_machine_at_home_does_not_claim_it_stops_when_folded() {
        let mut pixel = on_demand("pixel");
        pixel.kept = true;
        let t = offline_text(&pixel);
        assert!(t.contains("at home"), "{t}");
        assert!(!t.contains("only while this panel is open"), "{t}");
    }
}
