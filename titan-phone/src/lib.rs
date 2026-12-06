//! What the phone's services share: ModemManager through `mmcli`'s key-value output, and
//! carrier names. Never log what comes back from mmcli unread: it can hold identities and
//! numbers.
use std::process::{Command, Stdio};

pub mod cells;

/// mobile-broadband-provider-info's database: operator codes (MCC + MNC) to carriers
pub const PROVIDERS: &str = "/usr/share/mobile-broadband-provider-info/serviceproviders.xml";

/// A carrier's name for an operator code, from the provider database (titan-carrier's choice:
/// an entry marked primary, else the first with a data APN, since virtual operators share their
/// host's codes and are often listed before it). The modem names none itself (its +COPS
/// answers are numeric in every format).
pub fn carrier_name(code: &str) -> Option<String> {
    carrier_name_in(&std::fs::read_to_string(PROVIDERS).ok()?, code)
}

pub fn carrier_name_in(xml: &str, code: &str) -> Option<String> {
    if code.len() < 5 || code.len() > 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (mcc, mnc) = code.split_at(3);
    titan_carrier::Carrier::from_sources(mcc, mnc, xml, "").name
}

/// `mmcli`'s output when it succeeds
pub fn mmcli(args: &[&str]) -> Option<String> {
    let out = Command::new("mmcli").args(args).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

/// A field of `mmcli -K` output; "--" means it has none
pub fn field<'a>(out: &'a str, key: &str) -> Option<&'a str> {
    for line in out.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        if k.trim() == key {
            let v = v.trim();
            return if v.is_empty() || v == "--" { None } else { Some(v) };
        }
    }
    None
}

/// ModemManager's order of states, from its name for one: MMModemState
pub fn state_rank(name: &str) -> i32 {
    match name {
        "failed" => -1,
        "unknown" => 0,
        "initializing" => 1,
        "locked" => 2,
        "disabled" => 3,
        "disabling" => 4,
        "enabling" => 5,
        "enabled" => 6,
        "searching" => 7,
        "registered" => 8,
        "disconnecting" => 9,
        "connecting" => 10,
        "connected" => 11,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "modem.generic.state                  : registered\n\
                       modem.signal.lte.rsrp                : -97.00\n\
                       modem.signal.lte.rsrq                : --\n";

    #[test]
    fn fields() {
        assert_eq!(field(OUT, "modem.generic.state"), Some("registered"));
        assert_eq!(field(OUT, "modem.signal.lte.rsrp"), Some("-97.00"));
        assert_eq!(field(OUT, "modem.signal.lte.rsrq"), None);
        assert_eq!(field(OUT, "modem.none"), None);
    }

    #[test]
    fn carriers() {
        let xml = r#"<serviceproviders format="2.0">
<country code="us">
  <provider>
    <name>T-Mobile</name>
    <gsm>
      <network-id mcc="310" mnc="260"/>
      <network-id mcc="310" mnc="240"/>
      <apn value="fast.t-mobile.com"><name>Internet</name></apn>
    </gsm>
  </provider>
  <provider>
    <name>Mint &amp; Co</name>
    <gsm><network-id mcc="310" mnc="260"/><network-id mnc="03" mcc="213"/></gsm>
  </provider>
</country></serviceproviders>"#;
        assert_eq!(carrier_name_in(xml, "310260").as_deref(), Some("T-Mobile"));
        assert_eq!(carrier_name_in(xml, "310240").as_deref(), Some("T-Mobile"));
        assert_eq!(carrier_name_in(xml, "21303").as_deref(), Some("Mint & Co"));
        assert_eq!(carrier_name_in(xml, "310999"), None);
        assert_eq!(carrier_name_in(xml, "T-Mo"), None);
    }

    #[test]
    fn ranks() {
        assert!(state_rank("registered") > state_rank("enabled"));
        assert!(state_rank("disabled") < state_rank("enabled"));
    }
}
