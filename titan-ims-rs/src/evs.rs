//! EVS (3GPP TS 26.441-26.451) through libtitan-evs.so: the 3GPP floating-point reference codec
//! (TS 26.443) behind a frame-at-a-time C interface (evs/titan_evs.c), loaded with dlopen like
//! the AMR libraries. The library is built locally and never published (EVS is
//! patent-encumbered); without it EVS is simply not offered.
//!
//! Only the EVS primary modes are used (7.2-128 kbit/s; 5.9 kbit/s SC-VBR and AMR-WB IO mode
//! are neither sent nor offered, and AMR-WB IO frames received are dropped). The RTP payload
//! (TS 26.445 Annex A): the compact format (one frame, no header; the payload's size names the
//! mode) unless the other side asks for the header-full one (`hf-only=1`, or `cmr=1`, which needs
//! a CMR byte in every packet). The RTP clock is 16 kHz whatever the audio rate.
use std::ffi::{c_void, CString};
use std::os::raw::c_char;
use std::sync::OnceLock;

/// where build.sh's library is installed; TITAN_EVS_LIB overrides (the tests use it)
pub const LIB: &str = "/usr/local/lib/libtitan-evs.so";
pub const RTP_RATE: u32 = 16000;

/// bits of an EVS primary frame by frame type index (0-11 the rates 2.8-128 kbit/s, 12 SID)
pub const BITS: [usize; 13] = [56, 144, 160, 192, 264, 328, 488, 640, 960, 1280, 1920, 2560, 48];
pub const RATES: [u32; 12] = [2800, 7200, 8000, 9600, 13200, 16400, 24400, 32000, 48000, 64000, 96000, 128000];
#[cfg_attr(not(test), allow(dead_code))]
pub const SID: u8 = 12;
pub const NO_DATA: u8 = 15;
/// AMR-WB IO mode compact payloads, in bits (with their 3 CMR bits; SID with STI/CMI): sizes
/// that are not EVS primary ones
const IO_BITS: [usize; 10] = [136, 184, 256, 288, 320, 368, 400, 464, 480, 40];

const RTLD_NOW: i32 = 2;
extern "C" {
    fn dlopen(path: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, sym: *const c_char) -> *mut c_void;
}

type EncNew = unsafe extern "C" fn(i32, i32, i32, i32) -> *mut c_void;
type EncSet = unsafe extern "C" fn(*mut c_void, i32, i32) -> i32;
type Enc = unsafe extern "C" fn(*mut c_void, *const i16, *mut u8) -> i32;
type DecNew = unsafe extern "C" fn(i32) -> *mut c_void;
type Dec = unsafe extern "C" fn(*mut c_void, *const u8, i32, i32, *mut i16) -> i32;
type Free = unsafe extern "C" fn(*mut c_void);

struct Api {
    enc_new: EncNew,
    #[allow(dead_code)]
    enc_set: EncSet,
    enc: Enc,
    enc_free: Free,
    dec_new: DecNew,
    dec: Dec,
    dec_free: Free,
}

unsafe impl Sync for Api {}
unsafe impl Send for Api {}

fn api() -> Option<&'static Api> {
    static A: OnceLock<Option<Api>> = OnceLock::new();
    A.get_or_init(|| unsafe {
        let path = std::env::var("TITAN_EVS_LIB").unwrap_or_else(|_| LIB.to_string());
        let c = CString::new(path).ok()?;
        let h = dlopen(c.as_ptr(), RTLD_NOW);
        if h.is_null() {
            return None;
        }
        let s = |n: &str| {
            let c = CString::new(n).unwrap();
            let p = dlsym(h, c.as_ptr());
            (!p.is_null()).then_some(p)
        };
        Some(Api {
            enc_new: std::mem::transmute::<*mut c_void, EncNew>(s("titan_evs_enc_new")?),
            enc_set: std::mem::transmute::<*mut c_void, EncSet>(s("titan_evs_enc_set")?),
            enc: std::mem::transmute::<*mut c_void, Enc>(s("titan_evs_enc")?),
            enc_free: std::mem::transmute::<*mut c_void, Free>(s("titan_evs_enc_free")?),
            dec_new: std::mem::transmute::<*mut c_void, DecNew>(s("titan_evs_dec_new")?),
            dec: std::mem::transmute::<*mut c_void, Dec>(s("titan_evs_dec")?),
            dec_free: std::mem::transmute::<*mut c_void, Free>(s("titan_evs_dec_free")?),
        })
    })
    .as_ref()
}

/// is the codec library there (else EVS is neither offered nor accepted)
pub fn available() -> bool {
    api().is_some()
}

/// what a call's EVS runs at, from the other side's fmtp
#[derive(Debug, Clone, PartialEq)]
pub struct Params {
    /// our sending rate, bit/s
    pub brate: u32,
    /// 0 NB, 1 WB, 2 SWB (FB isn't used: it needs 48 kHz audio)
    pub bw: u8,
    /// send the header-full format
    pub hf: bool,
    /// put a CMR byte in every packet (cmr=1)
    pub cmr: bool,
}

impl Params {
    /// the audio rate the bandwidth needs
    pub fn audio_rate(&self) -> u32 {
        [8000, 16000, 32000][self.bw.min(2) as usize]
    }
}

/// the highest rate we send by default: 24.4 kbit/s keeps a packet within b=AS:49
pub const MAX_SEND: u32 = 24400;

fn kbps(s: &str) -> Option<u32> {
    let v: f64 = s.trim().parse().ok()?;
    Some((v * 1000.0).round() as u32)
}

/// "5.9-24.4" or "13.2": the range, bit/s
fn range(v: &str) -> Option<(u32, u32)> {
    match v.split_once('-') {
        Some((a, b)) => Some((kbps(a)?, kbps(b)?)),
        None => kbps(v).map(|x| (x, x)),
    }
}

fn bw_index(s: &str) -> Option<u8> {
    match s.trim() {
        "nb" => Some(0),
        "wb" => Some(1),
        "swb" => Some(2),
        "fb" => Some(3),
        _ => None,
    }
}

/// "nb-swb" or "wb": the range of bandwidths
fn bw_range(v: &str) -> Option<(u8, u8)> {
    match v.split_once('-') {
        Some((a, b)) => Some((bw_index(a)?, bw_index(b)?)),
        None => bw_index(v).map(|x| (x, x)),
    }
}

/// Their fmtp (TS 26.445 A.3): how we send, and the fmtp for our answer. None: an EVS we can't
/// run (AMR-WB IO mode required, or no primary rate we send within their range).
pub fn negotiate(fmtp: &str) -> Option<(Params, String)> {
    let mut kv: Vec<(String, String)> = vec![];
    for p in fmtp.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        kv.push((k.trim().to_ascii_lowercase(), v.trim().to_ascii_lowercase()));
    }
    let get = |k: &str| kv.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
    if get("evs-mode-switch") == Some("1") {
        return None; // starts in AMR-WB IO mode: AMR-WB itself is the better pick then
    }
    // what they receive bounds what we send: br-recv/bw-recv (their side's view) over br/bw
    let (lo, hi) = get("br-recv").or(get("br")).and_then(range).unwrap_or((5900, 128000));
    let (blo, bhi) = get("bw-recv").or(get("bw")).and_then(bw_range).unwrap_or((0, 3));
    // the widest bandwidth (up to SWB) with a primary rate in their range that carries it (SWB
    // needs 9.6 kbit/s or more), at the highest such rate up to MAX_SEND
    let (bw, brate) = (blo..=bhi.min(2)).rev().find_map(|bw| {
        let min_for_bw = if bw == 2 { 9600 } else { 7200 };
        RATES.iter().copied().filter(|&r| r >= lo.max(min_for_bw) && r <= hi.min(MAX_SEND)).max().map(|r| (bw, r))
    })?;
    let hf = get("hf-only") == Some("1");
    let cmr = get("cmr") == Some("1");
    // the answer: their parameters with the bandwidth held to what we can do
    let answer: Vec<String> = kv
        .iter()
        .map(|(k, v)| match k.as_str() {
            "bw" | "bw-send" | "bw-recv" => {
                let (a, b) = bw_range(v).unwrap_or((0, 2));
                let names = ["nb", "wb", "swb", "fb"];
                let (a, b) = (a.min(2), b.min(2));
                if a == b {
                    format!("{k}={}", names[a as usize])
                } else {
                    format!("{k}={}-{}", names[a as usize], names[b as usize])
                }
            }
            _ if v.is_empty() => k.clone(),
            _ => format!("{k}={v}"),
        })
        .collect();
    Some((Params { brate, bw, hf, cmr }, answer.join(";")))
}

/// the fmtp of our own offer (GSMA IR.92's usual one)
pub const OFFER_FMTP: &str = "br=5.9-24.4;bw=nb-swb;max-red=0";

/// one call's encoder and decoder
pub struct Evs {
    enc: *mut c_void,
    dec: *mut c_void,
    pub p: Params,
    /// audio samples per 20 ms frame
    pub samples: usize,
}

unsafe impl Send for Evs {}
unsafe impl Sync for Evs {}

impl Evs {
    pub fn new(p: Params) -> Option<Evs> {
        let a = api()?;
        let fs = p.audio_rate();
        let (enc, dec) = unsafe { ((a.enc_new)(fs as i32, p.brate as i32, p.bw as i32, 0), (a.dec_new)(fs as i32)) };
        if enc.is_null() || dec.is_null() {
            unsafe {
                (a.enc_free)(enc);
                (a.dec_free)(dec);
            }
            return None;
        }
        Some(Evs { enc, dec, samples: (fs / 50) as usize, p })
    }

    /// (frame type index, frame bytes) of one 20 ms frame of S16 samples
    pub fn encode(&self, pcm: &[u8]) -> (u8, Vec<u8>) {
        let a = api().unwrap();
        let s: Vec<i16> = pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        let mut out = [0u8; 400];
        let bits = unsafe { (a.enc)(self.enc, s.as_ptr(), out.as_mut_ptr()) } as usize;
        match BITS.iter().position(|&b| b == bits) {
            Some(ft) => (ft as u8, out[..bits.div_ceil(8)].to_vec()),
            None => (NO_DATA, vec![]),
        }
    }

    /// S16 sample bytes of a frame; NO_DATA (or anything not a primary frame) conceals
    pub fn decode(&self, ft: u8, frame: &[u8]) -> Vec<u8> {
        let a = api().unwrap();
        let bits = BITS.get(ft as usize).copied().filter(|&b| frame.len() * 8 >= b);
        let mut s = vec![0i16; self.samples];
        let n = unsafe {
            match bits {
                Some(b) => (a.dec)(self.dec, frame.as_ptr(), b as i32, 0, s.as_mut_ptr()),
                None => (a.dec)(self.dec, std::ptr::null(), 0, 1, s.as_mut_ptr()),
            }
        };
        if n <= 0 {
            s.fill(0); // nothing received yet
        }
        s.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    /// the RTP payload of one frame
    pub fn pack(&self, ft: u8, frame: &[u8]) -> Vec<u8> {
        pack(ft, frame, self.p.hf || self.p.cmr, self.p.cmr)
    }
}

impl Drop for Evs {
    fn drop(&mut self) {
        if let Some(a) = api() {
            unsafe {
                (a.enc_free)(self.enc);
                (a.dec_free)(self.dec);
            }
        }
    }
}

/// compact payload sizes, in bytes, that a header-full payload must not have (A.2.3.4)
fn protected(len: usize) -> bool {
    BITS.iter().chain(IO_BITS.iter()).any(|&b| b.div_ceil(8) == len)
}

/// One frame as an RTP payload: compact (the frame alone), or header-full (a CMR byte asking
/// nothing when `cmr`, then the ToC byte, then the frame, padded off the compact sizes)
pub fn pack(ft: u8, frame: &[u8], hf: bool, cmr: bool) -> Vec<u8> {
    if !hf {
        return frame.to_vec();
    }
    let mut v = vec![];
    if cmr {
        v.push(0xFF); // H=1, T=111, D=1111: no request
    }
    v.push(ft & 0x0F); // H=0, F=0, EVS mode, Q=0
    v.extend_from_slice(frame);
    while protected(v.len()) {
        v.push(0);
    }
    v
}

/// [(frame type index, frame bytes)] of an RTP payload; AMR-WB IO frames are left out
pub fn unpack(p: &[u8], hf_only: bool) -> Vec<(u8, Vec<u8>)> {
    if p.is_empty() {
        return vec![];
    }
    if !hf_only {
        let bits = p.len() * 8;
        if let Some(ft) = BITS.iter().position(|&b| b == bits) {
            return vec![(ft as u8, p.to_vec())];
        }
        // 2.8 kbit/s is 56 bits, 7 bytes: matched above. AMR-WB IO compact sizes: not ours
        if IO_BITS.contains(&bits) {
            return vec![];
        }
    }
    // header-full: CMR bytes (H=1), then ToC bytes (H=0, F follows), then the frames
    let mut i = 0;
    while i < p.len() && p[i] & 0x80 != 0 {
        i += 1;
    }
    let mut tocs = vec![];
    while i < p.len() {
        let t = p[i];
        i += 1;
        tocs.push(t);
        if t & 0x40 == 0 {
            break;
        }
    }
    let mut out = vec![];
    for t in tocs {
        let ft = t & 0x0F;
        let io = t & 0x20 != 0;
        let n = if io { IO_BITS.get(ft as usize).map(|b| b - 3) } else { BITS.get(ft as usize).copied() };
        let n = n.unwrap_or(0).div_ceil(8);
        if i + n > p.len() {
            break;
        }
        if !io {
            out.push((ft, p[i..i + n].to_vec()));
        }
        i += n;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiation() {
        let (p, a) = negotiate("br=5.9-24.4;bw=nb-swb;max-red=0").unwrap();
        assert_eq!(p, Params { brate: 24400, bw: 2, hf: false, cmr: false });
        assert_eq!(a, "br=5.9-24.4;bw=nb-swb;max-red=0");
        assert_eq!(p.audio_rate(), 32000);
        // FB held to SWB in the answer; one rate
        let (p, a) = negotiate("br=13.2;bw=nb-fb;cmr=1").unwrap();
        assert_eq!((p.brate, p.bw, p.cmr), (13200, 2, true));
        assert_eq!(a, "br=13.2;bw=nb-swb;cmr=1");
        // WB only, up to 128 kbit/s: our ceiling
        let (p, _) = negotiate("bw=wb;hf-only=1").unwrap();
        assert_eq!((p.brate, p.bw, p.hf), (24400, 1, true));
        // nothing within reach, or AMR-WB IO at the start
        assert!(negotiate("br=5.9").is_none());
        assert!(negotiate("bw=fb").is_none());
        assert!(negotiate("evs-mode-switch=1").is_none());
        // their receive range bounds our sending
        assert_eq!(negotiate("br=5.9-24.4;br-recv=9.6-13.2;bw=swb").unwrap().0.brate, 13200);
        // SWB needs 9.6 kbit/s: at 7.2-8 it's WB
        assert_eq!(negotiate("br=7.2-8;bw=nb-swb").unwrap().0, Params { brate: 8000, bw: 1, hf: false, cmr: false });
    }

    #[test]
    fn payloads() {
        let f13 = vec![0xA5u8; 33];
        // compact: the frame alone, read back by its size
        assert_eq!(pack(4, &f13, false, false), f13);
        assert_eq!(unpack(&f13, false), vec![(4, f13.clone())]);
        // header-full with a CMR byte: 35 bytes, not a compact size
        let p = pack(4, &f13, true, true);
        assert_eq!(p.len(), 35);
        assert_eq!((p[0], p[1]), (0xFF, 0x04));
        assert_eq!(unpack(&p, false), vec![(4, f13.clone())]);
        // a SID header-full is 7 bytes, the compact 2.8 kbit/s size: padded to 8
        let sid = vec![0x11u8; 6];
        let p = pack(SID, &sid, true, false);
        assert_eq!(p.len(), 8);
        assert_eq!(unpack(&p, false), vec![(SID, sid.clone())]);
        // hf-only: a payload of a compact size is still read as header-full
        let p = [0x01u8; 18];
        assert_eq!(unpack(&p, false), vec![(1, p.to_vec())]);
        let mut hf = vec![0x01];
        hf.extend_from_slice(&[0u8; 18]);
        hf.extend_from_slice(&[0u8; 2]);
        assert_eq!(unpack(&hf, true)[0].0, 1);
        // two frames (F set on the first ToC), and an AMR-WB IO compact frame dropped
        let mut two = vec![0x44, 0x04];
        two.extend_from_slice(&[1u8; 33]);
        two.extend_from_slice(&[2u8; 33]);
        let u = unpack(&two, false);
        assert_eq!((u.len(), u[1].1[0]), (2, 2));
        assert!(unpack(&[0u8; 17], false).is_empty());
    }

    /// with the library (TITAN_EVS_LIB): a tone through encoder and decoder comes back
    #[test]
    fn round_trip() {
        if std::env::var("TITAN_EVS_LIB").is_err() || !available() {
            eprintln!("no TITAN_EVS_LIB: skipped");
            return;
        }
        let p = negotiate("br=13.2;bw=swb").unwrap().0;
        let e = Evs::new(p).unwrap();
        assert_eq!(e.samples, 640);
        let (mut inp, mut outp) = (0f64, 0f64);
        for f in 0..50 {
            let pcm: Vec<u8> = (0..640)
                .flat_map(|i| ((((f * 640 + i) as f64 / 32000.0 * 2.0 * std::f64::consts::PI * 1000.0).sin() * 8000.0) as i16).to_le_bytes())
                .collect();
            let (ft, fr) = e.encode(&pcm);
            assert_eq!((ft, fr.len()), (4, 33));
            let wire = e.pack(ft, &fr);
            let (ft2, fr2) = unpack(&wire, false).remove(0);
            let out = e.decode(ft2, &fr2);
            assert_eq!(out.len(), 1280);
            if f >= 10 {
                let rms = |b: &[u8]| b.chunks_exact(2).map(|c| (i16::from_le_bytes([c[0], c[1]]) as f64).powi(2)).sum::<f64>();
                inp += rms(&pcm);
                outp += rms(&out);
            }
        }
        let ratio = outp / inp;
        assert!(ratio > 0.5 && ratio < 2.0, "level ratio {ratio}");
        // a lost frame is concealed, not silent
        let out = e.decode(NO_DATA, &[]);
        assert!(out.iter().any(|&b| b != 0));
    }
}
