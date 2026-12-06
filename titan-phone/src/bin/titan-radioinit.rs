//! titan-radioinit: the modem's start-up on its radio channel, as Android's RIL: the SIM up
//! and the radio off, ready for ModemManager (or AT+EFUN=1). It replaces AT+CFUN=4 as the
//! first command: from that state the modem refuses AT+ESIMS and AT+ESADM=3. Runs once the
//! mux's ports exist (titan-modem.service, after titan-mdd); a command it refuses is logged
//! and the next one still goes. AT+CEMODE=2 is ours, not Android's: the modem starts
//! voice-centric, and with no IMS registered it leaves LTE 60 s after radio on (measured).
//! It forgets this when restarted. (tools/modem/radioinit.py is the same in Python.)
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::exit;
use std::thread::sleep;
use std::time::{Duration, Instant};

const PORT: &str = "/dev/wwan0at8"; // cmd9
const LAST: &str = "/dev/wwan0at23"; // the table's last
const SEQ: [&str; 12] = [
    "ATE0Q0V1", "AT+CMEE=1", "AT+ESIMS=1", "AT+ESIMS", "AT+EGTP=1", "AT+EMPPCH=1",
    "AT+ESADM=3", "AT+EBOOT=0", "AT+EDSBP=1", "AT+EPOC", "AT+EFUN=0", "AT+CEMODE=2",
];

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

/// What became of a command, from the modem's answer so far: None while it's still coming
fn outcome(answer: &str) -> Option<bool> {
    if answer.contains("OK\r\n") {
        Some(true)
    } else if answer.contains("ERROR") {
        Some(false)
    } else {
        None
    }
}

fn main() {
    let end = Instant::now() + Duration::from_secs(60);
    while !Path::new(LAST).exists() {
        if Instant::now() > end {
            eprintln!("no AT ports");
            exit(1);
        }
        sleep(Duration::from_millis(100));
    }
    const O_NOCTTY: i32 = 0o400;
    const O_NONBLOCK: i32 = 0o4000;
    let mut port = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NOCTTY | O_NONBLOCK)
        .open(PORT)
        .unwrap_or_else(|e| {
            eprintln!("{PORT}: {e}");
            exit(1)
        });
    for c in SEQ {
        if let Err(e) = port.write_all(format!("{c}\r").as_bytes()) {
            eprintln!("{PORT}: {e}");
            exit(1);
        }
        let mut answer = String::new();
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end && outcome(&answer).is_none() {
            let mut p = PollFd { fd: port.as_raw_fd(), events: 1, revents: 0 };
            if unsafe { poll(&mut p, 1, 200) } > 0 {
                let mut b = [0u8; 4096];
                if let Ok(n) = port.read(&mut b) {
                    answer += &String::from_utf8_lossy(&b[..n]);
                }
            }
        }
        if !answer.contains("OK\r\n") {
            println!("{c}: {}", if answer.contains("ERROR") { "refused" } else { "no answer" });
        }
    }
    println!("radio channel ready");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers() {
        assert_eq!(outcome("\r\nOK\r\n"), Some(true));
        assert_eq!(outcome("\r\n+CME ERROR: 3\r\n"), Some(false));
        assert_eq!(outcome("\r\n+ESIMS: 1"), None);
    }
}
