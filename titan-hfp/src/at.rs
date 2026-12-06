//! The Audio Gateway's half of HFP's AT conversation (Hands-Free Profile 1.7): the service
//! level connection (features, indicators, event reporting, call holding), then the headset's
//! commands (answer, hang up, dial, redial, hold, DTMF, volume, codec choice) and the phone's
//! reports (+CIEV indicators, RING and +CLIP, +CCWA, +VGS, +BCS). No I/O here: `feed` takes
//! the headset's bytes and returns the answer and what the phone should do; main.rs carries
//! them to the RFCOMM socket and titan-ims.

/// a call as titan-ims reports it (states: dialing, ringing (out, alerting), incoming,
/// waiting, active, held, remote-held, resuming)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    pub id: u32,
    pub state: String,
    pub incoming: bool,
    pub number: String,
}

impl Call {
    fn up(&self) -> bool {
        matches!(self.state.as_str(), "active" | "remote-held" | "resuming")
    }
    fn held(&self) -> bool {
        self.state == "held"
    }
    fn ringing_in(&self) -> bool {
        self.incoming && matches!(self.state.as_str(), "incoming" | "waiting")
    }
}

/// what the headset is told about the phone
#[derive(Clone, Debug, Default)]
pub struct Phone {
    pub calls: Vec<Call>,
    pub registered: bool,
    /// 0-5
    pub battery: u8,
    pub last_dialed: Option<String>,
}

/// what the headset asked the phone to do
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// the service level connection is up
    Connected,
    Answer(u32),
    Hangup(u32),
    Dial(String),
    Hold(u32, bool),
    Swap,
    Merge,
    Dtmf(char),
    /// the headset wants the call's sound (AT+BCC, or the HSP button)
    AudioWanted,
    /// the headset agreed to this codec (AT+BCS): open the voice link with it
    Codec(u8),
    SpeakerGain(u8),
}

// AG features (+BRSF)
const AG_THREE_WAY: u32 = 1 << 0;
const AG_REJECT: u32 = 1 << 5;
const AG_ENHANCED_STATUS: u32 = 1 << 6;
const AG_EXT_ERRORS: u32 = 1 << 8;
const AG_CODEC_NEG: u32 = 1 << 9;
// HF features (AT+BRSF=)
const HF_THREE_WAY: u32 = 1 << 1;
const HF_CODEC_NEG: u32 = 1 << 7;

pub const CODEC_CVSD: u8 = 1;
pub const CODEC_MSBC: u8 = 2;

/// SDP's SupportedFeatures for the profile (a different layout from +BRSF): three-way
/// calling, and wideband speech with mSBC
pub fn sdp_features(wb: bool) -> u16 {
    1 | if wb { 1 << 5 } else { 0 }
}

const CIND_TEST: &str = "+CIND: (\"service\",(0,1)),(\"call\",(0,1)),(\"callsetup\",(0-3)),(\"callheld\",(0-2)),(\"signal\",(0-5)),(\"roam\",(0,1)),(\"battchg\",(0-5))";

fn line(out: &mut String, s: &str) {
    out.push_str("\r\n");
    out.push_str(s);
    out.push_str("\r\n");
}

fn number_type(n: &str) -> u32 {
    if n.starts_with('+') { 145 } else { 129 }
}

/// the seven indicators, in CIND's order
pub fn indicators(ph: &Phone) -> [u8; 7] {
    let live = || ph.calls.iter().filter(|c| c.state != "ended");
    let up = live().any(|c| c.up());
    let held = live().any(|c| c.held());
    let setup = if live().any(|c| c.ringing_in()) {
        1
    } else if live().any(|c| !c.incoming && c.state == "dialing") {
        2
    } else if live().any(|c| !c.incoming && c.state == "ringing") {
        3
    } else {
        0
    };
    let callheld = match (held, up) {
        (true, true) => 1,
        (true, false) => 2,
        _ => 0,
    };
    let signal = if ph.registered { 4 } else { 0 };
    [ph.registered as u8, (up || held) as u8, setup, callheld, signal, 0, ph.battery.min(5)]
}

pub struct Slc {
    pub hf_features: u32,
    ag_features: u32,
    pub hf_codecs: Vec<u8>,
    cmer: bool,
    clip: bool,
    ccwa: bool,
    cmee: bool,
    /// the service level connection is up
    pub up: bool,
    /// the indicators the headset last heard
    sent: [u8; 7],
    /// the codec offered with +BCS, waiting for AT+BCS
    pub pending_codec: Option<u8>,
    /// the codec last agreed (CVSD until one is)
    pub codec: u8,
    /// the speaker gain, 0-15 (the headset's, or ours sent with +VGS)
    pub gain: u8,
    buf: Vec<u8>,
}

impl Slc {
    /// `wb`: mSBC can run here (libsbc is there)
    pub fn new(wb: bool) -> Slc {
        let ag = AG_THREE_WAY | AG_REJECT | AG_ENHANCED_STATUS | AG_EXT_ERRORS | if wb { AG_CODEC_NEG } else { 0 };
        Slc { hf_features: 0, ag_features: ag, hf_codecs: vec![], cmer: false, clip: false, ccwa: false, cmee: false, up: false, sent: [0; 7], pending_codec: None, codec: CODEC_CVSD, gain: 8, buf: vec![] }
    }

    /// both sides do codec negotiation and the headset has mSBC
    pub fn wideband(&self) -> bool {
        self.ag_features & AG_CODEC_NEG != 0 && self.hf_features & HF_CODEC_NEG != 0 && self.hf_codecs.contains(&CODEC_MSBC)
    }

    /// both sides do codec negotiation (so +BCS comes before every voice link)
    pub fn negotiates(&self) -> bool {
        self.ag_features & AG_CODEC_NEG != 0 && self.hf_features & HF_CODEC_NEG != 0
    }

    /// The headset's bytes: the answer to send and what to do. Commands end with CR.
    pub fn feed(&mut self, data: &[u8], ph: &Phone) -> (String, Vec<Act>) {
        let mut out = String::new();
        let mut acts = vec![];
        self.buf.extend_from_slice(data);
        while let Some(i) = self.buf.iter().position(|&b| b == b'\r' || b == b'\n') {
            let cmd: Vec<u8> = self.buf.drain(..=i).collect();
            let cmd = String::from_utf8_lossy(&cmd[..i]).trim().to_string();
            if !cmd.is_empty() {
                self.command(&cmd, ph, &mut out, &mut acts);
            }
        }
        if self.buf.len() > 512 {
            self.buf.clear();
        }
        (out, acts)
    }

    fn error(&self, out: &mut String) {
        line(out, if self.cmee { "+CME ERROR: 3" } else { "ERROR" });
    }

    fn command(&mut self, cmd: &str, ph: &Phone, out: &mut String, acts: &mut Vec<Act>) {
        let upper = cmd.to_ascii_uppercase();
        let (name, arg) = match upper.find('=') {
            Some(i) => (&upper[..i], Some(&cmd[i + 1..])),
            None => (upper.as_str(), None),
        };
        let live: Vec<&Call> = ph.calls.iter().filter(|c| c.state != "ended").collect();
        let ok = |out: &mut String| line(out, "OK");
        match (name, arg) {
            ("AT+BRSF", Some(a)) => {
                self.hf_features = a.trim().parse().unwrap_or(0);
                line(out, &format!("+BRSF: {}", self.ag_features));
                ok(out);
            }
            ("AT+BAC", Some(a)) => {
                self.hf_codecs = a.split(',').filter_map(|c| c.trim().parse().ok()).collect();
                ok(out);
            }
            ("AT+CIND", Some("?")) => {
                line(out, CIND_TEST);
                ok(out);
            }
            ("AT+CIND?", None) => {
                self.sent = indicators(ph);
                let v: Vec<String> = self.sent.iter().map(|v| v.to_string()).collect();
                line(out, &format!("+CIND: {}", v.join(",")));
                ok(out);
            }
            ("AT+CMER", Some(a)) => {
                // 3,0,0,1: indicator events on
                self.cmer = a.split(',').nth(3).is_some_and(|v| v.trim() == "1");
                ok(out);
                if !(self.ag_features & AG_THREE_WAY != 0 && self.hf_features & HF_THREE_WAY != 0) {
                    self.connected(acts);
                }
            }
            ("AT+CHLD", Some("?")) => {
                line(out, "+CHLD: (0,1,2,3)");
                ok(out);
                self.connected(acts);
            }
            ("AT+CHLD", Some(a)) => {
                let waiting = live.iter().find(|c| c.ringing_in()).map(|c| c.id);
                let up: Vec<u32> = live.iter().filter(|c| c.up()).map(|c| c.id).collect();
                let held: Vec<u32> = live.iter().filter(|c| c.held()).map(|c| c.id).collect();
                let n = acts.len();
                match a.trim() {
                    // release the held calls, or decline the waiting one
                    "0" => match waiting {
                        Some(w) => acts.push(Act::Hangup(w)),
                        None => acts.extend(held.iter().map(|&h| Act::Hangup(h))),
                    },
                    // release the active calls, take the other
                    "1" => {
                        acts.extend(up.iter().map(|&u| Act::Hangup(u)));
                        match (waiting, held.first()) {
                            (Some(w), _) => acts.push(Act::Answer(w)),
                            (None, Some(&h)) => acts.push(Act::Hold(h, false)),
                            _ => {}
                        }
                    }
                    // hold the active call, take the other (titan-ims holds the rest on answer)
                    "2" => match (waiting, up.first(), held.first()) {
                        (Some(w), _, _) => acts.push(Act::Answer(w)),
                        (None, Some(_), Some(_)) => acts.push(Act::Swap),
                        (None, Some(&u), None) => acts.push(Act::Hold(u, true)),
                        (None, None, Some(&h)) => acts.push(Act::Hold(h, false)),
                        _ => {}
                    },
                    "3" => acts.push(Act::Merge),
                    _ => {}
                }
                if acts.len() > n { ok(out) } else { self.error(out) }
            }
            ("AT+CLIP", Some(a)) => {
                self.clip = a.trim() == "1";
                ok(out);
            }
            ("AT+CCWA", Some(a)) => {
                self.ccwa = a.trim() == "1";
                ok(out);
            }
            ("AT+CMEE", Some(a)) => {
                ok(out);
                self.cmee = a.trim() == "1";
            }
            ("ATA", None) => match live.iter().find(|c| c.ringing_in()) {
                Some(c) => {
                    acts.push(Act::Answer(c.id));
                    ok(out);
                }
                None => self.error(out),
            },
            ("AT+CHUP", None) => {
                let c = live.iter().find(|c| c.ringing_in()).or_else(|| live.iter().find(|c| c.up() || (!c.incoming && matches!(c.state.as_str(), "dialing" | "ringing"))));
                match c {
                    Some(c) => {
                        acts.push(Act::Hangup(c.id));
                        ok(out);
                    }
                    None => self.error(out),
                }
            }
            ("AT+BLDN", None) => match &ph.last_dialed {
                Some(n) => {
                    acts.push(Act::Dial(n.clone()));
                    ok(out);
                }
                None => self.error(out),
            },
            ("AT+CLCC", None) => {
                for c in &live {
                    let stat = match c.state.as_str() {
                        "held" => 1,
                        "dialing" => 2,
                        "ringing" if !c.incoming => 3,
                        "incoming" => 4,
                        "waiting" => 5,
                        _ => 0,
                    };
                    line(out, &format!("+CLCC: {},{},{},0,0,\"{}\",{}", c.id, c.incoming as u8, stat, c.number, number_type(&c.number)));
                }
                ok(out);
            }
            ("AT+VTS", Some(a)) => match a.trim().chars().next().filter(|c| "0123456789*#".contains(*c)) {
                Some(d) => {
                    acts.push(Act::Dtmf(d));
                    ok(out);
                }
                None => self.error(out),
            },
            ("AT+VGS", Some(a)) => {
                if let Ok(g) = a.trim().parse::<u8>() {
                    self.gain = g.min(15);
                    acts.push(Act::SpeakerGain(self.gain));
                }
                ok(out);
            }
            ("AT+BCS", Some(a)) => {
                let c = a.trim().parse::<u8>().ok();
                if c.is_some() && c == self.pending_codec {
                    self.pending_codec = None;
                    self.codec = c.unwrap();
                    ok(out);
                    acts.push(Act::Codec(self.codec));
                } else {
                    self.error(out);
                }
            }
            ("AT+BCC", None) => {
                ok(out);
                acts.push(Act::AudioWanted);
            }
            // the HSP button, which some headsets send over HFP as well
            ("AT+CKPD", Some(_)) => {
                ok(out);
                if let Some(c) = live.iter().find(|c| c.ringing_in()) {
                    acts.push(Act::Answer(c.id));
                } else if let Some(c) = live.iter().find(|c| c.up()) {
                    acts.push(Act::Hangup(c.id));
                }
            }
            ("AT+COPS?", None) => {
                line(out, "+COPS: 0,0,\"\"");
                ok(out);
            }
            // Apple's accessory extension: say what we take (battery reports), so it reports
            ("AT+XAPL", Some(_)) => {
                line(out, "+XAPL=iPhone,2");
                ok(out);
            }
            ("AT+VGM" | "AT+NREC" | "AT+COPS" | "AT+BIA" | "AT+BIEV" | "AT+BIND" | "AT+IPHONEACCEV" | "AT+CSRSF" | "AT+BTRH", _) | ("AT+CNUM" | "AT+BTRH?", None) => ok(out),
            _ if upper.starts_with("ATD") => {
                let n = cmd[3..].trim().trim_end_matches(';').to_string();
                if !n.is_empty() && !n.starts_with('>') && n.chars().all(|c| c.is_ascii_digit() || "+*#".contains(c)) {
                    acts.push(Act::Dial(n));
                    ok(out);
                } else {
                    self.error(out);
                }
            }
            _ => self.error(out),
        }
    }

    fn connected(&mut self, acts: &mut Vec<Act>) {
        if !self.up {
            self.up = true;
            acts.push(Act::Connected);
        }
    }

    /// +CIEV for each indicator that moved since the headset last heard (call before
    /// callsetup, as the profile wants)
    pub fn update(&mut self, ph: &Phone) -> String {
        let mut out = String::new();
        let now = indicators(ph);
        if self.up && self.cmer {
            for (i, (&a, &b)) in self.sent.iter().zip(now.iter()).enumerate() {
                if a != b {
                    line(&mut out, &format!("+CIEV: {},{}", i + 1, b));
                }
            }
        }
        self.sent = now;
        out
    }

    /// RING, and the number with +CLIP, while a call rings in (every few seconds); a call
    /// waiting behind another gets +CCWA once instead
    pub fn ring(&self, c: &Call, first: bool) -> String {
        let mut out = String::new();
        if !self.up {
            return out;
        }
        if c.state == "waiting" {
            if first && self.ccwa {
                line(&mut out, &format!("+CCWA: \"{}\",{},1", c.number, number_type(&c.number)));
            }
            return out;
        }
        line(&mut out, "RING");
        if self.clip {
            line(&mut out, &format!("+CLIP: \"{}\",{}", c.number, number_type(&c.number)));
        }
        out
    }

    /// Before a voice link: +BCS with the codec to use when both sides negotiate (the link
    /// opens once the headset agrees), else None (open it with CVSD now)
    pub fn offer_codec(&mut self) -> Option<String> {
        if !self.negotiates() {
            return None;
        }
        let c = if self.wideband() { CODEC_MSBC } else { CODEC_CVSD };
        self.pending_codec = Some(c);
        let mut out = String::new();
        line(&mut out, &format!("+BCS: {c}"));
        Some(out)
    }

    /// The phone's volume keys while the sound is on the headset: +VGS a step up or down
    pub fn volume(&mut self, up: bool) -> String {
        self.gain = if up { (self.gain + 1).min(15) } else { self.gain.saturating_sub(1) };
        let mut out = String::new();
        line(&mut out, &format!("+VGS: {}", self.gain));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: u32, state: &str, incoming: bool) -> Call {
        Call { id, state: state.into(), incoming, number: "+15550100".into() }
    }

    fn phone(calls: Vec<Call>) -> Phone {
        Phone { calls, registered: true, battery: 4, last_dialed: Some("5550199".into()) }
    }

    /// a headset's whole service level connection, as a typical HFP 1.7 headset sends it
    fn connect(wb: bool, hf_features: u32, codecs: &str) -> (Slc, Vec<Act>) {
        let mut s = Slc::new(wb);
        let ph = phone(vec![]);
        let mut acts = vec![];
        let script = format!("AT+BRSF={hf_features}\rAT+BAC={codecs}\rAT+CIND=?\rAT+CIND?\rAT+CMER=3,0,0,1\rAT+CHLD=?\r");
        let (out, a) = s.feed(script.as_bytes(), &ph);
        acts.extend(a);
        assert!(out.contains("+BRSF: "), "{out}");
        assert!(out.contains(CIND_TEST));
        assert!(out.contains("+CIND: 1,0,0,0,4,0,4"), "{out}");
        assert!(out.contains("+CHLD: (0,1,2,3)"));
        assert!(!out.contains("ERROR"), "{out}");
        (s, acts)
    }

    #[test]
    fn service_level_connection() {
        let (s, acts) = connect(true, 0x3ff, "1,2");
        assert!(s.up);
        assert_eq!(acts, vec![Act::Connected]);
        assert!(s.wideband());
        // without three-way calling, the connection is up at CMER
        let mut s = Slc::new(false);
        let (out, acts) = s.feed(b"AT+BRSF=0\r\nAT+CIND=?\r\nAT+CIND?\r\nAT+CMER=3,0,0,1\r\n", &phone(vec![]));
        assert_eq!(acts, vec![Act::Connected]);
        assert!(out.contains("+BRSF: 353"), "{out}"); // no codec negotiation without libsbc
        assert!(!s.negotiates());
    }

    #[test]
    fn split_commands_and_unknown() {
        let mut s = Slc::new(false);
        let (out, _) = s.feed(b"AT+BR", &phone(vec![]));
        assert!(out.is_empty());
        let (out, _) = s.feed(b"SF=4\rAT+FOO=1\r", &phone(vec![]));
        assert!(out.starts_with("\r\n+BRSF: 353\r\n\r\nOK\r\n"), "{out:?}");
        assert!(out.ends_with("\r\nERROR\r\n"));
    }

    #[test]
    fn incoming_call() {
        let (mut s, _) = connect(true, 0x3ff, "1,2");
        let _ = s.feed(b"AT+CLIP=1\rAT+CCWA=1\r", &phone(vec![]));
        let ring = phone(vec![call(1, "incoming", true)]);
        assert_eq!(s.update(&ring), "\r\n+CIEV: 3,1\r\n");
        assert_eq!(s.ring(&ring.calls[0], true), "\r\nRING\r\n\r\n+CLIP: \"+15550100\",145\r\n");
        let (out, acts) = s.feed(b"ATA\r", &ring);
        assert_eq!((out.as_str(), acts), ("\r\nOK\r\n", vec![Act::Answer(1)]));
        let up = phone(vec![call(1, "active", true)]);
        assert_eq!(s.update(&up), "\r\n+CIEV: 2,1\r\n\r\n+CIEV: 3,0\r\n");
        let (out, _) = s.feed(b"AT+CLCC\r", &up);
        assert_eq!(out, "\r\n+CLCC: 1,1,0,0,0,\"+15550100\",145\r\n\r\nOK\r\n");
        let (_, acts) = s.feed(b"AT+CHUP\r", &up);
        assert_eq!(acts, vec![Act::Hangup(1)]);
        assert_eq!(s.update(&phone(vec![])), "\r\n+CIEV: 2,0\r\n");
    }

    #[test]
    fn decline_and_dial() {
        let (mut s, _) = connect(false, 0, "1");
        let ring = phone(vec![call(4, "incoming", true)]);
        let (_, acts) = s.feed(b"AT+CHUP\r", &ring);
        assert_eq!(acts, vec![Act::Hangup(4)]);
        let (out, acts) = s.feed(b"ATD5550123;\r", &phone(vec![]));
        assert_eq!((out.as_str(), acts), ("\r\nOK\r\n", vec![Act::Dial("5550123".into())]));
        let (_, acts) = s.feed(b"AT+BLDN\r", &phone(vec![]));
        assert_eq!(acts, vec![Act::Dial("5550199".into())]);
        let (out, acts) = s.feed(b"ATD>1;\r", &phone(vec![]));
        assert_eq!((out.as_str(), acts.len()), ("\r\nERROR\r\n", 0));
        let dialing = phone(vec![call(5, "dialing", false)]);
        assert_eq!(s.update(&dialing), "\r\n+CIEV: 3,2\r\n");
        assert_eq!(s.update(&phone(vec![call(5, "ringing", false)])), "\r\n+CIEV: 3,3\r\n");
    }

    #[test]
    fn three_way() {
        let (mut s, _) = connect(true, 0x3ff, "1,2");
        let _ = s.feed(b"AT+CCWA=1\r", &phone(vec![]));
        let two = phone(vec![call(1, "active", true), call(2, "waiting", true)]);
        assert_eq!(s.ring(&two.calls[1], true), "\r\n+CCWA: \"+15550100\",145,1\r\n");
        assert_eq!(s.ring(&two.calls[1], false), "");
        assert_eq!(s.feed(b"AT+CHLD=2\r", &two).1, vec![Act::Answer(2)]);
        assert_eq!(s.feed(b"AT+CHLD=0\r", &two).1, vec![Act::Hangup(2)]);
        assert_eq!(s.feed(b"AT+CHLD=1\r", &two).1, vec![Act::Hangup(1), Act::Answer(2)]);
        let held = phone(vec![call(1, "held", true), call(2, "active", true)]);
        assert_eq!(s.feed(b"AT+CHLD=2\r", &held).1, vec![Act::Swap]);
        assert_eq!(s.feed(b"AT+CHLD=1\r", &held).1, vec![Act::Hangup(2), Act::Hold(1, false)]);
        assert_eq!(s.feed(b"AT+CHLD=3\r", &held).1, vec![Act::Merge]);
        assert_eq!(indicators(&held)[3], 1);
        assert_eq!(indicators(&phone(vec![call(1, "held", true)]))[3], 2);
        let (out, acts) = s.feed(b"AT+CHLD=2\r", &phone(vec![]));
        assert_eq!((out.as_str(), acts.len()), ("\r\nERROR\r\n", 0));
    }

    #[test]
    fn codec_negotiation() {
        let (mut s, _) = connect(true, 0x3ff, "1,2");
        assert_eq!(s.offer_codec().as_deref(), Some("\r\n+BCS: 2\r\n"));
        let (out, acts) = s.feed(b"AT+BCS=1\r", &phone(vec![]));
        assert!(out.contains("ERROR") && acts.is_empty());
        let (out, acts) = s.feed(b"AT+BCS=2\r", &phone(vec![]));
        assert_eq!((out.as_str(), acts), ("\r\nOK\r\n", vec![Act::Codec(2)]));
        assert_eq!(s.codec, CODEC_MSBC);
        // a negotiating headset without mSBC: CVSD, still through +BCS
        let (mut s, _) = connect(true, 0x3ff, "1");
        assert_eq!(s.offer_codec().as_deref(), Some("\r\n+BCS: 1\r\n"));
        // no negotiation: straight to CVSD
        let (mut s, _) = connect(true, 0x07f, "1,2");
        assert_eq!(s.offer_codec(), None);
        let (_, acts) = s.feed(b"AT+BCC\r", &phone(vec![]));
        assert_eq!(acts, vec![Act::AudioWanted]);
    }

    #[test]
    fn volume_and_dtmf() {
        let (mut s, _) = connect(false, 0, "1");
        let (_, acts) = s.feed(b"AT+VGS=12\rAT+VGM=9\rAT+NREC=0\r", &phone(vec![]));
        assert_eq!(acts, vec![Act::SpeakerGain(12)]);
        assert_eq!(s.volume(true), "\r\n+VGS: 13\r\n");
        assert_eq!(s.volume(false), "\r\n+VGS: 12\r\n");
        let up = phone(vec![call(1, "active", false)]);
        assert_eq!(s.feed(b"AT+VTS=7\r", &up).1, vec![Act::Dtmf('7')]);
        let (out, _) = s.feed(b"AT+CMEE=1\rAT+VTS=x\r", &up);
        assert!(out.ends_with("\r\n+CME ERROR: 3\r\n"), "{out:?}");
    }

    #[test]
    fn no_reports_before_cmer() {
        let mut s = Slc::new(false);
        let _ = s.feed(b"AT+BRSF=0\rAT+CIND?\r", &phone(vec![]));
        assert_eq!(s.update(&phone(vec![call(1, "incoming", true)])), "");
        assert_eq!(s.ring(&call(1, "incoming", true), true), "");
    }
}
