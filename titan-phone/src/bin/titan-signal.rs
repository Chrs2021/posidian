//! titan-signal: the LTE signal for the status bar (docs/modem.md, "Status bar signal").
//! Asks ModemManager and writes the bars, 0 to 4, to /run/titan-signal; the panel draws
//! them. The file is absent while the modem is off. RSRP from ModemManager's extended
//! signal interface: its plain quality reads 0 on LTE after a re-enable.
//!
//! The carrier's name goes to /run/titan-carrier while registered: ModemManager's, unless
//! that is only the operator code (the modem names none), then the provider database's
//! (titan_phone::carrier_name), else the code.
use std::fs;
use std::thread::sleep;
use std::time::Duration;
use titan_phone::{carrier_name, field, mmcli, state_rank};

const OUT: &str = "/run/titan-signal";
const CARRIER: &str = "/run/titan-carrier";
const RATE: u64 = 15;       // seconds between ModemManager's readings
const IDLE: u64 = 30;       // between looks while the modem is off
const ENABLED: i32 = 6;
const REGISTERED: i32 = 8;
// dBm for each bar; the modem's own view of a usable cell ends near -120
const LEVELS: [f64; 3] = [-110.0, -100.0, -90.0];

fn bars(rsrp: f64) -> u8 {
    1 + LEVELS.iter().filter(|l| rsrp >= **l).count() as u8
}

/// The bars given what ModemManager says: None while the modem is off
fn reading(rank: i32, rsrp: Option<f64>) -> Option<u8> {
    if rank < ENABLED {
        return None;
    }
    Some(match rsrp {
        Some(r) if rank >= REGISTERED => bars(r),
        _ => 0,
    })
}

fn write(value: Option<u8>, last: &mut Option<u8>) {
    if value == *last {
        return;
    }
    *last = value;
    match value {
        None => {
            let _ = fs::remove_file(OUT);
        }
        Some(v) => {
            let tmp = format!("{OUT}.new");
            if fs::write(&tmp, format!("{v}\n")).is_ok() {
                let _ = fs::rename(&tmp, OUT);
            }
        }
    }
}

/// The name to show for the network: ModemManager's if it is a name, else the database's
/// for the code, else the code
fn carrier(mm_name: Option<&str>, code: Option<&str>, lookup: &mut dyn FnMut(&str) -> Option<String>) -> Option<String> {
    let numeric = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    match (mm_name, code) {
        (Some(n), _) if !numeric(n) => Some(n.to_string()),
        (n, c) => {
            let c = c.or(n)?;
            Some(lookup(c).unwrap_or_else(|| c.to_string()))
        }
    }
}

/// /run/titan-carrier, written when it changes, absent with None
fn write_carrier(name: Option<String>, last: &mut Option<String>) {
    if name == *last {
        return;
    }
    match &name {
        None => {
            let _ = fs::remove_file(CARRIER);
        }
        Some(n) => {
            let tmp = format!("{CARRIER}.new");
            if fs::write(&tmp, format!("{n}\n")).is_ok() {
                let _ = fs::rename(&tmp, CARRIER);
            }
        }
    }
    *last = name;
}

fn main() {
    let _ = fs::remove_file(OUT);
    let _ = fs::remove_file(CARRIER);
    let mut last = None;
    let mut last_carrier = None;
    let mut looked_up: Option<(String, Option<String>)> = None; // the database read once per code
    let mut path = String::new();
    loop {
        let status = mmcli(&["-m", "any", "-K"]).unwrap_or_default();
        let rank = field(&status, "modem.generic.state").map_or(0, state_rank);
        if rank < ENABLED {
            path.clear();
            write(None, &mut last);
            write_carrier(None, &mut last_carrier);
            sleep(Duration::from_secs(IDLE));
            continue;
        }
        let signal = mmcli(&["-m", "any", "--signal-get", "-K"]).unwrap_or_default();
        // the reading stops when the modem is disabled: ask again on each enable
        let now = field(&status, "modem.dbus-path").unwrap_or("");
        let rate = field(&signal, "modem.signal.refresh.rate").unwrap_or("0");
        if path != now || rate == "0" {
            path = now.to_string();
            let _ = mmcli(&["-m", "any", &format!("--signal-setup={RATE}")]);
        }
        let rsrp = field(&signal, "modem.signal.lte.rsrp").and_then(|v| v.parse().ok());
        write(reading(rank, rsrp), &mut last);
        let name = if rank >= REGISTERED {
            let mut lookup = |c: &str| match &looked_up {
                Some((code, name)) if code == c => name.clone(),
                _ => {
                    let n = carrier_name(c);
                    looked_up = Some((c.to_string(), n.clone()));
                    n
                }
            };
            carrier(field(&status, "modem.3gpp.operator-name"), field(&status, "modem.3gpp.operator-code"), &mut lookup)
        } else {
            None
        };
        write_carrier(name, &mut last_carrier);
        sleep(Duration::from_secs(RATE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_python_versions_bars() {
        assert_eq!(bars(-120.0), 1);
        assert_eq!(bars(-110.0), 2);
        assert_eq!(bars(-100.0), 3);
        assert_eq!(bars(-90.0), 4);
        assert_eq!(bars(-70.0), 4);
    }

    #[test]
    fn carrier_names() {
        let mut db = |c: &str| (c == "310260").then(|| "T-Mobile".to_string());
        assert_eq!(carrier(Some("310260"), Some("310260"), &mut db).as_deref(), Some("T-Mobile"));
        assert_eq!(carrier(Some("Vodafone"), Some("26202"), &mut db).as_deref(), Some("Vodafone"));
        assert_eq!(carrier(None, Some("310999"), &mut db).as_deref(), Some("310999"));
        assert_eq!(carrier(None, None, &mut db), None);
    }

    #[test]
    fn states() {
        assert_eq!(reading(3, Some(-90.0)), None);       // disabled
        assert_eq!(reading(7, Some(-90.0)), Some(0));    // searching
        assert_eq!(reading(8, None), Some(0));
        assert_eq!(reading(8, Some(-90.0)), Some(4));
        assert_eq!(reading(11, Some(-105.0)), Some(2));  // connected
    }
}
