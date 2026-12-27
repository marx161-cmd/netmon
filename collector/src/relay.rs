//! `--relay`: one shared feed for a machine whose collector runs on demand (the Pixel).
//!
//! `netmon-collector --relay --bind ADDR:PORT -- CMD ARG...` runs no collector itself. While at least one
//! viewer is connected it runs CMD (ssh to the machine, `netmon-collector --stdout` there) once and passes
//! its samples on to every viewer, so any number of viewers means one collector on that machine. A viewer
//! that connects later first gets the history gathered so far. When the last viewer has been gone for
//! `GRACE` the command is ended; when the command ends by itself every viewer is dropped (it reconnects,
//! which starts the command again).
//!
//! `--tap ADDR:PORT` is the other end for programs that read a command's output: connect, copy to stdout.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long the command keeps running after the last viewer left (a viewer being restarted, a short drop).
const GRACE: Duration = Duration::from_secs(10);
const MAX_CLIENTS: usize = 16;

#[derive(Default)]
pub struct Feed {
    /// Counts live samples; a client sends the current line whenever this moved.
    seq: u64,
    line: Arc<String>,
    /// History for viewers that connect later: backlog lines as they came, plus a stripped copy of every live one.
    backlog: VecDeque<Arc<String>>,
    /// Counts ends of the command: a client whose run is over is dropped.
    run: u64,
    clients: usize,
}

impl Feed {
    /// One line from the command (without its line end). `keep`: how many history lines are kept.
    pub fn take(&mut self, line: &str, keep: usize) {
        let Ok(mut snap) = serde_json::from_str::<netmon_proto::Snapshot>(line) else { return };
        if !snap.bl {
            self.seq += 1;
            self.line = Arc::new(format!("{line}\n"));
            // the history copy: same sample without the process list, marked as backlog
            snap.procs = Vec::new();
            snap.bl = true;
            self.backlog.push_back(Arc::new(format!("{}\n", serde_json::to_string(&snap).unwrap_or_default())));
        } else {
            self.backlog.push_back(Arc::new(format!("{line}\n")));
        }
        while self.backlog.len() > keep {
            self.backlog.pop_front();
        }
    }

    /// The command ended: nothing of this run is of use to a later one.
    pub fn ended(&mut self) {
        self.run += 1;
        self.backlog.clear();
        self.line = Arc::default();
    }
}

type Shared = Arc<(Mutex<Feed>, Condvar)>;

fn serve(mut s: TcpStream, shared: Shared) {
    let _ = s.set_nodelay(true);
    let (m, cv) = &*shared;
    let (run, mut seen, backlog) = {
        let g = m.lock().unwrap();
        (g.run, g.seq, g.backlog.iter().map(|l| l.as_str()).collect::<String>())
    };
    let _ = s.set_write_timeout(Some(Duration::from_secs(15)));
    if !backlog.is_empty() && s.write_all(backlog.as_bytes()).is_err() {
        return;
    }
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    loop {
        let line = {
            let mut g = m.lock().unwrap();
            while g.seq == seen && g.run == run {
                g = cv.wait(g).unwrap();
            }
            if g.run != run {
                return;
            }
            seen = g.seq;
            g.line.clone()
        };
        if s.write_all(line.as_bytes()).is_err() {
            return;
        }
    }
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

pub fn relay(bind: &str, cmd: &[String], keep: usize) -> ! {
    let Some((prog, rest)) = cmd.split_first() else {
        eprintln!("netmon-collector --relay: no command after --");
        std::process::exit(2);
    };
    let listener = TcpListener::bind(bind).unwrap_or_else(|e| {
        eprintln!("netmon-collector: cannot bind {bind}: {e}");
        std::process::exit(1);
    });
    eprintln!("netmon-collector: relay on {bind} for: {}", cmd.join(" "));
    let shared: Shared = Arc::new((Mutex::new(Feed::default()), Condvar::new()));
    let sh = shared.clone();
    std::thread::Builder::new()
        .name("accept".into())
        .spawn(move || {
            for s in listener.incoming().flatten() {
                {
                    let mut g = sh.0.lock().unwrap();
                    if g.clients >= MAX_CLIENTS {
                        continue; // drops the stream
                    }
                    g.clients += 1;
                    sh.1.notify_all();
                }
                let sh = sh.clone();
                let _ = std::thread::Builder::new().name("client".into()).stack_size(64 * 1024).spawn(move || {
                    serve(s, sh.clone());
                    sh.0.lock().unwrap().clients -= 1;
                    sh.1.notify_all();
                });
            }
        })
        .expect("spawn accept thread");

    let (m, cv) = &*shared;
    loop {
        // nothing runs until somebody watches
        {
            let mut g = m.lock().unwrap();
            while g.clients == 0 {
                g = cv.wait(g).unwrap();
            }
        }
        match Command::new(prog).args(rest).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn() {
            Err(e) => eprintln!("netmon-collector: {prog}: {e}"),
            Ok(mut child) => {
                let out = child.stdout.take().expect("piped stdout");
                let mut alone_since: Option<Instant> = None;
                for line in BufReader::with_capacity(256 * 1024, out).lines() {
                    let Ok(line) = line else { break };
                    let mut g = m.lock().unwrap();
                    g.take(&line, keep);
                    cv.notify_all();
                    if g.clients > 0 {
                        alone_since = None;
                    } else if alone_since.get_or_insert_with(Instant::now).elapsed() >= GRACE {
                        break;
                    }
                }
                stop(&mut child);
            }
        }
        m.lock().unwrap().ended();
        cv.notify_all();
        // a command that fails at once (machine away) is not started in a tight loop
        std::thread::sleep(Duration::from_secs(2));
    }
}

pub fn tap(addr: &str) -> ! {
    let s = TcpStream::connect(addr).unwrap_or_else(|e| {
        eprintln!("no shared feed on {addr}: {e}");
        std::process::exit(1);
    });
    let mut out = std::io::stdout().lock();
    for line in BufReader::with_capacity(256 * 1024, s).lines() {
        let Ok(line) = line else { break };
        if out.write_all(line.as_bytes()).is_err() || out.write_all(b"\n").is_err() || out.flush().is_err() {
            std::process::exit(0);
        }
    }
    eprintln!("the shared feed on {addr} ended (machine not reachable?)");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(t: u64, bl: bool) -> String {
        let s = netmon_proto::Snapshot { t, bl, procs: vec![netmon_proto::Proc::default()], ..Default::default() };
        serde_json::to_string(&s).unwrap()
    }

    #[test]
    fn a_live_sample_becomes_the_current_line_and_a_stripped_history_line() {
        let mut f = Feed::default();
        let live = sample(5, false);
        f.take(&live, 10);
        assert_eq!(f.seq, 1);
        assert_eq!(*f.line, format!("{live}\n"), "passed on as it came, process list included");
        let h: netmon_proto::Snapshot = serde_json::from_str(&f.backlog[0]).unwrap();
        assert!(h.bl && h.procs.is_empty() && h.t == 5);
    }

    #[test]
    fn a_backlog_line_is_history_only() {
        let mut f = Feed::default();
        f.take(&sample(1, true), 10);
        assert_eq!((f.seq, f.backlog.len()), (0, 1));
        assert!(f.line.is_empty(), "not shown as a live sample");
    }

    #[test]
    fn history_is_capped_and_garbage_ignored() {
        let mut f = Feed::default();
        for t in 0..5 {
            f.take(&sample(t, false), 3);
        }
        f.take("not json", 3);
        assert_eq!((f.seq, f.backlog.len()), (5, 3));
        let oldest: netmon_proto::Snapshot = serde_json::from_str(&f.backlog[0]).unwrap();
        assert_eq!(oldest.t, 2);
    }

    #[test]
    fn the_end_of_the_command_drops_its_history_and_its_viewers() {
        let mut f = Feed::default();
        f.take(&sample(1, false), 3);
        f.ended();
        assert_eq!(f.run, 1, "clients of the old run are dropped");
        assert!(f.backlog.is_empty() && f.line.is_empty());
    }
}
