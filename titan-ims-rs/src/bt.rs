//! A Bluetooth headset's voice (HFP), for a call routed to it. On this SoC the SCO link's sound
//! doesn't travel as HCI data: the CPU moves the air codec's own bytes through BT's SRAM (the
//! `BTCVSD` PCM, upstream mtk-btcvsd; docs/mainline.md, "Bluetooth"). So the phone runs the
//! codec, as MediaTek's Android HAL does:
//!
//! - **CVSD** (narrowband, mandatory): the delta modulator of the Bluetooth Core spec (Vol 2,
//!   Part B, 9.2) at 64 kbit/s, one bit per 64 kHz sample, the 8 kHz voice band resampled to and
//!   from 64 kHz here. The driver's idle pattern is 0xaa.
//! - **mSBC** (wideband, HFP 1.6): SBC through the system's libsbc (dlopen, as the AMR libraries
//!   are), 120 samples at 16 kHz in 57 bytes, framed as 60: the H2 header (0x01 and a sequence
//!   byte), the frame, a pad byte.
//!
//! The PCM moves bytes, whatever its S16 format says: playback takes 60-byte packets; capture
//! gives 32-byte units, 30 bytes of the air's data and a 16-bit "valid" flag (0 when the
//! controller saw a bad packet). titan-hfp owns the link (the HFP control channel and the SCO
//! socket) and tells titan-ims which codec runs; this file only moves the sound.
use std::ffi::{c_void, CString};
use std::os::raw::c_char;

/// the air codec on the SCO link
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Air {
    Cvsd,
    Msbc,
}

impl Air {
    pub fn parse(s: &str) -> Option<Air> {
        match s.to_ascii_lowercase().as_str() {
            "cvsd" => Some(Air::Cvsd),
            "msbc" => Some(Air::Msbc),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Air::Cvsd => "cvsd",
            Air::Msbc => "msbc",
        }
    }

    /// the driver's band control
    pub fn band(self) -> &'static str {
        match self {
            Air::Cvsd => "NB",
            Air::Msbc => "WB",
        }
    }

    /// the rate the codec works at
    fn rate(self) -> u32 {
        match self {
            Air::Cvsd => CVSD_RATE,
            Air::Msbc => 16000,
        }
    }
}

pub const TX_PACKET: usize = 60;
pub const RX_UNIT: usize = 32;
const RX_DATA: usize = 30;
const CVSD_RATE: u32 = 64000;
const CVSD_IDLE: u8 = 0xaa;
const MSBC_FRAME: usize = 57;
const MSBC_SAMPLES: usize = 120;
/// the H2 header's second byte, by frame number mod 4
const H2: [u8; 4] = [0x08, 0x38, 0xc8, 0xf8];

/// the PCM device: the card's `BTCVSD` link (hw:0,7 when measured), found by its name
pub fn pcm_device() -> String {
    let dev = (0..32)
        .find(|n| {
            std::fs::read_to_string(format!("/proc/asound/titanpocket/pcm{n}p/info"))
                .is_ok_and(|s| s.lines().any(|l| (l.starts_with("id:") || l.starts_with("name:")) && l.contains("BTCVSD")))
        })
        .unwrap_or(7);
    format!("hw:CARD=titanpocket,DEV={dev}")
}

// ---- resampling by an integer factor ----

/// Up or down by a whole factor, through a windowed-sinc low-pass at 0.45 of the lower rate
/// (Blackman window, 24 taps per unit of the factor), keeping its history across calls.
pub struct Resampler {
    up: usize,
    down: usize,
    h: Vec<f32>,
    hist: Vec<f32>,
    pos: usize,
    phase: usize,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Resampler {
        let (up, down) = if to >= from && to % from == 0 {
            ((to / from) as usize, 1)
        } else if from > to && from % to == 0 {
            (1, (from / to) as usize)
        } else {
            crate::util::log(&format!("bluetooth: no resampler from {from} to {to} Hz"));
            (1, 1)
        };
        let f = up.max(down);
        let h = if f == 1 {
            vec![1.0]
        } else {
            let n = 24 * f + 1;
            let fc = 0.45 / f as f64; // cycles per sample at the higher rate
            let mid = (n - 1) as f64 / 2.0;
            let mut h: Vec<f64> = (0..n)
                .map(|i| {
                    let t = i as f64 - mid;
                    let sinc = if t == 0.0 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * t).sin() / (std::f64::consts::PI * t) };
                    let a = 2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64;
                    sinc * (0.42 - 0.5 * a.cos() + 0.08 * (2.0 * a).cos())
                })
                .collect();
            let sum: f64 = h.iter().sum();
            h.iter_mut().for_each(|v| *v /= sum);
            h.into_iter().map(|v| v as f32).collect()
        };
        let len = if up > 1 { h.len().div_ceil(up) } else { h.len() };
        // down: the first input makes an output, so the delay is whole samples at the lower rate
        Resampler { up, down, h, hist: vec![0.0; len], pos: 0, phase: down - 1 }
    }

    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let n = self.hist.len();
        for &x in input {
            self.pos = (self.pos + 1) % n;
            self.hist[self.pos] = x;
            if self.up > 1 {
                // polyphase: output p takes taps p, p + up, ...
                for p in 0..self.up {
                    let mut acc = 0.0;
                    let mut k = p;
                    let mut j = 0;
                    while k < self.h.len() {
                        acc += self.h[k] * self.hist[(self.pos + n - j) % n];
                        k += self.up;
                        j += 1;
                    }
                    out.push(acc * self.up as f32);
                }
            } else {
                self.phase += 1;
                if self.phase == self.down {
                    self.phase = 0;
                    let mut acc = 0.0;
                    for (k, &c) in self.h.iter().enumerate() {
                        acc += c * self.hist[(self.pos + n - k) % n];
                    }
                    out.push(acc);
                }
            }
        }
    }
}

// ---- CVSD (Bluetooth Core, Vol 2, Part B, 9.2) ----

/// One direction's delta modulator: J = 4, K = 4, h = 1 - 1/32, beta = 1 - 1/1024,
/// delta 10..1280, y within the 16-bit range
pub struct Cvsd {
    xhat: f32,
    delta: f32,
    last: u8, // the last J bits
}

const CVSD_H: f32 = 1.0 - 1.0 / 32.0;
const CVSD_BETA: f32 = 1.0 - 1.0 / 1024.0;
const CVSD_DMIN: f32 = 10.0;
const CVSD_DMAX: f32 = 1280.0;

impl Default for Cvsd {
    fn default() -> Self {
        Cvsd { xhat: 0.0, delta: CVSD_DMIN, last: 0b0101 }
    }
}

impl Cvsd {
    /// one bit through the modulator's state; returns the estimate x^(k)
    fn step(&mut self, b: u8) -> f32 {
        self.last = (self.last << 1 | b) & 0x0f;
        let alpha = self.last == 0 || self.last == 0x0f;
        self.delta = if alpha { (self.delta + CVSD_DMIN).min(CVSD_DMAX) } else { (CVSD_BETA * self.delta).max(CVSD_DMIN) };
        let y = (self.xhat + if b == 1 { self.delta } else { -self.delta }).clamp(-32768.0, 32767.0);
        self.xhat = CVSD_H * y;
        self.xhat
    }

    pub fn encode(&mut self, x: f32) -> u8 {
        let b = (x >= self.xhat) as u8;
        self.step(b);
        b
    }

    pub fn decode(&mut self, b: u8) -> f32 {
        self.step(b)
    }
}

/// the bit order in a byte: the first bit in time is the least significant (the air's order),
/// unless TITAN_IMS_CVSD_MSB=1 (not yet checked against a headset)
fn msb_first() -> bool {
    std::env::var("TITAN_IMS_CVSD_MSB").is_ok_and(|v| v == "1")
}

// ---- mSBC through libsbc ----

type SbcInit = unsafe extern "C" fn(*mut c_void, u64) -> i32;
type SbcCode = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_void, usize, *mut isize) -> isize;
type SbcFinish = unsafe extern "C" fn(*mut c_void);

extern "C" {
    fn dlopen(path: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, sym: *const c_char) -> *mut c_void;
}

/// an sbc_t (32 bytes on LP64: flags, seven u8 parameters, two pointers), kept 8-aligned and
/// with room to spare
struct Sbc {
    st: Box<[u64; 8]>,
    encode: SbcCode,
    decode: SbcCode,
    finish: SbcFinish,
}

unsafe impl Send for Sbc {}

impl Sbc {
    fn new() -> Option<Sbc> {
        unsafe {
            let lib = dlopen(c"libsbc.so.1".as_ptr(), 2);
            if lib.is_null() {
                return None;
            }
            let sym = |n: &str| {
                let c = CString::new(n).unwrap();
                let p = dlsym(lib, c.as_ptr());
                (!p.is_null()).then_some(p)
            };
            let init: SbcInit = std::mem::transmute(sym("sbc_init_msbc")?);
            let encode: SbcCode = std::mem::transmute(sym("sbc_encode")?);
            let decode: SbcCode = std::mem::transmute(sym("sbc_decode")?);
            let finish: SbcFinish = std::mem::transmute(sym("sbc_finish")?);
            let mut st = Box::new([0u64; 8]);
            if init(st.as_mut_ptr() as *mut c_void, 0) != 0 {
                return None;
            }
            // sbc_t.endian (byte 14): little-endian samples
            (st.as_mut_ptr() as *mut u8).add(14).write(0);
            Some(Sbc { st, encode, decode, finish })
        }
    }

    fn encode(&mut self, pcm: &[i16; MSBC_SAMPLES]) -> Option<[u8; MSBC_FRAME]> {
        let mut out = [0u8; MSBC_FRAME];
        let mut written: isize = 0;
        let used = unsafe {
            (self.encode)(self.st.as_mut_ptr() as *mut c_void, pcm.as_ptr() as *const c_void, MSBC_SAMPLES * 2, out.as_mut_ptr() as *mut c_void, MSBC_FRAME, &mut written)
        };
        (used == (MSBC_SAMPLES * 2) as isize && written == MSBC_FRAME as isize).then_some(out)
    }

    fn decode(&mut self, frame: &[u8]) -> Option<[i16; MSBC_SAMPLES]> {
        let mut out = [0i16; MSBC_SAMPLES];
        let mut written: isize = 0;
        let used = unsafe {
            (self.decode)(self.st.as_mut_ptr() as *mut c_void, frame.as_ptr() as *const c_void, frame.len(), out.as_mut_ptr() as *mut c_void, MSBC_SAMPLES * 2, &mut written)
        };
        (used > 0 && written == (MSBC_SAMPLES * 2) as isize).then_some(out)
    }
}

impl Drop for Sbc {
    fn drop(&mut self) {
        unsafe { (self.finish)(self.st.as_mut_ptr() as *mut c_void) }
    }
}

fn to_f32(pcm: &[i16]) -> Vec<f32> {
    pcm.iter().map(|&v| v as f32).collect()
}

fn to_i16(v: f32) -> i16 {
    v.round().clamp(-32768.0, 32767.0) as i16
}

// ---- the two directions ----

/// The call's sound (s16 at the call codec's rate) into the headset's packets
pub struct Encoder {
    air: Air,
    rs: Resampler,
    cvsd: Cvsd,
    sbc: Option<Sbc>,
    msb: bool,
    /// CVSD: bits not yet a whole byte, and bytes not yet a whole packet
    bits: u8,
    nbits: u8,
    pending: Vec<u8>,
    /// mSBC: samples not yet a whole frame, the frame count
    samples: Vec<i16>,
    seq: usize,
}

impl Encoder {
    /// None: mSBC without libsbc
    pub fn new(air: Air, rate: u32) -> Option<Encoder> {
        let sbc = if air == Air::Msbc { Some(Sbc::new()?) } else { None };
        Some(Encoder { air, rs: Resampler::new(rate, air.rate()), cvsd: Cvsd::default(), sbc, msb: msb_first(), bits: 0, nbits: 0, pending: vec![], samples: vec![], seq: 0 })
    }

    /// whole packets (a multiple of TX_PACKET bytes)
    pub fn push(&mut self, pcm: &[i16]) -> Vec<u8> {
        let mut up = Vec::with_capacity(pcm.len() * 8);
        self.rs.push(&to_f32(pcm), &mut up);
        let mut out = vec![];
        match self.air {
            Air::Cvsd => {
                for x in up {
                    let b = self.cvsd.encode(x);
                    self.bits |= if self.msb { b << (7 - self.nbits) } else { b << self.nbits };
                    self.nbits += 1;
                    if self.nbits == 8 {
                        self.pending.push(self.bits);
                        self.bits = 0;
                        self.nbits = 0;
                    }
                }
                let whole = self.pending.len() / TX_PACKET * TX_PACKET;
                out.extend(self.pending.drain(..whole));
            }
            Air::Msbc => {
                self.samples.extend(up.into_iter().map(to_i16));
                while self.samples.len() >= MSBC_SAMPLES {
                    let mut f = [0i16; MSBC_SAMPLES];
                    f.copy_from_slice(&self.samples[..MSBC_SAMPLES]);
                    self.samples.drain(..MSBC_SAMPLES);
                    let Some(frame) = self.sbc.as_mut().and_then(|s| s.encode(&f)) else { continue };
                    out.push(0x01);
                    out.push(H2[self.seq % 4]);
                    out.extend_from_slice(&frame);
                    out.push(0);
                    self.seq += 1;
                }
            }
        }
        out
    }
}

/// The headset's capture units into the call's sound (s16 at the call codec's rate)
pub struct Decoder {
    air: Air,
    rs: Resampler,
    cvsd: Cvsd,
    sbc: Option<Sbc>,
    msb: bool,
    /// mSBC: received bytes not yet a frame, each with its packet's validity
    buf: Vec<(u8, bool)>,
    /// the last good frame and how many frames have been made up since (concealment)
    last: [i16; MSBC_SAMPLES],
    lost: u32,
    pub bad: u64,
}

impl Decoder {
    pub fn new(air: Air, rate: u32) -> Option<Decoder> {
        let sbc = if air == Air::Msbc { Some(Sbc::new()?) } else { None };
        Some(Decoder { air, rs: Resampler::new(air.rate(), rate), cvsd: Cvsd::default(), sbc, msb: msb_first(), buf: vec![], last: [0; MSBC_SAMPLES], lost: 0, bad: 0 })
    }

    /// `units`: whole RX_UNITs as the PCM gives them
    pub fn push(&mut self, units: &[u8]) -> Vec<i16> {
        let mut at_rate: Vec<f32> = vec![];
        for u in units.chunks_exact(RX_UNIT) {
            let valid = u16::from_le_bytes([u[RX_DATA], u[RX_DATA + 1]]) != 0;
            if !valid {
                self.bad += 1;
            }
            match self.air {
                Air::Cvsd => {
                    for &byte in &u[..RX_DATA] {
                        let byte = if valid { byte } else { CVSD_IDLE };
                        for i in 0..8 {
                            let b = if self.msb { byte >> (7 - i) & 1 } else { byte >> i & 1 };
                            at_rate.push(self.cvsd.decode(b));
                        }
                    }
                }
                Air::Msbc => {
                    self.buf.extend(u[..RX_DATA].iter().map(|&b| (b, valid)));
                    while let Some(f) = self.frame() {
                        at_rate.extend(to_f32(&f));
                    }
                }
            }
        }
        let mut out = Vec::with_capacity(at_rate.len());
        self.rs.push(&at_rate, &mut out);
        out.into_iter().map(to_i16).collect()
    }

    /// the next 120 samples once a frame's 60 bytes are in: decoded, or made up from the last
    /// good one (halved each time, silent after the fourth)
    fn frame(&mut self) -> Option<[i16; MSBC_SAMPLES]> {
        // find the H2 header (0x01, 0bxx??1000) with SBC's mSBC sync word (0xad) after it
        let sync = |b: &[(u8, bool)]| b.len() >= 3 && b[0].0 == 0x01 && b[1].0 & 0x0f == 0x08 && b[2].0 == 0xad;
        let start = (0..self.buf.len()).find(|&i| sync(&self.buf[i..]) || self.buf.len() - i < 3);
        let skipped = start.unwrap_or(self.buf.len());
        if skipped > 0 {
            self.buf.drain(..skipped);
        }
        if self.buf.len() < TX_PACKET {
            // a bad packet with no header to be found still counts as a frame lost
            if skipped >= TX_PACKET {
                return Some(self.conceal());
            }
            return None;
        }
        let frame: Vec<(u8, bool)> = self.buf.drain(..TX_PACKET).collect();
        let valid = frame.iter().all(|b| b.1);
        let bytes: Vec<u8> = frame[2..2 + MSBC_FRAME].iter().map(|b| b.0).collect();
        match valid.then(|| self.sbc.as_mut().and_then(|s| s.decode(&bytes))).flatten() {
            Some(pcm) => {
                self.last = pcm;
                self.lost = 0;
                Some(pcm)
            }
            None => Some(self.conceal()),
        }
    }

    fn conceal(&mut self) -> [i16; MSBC_SAMPLES] {
        self.lost += 1;
        let gain = if self.lost > 4 { 0.0 } else { 0.5f32.powi(self.lost as i32) };
        let mut f = self.last;
        f.iter_mut().for_each(|v| *v = to_i16(*v as f32 * gain));
        f
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f64, amp: f64, n: usize) -> Vec<i16> {
        (0..n).map(|i| (amp * (2.0 * std::f64::consts::PI * hz * i as f64 / rate as f64).sin()) as i16).collect()
    }

    fn rms(v: &[i16]) -> f64 {
        (v.iter().map(|&x| (x as f64).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
    }

    /// playback packets as capture units: 30 bytes and a valid flag each
    fn to_units(packets: &[u8]) -> Vec<u8> {
        packets.chunks(RX_DATA).flat_map(|c| c.iter().copied().chain([1u8, 0])).collect()
    }

    /// signal-to-noise of b against a, at the delay that matches them best
    fn snr(a: &[i16], b: &[i16]) -> f64 {
        let (skip, len) = (400, 2000);
        (0..300)
            .map(|lag| {
                let (mut s, mut e) = (0.0, 0.0);
                for i in skip..skip + len {
                    let x = a[i] as f64;
                    let y = b[i + lag] as f64;
                    s += x * x;
                    e += (x - y) * (x - y);
                }
                10.0 * (s / e).log10()
            })
            .fold(f64::MIN, f64::max)
    }

    #[test]
    fn resampler_keeps_level() {
        for (lo, hi) in [(8000, 64000), (16000, 64000), (8000, 16000), (32000, 16000)] {
            let x = tone(lo, 1000.0, 8000.0, 4000);
            let mut up = vec![];
            Resampler::new(lo, hi).push(&to_f32(&x), &mut up);
            let mut back = vec![];
            Resampler::new(hi, lo).push(&up, &mut back);
            let y: Vec<i16> = back.into_iter().map(to_i16).collect();
            let (a, b) = (rms(&x[1000..3000]), rms(&y[1000..3000]));
            assert!((20.0 * (b / a).log10()).abs() < 0.3, "{lo}<->{hi}: {a} -> {b}");
            eprintln!("resampler {lo} <-> {hi} Hz: level {:.3} dB, snr {:.1} dB", 20.0 * (b / a).log10(), snr(&x, &y));
            assert!(snr(&x, &y) > 40.0, "{lo}<->{hi}: snr {}", snr(&x, &y));
        }
    }

    #[test]
    fn cvsd_round_trip() {
        for rate in [8000, 16000] {
            let x = tone(rate, 1000.0, 6000.0, rate as usize);
            let mut enc = Encoder::new(Air::Cvsd, rate).unwrap();
            let mut dec = Decoder::new(Air::Cvsd, rate).unwrap();
            let mut packets = vec![];
            for f in x.chunks(rate as usize / 50) {
                packets.extend(enc.push(f));
            }
            assert_eq!(packets.len() % TX_PACKET, 0);
            // 64 kbit/s: a second of sound is 8000 bytes, less what waits for a whole packet
            assert!(packets.len() > 8000 - 2 * TX_PACKET, "{}", packets.len());
            let y = dec.push(&to_units(&packets));
            let (a, b) = (rms(&x[2000..6000]), rms(&y[2000..6000]));
            assert!((20.0 * (b / a).log10()).abs() < 1.5, "{rate}: level {a} -> {b}");
            eprintln!("cvsd at {rate} Hz: level {:.2} dB, snr {:.1} dB", 20.0 * (b / a).log10(), snr(&x, &y));
            assert!(snr(&x, &y) > 12.0, "{rate}: snr {}", snr(&x, &y));
        }
    }

    #[test]
    fn cvsd_idle_is_quiet() {
        let mut dec = Decoder::new(Air::Cvsd, 8000).unwrap();
        // bad packets decode as the idle pattern
        let units: Vec<u8> = (0..100).flat_map(|i| std::iter::repeat((i * 37) as u8).take(RX_DATA).chain([0, 0])).collect();
        let y = dec.push(&units);
        assert!(rms(&y[200..]) < 30.0, "{}", rms(&y[200..]));
        assert_eq!(dec.bad, 100);
    }

    #[test]
    fn msbc_round_trip() {
        let Some(mut enc) = Encoder::new(Air::Msbc, 16000) else {
            eprintln!("no libsbc here: skipped");
            return;
        };
        let mut dec = Decoder::new(Air::Msbc, 16000).unwrap();
        let x = tone(16000, 1000.0, 6000.0, 16000);
        let mut packets = vec![];
        for f in x.chunks(320) {
            packets.extend(enc.push(f));
        }
        assert_eq!(packets.len(), 16000 / MSBC_SAMPLES * TX_PACKET);
        assert_eq!(&packets[..2], &[0x01, 0x08]);
        assert_eq!(&packets[TX_PACKET..TX_PACKET + 2], &[0x01, 0x38]);
        assert_eq!(packets[2], 0xad);
        // a stray byte first: the decoder finds the header again
        let mut units = to_units(&packets);
        units.splice(0..0, [0x55u8; RX_DATA].iter().copied().chain([1, 0]));
        let y = dec.push(&units);
        eprintln!("msbc at 16 kHz: snr {:.1} dB", snr(&x, &y));
        assert!(snr(&x, &y) > 20.0, "snr {}", snr(&x, &y));
        // and a call at AMR's 8 kHz
        let mut enc = Encoder::new(Air::Msbc, 8000).unwrap();
        let mut dec = Decoder::new(Air::Msbc, 8000).unwrap();
        let x = tone(8000, 700.0, 6000.0, 8000);
        let mut packets = vec![];
        for f in x.chunks(160) {
            packets.extend(enc.push(f));
        }
        let y = dec.push(&to_units(&packets));
        eprintln!("msbc at 8 kHz: snr {:.1} dB", snr(&x, &y));
        assert!(snr(&x, &y) > 20.0, "8 kHz snr {}", snr(&x, &y));
    }

    #[test]
    fn msbc_conceals_bad_frames() {
        let Some(mut enc) = Encoder::new(Air::Msbc, 16000) else { return };
        let mut dec = Decoder::new(Air::Msbc, 16000).unwrap();
        let x = tone(16000, 500.0, 6000.0, 4800);
        let mut units = to_units(&x.chunks(320).flat_map(|f| enc.push(f)).collect::<Vec<u8>>());
        // the 10th frame's second unit marked bad
        let at = (9 * 2 + 1) * RX_UNIT + RX_DATA;
        units[at] = 0;
        let y = dec.push(&units);
        assert_eq!(y.len(), 4800);
        assert_eq!(dec.bad, 1);
    }
}
