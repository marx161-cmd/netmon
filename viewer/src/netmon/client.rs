//! One thread per machine: connect to its collector, read NDJSON snapshots,
//! forward them to the UI; on any error report it, wait, reconnect.

use std::io::{BufRead, BufReader};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use netmon_proto::Snapshot;

pub enum Msg {
    Snap(usize, Box<Snapshot>),
    /// The collector's history backlog (oldest first) and the `t` of the first live
    /// snapshot after it: ages are taken against that, so clock skew does not matter.
    Backlog(usize, Vec<Snapshot>, u64),
    Down(usize, String),
}

pub fn spawn(idx: usize, addr: String, tx: Sender<Msg>) {
    std::thread::Builder::new()
        .name(format!("client-{idx}"))
        .spawn(move || {
            loop {
                let err = run_once(idx, &addr, &tx);
                if tx.send(Msg::Down(idx, err)).is_err() {
                    return; // UI gone
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        })
        .expect("spawn client thread");
}

fn run_once(idx: usize, addr: &str, tx: &Sender<Msg>) -> String {
    let sa = match addr.to_socket_addrs().map(|mut a| a.next()) {
        Ok(Some(sa)) => sa,
        Ok(None) => return format!("{addr}: no address"),
        Err(e) => return format!("{addr}: {e}"),
    };
    let s = match TcpStream::connect_timeout(&sa, Duration::from_secs(3)) {
        Ok(s) => s,
        Err(e) => return e.to_string(),
    };
    // The collector pushes about once per second; 6 s of silence = dead link.
    let _ = s.set_read_timeout(Some(Duration::from_secs(6)));
    pump(idx, BufReader::with_capacity(256 * 1024, s), tx)
}

/// Read snapshot lines until the stream ends or breaks; returns why it ended.
fn pump(idx: usize, mut r: impl BufRead, tx: &Sender<Msg>) -> String {
    let mut line = String::new();
    // backlog lines (bl: true) are held until the first live line arrives
    let mut backlog: Vec<Snapshot> = Vec::new();
    loop {
        line.clear();
        match r.read_line(&mut line) {
            Ok(0) => return "collector closed the connection".into(),
            Ok(_) => match serde_json::from_str::<Snapshot>(&line) {
                Ok(snap) if snap.bl => backlog.push(snap),
                Ok(snap) => {
                    if !backlog.is_empty() && tx.send(Msg::Backlog(idx, std::mem::take(&mut backlog), snap.t)).is_err() {
                        return String::new();
                    }
                    if tx.send(Msg::Snap(idx, Box::new(snap))).is_err() {
                        return String::new();
                    }
                }
                Err(e) => return format!("bad data: {e}"),
            },
            Err(e) => return e.to_string(),
        }
    }
}

/// A collector that runs only while somebody looks: `argv` (ssh to the machine, running the collector with
/// `--stdout`) is started by `open` and killed by `close`; its output is the snapshot stream. While open, a
/// command that ends is reported and started again. Nothing runs before the first `open`.
pub struct Demand {
    want: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    thread: std::thread::Thread,
}

impl Demand {
    pub fn spawn(idx: usize, argv: Vec<String>, tx: Sender<Msg>) -> Self {
        let want = Arc::new(AtomicBool::new(false));
        let child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let (w, c) = (want.clone(), child.clone());
        let handle = std::thread::Builder::new()
            .name(format!("demand-{idx}"))
            .spawn(move || {
                loop {
                    if !w.load(Ordering::SeqCst) {
                        std::thread::park_timeout(Duration::from_millis(500));
                        continue;
                    }
                    let err = Self::run_once(idx, &argv, &tx, &w, &c);
                    if !w.load(Ordering::SeqCst) {
                        continue; // closed on purpose: no error to report
                    }
                    if tx.send(Msg::Down(idx, err)).is_err() {
                        return; // UI gone
                    }
                    std::thread::park_timeout(Duration::from_secs(2));
                }
            })
            .expect("spawn demand thread");
        Self { want, child, thread: handle.thread().clone() }
    }

    fn run_once(idx: usize, argv: &[String], tx: &Sender<Msg>, want: &AtomicBool, slot: &Mutex<Option<Child>>) -> String {
        let Some((prog, rest)) = argv.split_first() else { return "no command".into() };
        let mut child = match Command::new(prog).args(rest).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => return format!("{prog}: {e}"),
        };
        let (out, errs) = (child.stdout.take(), child.stderr.take());
        *slot.lock().unwrap() = Some(child);
        if !want.load(Ordering::SeqCst) {
            Self::stop(slot); // closed while it was starting
        }
        let end = out.map(|o| pump(idx, BufReader::with_capacity(256 * 1024, o), tx)).unwrap_or_default();
        Self::stop(slot);
        // what ssh or the remote command said last is the better reason
        let mut said = String::new();
        if let Some(mut e) = errs {
            let _ = std::io::Read::read_to_string(&mut e, &mut said);
        }
        said.lines().map(str::trim).rfind(|l| !l.is_empty()).map(String::from).unwrap_or(end)
    }

    /// Kill and reap the running command, if any.
    fn stop(slot: &Mutex<Option<Child>>) {
        if let Some(mut c) = slot.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    pub fn open(&self) {
        self.want.store(true, Ordering::SeqCst);
        self.thread.unpark();
    }

    pub fn close(&self) {
        self.want.store(false, Ordering::SeqCst);
        Self::stop(&self.child);
    }

    pub fn is_open(&self) -> bool {
        self.want.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn pid(&self) -> Option<u32> {
        self.child.lock().unwrap().as_ref().map(Child::id)
    }
}

impl Drop for Demand {
    fn drop(&mut self) {
        self.close();
    }
}

/// Is an on-demand machine at home? Runs a local command now and then; exit 0 = at home. A command that
/// fails to run counts as away.
pub struct Presence {
    home: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: std::thread::Thread,
}

impl Presence {
    pub fn spawn(argv: Vec<String>, every: Duration) -> Self {
        let home = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (h, s) = (home.clone(), stop.clone());
        let handle = std::thread::Builder::new()
            .name("presence".into())
            .spawn(move || {
                while !s.load(Ordering::SeqCst) {
                    let ok = argv.split_first().is_some_and(|(prog, rest)| {
                        Command::new(prog).args(rest).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|st| st.success())
                    });
                    h.store(ok, Ordering::SeqCst);
                    std::thread::park_timeout(every);
                }
            })
            .expect("spawn presence thread");
        Self { home, stop, thread: handle.thread().clone() }
    }

    pub fn home(&self) -> bool {
        self.home.load(Ordering::SeqCst)
    }
}

impl Drop for Presence {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.unpark();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Instant;

    use super::*;

    fn line(t: u64, bl: bool) -> String {
        let mut s: Snapshot = serde_json::from_str(include_str!("testdata/snap.json")).expect("fixture parses");
        s.t = t;
        s.bl = bl;
        let mut l = serde_json::to_string(&s).expect("serializes");
        l.push('\n');
        l
    }
    fn alive(pid: u32) -> bool {
        // SAFETY: signal 0 only asks whether the process exists
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }
    /// A stand-in for "ssh phone collector --stdout": prints one sample every 0.1 s until killed.
    fn fake_collector(tag: &str) -> Vec<String> {
        let file = std::env::temp_dir().join(format!("netmon-test-{}-{tag}.json", std::process::id()));
        std::fs::write(&file, line(5_000, false)).expect("write fixture");
        vec!["sh".into(), "-c".into(), format!("while :; do cat '{}'; sleep 0.1; done", file.display())]
    }
    fn wait_snap(rx: &mpsc::Receiver<Msg>, secs: u64) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if let Ok(Msg::Snap(..)) = rx.recv_timeout(Duration::from_millis(100)) {
                return true;
            }
        }
        false
    }

    #[test]
    fn pump_holds_the_backlog_until_the_first_live_line() {
        let (tx, rx) = mpsc::channel();
        let text = format!("{}{}{}", line(1_000, true), line(2_000, true), line(3_000, false));
        let end = pump(7, std::io::Cursor::new(text), &tx);
        assert!(end.contains("closed"), "{end}");
        assert!(matches!(rx.try_recv(), Ok(Msg::Backlog(7, v, 3_000)) if v.len() == 2));
        assert!(matches!(rx.try_recv(), Ok(Msg::Snap(7, s)) if s.t == 3_000));
    }

    #[test]
    fn demand_runs_its_command_only_while_open() {
        let (tx, rx) = mpsc::channel();
        let d = Demand::spawn(2, fake_collector("open"), tx);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!d.is_open() && d.pid().is_none(), "nothing runs before the panel is opened");
        assert!(rx.try_recv().is_err());

        d.open();
        assert!(wait_snap(&rx, 5), "samples arrive once it is open");
        let pid = d.pid().expect("its command is running");
        assert!(alive(pid));

        d.close();
        let end = Instant::now() + Duration::from_secs(3);
        while alive(pid) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(pid), "closing ends the command");
        std::thread::sleep(Duration::from_millis(300));
        while rx.try_recv().is_ok() {}
        std::thread::sleep(Duration::from_millis(400));
        assert!(rx.try_recv().is_err(), "and nothing arrives any more, no error either");

        d.open();
        assert!(wait_snap(&rx, 5), "opening again starts it again");
    }

    #[test]
    fn demand_passes_on_why_the_command_failed() {
        let (tx, rx) = mpsc::channel();
        let d = Demand::spawn(0, vec!["sh".into(), "-c".into(), "echo 'sudo: a password is required' >&2; exit 1".into()], tx);
        d.open();
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Msg::Down(0, e)) => assert!(e.contains("a password is required"), "{e}"),
            _ => panic!("expected the failure"),
        }
    }

    #[test]
    fn dropping_a_demand_ends_its_command() {
        let (tx, rx) = mpsc::channel();
        let d = Demand::spawn(0, fake_collector("drop"), tx);
        d.open();
        assert!(wait_snap(&rx, 5));
        let pid = d.pid().expect("running");
        drop(d);
        let end = Instant::now() + Duration::from_secs(3);
        while alive(pid) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(pid));
    }

    #[test]
    fn presence_reads_home_from_the_exit_code() {
        let sh = |c: &str| vec!["sh".to_string(), "-c".to_string(), c.to_string()];
        let wait = |p: &Presence, want: bool| {
            let t0 = Instant::now();
            while p.home() != want && t0.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(20));
            }
            p.home()
        };
        let home = Presence::spawn(sh("exit 0"), Duration::from_secs(60));
        assert!(wait(&home, true), "exit 0 = at home, checked right at the start");
        let away = Presence::spawn(sh("exit 1"), Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!away.home(), "exit 1 = away");
        let broken = Presence::spawn(vec!["/nonexistent/netmon-home-check".into()], Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!broken.home(), "a check that cannot run counts as away");
    }

    #[test]
    fn presence_follows_a_change() {
        let dir = std::env::temp_dir().join(format!("netmon-presence-{}", std::process::id()));
        let _ = std::fs::remove_file(&dir);
        let p = Presence::spawn(vec!["test".into(), "-e".into(), dir.to_string_lossy().into_owned()], Duration::from_millis(50));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!p.home());
        std::fs::write(&dir, b"").expect("write");
        let t0 = Instant::now();
        while !p.home() && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(p.home(), "came home");
        std::fs::remove_file(&dir).expect("remove");
        let t0 = Instant::now();
        while p.home() && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!p.home(), "left again");
    }
}
