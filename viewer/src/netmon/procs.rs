//! Process actions (spec part 3): selecting a row, sorting, filtering, the detail view and sending a signal.
//! Works on the processes the collector sends; the collectors themselves take no commands.

use std::collections::BTreeMap;

use crossterm::event::KeyCode;
use netmon_proto::{Proc, flag};
use ratatui::layout::{Position, Rect};

use super::draw::{self, Target, Ui};
use super::model::Machine;

// ---------------------------------------------------------------------------
// Rows

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum SortBy {
    /// Trouble first, then the heaviest of CPU and GPU use.
    #[default]
    Auto,
    Cpu,
    Mem,
    Gpu,
    Pid,
    Name,
}

impl SortBy {
    pub fn next(self) -> Self {
        match self {
            SortBy::Auto => SortBy::Cpu,
            SortBy::Cpu => SortBy::Mem,
            SortBy::Mem => SortBy::Gpu,
            SortBy::Gpu => SortBy::Pid,
            SortBy::Pid => SortBy::Name,
            SortBy::Name => SortBy::Auto,
        }
    }
}

fn shown_cmd(p: &Proc) -> &str {
    if p.cmd.is_empty() { &p.name } else { &p.cmd }
}

/// The rows of a process table: zombies (they get one summary row) and empty kernel threads left out,
/// filtered (name, command or pid; case ignored) and sorted.
pub fn rows<'a>(procs: &'a [Proc], sort: SortBy, filter: &str) -> Vec<&'a Proc> {
    let needle = filter.trim().to_lowercase();
    let mut v: Vec<&Proc> = draw::sorted(procs)
        .into_iter()
        .filter(|p| !(p.rss == 0 && p.cpu < 0.5 && p.flags == 0))
        .filter(|p| needle.is_empty() || p.name.to_lowercase().contains(&needle) || p.cmd.to_lowercase().contains(&needle) || p.pid.to_string().contains(&needle))
        .collect();
    match sort {
        SortBy::Auto => {}
        SortBy::Cpu => v.sort_by(|a, b| b.cpu.total_cmp(&a.cpu)),
        SortBy::Mem => v.sort_by(|a, b| b.rss.cmp(&a.rss)),
        SortBy::Gpu => v.sort_by(|a, b| draw::gpu_sum(b).0.total_cmp(&draw::gpu_sum(a).0)),
        SortBy::Pid => v.sort_by_key(|p| p.pid),
        SortBy::Name => v.sort_by_key(|p| shown_cmd(p).to_lowercase()),
    }
    v
}

// ---------------------------------------------------------------------------
// One process panel's state

#[derive(Default, Debug, PartialEq)]
pub struct Panel {
    /// The selected process, by pid: the selection follows it when the list reorders.
    pub sel: Option<u32>,
    /// The row it was last seen on: where the selection stays when its process is gone.
    pub sel_row: usize,
    pub sort: SortBy,
    pub filter: String,
    /// The filter is being typed: every key goes into it.
    pub typing: bool,
    pub scroll: usize,
}

impl Panel {
    /// Bring the selection in line with the rows as they are now.
    pub fn sync(&mut self, rows: &[&Proc]) {
        let Some(pid) = self.sel else { return };
        if let Some(i) = rows.iter().position(|p| p.pid == pid) {
            self.sel_row = i;
        } else if rows.is_empty() {
            self.sel = None;
            self.sel_row = 0;
        } else {
            self.sel_row = self.sel_row.min(rows.len() - 1);
            self.sel = Some(rows[self.sel_row].pid);
        }
    }

    /// Move the selection by `delta` rows; with nothing selected, any step selects the first row.
    pub fn step(&mut self, rows: &[&Proc], delta: isize) {
        self.sync(rows);
        if rows.is_empty() {
            self.sel = None;
            return;
        }
        let row = match self.sel {
            None => (delta - delta.signum()).clamp(0, rows.len() as isize - 1) as usize,
            Some(_) => (self.sel_row as isize + delta).clamp(0, rows.len() as isize - 1) as usize,
        };
        self.sel_row = row;
        self.sel = Some(rows[row].pid);
    }

    /// Scroll so the selection is among the `height` rows shown, without empty space past the end.
    pub fn keep_visible(&mut self, height: usize, total: usize) {
        if self.sel.is_some() && height > 0 {
            if self.sel_row < self.scroll {
                self.scroll = self.sel_row;
            } else if self.sel_row >= self.scroll + height {
                self.scroll = self.sel_row + 1 - height;
            }
        }
        self.scroll = self.scroll.min(total.saturating_sub(height));
    }
}

/// What a click in a process table lands on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Row(u32),
    Col(SortBy),
}

// ---------------------------------------------------------------------------
// Dialogs

/// The signals offered, in this order: TERM first, KILL, then the rest.
pub const SIGNALS: [(&str, i32); 9] = [
    ("TERM", libc::SIGTERM),
    ("KILL", libc::SIGKILL),
    ("INT", libc::SIGINT),
    ("HUP", libc::SIGHUP),
    ("QUIT", libc::SIGQUIT),
    ("STOP", libc::SIGSTOP),
    ("CONT", libc::SIGCONT),
    ("USR1", libc::SIGUSR1),
    ("USR2", libc::SIGUSR2),
];

#[derive(Debug, PartialEq)]
pub enum Stage {
    Choose,
    /// Waiting for y.
    Confirm,
    Sending,
    Done(Result<(), String>),
}

#[derive(Debug, PartialEq)]
pub enum Modal {
    /// One process in full; `full` is its whole command line once fetched.
    Detail { mi: usize, pid: u32, full: Option<Result<String, String>> },
    /// `sig` indexes `SIGNALS`.
    Kill { mi: usize, pid: u32, name: String, sig: usize, stage: Stage },
}

// ---------------------------------------------------------------------------
// Doing it

/// How to reach a machine's processes.
#[derive(Clone, Debug, PartialEq)]
pub enum Where {
    /// The machine the viewer runs on.
    Local,
    Ssh { target: String, port: Option<u16> },
    Unknown,
}

/// The ssh targets of the known machines (spec: compiled in; others come from `--machine`).
pub fn known_ssh(name: &str) -> Option<&'static str> {
    match name {
        "comrade" => Some("comrade@comrade.taile6163a.ts.net"),
        "comintern" => Some("genosse@comintern.taile6163a.ts.net"),
        "pixel" => Some("system@100.69.13.12:8022"),
        _ => None,
    }
}

/// `user@host` or `user@host:port`.
pub fn parse_ssh(s: &str) -> Where {
    let s = s.trim();
    if s.is_empty() {
        return Where::Unknown;
    }
    match s.rsplit_once(':').and_then(|(t, p)| Some((t, p.parse::<u16>().ok()?))) {
        Some((target, port)) => Where::Ssh { target: target.into(), port: Some(port) },
        None => Where::Ssh { target: s.into(), port: None },
    }
}

/// True when `addr` (HOST:PORT of a collector) is an address of this machine.
fn is_local(addr: &str) -> bool {
    use std::net::ToSocketAddrs;
    let Ok(mut it) = addr.to_socket_addrs() else { return false };
    // an address can be bound only where it lives
    it.any(|a| std::net::UdpSocket::bind((a.ip(), 0)).is_ok())
}

pub fn where_for(name: &str, addr: &str, ssh: Option<&str>) -> Where {
    if is_local(addr) {
        return Where::Local;
    }
    ssh.or(known_ssh(name)).map_or(Where::Unknown, parse_ssh)
}

/// ssh that never asks for anything and gives up on a dead host: existing keys only.
pub fn ssh_args(target: &str, port: Option<u16>, remote: &str) -> Vec<String> {
    let mut a: Vec<String> = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=5"].iter().map(|s| s.to_string()).collect();
    if let Some(p) = port {
        a.push("-p".into());
        a.push(p.to_string());
    }
    a.push(target.into());
    a.push(remote.into());
    a
}

/// The command line that runs `remote` on a machine and hands us its output: the feed of an on-demand
/// machine. Over ssh it must notice a link that died without a word (a phone leaving the network).
pub fn feed_args(w: &Where, remote: &str) -> Option<Vec<String>> {
    match w {
        Where::Local => Some(vec!["sh".into(), "-c".into(), remote.into()]),
        Where::Ssh { target, port } => {
            let mut a: Vec<String> = ["ssh", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=2"].iter().map(|s| s.to_string()).collect();
            a.extend(ssh_args(target, *port, remote));
            Some(a)
        }
        Where::Unknown => None,
    }
}

pub fn last_line(text: &str) -> String {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).next_back().unwrap_or("failed").to_string()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    Kill { mi: usize, pid: u32, sig: usize },
    Cmdline { mi: usize, pid: u32 },
}

#[derive(Debug, PartialEq)]
pub enum Done {
    Kill { mi: usize, pid: u32, res: Result<(), String> },
    Cmdline { mi: usize, pid: u32, res: Result<String, String> },
}

const NO_WAY: &str = "no ssh target for this machine (give one: --machine NAME=HOST:PORT=#RRGGBB=user@host[:port])";

fn ssh(target: &str, port: Option<u16>, remote: &str) -> Result<String, String> {
    let out = std::process::Command::new("ssh")
        .args(ssh_args(target, port, remote))
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("ssh: {e}"))?;
    if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).into_owned()) } else { Err(last_line(&String::from_utf8_lossy(&out.stderr))) }
}

fn kill(pid: u32, sig: usize, w: &Where) -> Result<(), String> {
    let (name, num) = SIGNALS.get(sig).copied().ok_or("no such signal")?;
    // 0 would signal our own process group, 1 is init
    if pid <= 1 || pid > i32::MAX as u32 {
        return Err(format!("refusing to signal pid {pid}"));
    }
    match w {
        Where::Local => {
            if unsafe { libc::kill(pid as libc::pid_t, num) } == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error().to_string())
            }
        }
        Where::Ssh { target, port } => ssh(target, *port, &format!("kill -s {name} {pid}")).map(|_| ()),
        Where::Unknown => Err(NO_WAY.into()),
    }
}

fn cmdline(pid: u32, w: &Where) -> Result<String, String> {
    let raw = match w {
        Where::Local => std::fs::read(format!("/proc/{pid}/cmdline")).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| e.to_string())?,
        Where::Ssh { target, port } => ssh(target, *port, &format!("cat /proc/{pid}/cmdline"))?,
        Where::Unknown => return Err(NO_WAY.into()),
    };
    Ok(raw.split('\0').filter(|a| !a.is_empty()).collect::<Vec<_>>().join(" "))
}

/// Run a job to its end (blocking: ssh can take seconds, so the viewer runs this on a thread).
pub fn run(job: &Job, w: &Where) -> Done {
    match *job {
        Job::Kill { mi, pid, sig } => Done::Kill { mi, pid, res: kill(pid, sig, w) },
        Job::Cmdline { mi, pid } => Done::Cmdline { mi, pid, res: cmdline(pid, w) },
    }
}

/// A job's result comes back: into the dialog that asked for it, if that is still open.
pub fn done(ui: &mut Ui, d: Done) {
    match (&mut ui.modal, d) {
        (Some(Modal::Kill { mi, pid, stage, .. }), Done::Kill { mi: dm, pid: dp, res }) if *mi == dm && *pid == dp && *stage == Stage::Sending => {
            *stage = Stage::Done(res);
        }
        (Some(Modal::Detail { mi, pid, full }), Done::Cmdline { mi: dm, pid: dp, res }) if *mi == dm && *pid == dp => *full = Some(res),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Keys and mouse

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Not a process action: the viewer's other keys apply.
    Pass,
    Used,
    /// Used, and this has to be run (`run`) and handed back (`done`).
    Run(Job),
}

/// Per-panel state lives in the UI, keyed by machine.
pub type Panels = BTreeMap<usize, Panel>;

impl Ui {
    pub fn panel(&mut self, mi: usize) -> &mut Panel {
        self.panels.entry(mi).or_default()
    }

    /// The machine whose process panel takes the keys: the big table when open, else the focused panel.
    fn proc_panel(&self) -> Option<usize> {
        match (&self.expanded, &self.focus) {
            (Some(Target::Procs(mi)), _) => Some(*mi),
            (Some(_), _) => None,
            (None, Some(Target::Procs(mi))) if !self.is_folded(*mi) => Some(*mi),
            _ => None,
        }
    }
}

fn procs_of(ms: &[Machine], mi: usize) -> &[Proc] {
    ms.get(mi).and_then(|m| m.snap.as_ref()).map_or(&[], |s| &s.procs)
}

fn open_detail(ui: &mut Ui, mi: usize, pid: u32) -> Outcome {
    ui.modal = Some(Modal::Detail { mi, pid, full: None });
    Outcome::Run(Job::Cmdline { mi, pid })
}

fn open_kill(ui: &mut Ui, ms: &[Machine], mi: usize, pid: u32) {
    if let Some(p) = procs_of(ms, mi).iter().find(|p| p.pid == pid && p.flags & flag::ZOMBIE == 0) {
        ui.modal = Some(Modal::Kill { mi, pid, name: p.name.clone(), sig: 0, stage: Stage::Choose });
    }
}

fn modal_key(ui: &mut Ui, code: KeyCode, ms: &[Machine]) -> Outcome {
    let Some(modal) = &mut ui.modal else { return Outcome::Pass };
    match modal {
        Modal::Detail { mi, pid, .. } => {
            let (mi, pid) = (*mi, *pid);
            ui.modal = None;
            if code == KeyCode::Char('k') {
                open_kill(ui, ms, mi, pid);
            }
        }
        Modal::Kill { mi, pid, name, sig, stage } => match (&*stage, code) {
            (Stage::Choose, KeyCode::Down | KeyCode::Tab) => *sig = (*sig + 1) % SIGNALS.len(),
            (Stage::Choose, KeyCode::Up | KeyCode::BackTab) => *sig = (*sig + SIGNALS.len() - 1) % SIGNALS.len(),
            (Stage::Choose, KeyCode::Enter) => *stage = Stage::Confirm,
            (Stage::Confirm, KeyCode::Char('y' | 'Y')) => {
                // the pid may belong to another program by now
                if procs_of(ms, *mi).iter().any(|p| p.pid == *pid && p.name == *name) {
                    *stage = Stage::Sending;
                    return Outcome::Run(Job::Kill { mi: *mi, pid: *pid, sig: *sig });
                }
                *stage = Stage::Done(Err(format!("{name} ({pid}) is gone; nothing sent")));
            }
            (Stage::Confirm, KeyCode::Enter) => {}
            (Stage::Sending, KeyCode::Esc) | (Stage::Choose | Stage::Confirm, KeyCode::Esc | KeyCode::Char('n' | 'N')) | (Stage::Done(_), _) => ui.modal = None,
            _ => {}
        },
    }
    Outcome::Used
}

/// A key press. Dialogs and a filter being typed take every key; otherwise only the keys of the active
/// process panel are used.
pub fn key(ui: &mut Ui, code: KeyCode, ms: &[Machine]) -> Outcome {
    if ui.modal.is_some() {
        return modal_key(ui, code, ms);
    }
    let Some(mi) = ui.proc_panel() else {
        // `/` from anywhere: filter the first open machine's processes
        if code == KeyCode::Char('/') && ui.expanded.is_none() {
            if let Some(first) = (0..ms.len()).find(|i| !ui.is_folded(*i)) {
                ui.focus = Some(Target::Procs(first));
                ui.panel(first).typing = true;
                return Outcome::Used;
            }
        }
        return Outcome::Pass;
    };
    let panel = ui.panels.entry(mi).or_default();
    if panel.typing {
        match code {
            KeyCode::Char(c) => panel.filter.push(c),
            KeyCode::Backspace => {
                panel.filter.pop();
            }
            KeyCode::Enter => panel.typing = false,
            KeyCode::Esc => {
                panel.typing = false;
                panel.filter.clear();
            }
            _ => {}
        }
        return Outcome::Used;
    }
    let list = rows(procs_of(ms, mi), panel.sort, &panel.filter);
    let step = match code {
        KeyCode::Down => Some(1),
        KeyCode::Up if panel.sel.is_some() => Some(-1),
        KeyCode::PageDown => Some(10),
        KeyCode::PageUp if panel.sel.is_some() => Some(-10),
        KeyCode::Home if panel.sel.is_some() => Some(isize::MIN / 2),
        KeyCode::End => Some(isize::MAX / 2),
        _ => None,
    };
    if let Some(d) = step {
        panel.step(&list, d);
        return Outcome::Used;
    }
    panel.sync(&list);
    match (code, panel.sel) {
        (KeyCode::Enter | KeyCode::Char(' '), Some(pid)) => open_detail(ui, mi, pid),
        (KeyCode::Char('k'), Some(pid)) => {
            open_kill(ui, ms, mi, pid);
            Outcome::Used
        }
        (KeyCode::Char('k'), None) => Outcome::Used,
        (KeyCode::Char('/'), _) => {
            panel.typing = true;
            Outcome::Used
        }
        (KeyCode::Char('s'), _) => {
            panel.sort = panel.sort.next();
            Outcome::Used
        }
        (KeyCode::Esc, _) if !panel.filter.is_empty() => {
            panel.filter.clear();
            Outcome::Used
        }
        (KeyCode::Esc, Some(_)) => {
            panel.sel = None;
            Outcome::Used
        }
        _ => Outcome::Pass,
    }
}

/// A left click. Rows select (a second click opens the detail), column heads sort, and any click closes a
/// dialog.
pub fn click(ui: &mut Ui, x: u16, y: u16, _ms: &[Machine]) -> Outcome {
    if ui.modal.take().is_some() {
        return Outcome::Used;
    }
    let Some((_, mi, hit)) = ui.proc_hits.iter().find(|(r, _, _)| r.contains(Position::new(x, y))).copied() else { return Outcome::Pass };
    match hit {
        Hit::Row(pid) => {
            if ui.panel(mi).sel == Some(pid) {
                return open_detail(ui, mi, pid);
            }
            ui.panel(mi).sel = Some(pid);
            if ui.expanded.is_none() {
                ui.focus = Some(Target::Procs(mi));
            }
        }
        Hit::Col(s) => {
            let p = ui.panel(mi);
            p.sort = if p.sort == s { SortBy::Auto } else { s };
        }
    }
    Outcome::Used
}

/// Where a click on a process table goes: `(area, machine, what)`.
pub type Hits = Vec<(Rect, usize, Hit)>;

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;
    use netmon_proto::{Proc, Snapshot, flag};
    use ratatui::layout::Rect;
    use ratatui::style::Color;

    use super::super::draw::{Target, Ui};
    use super::super::model::{Machine, MachineCfg};
    use super::*;

    fn pr(pid: u32, name: &str, cpu: f32, rss: u64) -> Proc {
        Proc { pid, name: name.into(), cmd: format!("{name} --flag"), st: 'S', cpu, rss, ..Proc::default() }
    }
    fn sample() -> Vec<Proc> {
        vec![
            pr(30, "firefox", 12.0, 900_000),
            pr(10, "Xorg", 3.0, 70_000),
            pr(20, "python3", 80.0, 2_000_000),
            Proc { st: 'Z', flags: flag::ZOMBIE, ..pr(40, "dead", 0.0, 0) },
            pr(50, "kthread", 0.0, 0),
        ]
    }
    fn pids(v: &[&Proc]) -> Vec<u32> {
        v.iter().map(|p| p.pid).collect()
    }
    fn machine(procs: Vec<Proc>) -> Machine {
        let mut s: Snapshot = serde_json::from_str(include_str!("testdata/snap.json")).expect("fixture");
        s.procs = procs;
        let mut m = Machine::new(MachineCfg { name: "box".into(), addr: "test:1".into(), color: Color::Rgb(1, 2, 3), sat: 0.8, ssh: None, home_check: None, on_demand: None });
        m.ingest(s);
        m
    }
    fn focused() -> (Ui, [Machine; 1]) {
        (Ui { focus: Some(Target::Procs(0)), ..Ui::default() }, [machine(sample())])
    }
    fn keys(ui: &mut Ui, ms: &[Machine], codes: &[KeyCode]) -> Vec<Outcome> {
        codes.iter().map(|c| key(ui, *c, ms)).collect()
    }

    // --- rows ---

    #[test]
    fn rows_hide_zombies_and_empty_kernel_threads() {
        assert_eq!(pids(&rows(&sample(), SortBy::Auto, "")), vec![20, 30, 10]);
    }
    #[test]
    fn rows_sort() {
        let s = sample();
        assert_eq!(pids(&rows(&s, SortBy::Cpu, "")), vec![20, 30, 10]);
        assert_eq!(pids(&rows(&s, SortBy::Mem, "")), vec![20, 30, 10]);
        assert_eq!(pids(&rows(&s, SortBy::Pid, "")), vec![10, 20, 30]);
        assert_eq!(pids(&rows(&s, SortBy::Name, "")), vec![30, 20, 10], "by name, case ignored");
    }
    #[test]
    fn rows_filter_by_name_command_or_pid() {
        let s = sample();
        assert_eq!(pids(&rows(&s, SortBy::Pid, "FIRE")), vec![30]);
        assert_eq!(pids(&rows(&s, SortBy::Pid, "--flag")), vec![10, 20, 30]);
        assert_eq!(pids(&rows(&s, SortBy::Pid, "20")), vec![20]);
        assert!(rows(&s, SortBy::Pid, "nothing-like-this").is_empty());
    }
    #[test]
    fn sort_cycles_through_all_and_back() {
        let mut s = SortBy::Auto;
        let mut seen = vec![s];
        for _ in 0..5 {
            s = s.next();
            seen.push(s);
        }
        assert_eq!(seen, vec![SortBy::Auto, SortBy::Cpu, SortBy::Mem, SortBy::Gpu, SortBy::Pid, SortBy::Name]);
        assert_eq!(s.next(), SortBy::Auto);
    }

    // --- selection ---

    #[test]
    fn stepping_selects_and_stops_at_the_ends() {
        let s = sample();
        let r = rows(&s, SortBy::Pid, "");
        let mut p = Panel::default();
        p.step(&r, 1);
        assert_eq!(p.sel, Some(10));
        p.step(&r, 1);
        p.step(&r, 5);
        assert_eq!(p.sel, Some(30));
        p.step(&r, -100);
        assert_eq!(p.sel, Some(10));
        let mut p = Panel::default();
        p.step(&[], 1);
        assert_eq!(p.sel, None);
    }
    #[test]
    fn selection_follows_the_process_when_the_list_reorders() {
        let s = sample();
        let mut p = Panel::default();
        let by_pid = rows(&s, SortBy::Pid, "");
        p.step(&by_pid, 1);
        p.step(&by_pid, 1);
        assert_eq!((p.sel, p.sel_row), (Some(20), 1));
        p.sync(&rows(&s, SortBy::Cpu, ""));
        assert_eq!((p.sel, p.sel_row), (Some(20), 0));
    }
    #[test]
    fn selection_takes_the_same_row_when_its_process_is_gone() {
        let mut s = sample();
        let mut p = Panel::default();
        let r = rows(&s, SortBy::Pid, "");
        p.step(&r, 2);
        assert_eq!(p.sel, Some(20));
        s.retain(|x| x.pid != 20);
        p.sync(&rows(&s, SortBy::Pid, ""));
        assert_eq!(p.sel, Some(30));
        s.clear();
        p.sync(&rows(&s, SortBy::Pid, ""));
        assert_eq!(p.sel, None);
    }
    #[test]
    fn scroll_keeps_the_selection_on_screen() {
        let mut p = Panel { sel: Some(1), sel_row: 9, ..Panel::default() };
        p.keep_visible(4, 20);
        assert_eq!(p.scroll, 6);
        p.sel_row = 2;
        p.keep_visible(4, 20);
        assert_eq!(p.scroll, 2);
        // a list that got shorter does not leave empty space
        p.scroll = 18;
        p.sel = None;
        p.keep_visible(4, 5);
        assert_eq!(p.scroll, 1);
    }

    // --- where and how a signal goes ---

    #[test]
    fn term_first_then_kill() {
        assert_eq!(SIGNALS[0], ("TERM", libc::SIGTERM));
        assert_eq!(SIGNALS[1], ("KILL", libc::SIGKILL));
        assert!(SIGNALS.len() >= 6);
    }
    #[test]
    fn ssh_targets() {
        assert_eq!(parse_ssh("genosse@comintern.taile6163a.ts.net"), Where::Ssh { target: "genosse@comintern.taile6163a.ts.net".into(), port: None });
        assert_eq!(parse_ssh("system@100.69.13.12:8022"), Where::Ssh { target: "system@100.69.13.12".into(), port: Some(8022) });
        assert_eq!(parse_ssh(""), Where::Unknown);
        assert_eq!(known_ssh("comintern"), Some("genosse@comintern.taile6163a.ts.net"));
        assert_eq!(known_ssh("pixel"), Some("system@100.69.13.12:8022"));
        assert_eq!(known_ssh("elsewhere"), None);
    }
    #[test]
    fn ssh_never_asks_and_never_hangs() {
        let a = ssh_args("u@h", Some(8022), "kill -s TERM 5");
        assert_eq!(a, ["-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "-p", "8022", "u@h", "kill -s TERM 5"]);
        assert_eq!(ssh_args("u@h", None, "x").len(), 6);
    }
    #[test]
    fn where_for_a_machine() {
        assert_eq!(where_for("x", "127.0.0.1:9851", None), Where::Local);
        assert_eq!(where_for("x", "192.0.2.1:9851", None), Where::Unknown);
        assert_eq!(where_for("x", "192.0.2.1:9851", Some("a@b")), Where::Ssh { target: "a@b".into(), port: None });
        assert!(matches!(where_for("comintern", "192.0.2.1:9851", None), Where::Ssh { .. }));
    }
    #[test]
    fn last_line_of_an_error() {
        assert_eq!(last_line("Warning: x\nbash: line 1: kill: (1) - Operation not permitted\n\n"), "bash: line 1: kill: (1) - Operation not permitted");
        assert_eq!(last_line(""), "failed");
    }
    #[test]
    fn local_kill_really_signals() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = std::process::Command::new("sleep").arg("60").spawn().expect("sleep");
        let d = run(&Job::Kill { mi: 0, pid: child.id(), sig: 0 }, &Where::Local);
        assert_eq!(d, Done::Kill { mi: 0, pid: child.id(), res: Ok(()) });
        assert_eq!(child.wait().expect("wait").signal(), Some(libc::SIGTERM));
        // gone now: the refusal comes back as text
        let Done::Kill { res: Err(e), .. } = run(&Job::Kill { mi: 0, pid: child.id(), sig: 0 }, &Where::Local) else { panic!("expected a refusal") };
        assert!(e.to_lowercase().contains("no such process"), "{e}");
    }
    #[test]
    fn never_signals_pid_zero_or_one_or_without_a_way() {
        for pid in [0, 1] {
            assert!(matches!(run(&Job::Kill { mi: 0, pid, sig: 0 }, &Where::Local), Done::Kill { res: Err(_), .. }));
        }
        let Done::Kill { res: Err(e), .. } = run(&Job::Kill { mi: 0, pid: 4_000_000, sig: 0 }, &Where::Unknown) else { panic!() };
        assert!(e.contains("ssh"), "{e}");
    }
    #[test]
    fn local_full_command_line() {
        let Done::Cmdline { res: Ok(c), .. } = run(&Job::Cmdline { mi: 0, pid: std::process::id() }, &Where::Local) else { panic!() };
        assert!(!c.is_empty() && !c.contains('\0'), "{c:?}");
    }

    // --- keys ---

    #[test]
    fn down_enters_the_list_and_k_walks_the_kill_dialog() {
        let (mut ui, ms) = focused();
        assert_eq!(key(&mut ui, KeyCode::Down, &ms), Outcome::Used);
        assert_eq!(ui.panel(0).sel, Some(20), "the first row of the default order");
        assert_eq!(key(&mut ui, KeyCode::Char('k'), &ms), Outcome::Used);
        assert_eq!(ui.modal, Some(Modal::Kill { mi: 0, pid: 20, name: "python3".into(), sig: 0, stage: Stage::Choose }));
        keys(&mut ui, &ms, &[KeyCode::Down, KeyCode::Enter]);
        assert_eq!(ui.modal, Some(Modal::Kill { mi: 0, pid: 20, name: "python3".into(), sig: 1, stage: Stage::Confirm }));
        // Enter does not confirm: only y does
        assert_eq!(key(&mut ui, KeyCode::Enter, &ms), Outcome::Used);
        assert!(matches!(ui.modal, Some(Modal::Kill { stage: Stage::Confirm, .. })));
        assert_eq!(key(&mut ui, KeyCode::Char('y'), &ms), Outcome::Run(Job::Kill { mi: 0, pid: 20, sig: 1 }));
        assert!(matches!(ui.modal, Some(Modal::Kill { stage: Stage::Sending, .. })));
        done(&mut ui, Done::Kill { mi: 0, pid: 20, res: Err("Operation not permitted".into()) });
        assert!(matches!(&ui.modal, Some(Modal::Kill { stage: Stage::Done(Err(e)), .. }) if e == "Operation not permitted"));
        assert_eq!(key(&mut ui, KeyCode::Char('x'), &ms), Outcome::Used);
        assert_eq!(ui.modal, None);
    }
    #[test]
    fn n_and_esc_back_out_of_a_kill() {
        for back in [KeyCode::Char('n'), KeyCode::Esc] {
            let (mut ui, ms) = focused();
            let out = keys(&mut ui, &ms, &[KeyCode::Down, KeyCode::Char('k'), KeyCode::Enter, back]);
            assert!(out.iter().all(|o| *o == Outcome::Used), "{out:?}");
            assert_eq!(ui.modal, None);
        }
    }
    #[test]
    fn q_does_not_quit_inside_a_dialog() {
        let (mut ui, ms) = focused();
        keys(&mut ui, &ms, &[KeyCode::Down, KeyCode::Char('k')]);
        assert_eq!(key(&mut ui, KeyCode::Char('q'), &ms), Outcome::Used);
    }
    #[test]
    fn a_process_that_went_away_is_not_signalled() {
        let (mut ui, ms) = focused();
        keys(&mut ui, &ms, &[KeyCode::Down, KeyCode::Char('k'), KeyCode::Enter]);
        // same pid, another program: the pid was reused
        let later = [machine(vec![pr(20, "innocent", 1.0, 5)])];
        assert_eq!(key(&mut ui, KeyCode::Char('y'), &later), Outcome::Used);
        assert!(matches!(&ui.modal, Some(Modal::Kill { stage: Stage::Done(Err(e)), .. }) if e.contains("gone")));
    }
    #[test]
    fn k_without_a_selection_does_nothing() {
        let (mut ui, ms) = focused();
        assert_eq!(key(&mut ui, KeyCode::Char('k'), &ms), Outcome::Used);
        assert_eq!(ui.modal, None);
    }
    #[test]
    fn slash_types_a_filter() {
        let (mut ui, ms) = focused();
        let out = keys(&mut ui, &ms, &[KeyCode::Char('/'), KeyCode::Char('q'), KeyCode::Char('k'), KeyCode::Char('1'), KeyCode::Backspace]);
        assert!(out.iter().all(|o| *o == Outcome::Used), "typed keys never reach quit, kill or fold: {out:?}");
        assert_eq!((ui.panel(0).filter.clone().as_str(), ui.panel(0).typing), ("qk", true));
        key(&mut ui, KeyCode::Enter, &ms);
        assert_eq!((ui.panel(0).filter.clone().as_str(), ui.panel(0).typing), ("qk", false));
        // Esc: first the filter, then the selection, then it is not ours any more
        key(&mut ui, KeyCode::Char('/'), &ms);
        assert_eq!(key(&mut ui, KeyCode::Esc, &ms), Outcome::Used);
        assert_eq!((ui.panel(0).filter.clone().as_str(), ui.panel(0).typing), ("", false));
        key(&mut ui, KeyCode::Down, &ms);
        assert_eq!(key(&mut ui, KeyCode::Esc, &ms), Outcome::Used);
        assert_eq!(ui.panel(0).sel, None);
        assert_eq!(key(&mut ui, KeyCode::Esc, &ms), Outcome::Pass);
    }
    #[test]
    fn slash_with_nothing_focused_goes_to_the_first_open_machine() {
        let ms = [machine(sample()), machine(sample())];
        let mut ui = Ui::default();
        ui.toggle_fold(0);
        assert_eq!(key(&mut ui, KeyCode::Char('/'), &ms), Outcome::Used);
        assert_eq!(ui.focus, Some(Target::Procs(1)));
        assert!(ui.panel(1).typing);
    }
    #[test]
    fn other_keys_pass_when_no_process_panel_is_active() {
        let ms = [machine(sample())];
        let mut ui = Ui::default();
        for c in [KeyCode::Down, KeyCode::Char('k'), KeyCode::Char('s'), KeyCode::Enter, KeyCode::Char('q'), KeyCode::Esc] {
            assert_eq!(key(&mut ui, c, &ms), Outcome::Pass, "{c:?}");
        }
    }
    #[test]
    fn enter_opens_the_detail_and_asks_for_the_full_command_line() {
        let (mut ui, ms) = focused();
        assert_eq!(key(&mut ui, KeyCode::Enter, &ms), Outcome::Pass, "no selection: the old behaviour (open the big table)");
        key(&mut ui, KeyCode::Down, &ms);
        assert_eq!(key(&mut ui, KeyCode::Enter, &ms), Outcome::Run(Job::Cmdline { mi: 0, pid: 20 }));
        assert_eq!(ui.modal, Some(Modal::Detail { mi: 0, pid: 20, full: None }));
        done(&mut ui, Done::Cmdline { mi: 0, pid: 99, res: Ok("someone else".into()) });
        assert_eq!(ui.modal, Some(Modal::Detail { mi: 0, pid: 20, full: None }), "an answer for another process is dropped");
        done(&mut ui, Done::Cmdline { mi: 0, pid: 20, res: Ok("python3 a b c".into()) });
        assert_eq!(ui.modal, Some(Modal::Detail { mi: 0, pid: 20, full: Some(Ok("python3 a b c".into())) }));
        // k from the detail goes on to the kill dialog
        key(&mut ui, KeyCode::Char('k'), &ms);
        assert!(matches!(ui.modal, Some(Modal::Kill { pid: 20, stage: Stage::Choose, .. })));
    }
    #[test]
    fn s_changes_the_order_and_keeps_the_selection() {
        let (mut ui, ms) = focused();
        key(&mut ui, KeyCode::Down, &ms);
        assert_eq!(key(&mut ui, KeyCode::Char('s'), &ms), Outcome::Used);
        assert_eq!(ui.panel(0).sort, SortBy::Cpu);
        assert_eq!(ui.panel(0).sel, Some(20));
    }
    #[test]
    fn works_in_the_big_table_too() {
        let ms = [machine(sample())];
        let mut ui = Ui { expanded: Some(Target::Procs(0)), ..Ui::default() };
        assert_eq!(key(&mut ui, KeyCode::Down, &ms), Outcome::Used);
        assert_eq!(ui.panel(0).sel, Some(20));
    }

    // --- mouse ---

    #[test]
    fn clicking_a_row_selects_it_and_again_opens_it() {
        let (mut ui, ms) = focused();
        ui.focus = None;
        ui.proc_hits = vec![(Rect::new(0, 5, 40, 1), 0, Hit::Row(30)), (Rect::new(10, 4, 5, 1), 0, Hit::Col(SortBy::Mem))];
        assert_eq!(click(&mut ui, 3, 5, &ms), Outcome::Used);
        assert_eq!((ui.panel(0).sel, ui.focus.clone()), (Some(30), Some(Target::Procs(0))));
        assert_eq!(click(&mut ui, 3, 5, &ms), Outcome::Run(Job::Cmdline { mi: 0, pid: 30 }));
        assert!(matches!(ui.modal, Some(Modal::Detail { pid: 30, .. })));
        // a click anywhere closes a dialog
        assert_eq!(click(&mut ui, 70, 20, &ms), Outcome::Used);
        assert_eq!(ui.modal, None);
        assert_eq!(click(&mut ui, 70, 20, &ms), Outcome::Pass);
    }
    #[test]
    fn clicking_a_column_sorts_by_it_and_again_goes_back() {
        let (mut ui, ms) = focused();
        ui.proc_hits = vec![(Rect::new(10, 4, 5, 1), 0, Hit::Col(SortBy::Mem))];
        assert_eq!(click(&mut ui, 12, 4, &ms), Outcome::Used);
        assert_eq!(ui.panel(0).sort, SortBy::Mem);
        click(&mut ui, 12, 4, &ms);
        assert_eq!(ui.panel(0).sort, SortBy::Auto);
    }

    #[test]
    fn feed_command_is_ssh_that_notices_a_dead_link() {
        let a = feed_args(&Where::Ssh { target: "system@100.69.13.12".into(), port: Some(8022) }, "sudo -n col --stdout").expect("reachable");
        assert_eq!(a[0], "ssh");
        assert!(a.windows(2).any(|w| w[0] == "-p" && w[1] == "8022"));
        assert!(a.contains(&"BatchMode=yes".to_string()) && a.contains(&"ServerAliveInterval=5".to_string()));
        assert_eq!(a[a.len() - 2..], ["system@100.69.13.12".to_string(), "sudo -n col --stdout".to_string()]);
        // the viewer on the machine itself needs no ssh
        assert_eq!(feed_args(&Where::Local, "col --stdout"), Some(vec!["sh".to_string(), "-c".to_string(), "col --stdout".to_string()]));
        assert_eq!(feed_args(&Where::Unknown, "col"), None);
    }
}
