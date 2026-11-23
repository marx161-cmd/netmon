//! netmon: network-wide system monitor. This module is the netmon patch on top of
//! bottom 0.14.1 (MIT, Clement Tsang): instead of collecting the local machine it
//! reads netmon-collector daemons over Tailscale and draws one colour-coded group
//! per machine. bottom's TimeGraph / braille chart is used for the expanded views.
//!
//! Usage: netmon [--machine NAME=HOST:PORT[=#RRGGBB]]...
//! Default machines: comrade (teal) and comintern (laser red).
//! Keys / mouse: click a block (or Tab + Enter) to open its big graphs; +/- zoom the
//! graph window (30 s .. 10 min); click / Esc closes; q quits.

mod client;
mod draw;
mod fmt;
mod model;

use std::io::stdout;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crossterm::{
    cursor::{Hide, Show},
    event::{
        DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton,
        MouseEventKind, poll, read,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend, style::Color};

use model::{Machine, MachineCfg};

fn parse_color(s: &str) -> Option<Color> {
    let h = s.trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

fn machines_from_args() -> anyhow::Result<Vec<MachineCfg>> {
    let mut out = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--machine" | "-m" => {
                let spec = args.next().ok_or_else(|| anyhow::anyhow!("--machine NAME=HOST:PORT[=#RRGGBB]"))?;
                let mut it = spec.splitn(3, '=');
                let name = it.next().unwrap_or_default().to_string();
                let addr = it.next().ok_or_else(|| anyhow::anyhow!("--machine {spec}: missing HOST:PORT"))?.to_string();
                let color = it.next().and_then(parse_color).unwrap_or(Color::Rgb(0xc8, 0xc8, 0xc8));
                out.push(MachineCfg { name, addr, color });
            }
            "-h" | "--help" => {
                println!("netmon [--machine NAME=HOST:PORT[=#RRGGBB]]...\n  click a strip: full graph · Esc/click: close · Tab/Enter: keyboard · q: quit");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("netmon {} (bottom 0.14.1 fork)", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => anyhow::bail!("unknown argument {other}"),
        }
    }
    if out.is_empty() {
        let port = netmon_proto::DEFAULT_PORT;
        out.push(MachineCfg { name: "comrade".into(), addr: format!("100.108.8.60:{port}"), color: Color::Rgb(0x66, 0xff, 0xe8) });
        out.push(MachineCfg { name: "comintern".into(), addr: format!("100.109.55.11:{port}"), color: Color::Rgb(0xff, 0x00, 0x62) });
    }
    Ok(out)
}

fn restore() {
    let _ = disable_raw_mode();
    let _ = execute!(stdout(), DisableMouseCapture, LeaveAlternateScreen, Show);
}

pub fn main() -> anyhow::Result<()> {
    let cfgs = machines_from_args()?;
    let (tx, rx) = mpsc::channel();
    for (i, c) in cfgs.iter().enumerate() {
        client::spawn(i, c.addr.clone(), tx.clone());
    }
    drop(tx);
    let mut ms: Vec<Machine> = cfgs.into_iter().map(Machine::new).collect();

    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info);
    }));
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen, EnableMouseCapture, Hide)?;
    let mut term = Terminal::new(CrosstermBackend::new(stdout()))?;
    term.clear()?;
    let mut ui = draw::Ui::default();
    let mut dirty = true;
    let mut last_draw = Instant::now() - Duration::from_secs(5);
    let res: anyhow::Result<()> = (|| {
        loop {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    client::Msg::Snap(i, s) => ms[i].ingest(*s),
                    client::Msg::Backlog(i, v, t) => ms[i].ingest_backlog(v, t),
                    client::Msg::Down(i, e) => ms[i].err = Some(e),
                }
                dirty = true;
            }
            if dirty || last_draw.elapsed() >= Duration::from_secs(1) {
                term.draw(|f| draw::draw(f, &ms, &mut ui))?;
                last_draw = Instant::now();
                dirty = false;
            }
            if poll(Duration::from_millis(100))? {
                match read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                        KeyCode::Char('q') => return Ok(()),
                        KeyCode::Char('+') | KeyCode::Char('=') => ui.zoom(true),
                        KeyCode::Char('-') | KeyCode::Char('_') => ui.zoom(false),
                        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
                        KeyCode::Esc => {
                            if ui.expanded.take().is_none() {
                                ui.focus = None;
                            }
                        }
                        KeyCode::Tab | KeyCode::BackTab | KeyCode::Down | KeyCode::Up => {
                            let targets: Vec<draw::Target> = ui.hits.iter().map(|h| h.1.clone()).collect();
                            if !targets.is_empty() {
                                let back = matches!(k.code, KeyCode::BackTab | KeyCode::Up);
                                let cur = ui.focus.as_ref().and_then(|f| targets.iter().position(|t| t == f));
                                let next = match (cur, back) {
                                    (None, false) => 0,
                                    (None, true) => targets.len() - 1,
                                    (Some(i), false) => (i + 1) % targets.len(),
                                    (Some(i), true) => (i + targets.len() - 1) % targets.len(),
                                };
                                ui.focus = Some(targets[next].clone());
                            }
                        }
                        KeyCode::Enter | KeyCode::Char(' ') => {
                            if ui.expanded.is_some() {
                                ui.expanded = None;
                            } else {
                                ui.expanded = ui.focus.clone();
                            }
                        }
                        _ => {}
                    },
                    Event::Mouse(me) if me.kind == MouseEventKind::Down(MouseButton::Left) => {
                        if ui.expanded.is_some() {
                            ui.expanded = None;
                        } else {
                            ui.expanded = ui.hit(me.column, me.row);
                        }
                    }
                    _ => {}
                }
                dirty = true;
            }
        }
    })();
    restore();
    res
}
