//! AMR and AMR-WB through the system's opencore-amr and vo-amrwbenc, loaded with dlopen (as
//! the Python did with ctypes, so the build needs no codec libraries). Their frames are
//! storage format: one byte (FT << 3 | Q << 2), then the speech bits, padded to a byte. We
//! never implement the codec ourselves; these are the standard public AMR libraries. EVS
//! (evs.rs) is the 3GPP reference codec in a library of our own build.
use std::ffi::{c_void, CString};
use std::os::raw::c_char;

const RTLD_NOW: i32 = 2;

extern "C" {
    fn dlopen(path: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, sym: *const c_char) -> *mut c_void;
}

fn sym(lib: *mut c_void, name: &str) -> *mut c_void {
    let c = CString::new(name).unwrap();
    let p = unsafe { dlsym(lib, c.as_ptr()) };
    assert!(!p.is_null(), "codec symbol missing: {name}");
    p
}

fn open_lib(name: &str) -> *mut c_void {
    let c = CString::new(name).unwrap();
    let h = unsafe { dlopen(c.as_ptr(), RTLD_NOW) };
    assert!(!h.is_null(), "cannot load {name}");
    h
}

// The two init shapes return a handle; the encode/decode shapes take it.
type Init0 = unsafe extern "C" fn() -> *mut c_void;
type InitDtx = unsafe extern "C" fn(i32) -> *mut c_void;
type Encode = unsafe extern "C" fn(*mut c_void, i32, *const i16, *mut u8, i32) -> i32;
type Decode = unsafe extern "C" fn(*mut c_void, *const u8, *mut i16, i32);

pub const NB_BITS: [usize; 9] = [95, 103, 118, 134, 148, 159, 204, 244, 39];
pub const WB_BITS: [usize; 10] = [132, 177, 253, 285, 317, 365, 397, 461, 477, 40];
pub const NO_DATA: u8 = 15;

pub struct Codec {
    pub rate: u32,
    pub samples: usize, // per 20 ms frame
    /// the RTP clock and its ticks per frame (EVS: 16 kHz whatever the audio rate)
    pub rtp_rate: u32,
    pub rtp_samples: usize,
    /// EVS does the work when set; the AMR fields are then unused
    evs: Option<crate::evs::Evs>,
    bits: &'static [usize],
    mode: i32,
    enc: *mut c_void,
    dec: *mut c_void,
    encode: Encode,
    decode: Decode,
}

// the handles are owned for the call's lifetime and used only from the media threads
unsafe impl Send for Codec {}

unsafe extern "C" fn no_encode(_: *mut c_void, _: i32, _: *const i16, _: *mut u8, _: i32) -> i32 {
    0
}
unsafe extern "C" fn no_decode(_: *mut c_void, _: *const u8, _: *mut i16, _: i32) {}

impl Codec {
    /// AMR or AMR-WB at `mode`, or EVS with `evs`'s parameters
    pub fn new(name: &str, mode: Option<i32>, evs: Option<crate::evs::Params>) -> Codec {
        if name.eq_ignore_ascii_case("EVS") {
            let e = crate::evs::Evs::new(evs.unwrap_or_else(|| crate::evs::negotiate("").unwrap().0)).expect("EVS codec library");
            return Codec {
                rate: e.p.audio_rate(),
                samples: e.samples,
                rtp_rate: crate::evs::RTP_RATE,
                rtp_samples: (crate::evs::RTP_RATE / 50) as usize,
                evs: Some(e),
                bits: &WB_BITS,
                mode: 0,
                enc: std::ptr::null_mut(),
                dec: std::ptr::null_mut(),
                encode: no_encode,
                decode: no_decode,
            };
        }
        let wb = name == "AMR-WB";
        let rate = if wb { 16000 } else { 8000 };
        let samples = (rate / 50) as usize;
        let bits: &'static [usize] = if wb { &WB_BITS } else { &NB_BITS };
        let mode = mode.unwrap_or(if wb { 2 } else { 7 }); // 12.65 and 12.2 kbit/s
        let (enc, dec, encode, decode): (*mut c_void, *mut c_void, Encode, Decode) = unsafe {
            if wb {
                let el = open_lib("libvo-amrwbenc.so.0");
                let dl = open_lib("libopencore-amrwb.so.0");
                let e_init: Init0 = std::mem::transmute(sym(el, "E_IF_init"));
                let d_init: Init0 = std::mem::transmute(sym(dl, "D_IF_init"));
                (
                    e_init(),
                    d_init(),
                    std::mem::transmute::<_, Encode>(sym(el, "E_IF_encode")),
                    std::mem::transmute::<_, Decode>(sym(dl, "D_IF_decode")),
                )
            } else {
                let l = open_lib("libopencore-amrnb.so.0");
                let e_init: InitDtx = std::mem::transmute(sym(l, "Encoder_Interface_init"));
                let d_init: Init0 = std::mem::transmute(sym(l, "Decoder_Interface_init"));
                (
                    e_init(0),
                    d_init(),
                    std::mem::transmute::<_, Encode>(sym(l, "Encoder_Interface_Encode")),
                    std::mem::transmute::<_, Decode>(sym(l, "Decoder_Interface_Decode")),
                )
            }
        };
        Codec { rate, samples, rtp_rate: rate, rtp_samples: samples, evs: None, bits, mode, enc, dec, encode, decode }
    }

    /// the frame type is speech (not SID, NO_DATA or lost)
    pub fn is_speech(&self, ft: u8) -> bool {
        if self.evs.is_some() {
            (ft as usize) < crate::evs::RATES.len()
        } else {
            ft < if self.bits.len() == WB_BITS.len() { 9 } else { 8 }
        }
    }

    /// a short description for the log
    pub fn describe(&self) -> String {
        match &self.evs {
            Some(e) => format!("EVS {:.1} kbit/s {} ({} Hz audio, {})", e.p.brate as f64 / 1000.0, ["NB", "WB", "SWB"][e.p.bw.min(2) as usize], self.rate, if e.p.hf || e.p.cmr { "header-full" } else { "compact" }),
            None => format!("{} mode {}", if self.bits.len() == WB_BITS.len() { "AMR-WB" } else { "AMR" }, self.mode),
        }
    }

    fn nbits(&self, ft: usize) -> usize {
        self.bits.get(ft).copied().unwrap_or(0)
    }

    /// (FT, speech bytes) of one 20 ms frame of S16 samples
    pub fn encode(&self, pcm: &[u8]) -> (u8, Vec<u8>) {
        if let Some(e) = &self.evs {
            return e.encode(pcm);
        }
        let s: Vec<i16> = pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        let mut out = [0u8; 64];
        let n = unsafe { (self.encode)(self.enc, self.mode, s.as_ptr(), out.as_mut_ptr(), 0) };
        let n = n.max(1) as usize;
        ((out[0] >> 3) & 15, out[1..n].to_vec())
    }

    /// S16 sample bytes of a frame; ft NO_DATA conceals a lost one
    pub fn decode(&self, ft: u8, speech: &[u8]) -> Vec<u8> {
        if let Some(e) = &self.evs {
            return e.decode(ft, speech);
        }
        let mut data = vec![(ft << 3) | 4];
        data.extend_from_slice(speech);
        data.extend_from_slice(&[0u8; 64]);
        let mut s = vec![0i16; self.samples];
        unsafe { (self.decode)(self.dec, data.as_ptr(), s.as_mut_ptr(), 0) };
        s.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    /// An RTP payload (RFC 4867) with one frame, no rate request
    pub fn pack(&self, ft: u8, speech: &[u8], octet: bool) -> Vec<u8> {
        if let Some(e) = &self.evs {
            return e.pack(ft, speech);
        }
        if octet {
            let mut v = vec![0xF0, (ft << 3) | 4];
            v.extend_from_slice(speech);
            return v;
        }
        let n = self.nbits(ft as usize);
        let mut w = BitWriter::default();
        w.put(15, 4); // CMR
        w.put(0, 1); // F = 0, the last frame
        w.put(ft as u64, 4); // FT
        w.put(1, 1); // Q
        // the frame's top n speech bits (speech bytes are MSB-first)
        let mut r = BitReader::new(speech);
        for _ in 0..n {
            w.put(r.get(1), 1);
        }
        w.finish()
    }

    /// [(FT, speech bytes)] of an RTP payload
    pub fn unpack(&self, p: &[u8], octet: bool) -> Vec<(u8, Vec<u8>)> {
        if let Some(e) = &self.evs {
            return crate::evs::unpack(p, e.p.hf);
        }
        let mut out = vec![];
        if octet {
            let mut i = 1;
            let mut tocs = vec![];
            while i < p.len() {
                let t = p[i];
                i += 1;
                tocs.push((t >> 3) & 15);
                if t & 0x80 == 0 {
                    break;
                }
            }
            for ft in tocs {
                let n = self.nbits(ft as usize).div_ceil(8);
                let end = (i + n).min(p.len());
                out.push((ft, p[i..end].to_vec()));
                i += n;
            }
            return out;
        }
        let total = p.len() * 8;
        let mut r = BitReader::new(p);
        r.get(4); // CMR
        let mut tocs = vec![];
        while r.pos + 6 <= total {
            let t = r.get(6) as u8; // F(1) FT(4) Q(1)
            tocs.push((t >> 1) & 15);
            if t & 32 == 0 {
                break;
            }
        }
        for ft in tocs {
            let n = self.nbits(ft as usize);
            if r.pos + n > total {
                break;
            }
            let mut w = BitWriter::default();
            for _ in 0..n {
                w.put(r.get(1), 1);
            }
            out.push((ft, w.finish()));
        }
        out
    }
}

/// Big-endian bits, MSB first (RFC 4867's order)
#[derive(Default)]
struct BitWriter {
    out: Vec<u8>,
    acc: u8,
    n: u32,
}

impl BitWriter {
    fn put(&mut self, v: u64, len: u32) {
        for i in (0..len).rev() {
            self.acc = self.acc << 1 | ((v >> i) & 1) as u8;
            self.n += 1;
            if self.n == 8 {
                self.out.push(self.acc);
                self.acc = 0;
                self.n = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.acc << (8 - self.n)); // pad with zero bits
        }
        self.out
    }
}

struct BitReader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(b: &'a [u8]) -> BitReader<'a> {
        BitReader { b, pos: 0 }
    }

    fn get(&mut self, len: usize) -> u64 {
        let mut v = 0u64;
        for _ in 0..len {
            let bit = self.b.get(self.pos / 8).map_or(0, |&byte| (byte >> (7 - self.pos % 8)) & 1);
            v = v << 1 | bit as u64;
            self.pos += 1;
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // pack/unpack are pure bit math; test them without the libraries by faking a Codec.
    fn fake(wb: bool) -> Codec {
        Codec {
            rate: if wb { 16000 } else { 8000 },
            samples: 0,
            rtp_rate: if wb { 16000 } else { 8000 },
            rtp_samples: 0,
            evs: None,
            bits: if wb { &WB_BITS } else { &NB_BITS },
            mode: 0,
            enc: std::ptr::null_mut(),
            dec: std::ptr::null_mut(),
            encode: dummy_encode,
            decode: dummy_decode,
        }
    }
    unsafe extern "C" fn dummy_encode(_: *mut c_void, _: i32, _: *const i16, _: *mut u8, _: i32) -> i32 {
        0
    }
    unsafe extern "C" fn dummy_decode(_: *mut c_void, _: *const u8, _: *mut i16, _: i32) {}

    #[test]
    fn round_trip_bandwidth_efficient() {
        let c = fake(true);
        // AMR-WB mode 2 (FT 2) has 253 speech bits = 32 bytes
        let speech: Vec<u8> = (0..32).map(|i| (i * 7 + 1) as u8).collect();
        let p = c.pack(2, &speech, false);
        let got = c.unpack(&p, false);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, 2);
        // the 253 significant bits must match (the last byte has 5 pad bits)
        assert_eq!(&got[0].1[..31], &speech[..31]);
        assert_eq!(got[0].1[31] & 0xf8, speech[31] & 0xf8);
    }

    #[test]
    fn round_trip_octet() {
        let c = fake(false);
        let speech: Vec<u8> = (0..20).map(|i| i as u8).collect();
        let p = c.pack(7, &speech, true);
        assert_eq!(p[0], 0xF0);
        let got = c.unpack(&p, true);
        assert_eq!(got, vec![(7u8, speech)]);
    }
}
