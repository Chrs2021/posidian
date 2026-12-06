//! titan-call-audio: a phone call's sound on Linux 6.12 (docs/modem.md, "Phone apps").
//!
//!     titan-call-audio run DEVICE   earpiece, speaker, headphones or headset:
//!                                   until SIGTERM, SIGINT or SIGHUP
//!     titan-call-audio mute on|off  the microphone into the modem's uplink
//!     titan-call-audio show DEVICE  print the switches run would make, and undo
//!
//! The modem's voice never passes the CPU: the AFE's modem PCM interface (PCM 2) links the
//! codec's ADC to the modem's uplink and its downlink to the earpiece or headphone DAC, or to
//! the loudspeaker's I2S3. `run` switches those routes with the cset lines of the UCM
//! profile's Voice Call devices (ucm2/Unihertz/titan-pocket/VoiceCall.conf, so the routes
//! live in one place), opens the Hostless_Speech PCM both ways (the links only carry sound
//! while it runs), and turns the modem's speech on through mdd.py (titan-modem.service:
//! SIGUSR1 on, SIGUSR2 off). At the end it undoes all three in reverse. VoLTE calls don't
//! use it: titan-ims plays their sound itself.
use std::process::{exit, Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::Duration;

const CARD: &str = "titanpocket";
const UCM: &str = "/usr/share/alsa/ucm2/Unihertz/titan-pocket/VoiceCall.conf";
const HOSTLESS: &str = "hw:CARD=titanpocket,DEV=5";
const RATE: &str = "32000"; // PCM 2 at the modem's 32 kHz speech
const UPLINK: [&str; 2] = ["PCM_2_PB_CH1 ADDA_UL_CH1", "PCM_2_PB_CH2 ADDA_UL_CH2"];
const USAGE: &str = "usage: titan-call-audio run|show earpiece|speaker|headphones|headset\n       titan-call-audio mute on|off";

fn log(msg: &str) {
    eprintln!("titan-call-audio: {msg}");
}

/// The UCM devices a call device uses: output, then microphone
fn devices(name: &str) -> Option<[&'static str; 2]> {
    Some(match name {
        "earpiece" => ["Earpiece", "Mic"],
        "speaker" => ["Speaker", "Mic"],
        "headphones" => ["Headphones", "Mic"],
        "headset" => ["Headphones", "Headset"],
        _ => return None,
    })
}

type Csets = Vec<(String, String)>;

/// The cset lines (control name, value) of a list: `cset "name='NAME' VALUE"`
fn csets(list: &str) -> Csets {
    let mut out = vec![];
    for line in list.lines() {
        let Some(rest) = line.trim().strip_prefix("cset \"name='") else { continue };
        let Some((name, value)) = rest.split_once("' ") else { continue };
        out.push((name.to_string(), value.trim_end_matches('"').to_string()));
    }
    out
}

/// A device's enable and disable sequences from the UCM file
fn sequences(text: &str, device: &str) -> (Csets, Csets) {
    let head = format!("SectionDevice.\"{device}\"");
    let Some(start) = text.find(&head) else { return (vec![], vec![]) };
    let body = &text[start..];
    // the section ends at the next SectionDevice (or the file's end)
    let body = match body[head.len()..].find("SectionDevice.") {
        Some(e) => &body[..head.len() + e],
        None => body,
    };
    let list = |kind: &str| -> Csets {
        let Some(i) = body.find(kind) else { return vec![] };
        let rest = &body[i..];
        let (Some(a), Some(b)) = (rest.find('['), rest.find(']')) else { return vec![] };
        csets(&rest[a + 1..b])
    };
    (list("EnableSequence"), list("DisableSequence"))
}

fn cset(name: &str, value: &str) {
    let r = Command::new("amixer")
        .args(["-q", "-c", CARD, "cset", &format!("name={name}"), value])
        .stdout(Stdio::null())
        .output();
    match r {
        Ok(o) if !o.status.success() => {
            log(&format!("{name} = {value}: {}", String::from_utf8_lossy(&o.stderr).trim()))
        }
        Err(e) => log(&format!("amixer: {e}")),
        _ => {}
    }
}

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}
const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGUSR1: i32 = 10;
const SIGUSR2: i32 = 12;
const SIGTERM: i32 = 15;

/// The modem's speech through mdd.py, the service's main process
fn speech(on: bool) {
    let pid = Command::new("systemctl")
        .args(["show", "-p", "MainPID", "--value", "titan-modem"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0);
    if pid <= 0 {
        log("speech: titan-modem is not running");
    } else if unsafe { kill(pid, if on { SIGUSR1 } else { SIGUSR2 }) } != 0 {
        log("speech: the signal failed");
    }
}

/// The Hostless_Speech PCM open both ways (no data flows through it)
fn hostless() -> Vec<Child> {
    let fmt = ["-q", "-D", HOSTLESS, "-f", "S16_LE", "-r", RATE, "-c", "2", "-t", "raw"];
    let mut procs = vec![];
    for (cmd, file) in [("aplay", "/dev/zero"), ("arecord", "/dev/null")] {
        match Command::new(cmd).args(fmt).arg(file).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            Ok(c) => procs.push(c),
            Err(e) => log(&format!("{cmd}: {e}")),
        }
    }
    procs
}

static DONE: AtomicBool = AtomicBool::new(false);
extern "C" fn on_signal(_: i32) {
    DONE.store(true, Ordering::SeqCst);
}

fn run(device: &str) {
    let names = devices(device).unwrap();
    let text = std::fs::read_to_string(UCM).unwrap_or_else(|e| {
        log(&format!("{UCM}: {e}"));
        exit(1)
    });
    let seqs: Vec<(Csets, Csets)> = names.iter().map(|n| sequences(&text, n)).collect();
    for (enable, _) in &seqs {
        for (name, value) in enable {
            cset(name, value);
        }
    }
    let mut procs = hostless();
    speech(true);
    log(&format!("on: {}", names.join(" + ")));
    for s in [SIGTERM, SIGINT, SIGHUP] {
        unsafe { signal(s, on_signal) };
    }
    while !DONE.load(Ordering::SeqCst) {
        sleep(Duration::from_millis(200));
        if procs.iter_mut().any(|p| matches!(p.try_wait(), Ok(Some(_)))) {
            log("the hostless PCM closed");
            break;
        }
    }
    speech(false);
    for p in &mut procs {
        let _ = p.kill();
    }
    for p in &mut procs {
        let _ = p.wait();
    }
    for (_, disable) in seqs.iter().rev() {
        for (name, value) in disable {
            cset(name, value);
        }
    }
    log("off");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["run", d] if devices(d).is_some() => run(d),
        ["show", d] if devices(d).is_some() => {
            let text = std::fs::read_to_string(UCM).unwrap_or_default();
            for n in devices(d).unwrap() {
                let (en, dis) = sequences(&text, n);
                for (k, v) in en {
                    println!("{n} enable: {k} = {v}");
                }
                for (k, v) in dis {
                    println!("{n} disable: {k} = {v}");
                }
            }
        }
        ["mute", m @ ("on" | "off")] => {
            for name in UPLINK {
                cset(name, if m == "on" { "off" } else { "on" });
            }
        }
        _ => {
            eprintln!("{USAGE}");
            exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = r#"
SectionDevice."Earpiece" {
	Comment "Earpiece"
	EnableSequence [
		cset "name='PCM_2_PB_CH1 ADDA_UL_CH1' on"
		cset "name='Handset Volume' 20"
	]
	DisableSequence [
		cset "name='PCM_2_PB_CH1 ADDA_UL_CH1' off"
	]
}
SectionDevice."Mic" {
	EnableSequence [
		cset "name='ADC L Mux' Left Preamplifier"
	]
	DisableSequence [
	]
}
"#;

    #[test]
    fn parse() {
        let (en, dis) = sequences(CONF, "Earpiece");
        assert_eq!(en, vec![
            ("PCM_2_PB_CH1 ADDA_UL_CH1".to_string(), "on".to_string()),
            ("Handset Volume".to_string(), "20".to_string()),
        ]);
        assert_eq!(dis, vec![("PCM_2_PB_CH1 ADDA_UL_CH1".to_string(), "off".to_string())]);
        let (en, dis) = sequences(CONF, "Mic");
        assert_eq!(en, vec![("ADC L Mux".to_string(), "Left Preamplifier".to_string())]);
        assert!(dis.is_empty());
        assert_eq!(sequences(CONF, "Nothing"), (vec![], vec![]));
    }

    #[test]
    fn device_names() {
        assert_eq!(devices("headset"), Some(["Headphones", "Headset"]));
        assert_eq!(devices("radio"), None);
    }
}
