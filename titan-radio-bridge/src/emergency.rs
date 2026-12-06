//! Emergency numbers, which a guest may not call through pOSidian: the phone doesn't support
//! emergency calls from a world, and a guest's dial of one is answered with a failure before
//! titan-ims hears of it (docs/worlds.md). The list is the usual numbers worldwide plus the
//! network's own, as titan-ims keeps them from the modem (AT+CEN, one `number category` a line
//! in /var/lib/titan-modem/emergency-numbers).
//!
//! Only ever tested with unit tests: never dial an emergency number to try this.

/// numbers refused everywhere: 911 and 112 (GSM's), 999 (UK), 000 (Australia), 08 (GSM's
/// no-SIM list), 110, 118 and 119 (the same list, and Japan's, Taiwan's, Korea's)
pub const ALWAYS: &[&str] = &["911", "112", "999", "000", "08", "110", "118", "119"];

/// titan-ims's copy of the network's list
pub const NETWORK_LIST: &str = "/var/lib/titan-modem/emergency-numbers";

/// The digits a dial reaches: separators dropped, a leading `+`, and the caller ID prefixes
/// (`*31#`, `#31#`, `*67`, `*82`) taken off, and nothing after a pause or wait (`,` `;` `p` `w`).
pub fn dialled(number: &str) -> String {
    let main = number.split(|c: char| matches!(c, ',' | ';' | 'p' | 'P' | 'w' | 'W')).next().unwrap_or("");
    let mut d: String = main.chars().filter(|c| c.is_ascii_digit() || matches!(c, '*' | '#' | '+')).collect();
    loop {
        let before = d.len();
        for p in ["*31#", "#31#", "*67", "*82", "+"] {
            if let Some(rest) = d.strip_prefix(p) {
                d = rest.to_string();
            }
        }
        if d.len() == before {
            break;
        }
    }
    d
}

/// Whether `number` dials an emergency service, by ALWAYS and the network's list (its text).
pub fn is_emergency_in(number: &str, network: &str) -> bool {
    let d = dialled(number);
    if d.is_empty() {
        return false;
    }
    ALWAYS.contains(&d.as_str())
        || network.lines().filter(|l| !l.starts_with('#')).any(|l| l.split_whitespace().next() == Some(d.as_str()))
}

/// Whether `number` dials an emergency service, with the phone's network list if it has one.
pub fn is_emergency(number: &str) -> bool {
    is_emergency_in(number, &std::fs::read_to_string(NETWORK_LIST).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_usual_numbers() {
        for n in ALWAYS {
            assert!(is_emergency_in(n, ""), "{n}");
        }
        assert!(is_emergency_in("+911", ""));
        assert!(is_emergency_in("9-1-1", ""));
        assert!(is_emergency_in("*31#112", ""));
        assert!(is_emergency_in("#31#999", ""));
        assert!(is_emergency_in("*67911", ""));
        assert!(is_emergency_in("112,1234", ""));
    }

    #[test]
    fn ordinary_numbers_pass() {
        for n in ["5551234567", "+15559110000", "9110", "0800123456", "1120", "08123", "*123#", "411", "", "+"] {
            assert!(!is_emergency_in(n, ""), "{n}");
        }
    }

    #[test]
    fn the_networks_list() {
        let list = "# mcc 310 mnc 260\n933 4\n922\n";
        assert!(is_emergency_in("933", list));
        assert!(is_emergency_in("922", list));
        assert!(!is_emergency_in("933", ""));
        // a comment is not a number
        assert!(!is_emergency_in("310", "# 310\n"));
    }
}
