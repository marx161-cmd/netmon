//! netmon: network-wide system monitor. This module is the netmon patch on top of
//! bottom 0.14.1 (MIT, Clement Tsang): instead of collecting the local machine it
//! reads netmon-collector daemons over Tailscale and draws one colour-coded group
//! per machine. bottom's TimeGraph / braille chart is used for the expanded views.
//!
//! Usage: netmon [--machine NAME=HOST:PORT[=#RRGGBB]]... [--graphics auto|kitty|text] [--cores auto|image|text]
//! Graphs are real images where the terminal speaks the kitty graphics protocol (see `gfx`), braille elsewhere.
//! Default machines: comrade, comintern (muted colours) and pixel (full colours; folded at start, and its
//! collector runs on the phone only while its panel is open).
//! Keys / mouse: click a block (or Tab + Enter) to open its big graphs; +/- zoom the
//! graph window (30 s .. 10 min); click / Esc closes; q quits.

mod client;
mod draw;
mod fmt;
mod gfx;
mod model;
mod procs;
mod state;

use std::io::{Write, stdout};
use std::sync::OnceLock;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crossterm::{
    cursor::{Hide, Show},
    event::{
        DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton,
        MouseEventKind, poll, read,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode, window_size},
};
use ratatui::{Terminal, backend::CrosstermBackend, style::Color};

use gfx::detect::{self, Choice};
use gfx::{Gfx, kitty};
use model::{Machine, MachineCfg};

fn parse_color(s: &str) -> Option<Color> {
    let h = s.trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// Every machine uses the same load colours; saturation tells them apart (owner 2026-12-27): the Dell muted,
/// comrade normal, the Pixel full.
fn default_machines() -> Vec<MachineCfg> {
    let port = netmon_proto::DEFAULT_PORT;
    let mk = |name: &str, addr: String, sat: f32, on_demand: Option<&str>| {
        let (r, g, b) = gfx::raster::heat(0.0, sat);
        MachineCfg { name: name.into(), addr, color: Color::Rgb(r, g, b), sat, ssh: None, home_check: None, on_demand: on_demand.map(String::from) }
    };
    vec![
        mk("comrade", format!("100.108.8.60:{port}"), 0.8, None),
        mk("comintern", format!("100.109.55.11:{port}"), 0.45, None),
        // No collector service and no port on the phone: its collector runs only while somebody watches,
        // started over ssh by the shared feed on comrade (the address here is the phone's sshd, for signals).
        MachineCfg { home_check: Some(PIXEL_HOME_CHECK.into()), ..mk("pixel", "100.69.13.12:8022".into(), 1.0, Some(PIXEL_COLLECTOR)) },
    ]
}

/// Exit 0 while the Pixel is on the home network (the homelab's own check: how Tailscale reaches the phone).
/// While it says so the Pixel's collector is kept running also with the panel folded; where the script is
/// missing the check fails and the collector runs only while the panel is open.
const PIXEL_HOME_CHECK: &str = "\"$HOME/bin/pixel-where\" -q";

/// How often the home check runs.
const HOME_CHECK_EVERY: Duration = Duration::from_secs(60);

/// An on-demand machine's collector runs while its panel is open, and also folded while the machine is at home.
fn feed_wanted(folded: bool, home: bool) -> bool {
    !folded || home
}

/// Where the Pixel's samples come from: the one shared feed on comrade (`netmon-pixel-relay.service`, see
/// collector/src/relay.rs). It runs the phone's collector over ssh while at least one viewer reads it, so
/// any number of viewers, on any machine, means one collector on the phone.
const PIXEL_COLLECTOR: &str = "here: exec \"$HOME/.local/bin/netmon-collector\" --tap 100.108.8.60:9852";

/// The command line of an on-demand feed. A command marked `here:` is run on the machine the viewer runs
/// on (it reads a shared feed); any other on the watched machine itself.
fn demand_argv(w: &procs::Where, cmd: &str) -> Option<Vec<String>> {
    match cmd.strip_prefix("here:") {
        Some(local) => procs::feed_args(&procs::Where::Local, local.trim_start()),
        None => procs::feed_args(w, cmd),
    }
}

struct Args {
    machines: Vec<MachineCfg>,
    graphics: Choice,
    top_rows: u16,
    /// Some(true) = per-core strips as text, Some(false) = as images, None = decide (text over ssh).
    cores: Option<bool>,
}

const USAGE: &str = "netmon [--machine NAME=HOST:PORT[=#RRGGBB[=USER@HOST[:SSHPORT]]]]... [--graphics auto|kitty|text] [--cores auto|image|text] [--top-rows N]";

fn parse_args() -> anyhow::Result<Args> {
    let mut out = Vec::new();
    let mut graphics = Choice::Auto;
    let mut top_rows = 0u16;
    let mut cores = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--machine" | "-m" => {
                let spec = args.next().ok_or_else(|| anyhow::anyhow!("--machine NAME=HOST:PORT[=#RRGGBB]"))?;
                let mut it = spec.splitn(4, '=');
                let name = it.next().unwrap_or_default().to_string();
                let addr = it.next().ok_or_else(|| anyhow::anyhow!("--machine {spec}: missing HOST:PORT"))?.to_string();
                let color = it.next().and_then(parse_color).unwrap_or(Color::Rgb(0xc8, 0xc8, 0xc8));
                let ssh = it.next().filter(|s| !s.is_empty()).map(String::from);
                out.push(MachineCfg { name, addr, color, sat: 0.8, ssh, home_check: None, on_demand: None });
            }
            "--graphics" => {
                let v = args.next().unwrap_or_default();
                graphics = detect::parse_choice(&v).ok_or_else(|| anyhow::anyhow!("--graphics {v}: auto, kitty or text"))?;
            }
            "--top-rows" => {
                top_rows = args.next().and_then(|v| v.parse().ok()).ok_or_else(|| anyhow::anyhow!("--top-rows N"))?;
            }
            "--cores" => {
                let v = args.next().unwrap_or_default();
                cores = detect::parse_cores(&v).ok_or_else(|| anyhow::anyhow!("--cores {v}: auto, image or text"))?;
            }
            "-h" | "--help" => {
                println!(
                    "{USAGE}\n  --graphics: pixel graphs through the kitty graphics protocol (auto: ask the terminal; inside tmux say kitty,\n              or set NETMON_GRAPHICS=kitty)\n  --cores:    per-core strips as images or braille (auto: braille over ssh, they are most of the traffic)\n  --top-rows: rows left empty at the top (a phone's status bar)\n  click a strip: full graph · Esc/click: close · Tab/Enter: keyboard · q: quit\n  click a title or 1..9: fold a machine\n  processes: click a row or Tab to the panel, then up/down: select · Enter: detail · k: signal · /: filter · s: sort\n             signals go out directly on this machine, over ssh (existing keys, no sudo) on the others"
                );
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
        out = default_machines();
    }
    Ok(Args { machines: out, graphics, cores, top_rows })
}

/// What `restore` has to undo besides the screen state.
struct Cleanup {
    /// Images are on screen: remove them (the bytes to send).
    images: Vec<u8>,
    /// tmux pane whose allow-passthrough was switched on, and its value before.
    tmux_pane: Option<(String, String)>,
}

static CLEANUP: OnceLock<Cleanup> = OnceLock::new();

fn restore() {
    if let Some(c) = CLEANUP.get() {
        let mut out = stdout();
        let _ = out.write_all(&c.images);
        let _ = out.flush();
    }
    let _ = disable_raw_mode();
    let _ = execute!(stdout(), DisableMouseCapture, LeaveAlternateScreen, Show);
    if let Some((pane, old)) = CLEANUP.get().and_then(|c| c.tmux_pane.as_ref()) {
        let mut cmd = std::process::Command::new("tmux");
        if old.is_empty() {
            cmd.args(["set", "-pu", "-t", pane, "allow-passthrough"]);
        } else {
            cmd.args(["set", "-p", "-t", pane, "allow-passthrough", old]);
        }
        let _ = cmd.status();
    }
}

/// Ask the terminal whether it draws kitty images (raw mode must be on). Waits at most 300 ms.
fn probe() -> bool {
    let mut out = stdout();
    if out.write_all(kitty::QUERY).is_err() || out.flush().is_err() {
        return false;
    }
    let deadline = Instant::now() + Duration::from_millis(300);
    let mut got: Vec<u8> = Vec::new();
    while !detect::reply_complete(&got) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let mut fds = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd, and a read into a buffer of the length given.
        let n = unsafe {
            if libc::poll(&mut fds, 1, left.as_millis() as libc::c_int) <= 0 {
                break;
            }
            let mut b = [0u8; 256];
            let n = libc::read(0, b.as_mut_ptr().cast(), b.len());
            if n > 0 {
                got.extend_from_slice(&b[..n as usize]);
            }
            n
        };
        if n <= 0 {
            break;
        }
    }
    kitty::query_ok(&got)
}

/// Whether an event can change what is on screen. Mouse capture reports every movement; redrawing for those
/// would re-render and re-send open image graphs for nothing.
fn redraws(ev: &Event) -> bool {
    match ev {
        Event::Key(k) => k.kind == KeyEventKind::Press,
        Event::Mouse(me) => me.kind == MouseEventKind::Down(MouseButton::Left),
        Event::Resize(..) => true,
        _ => false,
    }
}

const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";

fn cell_px_now() -> (u16, u16) {
    window_size().map(|w| detect::cell_px(w.columns, w.rows, w.width, w.height)).unwrap_or((0, 0))
}

/// Images reach the terminal through tmux only with allow-passthrough on: switch it on for our own pane.
/// Returns the pane and the value it had.
fn tmux_passthrough_on() -> Option<(String, String)> {
    let pane = std::env::var("TMUX_PANE").ok()?;
    let old = std::process::Command::new("tmux").args(["show", "-pv", "-t", &pane, "allow-passthrough"]).output().ok()?;
    let old = String::from_utf8_lossy(&old.stdout).trim().to_string();
    std::process::Command::new("tmux").args(["set", "-p", "-t", &pane, "allow-passthrough", "on"]).status().ok()?;
    Some((pane, old))
}

pub fn main() -> anyhow::Result<()> {
    let args = parse_args()?;
    let cfgs = args.machines;
    let (tx, rx) = mpsc::channel();
    // machines with a collector service are read over TCP; on-demand ones get a feed that runs only while open
    let mut feeds: Vec<Option<client::Demand>> = Vec::new();
    let mut no_feed: Vec<(usize, String)> = Vec::new();
    for (i, c) in cfgs.iter().enumerate() {
        feeds.push(match &c.on_demand {
            None => {
                client::spawn(i, c.addr.clone(), tx.clone());
                None
            }
            Some(cmd) => {
                let argv = demand_argv(&procs::where_for(&c.name, &c.addr, c.ssh.as_deref()), cmd);
                if argv.is_none() {
                    no_feed.push((i, "no ssh target known for this machine".into()));
                }
                argv.map(|a| client::Demand::spawn(i, a, tx.clone()))
            }
        });
    }
    drop(tx);
    // is an on-demand machine at home? (only asked for machines that have a feed and a check)
    let presence: Vec<Option<client::Presence>> = cfgs
        .iter()
        .zip(&feeds)
        .map(|(c, f)| match (&c.home_check, f) {
            (Some(cmd), Some(_)) => Some(client::Presence::spawn(vec!["sh".into(), "-c".into(), cmd.clone()], HOME_CHECK_EVERY)),
            _ => None,
        })
        .collect();
    let mut ms: Vec<Machine> = cfgs.into_iter().map(Machine::new).collect();
    for (i, e) in no_feed {
        ms[i].err = Some(e);
    }

    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info);
    }));
    enable_raw_mode()?;
    // pixel graphs or braille
    let in_tmux = std::env::var_os("TMUX").is_some();
    let env = std::env::var("NETMON_GRAPHICS").ok();
    let mut note: Option<&str> = None;
    let mut gfx = Gfx::text();
    let no_placeholders =
        detect::lacks_placeholders(std::env::var("KONSOLE_VERSION").ok().as_deref(), std::env::var("TERM_PROGRAM").ok().as_deref());
    if detect::use_kitty(args.graphics, env.as_deref(), in_tmux, no_placeholders, &mut probe) {
        let cell = cell_px_now();
        if cell.0 == 0 || cell.1 == 0 {
            note = Some("netmon: this terminal does not report its size in pixels, so the graphs stayed braille");
        } else {
            gfx = Gfx::kitty(cell, in_tmux);
            let tmux_pane = if in_tmux { tmux_passthrough_on() } else { None };
            let _ = CLEANUP.set(Cleanup { images: kitty::delete_all(in_tmux), tmux_pane });
        }
    }
    // a kill (TERM, HUP) must leave the terminal and tmux as they were, too
    let _ = ctrlc::set_handler(|| {
        restore();
        std::process::exit(0);
    });
    execute!(stdout(), EnterAlternateScreen, EnableMouseCapture, Hide)?;
    let mut term = Terminal::new(CrosstermBackend::new(stdout()))?;
    term.clear()?;
    let mut ui = draw::Ui {
        gfx,
        cores_as_text: detect::cores_as_text(args.cores, std::env::var_os("SSH_CONNECTION").is_some()),
        top_rows: args.top_rows,
        ..draw::Ui::default()
    };
    // process actions: how each machine is reached, and the channel their results come back on
    let wheres: Vec<procs::Where> = ms.iter().map(|m| procs::where_for(&m.cfg.name, &m.cfg.addr, m.cfg.ssh.as_deref())).collect();
    let (jtx, jrx) = mpsc::channel::<procs::Done>();
    let start = |job: procs::Job| {
        let mi = match job {
            procs::Job::Kill { mi, .. } | procs::Job::Cmdline { mi, .. } => mi,
        };
        let w = wheres.get(mi).cloned().unwrap_or(procs::Where::Unknown);
        let tx = jtx.clone();
        // ssh can take seconds: never on the drawing thread
        std::thread::spawn(move || {
            let _ = tx.send(procs::run(&job, &w));
        });
    };
    // which machines were folded last time (the Pixel always starts folded)
    let state_file = state::path();
    let saved = state_file.as_deref().map(state::load).unwrap_or_default();
    for (i, m) in ms.iter().enumerate() {
        if state::starts_folded(&m.cfg.name, &saved) {
            ui.folded.insert(i);
        }
    }
    let mut dirty = true;
    let mut last_draw = Instant::now() - Duration::from_secs(5);
    let res: anyhow::Result<()> = (|| {
        loop {
            // an on-demand machine's collector runs while its panel is open, or while the machine is at home
            for (i, feed) in feeds.iter().enumerate() {
                let Some(feed) = feed else { continue };
                let home = presence[i].as_ref().is_some_and(|p| p.home());
                if ms[i].kept != home {
                    ms[i].kept = home;
                    dirty = true;
                }
                match (feed_wanted(ui.is_folded(i), home), feed.is_open()) {
                    (true, false) => feed.open(),
                    (false, true) => {
                        feed.close();
                        ms[i].reset();
                        dirty = true;
                    }
                    _ => {}
                }
            }
            while let Ok(msg) = rx.try_recv() {
                let i = match &msg {
                    client::Msg::Snap(i, _) | client::Msg::Backlog(i, ..) | client::Msg::Down(i, _) => *i,
                };
                // samples still on their way from a feed that was just closed
                if feeds[i].as_ref().is_some_and(|f| !f.is_open()) {
                    continue;
                }
                match msg {
                    client::Msg::Snap(i, s) => ms[i].ingest(*s),
                    client::Msg::Backlog(i, v, t) => ms[i].ingest_backlog(v, t),
                    client::Msg::Down(i, e) => ms[i].err = Some(e),
                }
                dirty = true;
            }
            while let Ok(d) = jrx.try_recv() {
                procs::done(&mut ui, d);
                dirty = true;
            }
            if dirty || last_draw.elapsed() >= Duration::from_secs(1) {
                // The whole frame, text and images, reaches the screen as one update (synchronized output,
                // mode 2026): without it Ghostty showed black frames while a big graph's image was replaced.
                let mut out = stdout();
                out.write_all(SYNC_BEGIN)?;
                term.draw(|f| draw::draw(f, &ms, &mut ui))?;
                // image data goes to the terminal beside ratatui's text
                out.write_all(&ui.gfx.end_frame())?;
                out.write_all(SYNC_END)?;
                out.flush()?;
                last_draw = Instant::now();
                dirty = false;
            }
            if poll(Duration::from_millis(100))? {
                let ev = read()?;
                dirty |= redraws(&ev);
                let mut refold = false;
                // process panels and their dialogs get first go at keys and clicks
                let outcome = match &ev {
                    Event::Key(k) if k.kind == KeyEventKind::Press && !(k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL)) => procs::key(&mut ui, k.code, &ms),
                    Event::Mouse(me) if me.kind == MouseEventKind::Down(MouseButton::Left) => procs::click(&mut ui, me.column, me.row, &ms),
                    _ => procs::Outcome::Pass,
                };
                let handled = match outcome {
                    procs::Outcome::Pass => false,
                    procs::Outcome::Used => true,
                    procs::Outcome::Run(job) => {
                        start(job);
                        true
                    }
                };
                match ev {
                    _ if handled => {}
                    Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                        KeyCode::Char('q') => return Ok(()),
                        KeyCode::Char('+') | KeyCode::Char('=') => ui.zoom(true),
                        KeyCode::Char('-') | KeyCode::Char('_') => ui.zoom(false),
                        KeyCode::Char('a') => ui.auto_zoom(),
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
                            let t = ui.focus.clone();
                            refold = ui.activate(t);
                        }
                        // 1..9: fold or open that machine
                        KeyCode::Char(c @ '1'..='9') => {
                            let mi = c as usize - '1' as usize;
                            if mi < ms.len() && ui.expanded.is_none() {
                                ui.toggle_fold(mi);
                                refold = true;
                            }
                        }
                        _ => {}
                    },
                    Event::Resize(..) => ui.gfx.set_cell_px(cell_px_now()),
                    Event::Mouse(me) if me.kind == MouseEventKind::Down(MouseButton::Left) => {
                        let t = ui.hit(me.column, me.row);
                        refold = ui.activate(t);
                    }
                    _ => {}
                }
                if refold {
                    if let Some(file) = &state_file {
                        let names: Vec<String> = ui.folded.iter().filter_map(|i| ms.get(*i)).map(|m| m.cfg.name.clone()).collect();
                        // not being able to remember a fold is no reason to stop
                        let _ = state::save(file, &names);
                    }
                }
            }
        }
    })();
    // ends the collectors we started on other machines
    drop(feeds);
    restore();
    if let Some(n) = note {
        eprintln!("{n}");
    }
    res
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyEvent, MouseEvent};

    use super::*;

    fn mouse(kind: MouseEventKind) -> Event {
        Event::Mouse(MouseEvent { kind, column: 3, row: 3, modifiers: KeyModifiers::NONE })
    }

    #[test]
    fn mouse_movement_does_not_redraw() {
        // with mouse capture on every movement arrives as an event; a redraw re-renders open image graphs
        assert!(!redraws(&mouse(MouseEventKind::Moved)));
        assert!(!redraws(&mouse(MouseEventKind::Drag(MouseButton::Left))));
        assert!(!redraws(&mouse(MouseEventKind::Up(MouseButton::Left))));
        assert!(!redraws(&mouse(MouseEventKind::ScrollDown)));
        assert!(!redraws(&Event::FocusGained));
    }
    #[test]
    fn clicks_keys_and_resizes_redraw() {
        assert!(redraws(&mouse(MouseEventKind::Down(MouseButton::Left))));
        assert!(redraws(&Event::Key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE))));
        assert!(redraws(&Event::Resize(80, 24)));
    }

    #[test]
    fn default_machines_differ_by_saturation_only() {
        let ms = default_machines();
        assert_eq!(ms[0].name, "comrade");
        assert_eq!(ms[1].name, "comintern");
        assert!(ms[1].sat < ms[0].sat && ms[0].sat < 1.0, "the Dell is muted; 1.0 stays free for the Pixel");
        for m in &ms {
            let (r, g, b) = gfx::raster::heat(0.0, m.sat);
            assert_eq!(m.color, Color::Rgb(r, g, b));
        }
    }

    #[test]
    fn the_pixel_is_the_third_machine_and_runs_on_demand() {
        let ms = default_machines();
        assert_eq!(ms.len(), 3);
        let p = &ms[2];
        assert_eq!(p.name, "pixel");
        assert_eq!(p.sat, 1.0, "the most saturated of the three");
        let cmd = p.on_demand.as_deref().expect("on demand");
        assert!(cmd.contains("--tap 100.108.8.60:9852"), "read from the one shared feed on comrade: {cmd}");
        // the feed is read on this machine, wherever the viewer runs: no ssh to the phone per viewer
        let argv = demand_argv(&procs::Where::Ssh { target: "system@100.69.13.12".into(), port: Some(8022) }, cmd).unwrap();
        assert_eq!(argv[..2], ["sh".to_string(), "-c".to_string()]);
        assert!(!argv[2].starts_with("here:") && argv[2].contains("--tap"));
        // a command without the mark still runs on the machine itself
        let argv = demand_argv(&procs::Where::Ssh { target: "u@h".into(), port: None }, "collector --stdout").unwrap();
        assert_eq!(argv[0], "ssh");
        assert!(ms[0].on_demand.is_none() && ms[1].on_demand.is_none());
        assert!(state::starts_folded(&p.name, &[]), "nothing runs on the phone until it is opened");
    }

    #[test]
    fn an_on_demand_collector_runs_while_open_or_at_home() {
        assert!(feed_wanted(false, false), "open, away");
        assert!(feed_wanted(false, true), "open, at home");
        assert!(feed_wanted(true, true), "folded, at home: kept running");
        assert!(!feed_wanted(true, false), "folded, away: nothing runs on the phone");
    }

    #[test]
    fn the_pixel_has_a_home_check_and_the_others_none() {
        let ms = default_machines();
        assert!(ms[2].home_check.as_deref().is_some_and(|c| c.contains("pixel-where")), "{:?}", ms[2].home_check);
        assert!(ms[0].home_check.is_none() && ms[1].home_check.is_none());
    }
}
