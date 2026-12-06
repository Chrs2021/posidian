//! Streaming a series of IR codes back-to-back, with halt support.
//!
//! Codes are sent with their timings unmodified. Consecutive codes with the
//! same carrier are concatenated and played from one open /dev/irtx in short
//! writes (~0.5 s), so progress can be reported per code and a halt takes
//! effect within one write. A code whose last space is shorter than the
//! inter-code gap gets that silence extended (the code itself is unchanged).
//!
//! Halting: SIGINT/SIGTERM stop after the current write; `titan-ir stop`
//! sends SIGTERM to the running transmitter (PID in /run/titan/ir.pid).

use crate::irtx;
use std::fs;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::Duration;

pub const PID_FILE: &str = "/run/titan/ir.pid";
/// bits per write while streaming: 0.5 s at 38 kHz
const STREAM_CHUNK_BITS: u64 = 57_000;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
    fn kill(pid: i32, sig: i32) -> i32;
}
const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

extern "C" fn on_signal(_sig: i32) {
    STOP.store(true, Ordering::SeqCst);
}

pub fn stopped() -> bool {
    STOP.load(Ordering::SeqCst)
}

/// Marks this process as the active transmitter until dropped: installs
/// the halt handlers and writes the PID file for `titan-ir stop`.
pub struct Session;

impl Session {
    pub fn start() -> Session {
        // SAFETY: on_signal only stores an atomic flag
        unsafe {
            signal(SIGINT, on_signal as extern "C" fn(i32) as usize);
            signal(SIGTERM, on_signal as extern "C" fn(i32) as usize);
        }
        let _ = fs::write(PID_FILE, format!("{}\n", std::process::id()));
        Session
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if fs::read_to_string(PID_FILE).map(|s| s.trim() == std::process::id().to_string()).unwrap_or(false) {
            let _ = fs::remove_file(PID_FILE);
        }
    }
}

/// `titan-ir stop`: halt the running transmitter, if any.
pub fn stop_other() -> Result<bool, String> {
    let Ok(s) = fs::read_to_string(PID_FILE) else { return Ok(false) };
    let pid: i32 = s.trim().parse().map_err(|_| format!("bad {PID_FILE}"))?;
    // SAFETY: plain kill(2)
    if unsafe { kill(pid, SIGTERM) } != 0 {
        let _ = fs::remove_file(PID_FILE); // stale
        return Ok(false);
    }
    Ok(true)
}

pub struct Item {
    pub label: String,
    pub carrier: u32,
    pub timings: Vec<u32>,
}

/// sleep in small steps so a halt is noticed
fn pause(us: u64) {
    let mut left = us;
    while left > 0 && !stopped() {
        let step = left.min(20_000);
        sleep(Duration::from_micros(step));
        left -= step;
    }
}

/// Send `items` in order. `gap_us`: minimum silence after each code.
/// Returns the number of codes started (fewer than items.len() if halted).
pub fn run(items: &[Item], gap_us: u32, progress: bool) -> Result<usize, String> {
    if items.is_empty() {
        return Ok(0);
    }
    let _session = Session::start();
    let mut dev = irtx::Device::open(items[0].carrier)?;
    let total = items.len();
    let mut started = 0usize;
    let mut i = 0usize;
    while i < items.len() && !stopped() {
        // a run of codes with the same carrier, concatenated
        let carrier = items[i].carrier;
        let mut timings: Vec<u32> = Vec::new();
        let mut starts: Vec<(u64, usize)> = Vec::new(); // (signal time, item index)
        let mut t = 0u64;
        while i < items.len() && items[i].carrier == carrier {
            let mut code = items[i].timings.clone();
            if code.is_empty() {
                i += 1;
                continue;
            }
            if code.len() % 2 == 1 {
                code.push(0);
            }
            let last = code.last_mut().unwrap();
            if *last < gap_us {
                *last = gap_us;
            }
            starts.push((t, i));
            t += code.iter().map(|&v| v as u64).sum::<u64>();
            timings.extend(code);
            i += 1;
        }
        let plan = irtx::plan_chunked(carrier, &timings, STREAM_CHUNK_BITS)?;
        let mut next = 0usize;
        for (k, w) in plan.writes.iter().enumerate() {
            if stopped() {
                break;
            }
            // codes starting before the next write begins
            let end = plan.writes.get(k + 1).map(|n| n.start_us).unwrap_or(u64::MAX);
            while next < starts.len() && starts[next].0 < end {
                started += 1;
                if progress {
                    println!("{}/{} {}", starts[next].1 + 1, total, items[starts[next].1].label);
                    let _ = std::io::stdout().flush();
                }
                next += 1;
            }
            dev.write(carrier, &w.buf)?;
            pause(w.pause_us);
        }
    }
    if stopped() && progress {
        println!("halted");
    }
    Ok(started)
}
