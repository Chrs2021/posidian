//! titan-ir: infrared remote for the Titan Pocket.
//!
//! Sends codes from Flipper Zero ".ir" files (Flipper-IRDB, CC0) through
//! the MediaTek IR blaster (/dev/irtx; /dev/lirc0 on Linux 6.12). Timings are
//! sent unmodified.

mod irfile;
mod irtx;
mod proto;
mod stream;

use irfile::{Kind, Signal};
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use stream::Item;

const LIBRARY: &str = "/usr/local/share/titan-ir/Flipper-IRDB";
const TOGGLE_STATE: &str = "/run/titan/ir.toggle";
const UNIVERSAL_TV_OFF: &str = "Universal_TV_Remotes/UNIVERSAL_POWER_OFF_DEVICES.ir";
const DEFAULT_GAP_MS: u32 = 50;

const USAGE: &str = "\
titan-ir: send infrared codes from Flipper Zero .ir files

  titan-ir find WORDS...            search the remote library by path
  titan-ir list FILE                buttons in a remote file
  titan-ir send FILE BUTTON [-n N]  send a button (N times)
  titan-ir send-all FILE [OPTS]     send every button of a file, in order
  titan-ir proto PROTO ADDR CMD     send a code, e.g. proto NEC 0x04 0x08
  titan-ir raw FREQ T1 T2 ...       send raw mark/space timings (us)
  titan-ir stream [OPTS] [SCRIPT]   send a series of codes, one per line
                                    (from SCRIPT or stdin):
                                      send FILE BUTTON | all FILE |
                                      proto PROTO ADDR CMD | raw FREQ T1 T2 ...
  titan-ir tvbgone [OPTS] [--list]  universal TV power off: every distinct
                                    TV power code in the library, most
                                    common first (--list: print, don't send)
  titan-ir stop                     halt whatever titan-ir is sending
  titan-ir timings FILE BUTTON      print carrier and mark/space timings
  titan-ir check [DIR]              encode every signal in the library

OPTS: -g MS   minimum silence between codes (default 50)
      -p      print progress (\"N/TOTAL label\" per code)
      -n N    tvbgone: only the first N codes

Sending stops cleanly on Ctrl-C, SIGTERM or `titan-ir stop`.
FILE is a path or a path in the library (/usr/local/share/titan-ir/Flipper-IRDB).";

fn resolve(file: &str) -> Result<PathBuf, String> {
    let p = Path::new(file);
    if p.exists() {
        return Ok(p.to_path_buf());
    }
    let lib = Path::new(LIBRARY).join(file);
    if lib.exists() {
        return Ok(lib);
    }
    Err(format!("no such remote file: {file}"))
}

fn find_button<'a>(sigs: &'a [Signal], name: &str) -> Result<&'a Signal, String> {
    sigs.iter()
        .find(|s| s.name == name)
        .or_else(|| sigs.iter().find(|s| s.name.eq_ignore_ascii_case(name)))
        .ok_or_else(|| {
            let names: Vec<&str> = sigs.iter().map(|s| s.name.as_str()).collect();
            format!("no button {name:?} (have: {})", names.join(", "))
        })
}

/// RC5/RC6 toggle bit: flips between invocations (state in /run)
fn next_toggle() -> bool {
    let t = fs::read_to_string(TOGGLE_STATE).map(|s| s.trim() == "1").unwrap_or(false);
    let _ = fs::write(TOGGLE_STATE, if t { "0" } else { "1" });
    t
}

fn timings_of(sig: &Signal, toggle: bool) -> Result<proto::Encoded, String> {
    match &sig.kind {
        Kind::Parsed { protocol, address, command } => proto::encode(protocol, *address, *command, toggle),
        Kind::Raw { frequency, timings } => Ok(proto::Encoded { carrier: *frequency, timings: timings.clone() }),
    }
}

fn item(label: String, e: proto::Encoded) -> Item {
    Item { label, carrier: e.carrier, timings: e.timings }
}

fn parse_num(s: &str) -> Result<u32, String> {
    let r = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16),
        None => s.parse(),
    };
    r.map_err(|_| format!("bad number {s:?}"))
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
            continue;
        }
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|e| e == "ir") {
            out.push(p);
        }
    }
}

fn stem(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

/// options shared by the streaming commands; returns the positional args
struct Opts {
    gap_us: u32,
    progress: bool,
    limit: Option<usize>,
    list: bool,
}

fn parse_opts(args: &[String]) -> Result<(Opts, Vec<String>), String> {
    let mut o = Opts { gap_us: DEFAULT_GAP_MS * 1000, progress: false, limit: None, list: false };
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-g" => o.gap_us = parse_num(it.next().ok_or("-g needs a value")?)? * 1000,
            "-p" => o.progress = true,
            "-n" => o.limit = Some(parse_num(it.next().ok_or("-n needs a value")?)? as usize),
            "--list" => o.list = true,
            _ => rest.push(a.clone()),
        }
    }
    Ok((o, rest))
}

/// one `stream` script line -> codes
fn script_line(line: &str, out: &mut Vec<Item>) -> Result<(), String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    match words.as_slice() {
        [] => {}
        [w, ..] if w.starts_with('#') => {}
        ["send", file, button @ ..] if !button.is_empty() => {
            let path = resolve(file)?;
            let sigs = irfile::load(&path).map_err(|e| e.to_string())?;
            let sig = find_button(&sigs, &button.join(" "))?;
            out.push(item(format!("{} {}", stem(&path), sig.name), timings_of(sig, next_toggle())?));
        }
        ["all", file] => {
            let path = resolve(file)?;
            for sig in irfile::load(&path).map_err(|e| e.to_string())? {
                out.push(item(format!("{} {}", stem(&path), sig.name), timings_of(&sig, false)?));
            }
        }
        ["proto", p, a, c] => {
            let e = proto::encode(p, parse_num(a)?, parse_num(c)?, next_toggle())?;
            out.push(item(format!("{p} {a} {c}"), e));
        }
        ["raw", f, t @ ..] => {
            let timings = t.iter().map(|s| parse_num(s)).collect::<Result<Vec<_>, _>>()?;
            out.push(Item { label: format!("raw {f}"), carrier: parse_num(f)?, timings });
        }
        _ => return Err(format!("bad stream line: {line}")),
    }
    Ok(())
}

fn is_power_button(name: &str) -> bool {
    let n: String = name.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    matches!(n.as_str(), "power" | "poweroff" | "powertoggle" | "onoff" | "standby" | "pwr" | "off")
}

/// TV-B-Gone list: the curated universal power-off codes first, then every
/// distinct TV power code in the library, most common first.
fn tvbgone_items() -> Result<Vec<Item>, String> {
    let mut items = Vec::new();
    let mut seen: HashMap<(u32, Vec<u32>), usize> = HashMap::new();
    let universal = Path::new(LIBRARY).join(UNIVERSAL_TV_OFF);
    if let Ok(sigs) = irfile::load(&universal) {
        for sig in sigs {
            let e = timings_of(&sig, false)?;
            if seen.insert((e.carrier, e.timings.clone()), 0).is_none() {
                items.push(item(format!("universal {}", sig.name), e));
            }
        }
    }
    // (count, first label, code)
    let mut pool: HashMap<(u32, Vec<u32>), (usize, String)> = HashMap::new();
    let mut files = Vec::new();
    walk(&Path::new(LIBRARY).join("TVs"), &mut files);
    walk(&Path::new(LIBRARY).join("Universal_TV_Remotes"), &mut files);
    for f in &files {
        let Ok(sigs) = irfile::load(f) else { continue };
        for sig in sigs.iter().filter(|s| is_power_button(&s.name)) {
            let Ok(e) = timings_of(sig, false) else { continue };
            let key = (e.carrier, e.timings);
            if seen.contains_key(&key) {
                continue;
            }
            let label = f
                .strip_prefix(LIBRARY)
                .map(|r| r.with_extension("").to_string_lossy().to_string())
                .unwrap_or_else(|_| stem(f));
            pool.entry(key).and_modify(|v| v.0 += 1).or_insert((1, label));
        }
    }
    let mut rest: Vec<_> = pool.into_iter().collect();
    rest.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then_with(|| a.1 .1.cmp(&b.1 .1)));
    for ((carrier, timings), (count, label)) in rest {
        let label = if count > 1 { format!("{label} (+{} models)", count - 1) } else { label };
        items.push(Item { label, carrier, timings });
    }
    Ok(items)
}

fn send_items(items: Vec<Item>, o: &Opts) -> Result<(), String> {
    let n = stream::run(&items, o.gap_us, o.progress)?;
    if n < items.len() {
        eprintln!("titan-ir: halted after {n} of {} codes", items.len());
    }
    Ok(())
}

fn run(args: &[String]) -> Result<(), String> {
    let cmd = args.first().map(String::as_str).unwrap_or("");
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or_else(|| USAGE.to_string());
    match cmd {
        "find" => {
            let words: Vec<String> = args[1..].iter().map(|w| w.to_lowercase()).collect();
            let mut files = Vec::new();
            walk(Path::new(LIBRARY), &mut files);
            for f in files {
                let rel = f.strip_prefix(LIBRARY).unwrap_or(&f).to_string_lossy().to_string();
                if words.iter().all(|w| rel.to_lowercase().contains(w)) {
                    println!("{rel}");
                }
            }
        }
        "list" => {
            for s in irfile::load(&resolve(arg(1)?)?).map_err(|e| e.to_string())? {
                match &s.kind {
                    Kind::Parsed { protocol, address, command } => {
                        println!("{:<24} {protocol} 0x{address:X} 0x{command:X}", s.name)
                    }
                    Kind::Raw { frequency, timings } => {
                        println!("{:<24} raw {frequency} Hz, {} timings", s.name, timings.len())
                    }
                }
            }
        }
        "send" | "timings" => {
            let sigs = irfile::load(&resolve(arg(1)?)?).map_err(|e| e.to_string())?;
            let sig = find_button(&sigs, arg(2)?)?;
            if cmd == "timings" {
                let e = timings_of(sig, false)?;
                let us: u64 = e.timings.iter().map(|&t| t as u64).sum();
                println!("carrier {} Hz, {} timings, {us} us", e.carrier, e.timings.len());
                println!("{}", e.timings.iter().map(u32::to_string).collect::<Vec<_>>().join(" "));
                return Ok(());
            }
            let times = match args.get(3).map(String::as_str) {
                Some("-n") => parse_num(arg(4)?)?.max(1) as usize,
                _ => 1,
            };
            let toggle = next_toggle(); // same toggle for repeats of one press
            let e = timings_of(sig, toggle)?;
            let items = (0..times).map(|_| item(sig.name.clone(), proto::Encoded {
                carrier: e.carrier,
                timings: e.timings.clone(),
            })).collect();
            send_items(items, &Opts { gap_us: 0, progress: false, limit: None, list: false })?;
        }
        "send-all" => {
            let (o, rest) = parse_opts(&args[1..])?;
            let file = rest.first().ok_or_else(|| USAGE.to_string())?;
            let mut items = Vec::new();
            script_line(&format!("all {file}"), &mut items)?;
            send_items(items, &o)?;
        }
        "proto" => {
            let e = proto::encode(arg(1)?, parse_num(arg(2)?)?, parse_num(arg(3)?)?, next_toggle())?;
            send_items(vec![item(cmd.to_string(), e)], &Opts { gap_us: 0, progress: false, limit: None, list: false })?;
        }
        "raw" => {
            let freq = parse_num(arg(1)?)?;
            let t = args[2..].iter().map(|s| parse_num(s)).collect::<Result<Vec<_>, _>>()?;
            send_items(
                vec![Item { label: "raw".into(), carrier: freq, timings: t }],
                &Opts { gap_us: 0, progress: false, limit: None, list: false },
            )?;
        }
        "stream" => {
            let (o, rest) = parse_opts(&args[1..])?;
            let mut items = Vec::new();
            let lines: Vec<String> = match rest.first().map(String::as_str) {
                Some(f) if f != "-" => fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))?.lines().map(String::from).collect(),
                _ => io::stdin().lock().lines().map_while(Result::ok).collect(),
            };
            for line in &lines {
                script_line(line.trim(), &mut items)?;
            }
            send_items(items, &o)?;
        }
        "tvbgone" => {
            let (o, _) = parse_opts(&args[1..])?;
            let mut items = tvbgone_items()?;
            if let Some(n) = o.limit {
                items.truncate(n);
            }
            if o.list {
                let total_us: u64 = items.iter().map(|i| i.timings.iter().map(|&t| t as u64).sum::<u64>()).sum();
                for (k, i) in items.iter().enumerate() {
                    println!("{}/{} {} ({} Hz)", k + 1, items.len(), i.label, i.carrier);
                }
                println!("{} codes, about {:.0} s", items.len(), total_us as f64 / 1e6 + items.len() as f64 * o.gap_us as f64 / 1e6);
                return Ok(());
            }
            send_items(items, &o)?;
        }
        "stop" => {
            if !stream::stop_other()? {
                eprintln!("titan-ir: nothing is sending");
            }
        }
        "check" => {
            let dir = args.get(1).map(String::as_str).unwrap_or(LIBRARY);
            let mut files = Vec::new();
            walk(Path::new(dir), &mut files);
            let (mut ok, mut bad, mut max, mut split) = (0usize, 0usize, 0usize, 0usize);
            for f in &files {
                for s in irfile::load(f).map_err(|e| e.to_string())? {
                    match timings_of(&s, false).and_then(|e| irtx::plan(e.carrier, &e.timings)) {
                        Ok(p) => {
                            ok += 1;
                            max = max.max(p.largest());
                            if p.writes.len() > 1 {
                                split += 1;
                            }
                        }
                        Err(e) => {
                            bad += 1;
                            if bad <= 10 {
                                eprintln!("{}: {}: {e}", f.display(), s.name);
                            }
                        }
                    }
                }
            }
            println!(
                "{} files, {ok} signals encoded ({split} sent as several writes), {bad} failed, largest write {max} bytes",
                files.len()
            );
        }
        _ => return Err(USAGE.to_string()),
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("titan-ir: {e}");
            ExitCode::FAILURE
        }
    }
}
