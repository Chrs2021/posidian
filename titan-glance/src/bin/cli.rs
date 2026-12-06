//! titan-glance: put a pill on Home from a shell (scripts, tests).
//!
//!     titan-glance ID TEXT [--app APP] [--label LABEL] [--priority N] [--ttl SECONDS]
//!
//! The pill stays while this runs (it waits until killed, or the ttl ends): a pill lives as long
//! as the connection that posted it. Run it in the background; kill it to take the pill away.

use std::time::{Duration, Instant};
use titan_glance::{Client, Pill};

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let opt = |k: &str| a.iter().position(|x| x == k).and_then(|i| a.get(i + 1)).cloned();
    let pos: Vec<&String> = a.iter().enumerate().filter(|(i, x)| !x.starts_with("--") && !(*i > 0 && a[i - 1].starts_with("--"))).map(|(_, x)| x).collect();
    let (Some(id), Some(text)) = (pos.first(), pos.get(1)) else {
        eprintln!("usage: titan-glance ID TEXT [--app APP] [--label LABEL] [--priority N] [--ttl SECONDS]");
        std::process::exit(2);
    };
    let mut p = Pill::new(text);
    if let Some(v) = opt("--app") {
        p = p.app(&v);
    }
    if let Some(v) = opt("--label") {
        p = p.label(&v);
    }
    p = p.priority(opt("--priority").and_then(|v| v.parse().ok()).unwrap_or(0));
    let ttl: u64 = opt("--ttl").and_then(|v| v.parse().ok()).unwrap_or(0);
    p = p.ttl(ttl);
    let mut c = Client::new();
    c.post(id, p);
    if !c.connected() {
        eprintln!("titan-glance: the shell isn't listening ({}); waiting for it", titan_glance::sock_path());
    }
    let start = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(2));
        c.tick();
        if ttl > 0 && start.elapsed().as_secs() >= ttl {
            break;
        }
    }
}
