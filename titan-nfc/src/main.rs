//! titan-nfc: NFC for the Titan Pocket (STMicro ST21NFC, NCI over I2C).

mod emulate;
mod fido;
mod ndef;
mod nci;
mod rf;
mod tags;
mod tui;

use nci::{to_hex, Nci, Packet, MT_NTF};
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "\
titan-nfc: NFC for the Titan Pocket (ST21NFC)

  titan-nfc info              reset + init the controller, print its identity
  titan-nfc poll [SECONDS]    wait for a tag and print its type, UID, NDEF
  titan-nfc read [SECONDS]    wait for a tag and print its NDEF records
  titan-nfc dump [SECONDS]    hex dump a Type 2 tag's pages
  titan-nfc write-url URL     wait for a tag and write a URL NDEF record
  titan-nfc write-text TEXT   wait for a tag and write a text NDEF record
  titan-nfc emulate-url URL [SECONDS]   act as a Type 4 tag holding a URL
  titan-nfc emulate-vcard FILE [SECONDS]   act as a Type 4 tag holding a vCard (contact)
  titan-nfc emulate-text TEXT [SECONDS]   act as a Type 4 tag holding a text record
  titan-nfc watch             continuous machine-readable events (for the GUI)
  titan-nfc fido-bridge       NFC security keys as a USB one for the browser (a service)
  titan-nfc tui               interactive terminal UI

The default wait is 10 seconds. Set TITAN_NFC_TRACE=1 to print NCI packets.";

const DEFAULT_WAIT: u64 = 10;

/// Controller state after init
pub struct Ctrl {
    pub nci: Nci,
    pub nci_version: u8,
    pub max_ctrl_payload: usize,
    pub manufacturer: Vec<u8>,
}

/// Hardware reset, CORE_RESET, CORE_INIT (NCI 1.0 or 2.0)
pub(crate) fn init() -> Result<Ctrl, String> {
    let mut nci = Nci::open()?;
    nci.hw_reset()?;
    // the controller boots after the reset pulse (ST's own init script
    // waits too); it NAKs I2C until ready, then announces itself
    std::thread::sleep(Duration::from_millis(150));
    let start = std::time::Instant::now();
    loop {
        match nci.recv(Duration::from_millis(300)) {
            Ok(Some(p)) => {
                if nci.trace {
                    eprintln!("  (after reset: {}/{:02X})", p.gid, p.oid);
                }
            }
            Ok(None) => break,
            Err(e) if start.elapsed() < Duration::from_secs(2) => {
                if nci.trace {
                    eprintln!("  (not ready: {e})");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
    // CORE_RESET_CMD, reset type 0x01 = keep configuration
    let mut reset_ntf: Option<Packet> = None;
    let rsp = nci.transact(0x0, 0x00, &[0x01], |p| {
        if p.is(MT_NTF, 0x0, 0x00) {
            reset_ntf = Some(p.clone());
        }
    })?;
    // NCI 1.0: version in the response; NCI 2.0: in CORE_RESET_NTF
    let mut version = rsp.payload.get(1).copied().unwrap_or(0);
    if rsp.payload.len() == 1 {
        if reset_ntf.is_none() {
            if let Some(p) = nci.recv(Duration::from_millis(500))? {
                if p.is(MT_NTF, 0x0, 0x00) {
                    reset_ntf = Some(p);
                }
            }
        }
        version = reset_ntf.as_ref().and_then(|p| p.payload.get(2).copied()).unwrap_or(0x20);
    }
    let mut manufacturer = Vec::new();
    if let Some(ntf) = &reset_ntf {
        // NCI 2.0 CORE_RESET_NTF: trigger, config status, version,
        // manufacturer id, info length, info
        if ntf.payload.len() >= 5 {
            let n = ntf.payload[4] as usize;
            manufacturer = ntf.payload[3..(5 + n).min(ntf.payload.len())].to_vec();
        }
    }
    // CORE_INIT_CMD
    let init_payload: &[u8] = if version >= 0x20 { &[0x00, 0x00] } else { &[] };
    let mut rsp = nci.transact(0x0, 0x01, init_payload, |_| {})?;
    // ST's NFC mode off: nothing can start the radio until it's on (docs/nfc.md)
    if reset_ntf.as_ref().is_some_and(|p| nci::st_nfc_mode_off(&p.payload)) {
        rsp = nfc_mode_on(&mut nci, init_payload)?;
    }
    let max_ctrl_payload = if version >= 0x20 {
        // status, features(4), max logical conns, max routing (2),
        // max ctrl payload, ...
        rsp.payload.get(8).copied().unwrap_or(255) as usize
    } else {
        let n = rsp.payload.get(5).copied().unwrap_or(0) as usize;
        rsp.payload.get(6 + n + 3).copied().unwrap_or(255) as usize
    };
    if version < 0x20 {
        // NCI 1.0: manufacturer id + info at the end of CORE_INIT_RSP
        let len = rsp.payload.len();
        if len >= 5 {
            manufacturer = rsp.payload[len - 5..].to_vec();
        }
    }
    Ok(Ctrl { nci, nci_version: version, max_ctrl_payload, manufacturer })
}

/// Turn ST's NFC mode on (PROP_NFC_MODE_SET, 2F 02 02 02 01): the controller keeps the setting,
/// resets itself (CORE_RESET_NTF, trigger 0xA0) and wants CORE_INIT again, whose response this is.
fn nfc_mode_on(nci: &mut Nci, init_payload: &[u8]) -> Result<Packet, String> {
    eprintln!("titan-nfc: the controller's NFC mode was off: turning it on");
    let mut reset = false;
    nci.transact(0xF, 0x02, &[0x02, 0x01], |p| reset |= p.is(MT_NTF, 0x0, 0x00))?;
    let start = std::time::Instant::now();
    while !reset && start.elapsed() < Duration::from_millis(1500) {
        if let Some(p) = nci.recv(Duration::from_millis(300))? {
            reset = p.is(MT_NTF, 0x0, 0x00);
        }
    }
    if !reset {
        return Err("NFC mode on: the controller didn't reset".into());
    }
    nci.transact(0x0, 0x01, init_payload, |_| {})
}

/// init, start polling, wait for a tag and present it to `f`
fn with_tag<R>(secs: u64, f: impl FnOnce(&mut Ctrl, &rf::Tag) -> Result<R, String>) -> Result<R, String> {
    let mut c = init()?;
    rf::start_polling(&mut c)?;
    eprintln!("Hold a tag to the top of the phone...");
    let tag = rf::wait_tag(&mut c, Duration::from_secs(secs))?
        .ok_or_else(|| "no tag detected".to_string())?;
    let r = f(&mut c, &tag);
    let _ = rf::stop(&mut c);
    r
}

fn secs_arg(args: &[String], i: usize) -> u64 {
    args.get(i).and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_WAIT)
}

/// Continuous machine-readable polling for a GUI front end. One line per
/// event, flushed immediately; runs until killed. Line protocol:
///   READY|<status>
///   WAIT
///   TAG|<description>|<uid hex, no spaces>|<sak hex or ->
///   NDEF|<record description>
///   INFO|<text>          (e.g. "no NDEF message on tag")
///   END
fn watch() -> Result<(), String> {
    use std::io::Write;
    let emit = |s: String| {
        println!("{s}");
        let _ = std::io::stdout().flush();
    };
    let mut c = init()?;
    emit(format!(
        "READY|ST21NFC · NCI {}.{} · {}",
        c.nci_version >> 4,
        c.nci_version & 0xF,
        to_hex(&c.manufacturer).split_whitespace().take(3).collect::<Vec<_>>().join("")
    ));
    rf::start_polling(&mut c)?;
    loop {
        emit("WAIT".into());
        match rf::wait_tag(&mut c, Duration::from_secs(3600))? {
            Some(tag) => {
                let uid: String = tag.uid.iter().map(|b| format!("{b:02X}")).collect();
                let sak = tag.sel_res.map(|s| format!("{s:02X}")).unwrap_or_else(|| "-".into());
                emit(format!("TAG|{}|{}|{}", tag.describe(), uid, sak));
                match tags::read_ndef(&mut c, &tag) {
                    Ok(msg) => match ndef::parse(&msg) {
                        Ok(rs) if !rs.is_empty() => {
                            for r in &rs {
                                emit(format!("NDEF|{}", ndef::describe(r)));
                            }
                        }
                        Ok(_) => emit("INFO|empty NDEF message".into()),
                        Err(e) => emit(format!("INFO|unparsable NDEF: {e}")),
                    },
                    Err(e) => emit(format!("INFO|{e}")),
                }
                emit("END".into());
                rf::resume_discovery(&mut c);
            }
            None => {}
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str).unwrap_or("") {
        "tui" => {
            return tui::run();
        }
        "watch" => {
            return watch();
        }
        "fido-bridge" => {
            return fido::run();
        }
        "info" => {
            let c = init()?;
            println!("NCI version      {}.{}", c.nci_version >> 4, c.nci_version & 0xF);
            println!("max ctrl payload {}", c.max_ctrl_payload);
            println!("manufacturer     {}", to_hex(&c.manufacturer));
        }
        "poll" => {
            with_tag(secs_arg(args, 1), |c, tag| {
                println!("{}", tag.describe());
                println!("UID  {}", to_hex(&tag.uid));
                if let Some(sak) = tag.sel_res {
                    println!("SAK  {sak:#04x}");
                }
                match tags::read_ndef(c, tag) {
                    Ok(msg) => {
                        println!("NDEF ({} bytes):", msg.len());
                        tags::print_ndef(&msg);
                    }
                    Err(e) => println!("NDEF: {e}"),
                }
                Ok(())
            })?;
        }
        "read" => {
            with_tag(secs_arg(args, 1), |c, tag| {
                println!("{} · UID {}", tag.describe(), to_hex(&tag.uid));
                let msg = tags::read_ndef(c, tag)?;
                tags::print_ndef(&msg);
                Ok(())
            })?;
        }
        "dump" => {
            with_tag(secs_arg(args, 1), |c, tag| {
                println!("{} · UID {}", tag.describe(), to_hex(&tag.uid));
                print!("{}", tags::dump_t2(c, tag, 44)?);
                Ok(())
            })?;
        }
        "write-url" | "write-text" => {
            let arg = args.get(1).ok_or_else(|| USAGE.to_string())?.clone();
            let msg = if args[0] == "write-url" {
                ndef::uri(&arg)
            } else {
                ndef::text(&arg, "en")
            };
            with_tag(DEFAULT_WAIT, |c, tag| {
                println!("{} · UID {}", tag.describe(), to_hex(&tag.uid));
                tags::write_ndef(c, tag, &msg)?;
                println!("wrote {} bytes", msg.len());
                Ok(())
            })?;
        }
        "emulate-url" | "emulate-vcard" | "emulate-text" => {
            let arg = args.get(1).ok_or_else(|| USAGE.to_string())?;
            let secs = secs_arg(args, 2).max(1);
            let msg = match args[0].as_str() {
                "emulate-url" => ndef::uri(arg),
                "emulate-text" => ndef::text(arg, "en"),
                _ => {
                    let vcf = std::fs::read_to_string(arg).map_err(|e| format!("{arg}: {e}"))?;
                    ndef::vcard(&vcf)
                }
            };
            let mut c = init()?;
            eprintln!("Hold the phone to a reader (iPhone: just bring it near)...");
            let served = emulate::run(&mut c, &msg, secs, |s| eprintln!("  {s}"))?;
            println!("read {served} time(s)");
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
            eprintln!("titan-nfc: {e}");
            ExitCode::FAILURE
        }
    }
}
