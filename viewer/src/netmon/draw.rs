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
use super::model::{History, Machine, pct};

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Cpu(usize),
    Gpu(usize, usize),
    Mem(usize),
    NetDisk(usize),
    Procs(usize),
}

/// Graph windows for +/- zoom, seconds (the history ring is 10 min).
pub const WINDOWS: [f32; 5] = [30.0, 60.0, 120.0, 300.0, 600.0];

#[derive(Default)]
pub struct Ui {
    pub expanded: Option<Target>,
    /// Keyboard focus (Tab cycles through the clickable targets).
    pub focus: Option<Target>,
    pub hits: Vec<(Rect, Target)>,
    /// Zoom steps in from the full 10 min window (0 = 10 min).
    pub zoom_in: usize,
}

impl Ui {
    pub fn hit(&self, x: u16, y: u16) -> Option<Target> {
        self.hits.iter().find(|(r, _)| r.contains(Position::new(x, y))).map(|(_, t)| t.clone())
    }

    pub fn window(&self) -> f32 {
        WINDOWS[WINDOWS.len() - 1 - self.zoom_in.min(WINDOWS.len() - 1)]
    }

    pub fn zoom(&mut self, inward: bool) {
        if inward {
            self.zoom_in = (self.zoom_in + 1).min(WINDOWS.len() - 1);
        } else {
            self.zoom_in = self.zoom_in.saturating_sub(1);
        }
    }
}

const GREY: Color = Color::Rgb(0x5a, 0x5a, 0x5a);
const TEXT: Color = Color::Rgb(0xc8, 0xc8, 0xc8);
const SOFT: Color = Color::Rgb(0x8a, 0x8a, 0x8a);
const AMBER: Color = Color::Rgb(0xff, 0xd2, 0x3f);
const ORANGE: Color = Color::Rgb(0xff, 0x9f, 0x1a);
const VIOLET: Color = Color::Rgb(0xb4, 0x8c, 0xff);
const PINK: Color = Color::Rgb(0xff, 0x4f, 0xd8);

fn rgb(c: Color) -> (f32, f32, f32) {
    match c {
        Color::Rgb(r, g, b) => (r as f32, g as f32, b as f32),
        _ => (200.0, 200.0, 200.0),
    }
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
}

fn pal(m: &Machine) -> Pal {
    if m.online() {
        Pal { main: m.cfg.color, dim: scale(m.cfg.color, 0.55), faint: scale(m.cfg.color, 0.30), text: TEXT, soft: SOFT, online: true }
    } else {
        Pal { main: GREY, dim: scale(GREY, 0.8), faint: scale(GREY, 0.55), text: GREY, soft: scale(GREY, 0.8), online: false }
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
fn strip(buf: &mut Buffer, area: Rect, data: Option<&VecDeque<f32>>, max: f32, p: Pal) {
    if area.width == 0 || area.height == 0 {
        return;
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
                    let k = if h == 1 { 1.0 } else { 0.6 + 0.4 * (row as f32 / (h - 1) as f32) };
                    let c = if p.online { scale(p.main, k) } else { p.dim };
                    cell.set_char(char::from_u32(0x2800 + bits as u32).unwrap_or(' ')).set_fg(c);
                }
            }
        }
    }
}

/// Horizontal fill bar, left to right: empty = 0, full = 1 (eighth-cell resolution).
fn bar(buf: &mut Buffer, area: Rect, frac: f32, p: Pal) {
    const EIGHTHS: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let w = area.width as usize;
    if w == 0 || area.height == 0 {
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
        let k = 0.55 + 0.45 * (i as f32 / (w.max(2) - 1) as f32);
        let on = if p.online { scale(p.main, k) } else { p.dim };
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
    Strip(Option<&'a VecDeque<f32>>, f32),
    /// Fill bar, fraction 0..1.
    Bar(f32),
}

const LABEL_W: u16 = 5;

/// One labelled line (strip or bar, height h) with its value text. Returns its rect.
#[allow(clippy::too_many_arguments)]
fn viz_line(buf: &mut Buffer, area: Rect, label: &str, viz: Viz<'_>, rows: Vec<Parts>, p: Pal, focused: bool, vw_fixed: u16) -> Rect {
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
        Viz::Strip(data, max) => strip(buf, Rect::new(gx, area.y, gw, area.height), data, max, p),
        Viz::Bar(frac) => bar(buf, Rect::new(gx, area.y, gw, 1), frac, p),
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
    (s, Style::default().fg(p.main).add_modifier(Modifier::BOLD))
}

fn extra(s: String, p: Pal) -> (String, Style) {
    (s, Style::default().fg(p.soft))
}

fn hot(v: f32, warn: f32, s: String, p: Pal) -> (String, Style) {
    if p.online && v >= warn { (s, Style::default().fg(AMBER)) } else { extra(s, p) }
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
    2 + sh + core_rows(s.cpu.cores.len(), w.saturating_sub(2)) + gpus + 1 + mem + 1 + 1
}

fn title_line(m: &Machine, p: Pal) -> (Line<'static>, Line<'static>) {
    let name = m.cfg.name.clone();
    let mut spans = vec![ratatui::text::Span::styled(
        format!(" {name} "),
        Style::default().fg(if p.online { p.main } else { GREY }).add_modifier(Modifier::BOLD),
    )];
    let mut right = Vec::new();
    if p.online {
        if let Some(s) = &m.snap {
            spans.push(ratatui::text::Span::styled(
                format!("{} · up {} ", s.cpu.name, fmt::uptime(s.up)),
                Style::default().fg(p.dim),
            ));
            right.push(ratatui::text::Span::styled(
                format!(" collector {} {} ", fmt::pct(s.self_cpu), fmt::kib(s.self_rss)),
                Style::default().fg(p.faint),
            ));
        }
    } else {
        let when = match (m.last_seen, m.last_seen_wall) {
            (Some(t), Some(w)) => {
                let secs = t.elapsed().as_secs();
                let hm = wall_hm(w);
                format!("last seen {hm} ({} ago) · reconnecting ", fmt::ago(secs))
            }
            _ => "never seen · connecting ".into(),
        };
        spans.push(ratatui::text::Span::styled(when, Style::default().fg(GREY)));
        if let Some(e) = &m.err {
            right.push(ratatui::text::Span::styled(format!(" {} ", fmt::trunc(e, 40)), Style::default().fg(scale(GREY, 0.8))));
        }
    }
    (Line::from(spans), Line::from(right).right_aligned())
}

fn wall_hm(t: std::time::SystemTime) -> String {
    let secs = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let tt = secs as libc::time_t;
    unsafe { libc::localtime_r(&tt, &mut tm) };
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

fn block(m: &Machine, p: Pal, width: u16) -> Block<'static> {
    let (l, r) = title_line(m, p);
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
fn core_grid(buf: &mut Buffer, x: u16, y: u16, w: u16, rows_avail: u16, s: &Snapshot, hist: &History, p: Pal) -> u16 {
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
        strip(buf, Rect::new(cx + lw as u16 + 1, yy, gw, 1), hist.get(&format!("core{i}")), 100.0, p);
        let st = if p.online && *c >= 90.0 { Style::default().fg(AMBER) } else { Style::default().fg(p.main) };
        buf.set_stringn(cx + lw as u16 + 1 + gw + 1, yy, format!("{:>3.0}", c), 3, st);
    }
    rows.min(rows_avail)
}

fn draw_group(f: &mut Frame<'_>, area: Rect, mi: usize, m: &Machine, sh: u16, ui: &mut Ui) {
    let p = pal(m);
    let b = block(m, p, area.width);
    let inner = b.inner(area);
    f.render_widget(b, area);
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
        viz_line(buf, Rect::new(x, y, w, sh), "CPU", Viz::Strip(m.hist.get("cpu"), 100.0), crow, p, focus.as_ref() == Some(&t), vw);
        y += sh;
        y += core_grid(buf, x, y, w, bottom.saturating_sub(y), s, &m.hist, p);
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
        viz_line(buf, Rect::new(x, y, w, sh), "load", Viz::Strip(m.hist.get(&format!("gpu{gi}")), 100.0), rows, p, false, vw);
        y += sh;
        if let Some((frac, parts)) = vr {
            if y < bottom {
                viz_line(buf, Rect::new(x, y, w, 1), "VRAM", Viz::Bar(frac), vec![parts], p, false, vw);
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
        viz_line(buf, Rect::new(x, y, w, 1), &it.label, Viz::Bar(it.frac), vec![it.parts], p, false, vw);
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
    }
    ui.hits.extend(hits);
}

// ---------------------------------------------------------------------------
// Processes

fn gpu_sum(p: &Proc) -> (f32, f32) {
    p.gpu.iter().fold((0.0, 0.0), |(g, m), x| (g + x.gfx, m + x.media + x.ve))
}

const ABNORMAL: u32 = flag::DSTATE | flag::ZOMBIE | flag::GROWING | flag::SPIKE | flag::MEM_HOG;

fn sorted(procs: &[Proc]) -> Vec<&Proc> {
    let mut v: Vec<&Proc> = procs.iter().collect();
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
    if hint {
        b = b.title_bottom(Line::styled(" click a block: graph · +/-: zoom · esc: close · tab/enter: keys · q: quit ", Style::default().fg(scale(SOFT, 0.7))).right_aligned());
    }
    let inner = b.inner(area);
    f.render_widget(b, area);
    ui.hits.push((area, t));
    let Some(s) = &m.snap else { return };
    proc_table(f.buffer_mut(), inner, s, p, big);
}

fn proc_table(buf: &mut Buffer, inner: Rect, s: &Snapshot, p: Pal, big: bool) {
    let w = inner.width as usize;
    let show_user = w >= 96;
    let show_grow = w >= 70;
    let show_thr = big && w >= 110;
    let show_pid = w >= 52;
    let pid_w = if show_pid { 8 } else { 0 };
    // fixed columns: mark 2, pid 8, st 2, cpu 6, mem 7, gpu 5, med 5, [grow 8], [user 9], [thr 5]
    let fixed = 2 + pid_w + 2 + 6 + 7 + 5 + 5 + if show_grow { 8 } else { 0 } + if show_user { 9 } else { 0 } + if show_thr { 5 } else { 0 };
    let name_w = w.saturating_sub(fixed).max(6);
    let head = {
        let mut h = if show_pid { format!("  {:>7} {:<nw$}", "pid", "command", nw = name_w) } else { format!("  {:<nw$}", "command", nw = name_w) };
        if show_user {
            h.push_str(&format!(" {:<8}", "user"));
        }
        h.push_str(&format!(" s {:>5} {:>6} {:>4} {:>4}", "cpu", "mem", "gpu", "med"));
        if show_grow {
            h.push_str(&format!(" {:>7}", "grow/m"));
        }
        if show_thr {
            h.push_str(&format!(" {:>4}", "thr"));
        }
        h
    };
    buf.set_stringn(inner.x, inner.y, &head, w, Style::default().fg(p.dim));
    let rows = inner.height.saturating_sub(1) as usize;
    let visible = sorted(&s.procs).into_iter().filter(|pr| !(pr.rss == 0 && pr.cpu < 0.5 && pr.flags == 0));
    for (i, pr) in visible.take(rows).enumerate() {
        let y = inner.y + 1 + i as u16;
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
        let row_style = if mark.trim().is_empty() { Style::default().fg(if p.online { p.text } else { GREY }) } else { st };
        buf.set_stringn(inner.x, y, &line, w, row_style);
        if mark.trim().is_empty() && p.online && pr.cpu >= 25.0 {
            // tint the cpu column
            let off = 2 + pid_w + name_w + if show_user { 9 } else { 0 } + 3;
            buf.set_stringn(inner.x + off as u16, y, format!("{:>5}", cpu), 6, Style::default().fg(p.main));
        }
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
}

#[derive(Clone, Copy, PartialEq)]
enum GKind {
    Filled,
    Lines,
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

#[allow(clippy::too_many_arguments)]
fn tgraph(
    buf: &mut Buffer, area: Rect, title: String, hist: &History, series: &[GSeries<'_>], ymax: f32, yfmt: &dyn Fn(f32) -> String,
    window: f32, kind: GKind, p: Pal,
) {
    let b = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(p.dim))
        .title_top(Line::styled(title, Style::default().fg(p.main).add_modifier(Modifier::BOLD)))
        .title_top(Line::styled(format!(" {} · +/- zoom ", window_label(window)), Style::default().fg(p.dim)).right_aligned());
    let inner = b.inner(area);
    b.render(area, buf);
    if inner.width < 12 || inner.height < 3 {
        return;
    }
    let ymax = if ymax > 0.0 { ymax } else { 1.0 };
    let ylabels = [yfmt(ymax), yfmt(ymax / 2.0), yfmt(0.0)];
    let ylw = ylabels.iter().map(|s| fmt::width(s)).max().unwrap_or(0) as u16 + 1;
    // legend column on the right when there is room
    let lw = series.iter().map(|s| 2 + fmt::width(&s.name) + 1 + fmt::width(&s.val)).max().unwrap_or(0) as u16 + 2;
    let lw = if inner.width >= lw + ylw + 24 { lw } else { 0 };
    let plot = Rect::new(inner.x + ylw, inner.y, inner.width - ylw - lw, inner.height - 1);
    let (pw, ph) = (plot.width as usize, plot.height as usize);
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
    // braille grid: (bits, colour, bold) per cell, row 0 = top
    let mut grid: Vec<(u8, Color, bool)> = vec![(0, Color::Reset, false); pw * ph];
    let levels = ph * 4;
    let now = Instant::now();
    let dcols = pw * 2;
    let order: Vec<usize> = match kind {
        GKind::Filled => (0..series.len()).collect(),
        // lines: the first series (e.g. the total) is drawn last = on top
        GKind::Lines => (0..series.len()).rev().collect(),
    };
    let empty = VecDeque::new();
    for si in order {
        let s = &series[si];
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
    // legend
    if lw > 0 {
        let lx = plot.x + plot.width + 2;
        for (k, s) in series.iter().enumerate() {
            if k >= inner.height as usize {
                break;
            }
            let y = inner.y + k as u16;
            let c = if p.online { s.color } else { p.dim };
            let mut name_st = Style::default().fg(p.soft);
            let mut val_st = Style::default().fg(c);
            if s.bold {
                name_st = Style::default().fg(c).add_modifier(Modifier::BOLD);
                val_st = val_st.add_modifier(Modifier::BOLD);
            }
            buf.set_stringn(lx, y, "━", 1, Style::default().fg(c));
            let (nx, _) = buf.set_stringn(lx + 2, y, &s.name, (lw - 2) as usize, name_st);
            buf.set_stringn(nx + 1, y, &s.val, (lx + lw).saturating_sub(nx + 1) as usize, val_st);
        }
    }
}

const PALETTE2: [Color; 6] = [VIOLET, AMBER, ORANGE, Color::Rgb(0x7f, 0xd8, 0xff), Color::Rgb(0xa0, 0xa0, 0xa0), PINK];

/// n distinct bright colours around the hue wheel (per-core lines).
fn wheel(i: usize, n: usize) -> Color {
    let h = (i as f32 / n.max(1) as f32) * 6.0;
    let x = 1.0 - ((h % 2.0) - 1.0).abs();
    let (r, g, b) = match h as u32 {
        0 => (1.0, x, 0.0),
        1 => (x, 1.0, 0.0),
        2 => (0.0, 1.0, x),
        3 => (0.0, x, 1.0),
        4 => (x, 0.0, 1.0),
        _ => (1.0, 0.0, x),
    };
    // pastel: mix with white
    let f = |c: f32| ((0.35 + 0.65 * c) * 255.0) as u8;
    Color::Rgb(f(r), f(g), f(b))
}

fn pct_fmt(v: f32) -> String {
    format!("{v:.0}%")
}

fn max_of(d: Option<&VecDeque<f32>>) -> f32 {
    d.map_or(0.0, |d| d.iter().copied().fold(0.0, f32::max))
}

fn popup_area(full: Rect) -> Rect {
    let w = (full.width as u32 * 94 / 100) as u16;
    let h = (full.height as u32 * 92 / 100) as u16;
    Rect::new(full.x + (full.width - w) / 2, full.y + (full.height - h) / 2, w.max(20).min(full.width), h.max(8).min(full.height))
}

/// Split off `bottom_h` rows at the bottom.
fn split(area: Rect, bottom_h: u16) -> (Rect, Rect) {
    let gh = area.height.saturating_sub(bottom_h);
    (Rect::new(area.x, area.y, area.width, gh), Rect::new(area.x, area.y + gh, area.width, area.height - gh))
}

pub fn draw_expanded(f: &mut Frame<'_>, ms: &[Machine], t: &Target, window: f32) {
    let area = popup_area(f.area());
    f.render_widget(Clear, area);
    let mi = match t {
        Target::Cpu(m) | Target::Gpu(m, _) | Target::Mem(m) | Target::NetDisk(m) | Target::Procs(m) => *m,
    };
    let m = &ms[mi];
    let p = pal(m);
    let Some(s) = &m.snap else { return };
    let h = &m.hist;
    let name = &m.cfg.name;
    let detail_h = |want: u16| want.min(area.height / 3);
    match t {
        Target::Cpu(_) => {
            let n = s.cpu.cores.len();
            let has_temp = h.get("cpu.temp").is_some();
            let th = if has_temp { (area.height / 4).clamp(5, 10).min(area.height / 2) } else { 0 };
            let (ga, ta) = split(area, th);
            let mut series = vec![GSeries { name: "total".into(), data: h.get("cpu"), color: p.main, bold: true, val: fmt::pct(s.cpu.tot) }];
            for (i, c) in s.cpu.cores.iter().enumerate() {
                let mhz = s.cpu.mhz.get(i).map(|m| format!(" {:.1}G", *m as f32 / 1000.0)).unwrap_or_default();
                series.push(GSeries {
                    name: format!("c{i:<2}"),
                    data: h.get(&format!("core{i}")),
                    color: wheel(i, n),
                    bold: false,
                    val: format!("{:>3.0}%{mhz}", c),
                });
            }
            let mut title = format!(" {name} CPU · {} · {n} threads", s.cpu.name);
            let mhz = avg_mhz(s);
            if mhz > 0 {
                title.push_str(&format!(" · {} avg", fmt::mhz(mhz)));
            }
            if let Some(w) = s.cpu.pw {
                title.push_str(&format!(" · {w:.0}W"));
            }
            title.push_str(&format!(" · load {:.1} {:.1} {:.1} ", s.load[0], s.load[1], s.load[2]));
            tgraph(f.buffer_mut(), ga, title, h, &series, 100.0, &pct_fmt, window, GKind::Lines, p);
            if has_temp {
                let tmax = max_of(h.get("cpu.temp")).max(100.0);
                let tv = s.cpu.temp.map_or("--".into(), |t| format!("{t:.0}°C"));
                let ts = [GSeries { name: "temp".into(), data: h.get("cpu.temp"), color: AMBER, bold: false, val: tv }];
                tgraph(f.buffer_mut(), ta, " CPU temperature ".into(), h, &ts, tmax, &|v| format!("{v:.0}°C"), window, GKind::Filled, p);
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
            let mut series = vec![GSeries { name: "load".into(), data: h.get(&format!("gpu{gi}")), color: p.main, bold: true, val: g.use_.map_or("--".into(), fmt::pct) }];
            for (k, (e, v)) in g.eng.iter().enumerate() {
                series.push(GSeries { name: e.clone(), data: h.get(&format!("gpu{gi}.{e}")), color: PALETTE2[k % PALETTE2.len()], bold: false, val: fmt::pct(*v) });
            }
            let title = format!(" {name} {} · {} · {} ", g.kind, g.name, g.pci);
            tgraph(f.buffer_mut(), ga, title, h, &series, 100.0, &pct_fmt, window, GKind::Filled, p);
            // VRAM (own graph)
            if let (Some(u), Some(tot)) = (g.vram_used, g.vram_total) {
                let mut vs = vec![GSeries {
                    name: "VRAM".into(),
                    data: h.get(&format!("gpu{gi}.vram")),
                    color: p.main,
                    bold: true,
                    val: format!("{} {}/{}", fmt::pct(pct(u, tot)), fmt::kib(u), fmt::kib(tot)),
                }];
                if let (Some(gu), Some(gt)) = (g.gtt_used, g.gtt_total) {
                    vs.push(GSeries { name: "GTT".into(), data: h.get(&format!("gpu{gi}.gtt")), color: VIOLET, bold: false, val: format!("{} {}/{}", fmt::pct(pct(gu, gt)), fmt::kib(gu), fmt::kib(gt)) });
                }
                tgraph(f.buffer_mut(), va, " VRAM ".into(), h, &vs, 100.0, &pct_fmt, window, GKind::Filled, p);
            } else if let Some(u) = g.sys_used {
                let key = format!("gpu{gi}.vram_kib");
                let ymax = (max_of(h.get(&key)) * 1.25).max(64.0 * 1024.0);
                let vs = [GSeries { name: "client mem".into(), data: h.get(&key), color: p.main, bold: true, val: format!("{} (shared RAM)", fmt::kib(u)) }];
                tgraph(f.buffer_mut(), va, " VRAM · client memory in shared RAM ".into(), h, &vs, ymax, &|v| fmt::kib(v as u64), window, GKind::Filled, p);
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
                })
                .collect();
            tgraph(f.buffer_mut(), ga, format!(" {name} memory (% of each pool; zram = stored / disksize, zswap = % of RAM) "), h, &series, 100.0, &pct_fmt, window, GKind::Filled, p);
            let b = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(Style::default().fg(p.faint));
            let inner = b.inner(da);
            f.render_widget(b, da);
            let buf = f.buffer_mut();
            for (k, it) in items.into_iter().enumerate() {
                if k as u16 >= inner.height {
                    break;
                }
                viz_line(buf, Rect::new(inner.x, inner.y + k as u16, inner.width, 1), &it.label, Viz::Bar(it.frac), vec![it.parts], p, false, 0);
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
                })
                .collect();
            tgraph(f.buffer_mut(), ga, format!(" {name} network + disks "), h, &series, maxv, &|v| format!("{}/s", fmt::rate(v as u64)), window, GKind::Filled, p);
            let b = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(Style::default().fg(p.faint));
            let inner = b.inner(da);
            f.render_widget(b, da);
            let buf = f.buffer_mut();
            netdisk_parts(s, p).fit(inner.width as usize).draw(buf, inner.x, inner.y, inner.width);
        }
        Target::Procs(_) => {
            let b = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(p.dim))
                .title_top(Line::styled(format!(" {name} processes · {} total · top {} sent ", s.np, s.procs.len()), Style::default().fg(p.main).add_modifier(Modifier::BOLD)))
                .title_top(Line::styled(" Esc to go back ", Style::default().fg(p.main)).right_aligned())
                .title_bottom(Line::styled(" ! cpu hog  M mem hog  ▲ growing  ↑ spike  ● GPU  ◆ media  D/Z ", Style::default().fg(p.dim)));
            let inner = b.inner(area);
            f.render_widget(b, area);
            proc_table(f.buffer_mut(), inner, s, p, true);
        }
    }
}

// ---------------------------------------------------------------------------

pub fn draw(f: &mut Frame<'_>, ms: &[Machine], ui: &mut Ui) {
    let full = f.area();
    ui.hits.clear();
    let n = ms.len().max(1) as u16;
    // Side by side when wide, or when stacking would leave too few process rows.
    let stacked_need: u16 = ms.iter().map(|m| group_rows(m.snap.as_ref(), 1, full.width)).sum();
    let wide = n > 1 && (full.width >= 100 || (full.width >= 72 && full.height < stacked_need + 14));
    if wide {
        // columns: the first machine (big) gets 3 parts, the others 2
        let total_w = 3 + 2 * (n - 1);
        let mut widths = Vec::with_capacity(ms.len());
        let mut used = 0;
        for i in 0..ms.len() {
            let w = if i + 1 == ms.len() { full.width - used } else { full.width * if i == 0 { 3 } else { 2 } / total_w };
            widths.push(w);
            used += w;
        }
        let rows2: u16 = ms.iter().zip(&widths).map(|(m, w)| group_rows(m.snap.as_ref(), 2, *w)).max().unwrap_or(4);
        let sh = if full.height >= rows2 + 12 { 2 } else { 1 };
        let top_h = ms.iter().zip(&widths).map(|(m, w)| group_rows(m.snap.as_ref(), sh, *w)).max().unwrap_or(4).min(full.height);
        let mut x = full.x;
        for (i, m) in ms.iter().enumerate() {
            let w = widths[i];
            let col = Rect::new(x, full.y, w, full.height);
            let top = Rect::new(col.x, col.y, col.width, top_h);
            draw_group(f, top, i, m, sh, ui);
            let pr = Rect::new(col.x, col.y + top_h, col.width, col.height.saturating_sub(top_h));
            if pr.height >= 3 {
                draw_procs(f, pr, i, m, i == 0, ui, i + 1 == ms.len());
            }
            x += w;
        }
    } else {
        // stacked: all groups, then process panels (first machine gets 2/3 of the rest)
        let need2: u16 = ms.iter().map(|m| group_rows(m.snap.as_ref(), 2, full.width)).sum();
        let sh = if full.height >= need2 + 16 { 2 } else { 1 };
        let mut y = full.y;
        for (i, m) in ms.iter().enumerate() {
            let h = group_rows(m.snap.as_ref(), sh, full.width).min((full.y + full.height).saturating_sub(y));
            if h == 0 {
                break;
            }
            draw_group(f, Rect::new(full.x, y, full.width, h), i, m, sh, ui);
            y += h;
        }
        let rest = (full.y + full.height).saturating_sub(y);
        if rest >= 3 {
            let big = if ms.len() > 1 { (rest * 2 / 3).max(3) } else { rest };
            draw_procs(f, Rect::new(full.x, y, full.width, big), 0, &ms[0], true, ui, ms.len() == 1);
            let mut yy = y + big;
            let others = ms.len().saturating_sub(1) as u16;
            for (i, m) in ms.iter().enumerate().skip(1) {
                let h = if i + 1 == ms.len() { (full.y + full.height).saturating_sub(yy) } else { (rest - big) / others };
                if h >= 3 {
                    draw_procs(f, Rect::new(full.x, yy, full.width, h), i, m, false, ui, i + 1 == ms.len());
                }
                yy += h;
            }
        }
    }
    if let Some(t) = ui.expanded.clone() {
        draw_expanded(f, ms, &t, ui.window());
    }
}
