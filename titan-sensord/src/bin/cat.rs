//! titan-sensors-cat: print a stream of titan-sensord's, one reading per line (a look at the
//! sensors from a shell; the protocol's binary records aren't readable with socat).
//!
//!     titan-sensors-cat STREAM[@HZ]... [--keep] [-n COUNT]
//!
//! e.g. `titan-sensors-cat gravity@10 motion@10`. Each line: the stream, the time (s,
//! monotonic), x y z (device axes), and for the derived streams the screen form (x right, y
//! down). An on-change stream's state at subscription is marked "initial". Ends after COUNT
//! readings (all streams together), or on Ctrl-C.

use std::time::Duration;
use titan_sensors::{Client, FLAG_INITIAL, stream_name, wait_readable};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let keep = args.iter().any(|a| a == "--keep");
    let count: Option<usize> = args.iter().position(|a| a == "-n").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok());
    let streams: Vec<(String, u32)> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| !a.starts_with('-') && !(*i > 0 && args[i - 1] == "-n"))
        .map(|(_, a)| match a.split_once('@') {
            Some((s, hz)) => (s.to_string(), hz.parse().unwrap_or(0)),
            None => (a.clone(), 0),
        })
        .collect();
    if streams.is_empty() {
        eprintln!("usage: titan-sensors-cat STREAM[@HZ]... [--keep] [-n COUNT]");
        eprintln!("streams: acc gyro mag light prox gravity motion spin");
        std::process::exit(2);
    }
    let Some(mut c) = Client::connect() else {
        eprintln!("titan-sensors-cat: titan-sensord isn't running ({})", titan_sensors::sock_path());
        std::process::exit(1);
    };
    for (s, hz) in &streams {
        if !c.subscribe(s, *hz, keep) {
            eprintln!("titan-sensors-cat: {s}: not available");
            std::process::exit(1);
        }
    }
    let mut n = 0;
    loop {
        wait_readable(c.fd(), Duration::from_secs(3600));
        let Some(rs) = c.read() else {
            eprintln!("titan-sensors-cat: the server went away");
            std::process::exit(1);
        };
        for r in rs {
            let name = stream_name(r.id).unwrap_or("?");
            let derived = r.id >= 6;
            println!(
                "{name} {:.3} {:.4} {:.4} {:.4}{}{}",
                r.secs(),
                r.v[0],
                r.v[1],
                r.v[2],
                if derived { format!(" screen {:.4} {:.4}", r.screen[0], r.screen[1]) } else { String::new() },
                if r.flags & FLAG_INITIAL != 0 { " initial" } else { "" }
            );
            n += 1;
            if count.is_some_and(|c| n >= c) {
                return;
            }
        }
    }
}
