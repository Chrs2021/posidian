//! Echo cancellation for calls: the WebRTC audio processing (echo canceller, noise suppression,
//! high-pass filter) through PipeWire's own SPA plugin, libspa-aec-webrtc, loaded with dlopen
//! (Debian 12: pipewire 0.3.65, libwebrtc-audio-processing 0.3). The plugin's interface is
//! plain C (spa/interfaces/audio/aec.h): a handle factory, then init(args, info) and
//! run(rec, play, out, n), mono float in 10 ms blocks.
//!
//! In a call the far end's sound is handed in (`far`) as it goes to the player, after the
//! loudspeaker gain, and each microphone frame is cleaned against it (`process`) before it is
//! encoded. The two meet in a queue: the canceller's delay-agnostic mode finds the offset
//! between the reference and its echo in the mic, so the queue only has to stay bounded.
use std::collections::VecDeque;
use std::ffi::{c_void, CString};
use std::os::raw::c_char;
use std::sync::Mutex;

use crate::util::log;

const PLUGIN: &str = "/usr/lib/aarch64-linux-gnu/spa-0.2/aec/libspa-aec-webrtc.so";
const IFACE: &str = "Spa:Pointer:Interface:Audio:AEC";
const RTLD_NOW: i32 = 2;
const SPA_AUDIO_FORMAT_F32P: u32 = 0x206;
/// at most this much far-end sound waits for the mic (a stalled mic must not grow it)
const MAX_FAR_MS: u32 = 500;

extern "C" {
    fn dlopen(path: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, sym: *const c_char) -> *mut c_void;
}

#[repr(C)]
struct DictItem {
    key: *const c_char,
    value: *const c_char,
}

#[repr(C)]
struct Dict {
    flags: u32,
    n_items: u32,
    items: *const DictItem,
}

#[repr(C)]
struct Factory {
    version: u32,
    name: *const c_char,
    info: *const Dict,
    get_size: unsafe extern "C" fn(*const Factory, *const Dict) -> usize,
    init: unsafe extern "C" fn(*const Factory, *mut Handle, *const Dict, *const c_void, u32) -> i32,
    enum_interface_info: *const c_void,
}

#[repr(C)]
struct Handle {
    version: u32,
    get_interface: unsafe extern "C" fn(*mut Handle, *const c_char, *mut *mut c_void) -> i32,
    clear: unsafe extern "C" fn(*mut Handle) -> i32,
}

#[repr(C)]
struct Interface {
    type_: *const c_char,
    version: u32,
    funcs: *const Methods,
    data: *mut c_void,
}

#[repr(C)]
struct Methods {
    version: u32,
    add_listener: *const c_void,
    init: Option<unsafe extern "C" fn(*mut c_void, *const Dict, *const AudioInfoRaw) -> i32>,
    run: Option<unsafe extern "C" fn(*mut c_void, *const *const f32, *const *const f32, *const *mut f32, u32) -> i32>,
    set_props: *const c_void,
    activate: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
    deactivate: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
}

#[repr(C)]
struct AudioInfoRaw {
    format: u32,
    flags: u32,
    rate: u32,
    channels: u32,
    position: [u32; 64],
}

type Enum = unsafe extern "C" fn(*mut *const Factory, *mut u32) -> i32;

pub struct Aec {
    handle: Vec<u64>, // the plugin's handle lives in this memory (8-byte aligned)
    iface: *mut Interface,
    rate: u32,
    far: Mutex<VecDeque<f32>>,
    errors: Mutex<u32>,
}

// run() is called from the mic thread only; far() just queues
unsafe impl Send for Aec {}
unsafe impl Sync for Aec {}

impl Aec {
    /// The canceller for one call at `rate` Hz, or None (no plugin: the call goes on without)
    pub fn new(rate: u32) -> Option<Aec> {
        if std::env::var("TITAN_IMS_AEC").as_deref() == Ok("0") {
            return None;
        }
        unsafe {
            let path = CString::new(PLUGIN).unwrap();
            let lib = dlopen(path.as_ptr(), RTLD_NOW);
            if lib.is_null() {
                log("echo canceller: no libspa-aec-webrtc");
                return None;
            }
            let name = CString::new("spa_handle_factory_enum").unwrap();
            let e = dlsym(lib, name.as_ptr());
            if e.is_null() {
                return None;
            }
            let enum_fn: Enum = std::mem::transmute(e);
            let mut factory: *const Factory = std::ptr::null();
            let mut index = 0u32;
            if enum_fn(&mut factory, &mut index) <= 0 || factory.is_null() {
                log("echo canceller: the plugin has no factory");
                return None;
            }
            let empty = Dict { flags: 0, n_items: 0, items: std::ptr::null() };
            let size = ((*factory).get_size)(factory, &empty);
            let mut handle = vec![0u64; size.div_ceil(8).max(1)];
            let h = handle.as_mut_ptr() as *mut Handle;
            if ((*factory).init)(factory, h, &empty, std::ptr::null(), 0) < 0 {
                log("echo canceller: the plugin's init failed");
                return None;
            }
            let ty = CString::new(IFACE).unwrap();
            let mut iface: *mut c_void = std::ptr::null_mut();
            if ((*h).get_interface)(h, ty.as_ptr(), &mut iface) < 0 || iface.is_null() {
                log("echo canceller: no AEC interface");
                return None;
            }
            let iface = iface as *mut Interface;
            let m = &*(*iface).funcs;
            // the plugin's defaults (all on) are what calls want; named here so they stay so
            let keys: Vec<(CString, CString)> = [
                ("webrtc.extended_filter", "true"),
                ("webrtc.delay_agnostic", "true"),
                ("webrtc.high_pass_filter", "true"),
                ("webrtc.noise_suppression", "true"),
                ("webrtc.gain_control", "false"),
            ]
            .iter()
            .map(|(k, v)| (CString::new(*k).unwrap(), CString::new(*v).unwrap()))
            .collect();
            let items: Vec<DictItem> = keys.iter().map(|(k, v)| DictItem { key: k.as_ptr(), value: v.as_ptr() }).collect();
            let args = Dict { flags: 0, n_items: items.len() as u32, items: items.as_ptr() };
            let info = AudioInfoRaw { format: SPA_AUDIO_FORMAT_F32P, flags: 0, rate, channels: 1, position: [0; 64] };
            let Some(init) = m.init else { return None };
            if init((*iface).data, &args, &info) < 0 {
                log("echo canceller: init refused");
                return None;
            }
            if m.version >= 1 {
                if let Some(a) = m.activate {
                    a((*iface).data);
                }
            }
            m.run?;
            log(&format!("echo canceller: webrtc at {rate} Hz"));
            Some(Aec { handle, iface, rate, far: Mutex::new(VecDeque::new()), errors: Mutex::new(0) })
        }
    }

    /// The far end's sound as it goes to the speaker (s16 little-endian, mono)
    pub fn far(&self, pcm: &[u8]) {
        let mut q = self.far.lock().unwrap();
        q.extend(pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0));
        let max = (self.rate * MAX_FAR_MS / 1000) as usize;
        while q.len() > max {
            q.pop_front();
        }
    }

    /// A mic frame (s16 LE, a multiple of 10 ms), cleaned of the far end's echo in place
    pub fn process(&self, pcm: &mut [u8]) {
        let n = pcm.len() / 2;
        if n == 0 || (n as u32 * 100) % self.rate != 0 {
            return; // not whole 10 ms blocks
        }
        let rec: Vec<f32> = pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
        let play: Vec<f32> = {
            let mut q = self.far.lock().unwrap();
            (0..n).map(|_| q.pop_front().unwrap_or(0.0)).collect()
        };
        let mut out = vec![0f32; n];
        let ok = unsafe {
            let m = &*(*self.iface).funcs;
            let (r, p, o) = (rec.as_ptr(), play.as_ptr(), out.as_mut_ptr());
            m.run.map(|run| run((*self.iface).data, &r, &p, &o, n as u32)).unwrap_or(-1) >= 0
        };
        if !ok {
            let mut e = self.errors.lock().unwrap();
            *e += 1;
            if *e == 1 {
                log("echo canceller: run failed; the mic goes out as it is");
            }
            return;
        }
        for (i, v) in out.iter().enumerate() {
            let s = (v * 32768.0).clamp(-32768.0, 32767.0) as i16;
            pcm[2 * i..2 * i + 2].copy_from_slice(&s.to_le_bytes());
        }
    }
}

impl Drop for Aec {
    fn drop(&mut self) {
        unsafe {
            let m = &*(*self.iface).funcs;
            if m.version >= 1 {
                if let Some(d) = m.deactivate {
                    d((*self.iface).data);
                }
            }
            let h = self.handle.as_mut_ptr() as *mut Handle;
            ((*h).clear)(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A far end of noise and a mic that hears it 40 ms later at half level: after the
    /// canceller has converged, what it lets through is far below the echo. Skipped where the
    /// plugin isn't installed (run it in the phone's Debian tree).
    #[test]
    fn cancels_a_synthetic_echo() {
        let Some(a) = Aec::new(16000) else { return };
        let n = 320; // 20 ms
        let mut seed = 12345u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            ((seed >> 16) as i16 as f32 / 4.0) as i16
        };
        let far: Vec<i16> = (0..n * 500).map(|_| noise()).collect();
        let delay = 640;
        let (mut echo_e, mut out_e) = (0f64, 0f64);
        for f in 0..500 {
            let fbytes: Vec<u8> = far[f * n..(f + 1) * n].iter().flat_map(|s| s.to_le_bytes()).collect();
            a.far(&fbytes);
            let mut mic: Vec<u8> = (0..n)
                .map(|i| {
                    let j = (f * n + i) as i64 - delay;
                    if j >= 0 { far[j as usize] / 2 } else { 0 }
                })
                .flat_map(|s| s.to_le_bytes())
                .collect();
            let before: f64 = mic.chunks(2).map(|c| (i16::from_le_bytes([c[0], c[1]]) as f64).powi(2)).sum();
            a.process(&mut mic);
            if f >= 400 {
                echo_e += before;
                out_e += mic.chunks(2).map(|c| (i16::from_le_bytes([c[0], c[1]]) as f64).powi(2)).sum::<f64>();
            }
        }
        let db = 10.0 * (out_e / echo_e).log10();
        eprintln!("echo reduced by {:.1} dB", -db);
        assert!(db < -10.0, "only {db:.1} dB");
    }
}

#[cfg(test)]
mod near_tests {
    use super::*;

    /// With the far end silent, the mic's own voice (here a warbling tone) comes through
    #[test]
    fn keeps_the_near_end() {
        let Some(a) = Aec::new(16000) else { return };
        let n = 320;
        let (mut inp, mut outp) = (0f64, 0f64);
        for f in 0..300 {
            a.far(&vec![0u8; n * 2]);
            let mut mic: Vec<u8> = (0..n)
                .map(|i| {
                    let t = (f * n + i) as f64 / 16000.0;
                    let env = 0.5 + 0.5 * (2.0 * std::f64::consts::PI * 3.0 * t).sin();
                    (env * 6000.0 * (2.0 * std::f64::consts::PI * (300.0 + 50.0 * (t * 5.0).sin()) * t).sin()) as i16
                })
                .flat_map(|s| s.to_le_bytes())
                .collect();
            let before: f64 = mic.chunks(2).map(|c| (i16::from_le_bytes([c[0], c[1]]) as f64).powi(2)).sum();
            a.process(&mut mic);
            if f >= 100 {
                inp += before;
                outp += mic.chunks(2).map(|c| (i16::from_le_bytes([c[0], c[1]]) as f64).powi(2)).sum::<f64>();
            }
        }
        let db = 10.0 * (outp / inp).log10();
        eprintln!("near end kept at {db:.1} dB");
        assert!(db > -6.0, "near end lost: {db:.1} dB");
    }
}
