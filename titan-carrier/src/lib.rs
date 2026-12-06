//! What differs between carriers, found from the SIM's MCC and MNC, so the phone stack
//! (titan-ims, titan-ltedata) carries no carrier's names in its code (docs/modem.md,
//! "Carriers"). Each value comes from the first of:
//!
//! 1. **The override file** `/etc/titan/carrier.conf`: `key = value` lines, optionally under a
//!    `[MCCMNC]` section that applies only to that network (keys below); for a carrier nothing
//!    else knows, or to try another value without a rebuild.
//! 2. **Quirks** (QUIRKS): what a carrier does its own way and we have met. Only T-Mobile US
//!    today: its XCAP and BSF hosts, the IMEI header and the feature token its servers want.
//! 3. **Debian's provider database** (mobile-broadband-provider-info): the data APN (the
//!    `internet` one), the IMS APN where it lists one (`…ims`), the carrier's name.
//! 4. **The standards**: the IMS APN `ims` (GSMA IR.92), the home domain and the XCAP and BSF
//!    hosts built from the MCC and MNC (3GPP TS 23.003 13.2, 13.9, 16.2).
//!
//! Keys: `data_apn`, `ims_apn`, `xcap`, `bsf`, `xcap_imei_header`, `xcap_ua`, `name`.
//!
//! The MNC's length (2 or 3 digits) can't be told from the IMSI: it is on the SIM (EF_AD's
//! fourth byte, `mnc_len_from_ad`); a SIM without it falls back to the country's custom
//! (`mnc_len_guess`). Splitting it wrong gives the wrong home domain and no APN.

use std::path::Path;

pub const OVERRIDES: &str = "/etc/titan/carrier.conf";
pub const PROVIDERS: &str = "/usr/share/mobile-broadband-provider-info/serviceproviders.xml";
/// read the SIM's EF_AD (6FAD), 4 bytes: `+CRSM: 144,0,"<hex>"`
pub const AT_READ_AD: &str = "AT+CRSM=176,28589,0,0,4";

/// TS 24.109's product token for the GBA bootstrap and the XCAP requests
const XCAP_UA: &str = "Titan-Pocket-Linux/1.0 3gpp-gba";

/// a carrier's own ways, by MCC+MNC
struct Quirk {
    networks: &'static [&'static str],
    xcap: Option<&'static str>,
    bsf: Option<&'static str>,
    /// the IMEI in this header on the BSF and XCAP requests
    xcap_imei_header: Option<&'static str>,
    /// the user agent on those requests (the feature token MediaTek's operator table gives it)
    xcap_ua: Option<&'static str>,
}

const QUIRKS: &[Quirk] = &[
    // T-Mobile US (and the networks it absorbed): MediaTek's operator table names the msg.lab
    // hosts, which don't answer; msg.pc does. Without the IMEI header and the token the BSF
    // answers 403 instead of a challenge (2026-11-20).
    Quirk {
        networks: &["310260", "310240", "310160", "310200", "310210", "310220", "310230", "310250", "310270", "310310", "310490", "310660", "310800"],
        xcap: Some("xcap.msg.pc.t-mobile.com"),
        bsf: Some("bsf.msg.pc.t-mobile.com"),
        xcap_imei_header: Some("X-TMUS-IMEI"),
        xcap_ua: Some("Titan-Pocket-Linux/1.0 T-Mobile VoLTE-RCS-ePDG-IR94-RTT-ussd 3gpp-gba"),
    },
];

/// EF_AD's MNC length (its fourth byte's low nibble, 2 or 3) from `AT+CRSM`'s answer
pub fn mnc_len_from_ad(answer: &str) -> Option<usize> {
    let line = answer.lines().find(|l| l.contains("+CRSM:"))?;
    let f: Vec<&str> = line.split_once(':')?.1.split(',').map(str::trim).collect();
    if f.first() != Some(&"144") {
        return None;
    }
    let hex = f.get(2)?.trim_matches('"');
    let b = u8::from_str_radix(hex.get(6..8)?, 16).ok()?;
    matches!(b & 0x0f, 2 | 3).then_some((b & 0x0f) as usize)
}

/// the MNC's usual length in a country, for a SIM that doesn't say: 3 in North America and a
/// few others (ITU-T E.212's 3-digit MNC countries), 2 elsewhere
pub fn mnc_len_guess(mcc: &str) -> usize {
    const THREE: &[&str] = &[
        "302", "310", "311", "312", "313", "314", "315", "316", "334", "338", "342", "344", "346", "348", "354", "356", "358",
        "360", "365", "366", "374", "376", "405", "708", "722", "732",
    ];
    if THREE.contains(&mcc) { 3 } else { 2 }
}

/// the IMSI's MCC and MNC
pub fn split_imsi(imsi: &str, mnc_len: usize) -> Option<(String, String)> {
    if imsi.len() < 3 + mnc_len || !imsi.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((imsi[..3].to_string(), imsi[3..3 + mnc_len].to_string()))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Carrier {
    pub mcc: String,
    /// 2 or 3 digits, as the network has it
    pub mnc: String,
    pub name: Option<String>,
    /// for mobile data; None: nothing knows it (set `data_apn` in the override file)
    pub data_apn: Option<String>,
    pub ims_apn: String,
    pub xcap: String,
    /// the BSF, possibly with a path ("host/path")
    pub bsf: String,
    pub xcap_imei_header: Option<String>,
    pub xcap_ua: String,
    /// where data_apn and ims_apn came from: "override", "database" or "standard" (ims_apn),
    /// "none" (no data APN known)
    pub data_apn_source: &'static str,
    pub ims_apn_source: &'static str,
}

impl Carrier {
    /// the carrier of a SIM, from the system's files
    pub fn new(mcc: &str, mnc: &str) -> Carrier {
        let providers = std::fs::read_to_string(PROVIDERS).unwrap_or_default();
        let overrides = std::fs::read_to_string(OVERRIDES).unwrap_or_default();
        Carrier::from_sources(mcc, mnc, &providers, &overrides)
    }

    /// from an IMSI and EF_AD's answer (None: the SIM didn't say)
    pub fn from_imsi(imsi: &str, ad_answer: Option<&str>) -> Option<Carrier> {
        let mcc = imsi.get(..3)?;
        let len = ad_answer.and_then(mnc_len_from_ad).unwrap_or_else(|| mnc_len_guess(mcc));
        let (mcc, mnc) = split_imsi(imsi, len)?;
        Some(Carrier::new(&mcc, &mnc))
    }

    pub fn from_sources(mcc: &str, mnc: &str, providers: &str, overrides: &str) -> Carrier {
        let mccmnc = format!("{mcc}{mnc}");
        let quirk = QUIRKS.iter().find(|q| q.networks.contains(&mccmnc.as_str()));
        let ov = |k: &str| override_value(overrides, &mccmnc, k);
        let (db_name, db_apn, db_ims) = provider(providers, mcc, mnc);
        let mnc3 = format!("{mnc:0>3}");
        let data_apn_source = if ov("data_apn").is_some() { "override" } else if db_apn.is_some() { "database" } else { "none" };
        let ims_apn_source = if ov("ims_apn").is_some() { "override" } else if db_ims.is_some() { "database" } else { "standard" };
        Carrier {
            data_apn_source,
            ims_apn_source,
            mcc: mcc.into(),
            mnc: mnc.into(),
            name: ov("name").or(db_name),
            data_apn: ov("data_apn").or(db_apn),
            ims_apn: ov("ims_apn").or(db_ims).unwrap_or_else(|| "ims".into()),
            xcap: ov("xcap").or_else(|| quirk.and_then(|q| q.xcap).map(Into::into)).unwrap_or_else(|| format!("xcap.ims.mnc{mnc3}.mcc{mcc}.pub.3gppnetwork.org")),
            bsf: ov("bsf").or_else(|| quirk.and_then(|q| q.bsf).map(Into::into)).unwrap_or_else(|| format!("bsf.mnc{mnc3}.mcc{mcc}.pub.3gppnetwork.org")),
            xcap_imei_header: ov("xcap_imei_header").or_else(|| quirk.and_then(|q| q.xcap_imei_header).map(Into::into)).filter(|h| !h.is_empty()),
            xcap_ua: ov("xcap_ua").or_else(|| quirk.and_then(|q| q.xcap_ua).map(Into::into)).unwrap_or_else(|| XCAP_UA.into()),
        }
    }

    /// MCC and MNC run together ("310260", "23415"): the network's code
    pub fn mccmnc(&self) -> String {
        format!("{}{}", self.mcc, self.mnc)
    }

    /// the IMS home network domain (TS 23.003 13.2: the MNC to three digits)
    pub fn home_domain(&self) -> String {
        format!("ims.mnc{:0>3}.mcc{}.3gppnetwork.org", self.mnc, self.mcc)
    }

    /// a carrier we have met (a quirk entry): the others run on the standards alone
    pub fn known(&self) -> bool {
        let m = self.mccmnc();
        QUIRKS.iter().any(|q| q.networks.contains(&m.as_str()))
    }
}

/// `key = value` from the override file: in this network's `[MCCMNC]` section first, then
/// before any section (for every SIM)
fn override_value(text: &str, mccmnc: &str, key: &str) -> Option<String> {
    let mut section = String::new();
    let (mut general, mut ours) = (None, None);
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = s.trim().to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim() != key {
            continue;
        }
        let v = Some(v.trim().to_string());
        if section.is_empty() {
            general = v;
        } else if section == mccmnc {
            ours = v;
        }
    }
    ours.or(general)
}

/// XML's five entities, for names and values from the provider database
fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// an APN for IMS rather than data (Verizon's entry lists `vzwims` as an internet APN)
fn is_ims_apn(apn: &str) -> bool {
    apn.to_ascii_lowercase().ends_with("ims")
}

/// The provider database's entry for the network: its name, its data APN and, when it lists
/// one, its IMS APN. Resellers repeat their host's network code, often before it and with
/// only an MMS APN, so: an entry marked primary first, then the first with a data APN, then
/// the first at all. The data APN is the first marked `<usage type="internet"/>` that isn't
/// an IMS APN, else the first that is neither MMS-only nor IMS.
fn provider(xml: &str, mcc: &str, mnc: &str) -> (Option<String>, Option<String>, Option<String>) {
    let attr = |s: &str, k: &str| s.split(&format!("{k}=\"")).nth(1).and_then(|v| v.split('"').next()).map(unescape);
    struct Entry {
        primary: bool,
        name: Option<String>,
        data: Option<String>,
        ims: Option<String>,
    }
    let mut found: Vec<Entry> = vec![];
    for prov in xml.split("<provider").skip(1) {
        let head = prov.split('>').next().unwrap_or("");
        let prov = prov.split("</provider>").next().unwrap_or("");
        let ours = prov.split("<network-id").skip(1).any(|n| attr(n, "mcc").as_deref() == Some(mcc) && attr(n, "mnc").as_deref() == Some(mnc));
        if !ours {
            continue;
        }
        let apns: Vec<(String, &str)> = prov
            .split("<apn ")
            .skip(1)
            .map(|a| a.split("</apn>").next().unwrap_or(""))
            .filter_map(|a| attr(a, "value").map(|v| (v, a)))
            .collect();
        let mms_only = |a: &str| a.contains("type=\"mms\"") && !a.contains("type=\"internet\"");
        let data = apns
            .iter()
            .find(|(v, a)| a.contains("type=\"internet\"") && !is_ims_apn(v))
            .or_else(|| apns.iter().find(|(v, a)| !mms_only(a) && !is_ims_apn(v)))
            .map(|(v, _)| v.clone());
        let ims = apns.iter().find(|(v, _)| is_ims_apn(v)).map(|(v, _)| v.clone());
        // the provider's own name comes first, before any APN's; it may carry attributes (xml:lang)
        let name = prov.find("<name").and_then(|n| {
            let t = &prov[n..];
            let t = &t[t.find('>')? + 1..];
            Some(unescape(t[..t.find("</name>")?].trim()))
        });
        found.push(Entry { primary: head.contains("primary=\"true\""), name: name.filter(|n| !n.is_empty()), data, ims });
    }
    let pick = found.iter().find(|e| e.primary).or_else(|| found.iter().find(|e| e.data.is_some())).or(found.first());
    match pick {
        Some(e) => (e.name.clone(), e.data.clone(), e.ims.clone()),
        None => (None, None, None),
    }
}

/// The override file's text with `key` set to `value` in this network's `[MCCMNC]` section
/// (made when missing), or removed from it with None; other lines are kept as they are
pub fn set_override(text: &str, mccmnc: &str, key: &str, value: Option<&str>) -> String {
    let mut out: Vec<String> = vec![];
    let (mut section, mut found_section, mut done) = (String::new(), false, false);
    for line in text.lines() {
        let bare = line.split('#').next().unwrap_or("").trim();
        if let Some(s) = bare.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if section == mccmnc && !done {
                if let Some(v) = value {
                    out.push(format!("{key} = {v}"));
                }
                done = true;
            }
            section = s.trim().to_string();
            found_section |= section == mccmnc;
            out.push(line.to_string());
            continue;
        }
        if section == mccmnc && bare.split_once('=').is_some_and(|(k, _)| k.trim() == key) {
            if !done {
                if let Some(v) = value {
                    out.push(format!("{key} = {v}"));
                }
                done = true;
            }
            continue;
        }
        out.push(line.to_string());
    }
    if section == mccmnc && !done {
        if let Some(v) = value {
            out.push(format!("{key} = {v}"));
        }
    } else if !found_section {
        if let Some(v) = value {
            out.push(String::new());
            out.push(format!("[{mccmnc}]"));
            out.push(format!("{key} = {v}"));
        }
    }
    // a section left with nothing in it goes, with the blank lines before it
    let mut kept: Vec<String> = vec![];
    let mut i = 0;
    while i < out.len() {
        let is_header = |l: &str| l.trim().starts_with('[');
        if is_header(&out[i]) {
            let body_end = out[i + 1..].iter().position(|l| is_header(l)).map_or(out.len(), |p| i + 1 + p);
            if out[i + 1..body_end].iter().all(|l| l.trim().is_empty()) {
                while kept.last().is_some_and(|l| l.trim().is_empty()) {
                    kept.pop();
                }
                i = body_end;
                continue;
            }
        }
        kept.push(out[i].clone());
        i += 1;
    }
    let mut t = kept.join("\n");
    t.push('\n');
    t
}

/// an APN as the modem's table takes it: letters, digits, dots and hyphens (TS 23.003 9.1)
pub fn valid_apn(apn: &str) -> bool {
    !apn.is_empty() && apn.len() <= 62 && apn.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') && !apn.starts_with(['.', '-']) && !apn.ends_with(['.', '-'])
}

/// the override file's path exists (for a message saying where to set a missing value)
pub fn has_overrides() -> bool {
    Path::new(OVERRIDES).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DB: &str = r#"<serviceproviders><country code="us">
      <provider><name>T-Mobile</name><gsm><network-id mcc="310" mnc="260"/><network-id mcc="310" mnc="160"/>
        <apn value="fast.t-mobile.com"><usage type="internet"/></apn>
        <apn value="pcweb.tmobile.com"><usage type="internet"/></apn></gsm></provider></country>
      <provider><name>Reseller</name><gsm><network-id mcc="311" mnc="480"/>
        <apn value="reseller.mms"><usage type="mms"/></apn></gsm></provider>
      <provider><name>Verizon</name><gsm><network-id mcc="311" mnc="480"/>
        <apn value="vzwims"><usage type="internet"/></apn><apn value="vzwinternet"><usage type="internet"/></apn></gsm></provider>
      <provider><name>AT&amp;T</name><gsm><network-id mcc="310" mnc="410"/><apn value="NXTGENPHONE"><usage type="internet"/></apn></gsm></provider>
      <provider><name>Second</name><gsm><network-id mcc="310" mnc="410"/><apn value="other"/></gsm></provider>
      <provider primary="true"><name>Primary</name><gsm><network-id mcc="310" mnc="410"/><apn value="primary.apn"/></gsm></provider>
      </country>
      <country code="gb"><provider><name>Example UK</name><gsm><network-id mcc="234" mnc="15"/>
        <apn value="mms.example"><usage type="mms"/><mmsc>http://mms/</mmsc></apn>
        <apn value="internet.example"/></gsm></provider></country></serviceproviders>"#;

    #[test]
    fn mnc_length() {
        assert_eq!(mnc_len_from_ad("+CRSM: 144,0,\"00000003\"\r\nOK"), Some(3));
        assert_eq!(mnc_len_from_ad("+CRSM: 144,0,\"00FFFF02\""), Some(2));
        // three bytes (no length), an error, or a nibble that isn't 2 or 3
        assert_eq!(mnc_len_from_ad("+CRSM: 144,0,\"000000\""), None);
        assert_eq!(mnc_len_from_ad("+CRSM: 106,130,\"\""), None);
        assert_eq!(mnc_len_from_ad("+CRSM: 144,0,\"0000000F\""), None);
        assert_eq!(mnc_len_guess("310"), 3);
        assert_eq!(mnc_len_guess("234"), 2);
        assert_eq!(split_imsi("234150123456789", 2), Some(("234".into(), "15".into())));
        assert_eq!(split_imsi("310260123456789", 3), Some(("310".into(), "260".into())));
    }

    #[test]
    fn tmobile() {
        let c = Carrier::from_sources("310", "260", DB, "");
        assert_eq!(c.data_apn.as_deref(), Some("fast.t-mobile.com"));
        assert_eq!(c.name.as_deref(), Some("T-Mobile"));
        assert_eq!(c.ims_apn, "ims");
        assert_eq!((c.xcap.as_str(), c.bsf.as_str()), ("xcap.msg.pc.t-mobile.com", "bsf.msg.pc.t-mobile.com"));
        assert_eq!(c.xcap_imei_header.as_deref(), Some("X-TMUS-IMEI"));
        assert!(c.xcap_ua.contains("T-Mobile"));
        assert_eq!(c.home_domain(), "ims.mnc260.mcc310.3gppnetwork.org");
        assert!(c.known());
    }

    #[test]
    fn a_carrier_we_never_met() {
        let c = Carrier::from_sources("234", "15", DB, "");
        assert_eq!(c.mccmnc(), "23415");
        assert_eq!(c.data_apn.as_deref(), Some("internet.example"));
        assert_eq!(c.home_domain(), "ims.mnc015.mcc234.3gppnetwork.org");
        assert_eq!(c.xcap, "xcap.ims.mnc015.mcc234.pub.3gppnetwork.org");
        assert_eq!(c.bsf, "bsf.mnc015.mcc234.pub.3gppnetwork.org");
        assert_eq!(c.xcap_imei_header, None);
        assert_eq!(c.xcap_ua, XCAP_UA);
        assert!(!c.known());
        // nobody knows this one's APN
        assert_eq!(Carrier::from_sources("999", "99", DB, "").data_apn, None);
    }

    #[test]
    fn database_choices() {
        // a reseller with only MMS first: the host; its IMS APN listed as internet: not for data
        let v = Carrier::from_sources("311", "480", DB, "");
        assert_eq!((v.name.as_deref(), v.data_apn.as_deref(), v.ims_apn.as_str()), (Some("Verizon"), Some("vzwinternet"), "vzwims"));
        // primary wins; entities decoded
        let a = Carrier::from_sources("310", "410", DB, "");
        assert_eq!(a.data_apn.as_deref(), Some("primary.apn"));
        assert_eq!(unescape("AT&amp;T"), "AT&T");
    }

    #[test]
    fn overrides() {
        let conf = "# for every SIM\nims_apn = IMS\n[310260]\ndata_apn = fast.t-mobile.com.test  # trying another\n[23415]\nxcap = xcap.example\nxcap_imei_header =\n";
        let t = Carrier::from_sources("310", "260", DB, conf);
        assert_eq!(t.data_apn.as_deref(), Some("fast.t-mobile.com.test"));
        assert_eq!(t.ims_apn, "IMS");
        assert_eq!(t.xcap, "xcap.msg.pc.t-mobile.com");
        let u = Carrier::from_sources("234", "15", DB, conf);
        assert_eq!((u.xcap.as_str(), u.ims_apn.as_str()), ("xcap.example", "IMS"));
        assert_eq!(u.data_apn.as_deref(), Some("internet.example"));
        // an empty value turns a quirk's header off
        let conf2 = "[310260]\nxcap_imei_header =\n";
        assert_eq!(Carrier::from_sources("310", "260", DB, conf2).xcap_imei_header, None);
    }

    #[test]
    fn editing_overrides() {
        let base = "# notes\nims_apn = ims\n[23415]\nxcap = a\n";
        // a new section for another network, the rest untouched
        let t = set_override(base, "310260", "data_apn", Some("x.apn"));
        assert_eq!(t, "# notes\nims_apn = ims\n[23415]\nxcap = a\n\n[310260]\ndata_apn = x.apn\n");
        assert_eq!(override_value(&t, "310260", "data_apn").as_deref(), Some("x.apn"));
        // replaced in place, then removed
        let t = set_override(&t, "310260", "data_apn", Some("y.apn"));
        assert!(t.contains("data_apn = y.apn") && !t.contains("x.apn"));
        let t = set_override(&t, "310260", "data_apn", None);
        assert_eq!(override_value(&t, "310260", "data_apn"), None);
        // its section gone with it
        assert_eq!(t, base);
        // into an existing section that has other sections after it
        let t = set_override("[23415]\nxcap = a\n[1]\nb = c\n", "23415", "data_apn", Some("d"));
        assert_eq!(t, "[23415]\nxcap = a\ndata_apn = d\n[1]\nb = c\n");
        // the sources
        let c = Carrier::from_sources("310", "260", DB, &set_override("", "310260", "data_apn", Some("z")));
        assert_eq!((c.data_apn_source, c.ims_apn_source), ("override", "standard"));
        assert_eq!(Carrier::from_sources("311", "480", DB, "").ims_apn_source, "database");
        assert_eq!(Carrier::from_sources("999", "99", DB, "").data_apn_source, "none");
        assert!(valid_apn("fast.t-mobile.com") && valid_apn("NXTGENPHONE"));
        assert!(!valid_apn("") && !valid_apn("a b") && !valid_apn("a;b") && !valid_apn(".x") && !valid_apn("x\"y"));
    }

    #[test]
    fn from_imsi() {
        // the guess when the SIM doesn't say: 310 is a 3-digit MNC country
        let c = Carrier::from_imsi("310260123456789", None).unwrap();
        assert_eq!(c.mnc, "260");
        let c = Carrier::from_imsi("234150123456789", Some("+CRSM: 144,0,\"00000002\"")).unwrap();
        assert_eq!(c.mnc, "15");
        assert!(Carrier::from_imsi("31", None).is_none());
    }
}
