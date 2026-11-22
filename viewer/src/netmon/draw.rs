//! netmon layout: per machine a colour-coded group of thin history strips
//! (CPU, each GPU, every memory kind), a net/disk line, and its own process
//! panel. Clicking a strip opens a full graph (bottom's TimeGraph) as a popup.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::time::Instant;

use netmon_proto::{Gpu, Proc, Snapshot, flag};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Constraint, Position, Rect},
    style::{Color, Modifier, Style},
    symbols::Marker,
    text::Line,
    widgets::{Block, BorderType, Borders, Clear},
};
use timeless::data::ChunkedData;

use super::fmt;
use super::model::{Machine, pct};
use crate::canvas::components::time_series::{
    AxisBound, ChartScaling, GraphData, LegendConstraints, LegendPosition, TimeGraph,
};

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Cpu(usize),
    Gpu(usize, usize),
    Mem(usize),
    NetDisk(usize),
    Procs(usize),
}

#[derive(Default)]
pub struct Ui {
    pub expanded: Option<Target>,
    /// Keyboard focus (Tab cycles through the clickable targets).
    pub focus: Option<Target>,
    pub hits: Vec<(Rect, Target)>,
}

impl Ui {
    pub fn hit(&self, x: u16, y: u16) -> Option<Target> {
        self.hits.iter().find(|(r, _)| r.contains(Position::new(x, y))).map(|(_, t)| t.clone())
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
    Color::Rgb((r * k) as u8, (g * k) as u8, (b * k) as u8)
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

/// One labelled strip line (height h). Returns its rect for hit-testing.
#[allow(clippy::too_many_arguments)]
fn strip_line(
    buf: &mut Buffer, area: Rect, label: &str, data: Option<&VecDeque<f32>>, max: f32, rows: Vec<Parts>, p: Pal,
    focused: bool, vw_fixed: u16,
) -> Rect {
    let lw = 5u16.min(area.width);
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
    strip(buf, Rect::new(gx, area.y, gw, area.height), data, max, p);
    let vx = gx + gw + 1;
    for (i, r) in rows.iter().enumerate().take(area.height as usize) {
        r.draw(buf, vx, area.y + i as u16, vw);
    }
    area
}

/// Common value-column width for a set of strips, so their graphs line up.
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

// ---------------------------------------------------------------------------
// Machine group

fn cpu_rows(s: &Snapshot, p: Pal, h: u16) -> Vec<Parts> {
    let avg_mhz = if s.cpu.mhz.is_empty() { 0 } else { s.cpu.mhz.iter().map(|m| *m as u64).sum::<u64>() / s.cpu.mhz.len() as u64 };
    let mut a = vec![main_val(fmt::pct(s.cpu.tot), p)];
    let mut b = Vec::new();
    if avg_mhz > 0 {
        a.push(extra(fmt::mhz(avg_mhz as u32), p));
    }
    if let Some(t) = s.cpu.temp {
        a.push(hot(t, 85.0, format!("{t:.0}°C"), p));
    }
    if let Some(w) = s.cpu.pw {
        a.push(extra(format!("{w:.0}W"), p));
    }
    b.push(extra(format!("load {:.1} {:.1} {:.1}", s.load[0], s.load[1], s.load[2]), p));
    if h >= 2 { vec![Parts(a), Parts(b)] } else { vec![Parts(a)] }
}

fn gpu_rows(g: &Gpu, p: Pal, h: u16) -> Vec<Parts> {
    let mut a = vec![main_val(g.use_.map_or("--".into(), fmt::pct), p)];
    let mut eng = Vec::new();
    for (e, v) in &g.eng {
        let st = if p.online && *v >= 1.0 { Style::default().fg(VIOLET).add_modifier(Modifier::BOLD) } else { Style::default().fg(p.soft) };
        eng.push((format!("{e} {}", fmt::pct(*v)), st));
    }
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
        let mut b = vec![(fmt::trunc(&g.name, 12), Style::default().fg(p.dim))];
        b.extend(eng);
        vec![Parts(a), Parts(b)]
    } else {
        a.extend(eng);
        a.extend(info);
        vec![Parts(a)]
    }
}

struct MemItem {
    label: String,
    key: String,
    max: f32,
    parts: Parts,
}

fn mem_items(s: &Snapshot, p: Pal) -> Vec<MemItem> {
    let m = &s.mem;
    let mut v = Vec::new();
    v.push(MemItem {
        label: "RAM".into(),
        key: "mem.ram".into(),
        max: 100.0,
        parts: Parts(vec![
            main_val(fmt::pct(pct(m.used, m.total)), p),
            extra(format!("{}/{}", fmt::kib(m.used), fmt::kib(m.total)), p),
            extra(format!("avail {}", fmt::kib(m.avail)), p),
        ]),
    });
    if let Some(z) = &m.zram {
        let ratio = if z.compr > 0 { z.orig as f32 / z.compr as f32 } else { 0.0 };
        v.push(MemItem {
            label: "zram".into(),
            key: "mem.zram".into(),
            max: 100.0,
            parts: Parts(vec![
                main_val(fmt::kib(z.used), p),
                extra(format!("{}→{}", fmt::kib(z.orig), fmt::kib(z.compr)), p),
                extra(if ratio > 0.0 { format!("x{ratio:.1}") } else { String::new() }, p),
            ]),
        });
    }
    if let Some((pool, stored)) = m.zswap {
        v.push(MemItem {
            label: "zswp".into(),
            key: "mem.zswap".into(),
            max: 100.0,
            parts: Parts(vec![main_val(fmt::kib(pool), p), extra(format!("{}→{}", fmt::kib(stored), fmt::kib(pool)), p)]),
        });
    }
    if m.swap_total > 0 {
        v.push(MemItem {
            label: "swap".into(),
            key: "mem.swap".into(),
            max: 100.0,
            parts: Parts(vec![
                main_val(fmt::pct(pct(m.swap_used, m.swap_total)), p),
                extra(format!("{}/{}", fmt::kib(m.swap_used), fmt::kib(m.swap_total)), p),
            ]),
        });
    }
    for (i, g) in s.gpus.iter().enumerate() {
        let short = short_gpu(g);
        if let (Some(u), Some(t)) = (g.vram_used, g.vram_total) {
            let mut parts = vec![main_val(fmt::pct(pct(u, t)), p), extra(format!("{}/{}", fmt::kib(u), fmt::kib(t)), p)];
            if let Some(gu) = g.gtt_used {
                parts.push(extra(format!("gtt {}", fmt::kib(gu)), p));
            }
            v.push(MemItem { label: format!("v{short}"), key: format!("gpu{i}.vram"), max: 100.0, parts: Parts(parts) });
        } else if let Some(u) = g.sys_used {
            v.push(MemItem {
                label: format!("v{short}"),
                key: format!("gpu{i}.vram"),
                max: 100.0,
                parts: Parts(vec![main_val(fmt::kib(u), p), extra("shared RAM".into(), p)]),
            });
        }
    }
    v
}

/// "RX 9060 XT" -> "9060", "Radeon 760M" -> "760M", "UHD 630" -> "630"
fn short_gpu(g: &Gpu) -> String {
    g.name
        .split_whitespace()
        .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .unwrap_or(&g.kind)
        .chars()
        .take(4)
        .collect()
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

/// Rows a machine's top group needs with strip height `sh`.
fn group_rows(s: Option<&Snapshot>, sh: u16) -> u16 {
    let Some(s) = s else { return 4 };
    let mem = 1 + s.mem.zram.is_some() as u16 + s.mem.zswap.is_some() as u16 + (s.mem.swap_total > 0) as u16
        + s.gpus.iter().filter(|g| g.vram_total.is_some() || g.sys_used.is_some()).count() as u16;
    // borders + strips + "memory" divider + mem strips + divider + net/disk line
    2 + sh * (1 + s.gpus.len() as u16) + 1 + mem + 1 + 1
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

fn divider(buf: &mut Buffer, x: u16, y: u16, w: u16, label: &str, p: Pal) {
    let line: String = "╌".repeat(w as usize);
    buf.set_stringn(x, y, &line, w as usize, Style::default().fg(p.faint));
    if !label.is_empty() {
        buf.set_stringn(x + 1, y, format!(" {label} "), w.saturating_sub(1) as usize, Style::default().fg(p.dim));
    }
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
    // CPU
    let crow = cpu_rows(s, p, sh);
    let grows: Vec<Vec<Parts>> = s.gpus.iter().map(|g| gpu_rows(g, p, sh)).collect();
    let items = mem_items(s, p);
    let item_rows: Vec<Vec<Parts>> = items.iter().map(|it| vec![Parts(it.parts.0.clone())]).collect();
    let mut all: Vec<&Vec<Parts>> = vec![&crow];
    all.extend(grows.iter());
    all.extend(item_rows.iter());
    let vw = value_width(&all, w);
    let mut grows = grows.into_iter();
    if y + sh <= bottom {
        let t = Target::Cpu(mi);
        let r = strip_line(buf, Rect::new(x, y, w, sh), "CPU", m.hist.get("cpu"), 100.0, crow, p, focus.as_ref() == Some(&t), vw);
        hits.push((r, t));
        y += sh;
    }
    for (gi, g) in s.gpus.iter().enumerate() {
        if y + sh > bottom {
            break;
        }
        let t = Target::Gpu(mi, gi);
        let key = format!("gpu{gi}");
        let rows = grows.next().unwrap_or_default();
        let r = strip_line(buf, Rect::new(x, y, w, sh), &g.kind, m.hist.get(&key), 100.0, rows, p, focus.as_ref() == Some(&t), vw);
        hits.push((r, t));
        y += sh;
    }
    // memory field
    if y < bottom {
        divider(buf, x, y, w, "memory", p);
        y += 1;
    }
    let mem_top = y;
    let t = Target::Mem(mi);
    let mfocus = focus.as_ref() == Some(&t);
    for it in items {
        if y >= bottom {
            break;
        }
        strip_line(buf, Rect::new(x, y, w, 1), &it.label, m.hist.get(&it.key), it.max, vec![it.parts], p, mfocus && y == mem_top, vw);
        y += 1;
    }
    if y > mem_top {
        hits.push((Rect::new(x, mem_top, w, y - mem_top), t));
    }
    if y < bottom {
        divider(buf, x, y, w, "", p);
        y += 1;
    }
    if y < bottom {
        let t = Target::NetDisk(mi);
        let st = if focus.as_ref() == Some(&t) { Modifier::REVERSED } else { Modifier::empty() };
        let parts = netdisk_parts(s, p).fit(w as usize);
        if !st.is_empty() {
            buf.set_style(Rect::new(x, y, 4, 1), Style::default().add_modifier(st));
        }
        parts.draw(buf, x, y, w);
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
        b = b.title_bottom(Line::styled(" click a strip: graph · esc: close · tab/enter: keys · q: quit ", Style::default().fg(scale(SOFT, 0.7))).right_aligned());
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
// Expanded views (popup)

fn chunked(d: Option<&VecDeque<f32>>, n: usize) -> ChunkedData<f64> {
    let mut c = ChunkedData::default();
    if let Some(d) = d {
        let skip = d.len().saturating_sub(n);
        for v in d.iter().skip(skip) {
            c.push(*v as f64);
        }
    }
    c
}

struct Series {
    name: String,
    data: ChunkedData<f64>,
    color: Color,
}

fn graph(f: &mut Frame<'_>, area: Rect, title: String, times: &[Instant], series: &[Series], ymax: f64, ylabels: &[Cow<'_, str>], p: Pal) {
    let x_min = -(times.len().saturating_sub(1).max(30) as f64) * 1000.0;
    let tg = TimeGraph {
        x_min,
        hide_x_labels: false,
        y_bounds: AxisBound::Max(ymax),
        y_labels: ylabels,
        graph_style: Style::default().fg(p.dim),
        general_widget_style: Style::default(),
        border_style: Style::default().fg(p.dim),
        border_type: BorderType::Rounded,
        title: title.into(),
        is_selected: false,
        is_expanded: true,
        title_style: Style::default().fg(p.main).add_modifier(Modifier::BOLD),
        legend_position: Some(LegendPosition::TopLeft),
        legend_constraints: Some(LegendConstraints { width: Constraint::Percentage(50), height: Constraint::Percentage(80) }),
        marker: Marker::Braille,
        scaling: ChartScaling::Linear,
    };
    let data = series
        .iter()
        .map(|s| GraphData::default().time(times).values(&s.data).style(Style::default().fg(s.color)).name(Cow::Owned(s.name.clone())))
        .collect();
    tg.draw(f, area, data);
}

const PALETTE2: [Color; 6] = [VIOLET, AMBER, ORANGE, Color::Rgb(0x7f, 0xd8, 0xff), Color::Rgb(0xa0, 0xa0, 0xa0), PINK];

fn pct_labels() -> Vec<Cow<'static, str>> {
    vec!["0%".into(), "50%".into(), "100%".into()]
}

fn popup_area(full: Rect) -> Rect {
    let w = (full.width as u32 * 94 / 100) as u16;
    let h = (full.height as u32 * 92 / 100) as u16;
    Rect::new(full.x + (full.width - w) / 2, full.y + (full.height - h) / 2, w.max(20).min(full.width), h.max(8).min(full.height))
}

pub fn draw_expanded(f: &mut Frame<'_>, ms: &[Machine], t: &Target) {
    let area = popup_area(f.area());
    f.render_widget(Clear, area);
    let mi = match t {
        Target::Cpu(m) | Target::Gpu(m, _) | Target::Mem(m) | Target::NetDisk(m) | Target::Procs(m) => *m,
    };
    let m = &ms[mi];
    let p = pal(m);
    let Some(s) = &m.snap else { return };
    let times: Vec<Instant> = m.hist.times.iter().copied().collect();
    let n = times.len();
    let name = &m.cfg.name;
    // split: graph on top, details below
    let detail_h = |want: u16| want.min(area.height / 2);
    match t {
        Target::Cpu(_) => {
            let cores = s.cpu.cores.len() as u16;
            let cols = if area.width >= 100 { 3 } else if area.width >= 60 { 2 } else { 1 };
            let dh = detail_h(cores.div_ceil(cols) + 2);
            let (ga, da) = split(area, dh);
            let mut series = vec![Series { name: "total".into(), data: chunked(m.hist.get("cpu"), n), color: p.main }];
            if m.hist.get("cpu.temp").is_some() {
                series.push(Series { name: "temp °C".into(), data: chunked(m.hist.get("cpu.temp"), n), color: AMBER });
            }
            let title = format!(" {name} CPU · {} · {} cores ", s.cpu.name, cores);
            graph(f, ga, title, &times, &series, 100.5, &pct_labels(), p);
            let b = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(Style::default().fg(p.faint)).title_top(Line::styled(" per core ", Style::default().fg(p.dim)));
            let inner = b.inner(da);
            f.render_widget(b, da);
            let buf = f.buffer_mut();
            let cw = inner.width / cols;
            for (i, c) in s.cpu.cores.iter().enumerate() {
                let (col, row) = (i as u16 / cores.div_ceil(cols), i as u16 % cores.div_ceil(cols));
                if row >= inner.height {
                    continue;
                }
                let r = Rect::new(inner.x + col * cw, inner.y + row, cw.saturating_sub(1), 1);
                let mut parts = vec![main_val(fmt::pct(*c), p)];
                if let Some(mz) = s.cpu.mhz.get(i) {
                    parts.push(extra(fmt::mhz(*mz), p));
                }
                strip_line(buf, r, &format!("c{i}"), m.hist.get(&format!("core{i}")), 100.0, vec![Parts(parts)], p, false, 0);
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
            let dh = detail_h(4 + users.len().min(12) as u16 + 1);
            let (ga, da) = split(area, dh);
            let mut series = vec![Series { name: "use".into(), data: chunked(m.hist.get(&format!("gpu{gi}")), n), color: p.main }];
            for (k, (e, _)) in g.eng.iter().enumerate() {
                series.push(Series { name: e.clone(), data: chunked(m.hist.get(&format!("gpu{gi}.{e}")), n), color: PALETTE2[k % PALETTE2.len()] });
            }
            if m.hist.get(&format!("gpu{gi}.vram")).is_some() {
                series.push(Series { name: "mem".into(), data: chunked(m.hist.get(&format!("gpu{gi}.vram")), n), color: Color::Rgb(0xa0, 0xa0, 0xa0) });
            }
            let title = format!(" {name} {} · {} · {} ", g.kind, g.name, g.pci);
            graph(f, ga, title, &times, &series, 100.5, &pct_labels(), p);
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
            let series: Vec<Series> = items
                .iter()
                .enumerate()
                .map(|(k, it)| Series {
                    name: it.label.clone(),
                    data: chunked(m.hist.get(&it.key), n),
                    color: if k == 0 { p.main } else { PALETTE2[(k - 1) % PALETTE2.len()] },
                })
                .collect();
            graph(f, ga, format!(" {name} memory (% of each pool; zram/zswap = % of RAM) "), &times, &series, 100.5, &pct_labels(), p);
            let b = Block::default().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(Style::default().fg(p.faint));
            let inner = b.inner(da);
            f.render_widget(b, da);
            let buf = f.buffer_mut();
            for (k, it) in items.into_iter().enumerate() {
                if k as u16 >= inner.height {
                    break;
                }
                strip_line(buf, Rect::new(inner.x, inner.y + k as u16, inner.width, 1), &it.label, m.hist.get(&it.key), it.max, vec![it.parts], p, false, 0);
            }
        }
        Target::NetDisk(_) => {
            let keys = [("net ↓", "net.rx"), ("net ↑", "net.tx"), ("disk r", "disk.rd"), ("disk w", "disk.wr")];
            let maxv = keys.iter().filter_map(|(_, k)| m.hist.get(k)).flat_map(|d| d.iter().copied()).fold(1.0f32, f32::max) as f64 * 1.1;
            let (ga, da) = split(area, detail_h(3 + s.disk.mounts.len() as u16));
            let series: Vec<Series> = keys
                .iter()
                .enumerate()
                .map(|(k, (lbl, key))| Series { name: lbl.to_string(), data: chunked(m.hist.get(key), n), color: if k == 0 { p.main } else { PALETTE2[(k - 1) % PALETTE2.len()] } })
                .collect();
            let labels: Vec<Cow<'_, str>> = vec!["0".into(), fmt::rate((maxv / 2.0) as u64).into(), format!("{}/s", fmt::rate(maxv as u64)).into()];
            graph(f, ga, format!(" {name} network + disks "), &times, &series, maxv, &labels, p);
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

fn split(area: Rect, bottom_h: u16) -> (Rect, Rect) {
    let gh = area.height.saturating_sub(bottom_h);
    (Rect::new(area.x, area.y, area.width, gh), Rect::new(area.x, area.y + gh, area.width, area.height - gh))
}

// ---------------------------------------------------------------------------

pub fn draw(f: &mut Frame<'_>, ms: &[Machine], ui: &mut Ui) {
    let full = f.area();
    ui.hits.clear();
    let n = ms.len().max(1) as u16;
    // Side by side when wide, or when stacking would leave too few process rows.
    let stacked_need: u16 = ms.iter().map(|m| group_rows(m.snap.as_ref(), 1)).sum();
    let wide = n > 1 && (full.width >= 100 || (full.width >= 72 && full.height < stacked_need + 14));
    if wide {
        // columns: the first machine (big) gets 3 parts, the others 2
        let total_w = 3 + 2 * (n - 1);
        let mut x = full.x;
        let rows2: u16 = ms.iter().map(|m| group_rows(m.snap.as_ref(), 2)).max().unwrap_or(4);
        let sh = if full.height >= rows2 + 12 { 2 } else { 1 };
        let top_h = ms.iter().map(|m| group_rows(m.snap.as_ref(), sh)).max().unwrap_or(4).min(full.height);
        for (i, m) in ms.iter().enumerate() {
            let w = if i + 1 == ms.len() { full.x + full.width - x } else { full.width * if i == 0 { 3 } else { 2 } / total_w };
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
        let need2: u16 = ms.iter().map(|m| group_rows(m.snap.as_ref(), 2)).sum();
        let sh = if full.height >= need2 + 16 { 2 } else { 1 };
        let mut y = full.y;
        for (i, m) in ms.iter().enumerate() {
            let h = group_rows(m.snap.as_ref(), sh).min((full.y + full.height).saturating_sub(y));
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
        draw_expanded(f, ms, &t);
    }
}
