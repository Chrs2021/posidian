//! titan-gps-probe: drive the MT6631's GNSS receiver without libmnl, from a
//! replay script, and log what the chip answers (docs/gnss.md, "Stage 1").
//!
//!   titan-gps-probe SCRIPT|- [--seconds N] [--patch FILE | --libmnl PATH] [--log FILE] [--quiet]
//!   titan-gps-probe --extract-patch FILE [--libmnl PATH]
//!
//! SCRIPT comes from tools/gnss/session.py (generated) or stpgps-script.py (a
//! capture): `<ms> <type> <payload hex>` per host frame, and `<ms> PATCH`
//! where the firmware patch goes (`-`: the script comes on standard input as
//! the session goes, and the session lasts until that ends): from FILE, else from patch::FIRMWARE once
//! extracted there (--extract-patch), else from the phone's libmnl.so (see
//! titan_gps::patch). Each frame is written at its time; the chip's frames
//! are decoded as they come, logged (`<ms> <type> <seq> <payload hex>`, XOR
//! undone) and counted. At the end: how many of each
//! type arrived, for comparing with a capture of libmnl's own session
//! (stpgps-decode.py).
//!
//! Location must be off (titan-location off): only one process may hold
//! /dev/stpgps, and opening it is what powers the receiver.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use titan_gps::frame::{self, Decoder};
use titan_gps::patch::{self, Patch};

const DEVICE: &str = "/dev/stpgps";

enum Step {
    /// frames written together in one write(), as libmnl did
    Write(Vec<(u8, Vec<u8>)>),
    Patch,
}

fn parse_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// The script's steps, parsed on a thread as its lines come: from a file, or
/// from standard input (`-`), where whoever started the probe may write the
/// session as it goes (titan-gnss-open does, a little ahead of time, so a
/// session has no set length). A step is passed on once the line after its
/// last `+` line is read, or at the end.
fn script_steps(path: &str) -> io::Result<mpsc::Receiver<Result<(u64, Step), String>>> {
    let input: Box<dyn BufRead + Send> = if path == "-" {
        Box::new(BufReader::new(io::stdin()))
    } else {
        Box::new(BufReader::new(File::open(path)?))
    };
    let name = path.to_string();
    let (tx, rx) = mpsc::sync_channel(256);
    thread::spawn(move || {
        let mut pending: Option<(u64, Step)> = None;
        for (n, line) in input.lines().enumerate() {
            let Ok(line) = line else { break };
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parsed = (|| {
                let mut f = line.split_whitespace();
                let time = f.next()?;
                let (more, time) = match time.strip_prefix('+') {
                    Some(t) => (true, t),
                    None => (false, time),
                };
                let ms: u64 = time.parse().ok()?;
                match f.next()? {
                    "PATCH" => Some((ms, more, None)),
                    kind => Some((ms, more, Some((u8::from_str_radix(kind, 16).ok()?,
                                                  parse_hex(f.next().unwrap_or(""))?)))),
                }
            })();
            let Some((ms, more, frame)) = parsed else {
                let _ = tx.send(Err(format!("{name}:{}: bad line", n + 1)));
                return;
            };
            match (frame, &mut pending) {
                (Some(frame), Some((_, Step::Write(frames)))) if more => frames.push(frame),
                (frame, _) => {
                    if let Some(step) = pending.take() {
                        if tx.send(Ok(step)).is_err() {
                            return;
                        }
                    }
                    pending = Some((ms, match frame {
                        Some(frame) => Step::Write(vec![frame]),
                        None => Step::Patch,
                    }));
                }
            }
        }
        if let Some(step) = pending {
            let _ = tx.send(Ok(step));
        }
    });
    Ok(rx)
}

/// one write(), as libmnl does (a frame, or a moment's frames). With no
/// window space on the STP
/// link the driver takes nothing and returns ENOSPC ("native process should
/// not call GPS_write with no delay at all", stp_chrdev_gps.c): wait a
/// little and try again (libmnl's firmware chunks go about 11 ms apart).
fn write_frame(dev: &mut File, f: &[u8]) -> io::Result<()> {
    let give_up = Instant::now() + Duration::from_secs(2);
    let mut off = 0;
    while off < f.len() {
        match dev.write(&f[off..]) {
            Ok(n) => off += n,
            Err(e) if e.raw_os_error() == Some(28) && Instant::now() < give_up => {
                thread::sleep(Duration::from_millis(3));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// the chip's answer to the session header, and to each firmware chunk:
/// `32 [u16 n]` acknowledges chunk n (from 1; sent raw, not XORed), about
/// 10 ms after it. Now and then one doesn't come: libmnl then sends the
/// chunk again, and so does the probe (CHUNK_TRIES writes in all).
const HEADER_ACK: u8 = 0x31;
const CHUNK_ACK: u8 = 0x32;
const ACK_WAIT: Duration = Duration::from_millis(500);
const CHUNK_TRIES: usize = 3;
/// the header's answer comes within a few ms or not at all (about one
/// session in ten, soon after the last one); this is only a generous bound
const HEADER_WAIT: Duration = Duration::from_secs(3);
/// ms between opening the device and the session's first frame (see main)
const OPEN_SETTLE_MS: u64 = 100;

type Rx = mpsc::Receiver<(Duration, frame::Frame, usize, usize)>;

/// the chip's frames as they come: logged and counted
struct Seen {
    rx: Rx,
    quiet: bool,
    counts: BTreeMap<u8, usize>,
    stray: usize,
    bad: usize,
    /// the highest firmware chunk the chip has acknowledged (CHUNK_ACK)
    acked: u16,
}

impl Seen {
    /// take frames until `until`, or (with `want`) until one of that type
    /// arrives: true if it did
    fn until(&mut self, log: &mut Box<dyn Write + Send>, until: Instant, want: Option<u8>) -> bool {
        loop {
            let now = Instant::now();
            if now >= until {
                return false;
            }
            match self.rx.recv_timeout(until - now) {
                Ok((t, f, stray, bad)) => {
                    *self.counts.entry(f.kind).or_default() += 1;
                    if f.kind == CHUNK_ACK && f.payload.len() >= 2 {
                        let n = u16::from_le_bytes([f.payload[0] ^ 0xCA, f.payload[1] ^ 0xCA]);
                        self.acked = self.acked.max(n);
                    }
                    self.stray = stray;
                    self.bad = bad;
                    if !self.quiet {
                        let hex: String = f.payload.iter().map(|b| format!("{b:02x}")).collect();
                        let _ = writeln!(log, "{} {:02x} {:x} {}", t.as_millis(), f.kind, f.seq, hex);
                    }
                    if want == Some(f.kind) {
                        return true;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => return false,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    thread::sleep(until.saturating_duration_since(Instant::now()));
                    return false;
                }
            }
        }
    }
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    // once: the patch out of libmnl into a firmware file, so libmnl isn't
    // needed afterwards (patch::FIRMWARE)
    if let Some(out) = arg(&args, "--extract-patch") {
        let libmnl = arg(&args, "--libmnl").unwrap_or_else(|| patch::LIBMNL.to_string());
        return match Patch::load(&libmnl).and_then(|p| {
            if let Some(dir) = std::path::Path::new(&out).parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&out, p.to_file_bytes())
        }) {
            Ok(()) => {
                eprintln!("titan-gps-probe: patch written to {out}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("titan-gps-probe: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let Some(script_path) = args.get(1).filter(|a| !a.starts_with("--")).map(|s| s.as_str()) else {
        eprintln!("usage: titan-gps-probe SCRIPT|- [--seconds N] [--patch FILE | --libmnl PATH] [--log FILE] [--quiet]\n       titan-gps-probe --extract-patch FILE [--libmnl PATH]");
        return ExitCode::from(2);
    };
    // a file's session lasts --seconds (30 s by default); a stream's until it ends,
    // or --seconds if given
    let seconds: Option<f64> = arg(&args, "--seconds").and_then(|s| s.parse().ok())
        .or(if script_path == "-" { None } else { Some(30.0) });
    // the patch: --patch FILE, else the extracted firmware file if there is
    // one, else the phone's libmnl.so
    let source = arg(&args, "--patch").or_else(|| arg(&args, "--libmnl")).unwrap_or_else(|| {
        if std::path::Path::new(patch::FIRMWARE).exists() {
            patch::FIRMWARE.to_string()
        } else {
            patch::LIBMNL.to_string()
        }
    });
    let quiet = args.iter().any(|a| a == "--quiet");

    let steps = match script_steps(script_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("titan-gps-probe: {e}");
            return ExitCode::FAILURE;
        }
    };
    let patch = match Patch::load(&source) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("titan-gps-probe: {e}");
            return ExitCode::FAILURE;
        }
    };
    let chunks = patch.chunks();
    eprintln!("titan-gps-probe: patch {} bytes in {} chunks, script {}",
              patch.image.len(), chunks.len(), script_path);

    let mut log: Box<dyn Write + Send> = match arg(&args, "--log") {
        Some(p) => match File::create(&p) {
            Ok(f) => Box::new(io::BufWriter::new(f)),
            Err(e) => {
                eprintln!("titan-gps-probe: {p}: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => Box::new(io::stdout()),
    };

    let mut dev = match OpenOptions::new().read(true).write(true).open(DEVICE) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("titan-gps-probe: {DEVICE}: {e} (is Location off?)");
            return ExitCode::FAILURE;
        }
    };
    // Opening powers the GPS function on. On a cold chip the open itself
    // takes 1-2 s (the whole chip powers up) and the receiver is ready when
    // it returns; with Bluetooth or Wi-Fi already running it returns in ~30
    // ms and a header sent at once goes unanswered (6.12, 2026-11-14: 4 of 4
    // sessions). libmnl writes its header ~60 ms after the open (its ioctls
    // and reader thread come first). TITAN_GPS_OPEN_SETTLE_MS overrides.
    let settle = std::env::var("TITAN_GPS_OPEN_SETTLE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(OPEN_SETTLE_MS);
    thread::sleep(Duration::from_millis(settle));
    let start = Instant::now();

    // the chip's frames, read on a thread (reads block)
    let (tx, rx) = mpsc::channel();
    let mut reader = dev.try_clone().expect("dup /dev/stpgps");
    thread::spawn(move || {
        let mut dec = Decoder::new();
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => thread::sleep(Duration::from_millis(5)),
                Ok(n) => {
                    for f in dec.push(&buf[..n], true) {
                        if tx.send((start.elapsed(), f, dec.stray, dec.bad)).is_err() {
                            return;
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    eprintln!("titan-gps-probe: read: {e}");
                    return;
                }
            }
        }
    });

    let mut seen = Seen {
        rx,
        quiet,
        counts: BTreeMap::new(),
        stray: 0,
        bad: 0,
        acked: 0,
    };
    let mut written = 0usize;
    let end = seconds.map(|s| start + Duration::from_secs_f64(s));
    loop {
        // the next step, taking the chip's frames while it isn't there yet
        let step = loop {
            match steps.try_recv() {
                Ok(Ok(step)) => break Some(step),
                Ok(Err(e)) => {
                    eprintln!("titan-gps-probe: {e}");
                    return ExitCode::FAILURE;
                }
                Err(mpsc::TryRecvError::Disconnected) => break None,
                Err(mpsc::TryRecvError::Empty) => {
                    if end.is_some_and(|e| Instant::now() >= e) {
                        break None;
                    }
                    seen.until(&mut log, Instant::now() + Duration::from_millis(20), None);
                }
            }
        };
        let Some((ms, step)) = step else { break };
        let at = start + Duration::from_millis(ms);
        if end.is_some_and(|e| at >= e) {
            break;
        }
        seen.until(&mut log, at, None);
        match &step {
            Step::Write(frames) => {
                let bytes: Vec<u8> = frames.iter().flat_map(|(k, p)| frame::encode(*k, p)).collect();
                if let Err(e) = write_frame(&mut dev, &bytes) {
                    eprintln!("titan-gps-probe: write: {e}");
                    return ExitCode::FAILURE;
                }
                written += frames.len();
            }
            Step::Patch => {
                // as libmnl: the header's answer (0x31) first, then each
                // chunk only once the chip has acknowledged the last (0x32
                // [n]); a chunk sent on top of one still being taken in
                // stalls the link (its window fills, writes get ENOSPC). A
                // chunk not acknowledged is sent again.
                let deadline = Instant::now() + HEADER_WAIT;
                if seen.counts.get(&HEADER_ACK).is_none()
                    && !seen.until(&mut log, deadline, Some(HEADER_ACK))
                {
                    // the receiver isn't up: sending the patch into it
                    // anyway has hung the whole connectivity chip
                    eprintln!("titan-gps-probe: no answer to the session header; giving up \
                               (wait a while before the next session)");
                    return ExitCode::FAILURE;
                }
                for (i, c) in chunks.iter().enumerate() {
                    let number = i as u16 + 1;
                    for attempt in 1..=CHUNK_TRIES {
                        if let Err(e) = write_frame(&mut dev, &frame::encode(patch::FRAME, c)) {
                            eprintln!("titan-gps-probe: write: {e}");
                            return ExitCode::FAILURE;
                        }
                        written += 1;
                        let deadline = Instant::now() + ACK_WAIT;
                        while seen.acked < number
                            && seen.until(&mut log, deadline, Some(CHUNK_ACK)) {}
                        if seen.acked >= number {
                            break;
                        }
                        eprintln!("titan-gps-probe: chunk {number} of {} not acknowledged{}",
                                  chunks.len(),
                                  if attempt < CHUNK_TRIES { ", sending it again" } else { "" });
                        if attempt == CHUNK_TRIES {
                            eprintln!("titan-gps-probe: giving up on the patch");
                            return ExitCode::FAILURE;
                        }
                    }
                }
            }
        }
    }
    if let Some(end) = end {
        seen.until(&mut log, end, None);
    }
    let _ = log.flush();
    let Seen { counts, stray, bad, .. } = seen;

    eprintln!("titan-gps-probe: {:.1} s, {} frames written; from the chip:",
              start.elapsed().as_secs_f64(), written);
    for (kind, n) in &counts {
        eprintln!("  type 0x{kind:02x}  {n}");
    }
    eprintln!("  bytes outside frames {stray}, bad sums {bad}");
    // closing /dev/stpgps powers the receiver off
    ExitCode::SUCCESS
}
