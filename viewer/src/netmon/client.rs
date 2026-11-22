//! One thread per machine: connect to its collector, read NDJSON snapshots,
//! forward them to the UI; on any error report it, wait, reconnect.

use std::io::{BufRead, BufReader};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::Sender;
use std::time::Duration;

use netmon_proto::Snapshot;

pub enum Msg {
    Snap(usize, Box<Snapshot>),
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
    let mut r = BufReader::new(s);
    let mut line = String::new();
    loop {
        line.clear();
        match r.read_line(&mut line) {
            Ok(0) => return "collector closed the connection".into(),
            Ok(_) => match serde_json::from_str::<Snapshot>(&line) {
                Ok(snap) => {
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
