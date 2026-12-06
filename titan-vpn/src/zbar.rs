//! libzbar, loaded at run time (as the camera app's qr.rs): QR codes only, in grey frames
use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
use std::sync::OnceLock;

const Y800: c_ulong = 0x3030_3859;
const QRCODE: c_int = 64;
const CFG_ENABLE: c_int = 0;

type P = *mut c_void;

struct Zbar {
    scanner_create: unsafe extern "C" fn() -> P,
    scanner_destroy: unsafe extern "C" fn(P),
    scanner_set_config: unsafe extern "C" fn(P, c_int, c_int, c_int) -> c_int,
    image_create: unsafe extern "C" fn() -> P,
    image_destroy: unsafe extern "C" fn(P),
    image_set_format: unsafe extern "C" fn(P, c_ulong),
    image_set_size: unsafe extern "C" fn(P, c_uint, c_uint),
    image_set_data: unsafe extern "C" fn(P, *const c_void, c_ulong, P),
    scan_image: unsafe extern "C" fn(P, P) -> c_int,
    first_symbol: unsafe extern "C" fn(P) -> P,
    symbol_next: unsafe extern "C" fn(P) -> P,
    symbol_get_type: unsafe extern "C" fn(P) -> c_int,
    symbol_get_data: unsafe extern "C" fn(P) -> *const c_char,
    symbol_get_data_length: unsafe extern "C" fn(P) -> c_uint,
}

// the functions are plain C entry points of a library that stays loaded
unsafe impl Send for Zbar {}
unsafe impl Sync for Zbar {}

fn zbar() -> Option<&'static Zbar> {
    static Z: OnceLock<Option<Zbar>> = OnceLock::new();
    Z.get_or_init(|| unsafe {
        let h = libc::dlopen(c"libzbar.so.0".as_ptr(), libc::RTLD_NOW);
        if h.is_null() {
            return None;
        }
        macro_rules! sym {
            ($n:literal) => {{
                let p = libc::dlsym(h, concat!($n, "\0").as_ptr() as *const c_char);
                if p.is_null() {
                    return None;
                }
                std::mem::transmute(p)
            }};
        }
        Some(Zbar {
            scanner_create: sym!("zbar_image_scanner_create"),
            scanner_destroy: sym!("zbar_image_scanner_destroy"),
            scanner_set_config: sym!("zbar_image_scanner_set_config"),
            image_create: sym!("zbar_image_create"),
            image_destroy: sym!("zbar_image_destroy"),
            image_set_format: sym!("zbar_image_set_format"),
            image_set_size: sym!("zbar_image_set_size"),
            image_set_data: sym!("zbar_image_set_data"),
            scan_image: sym!("zbar_scan_image"),
            first_symbol: sym!("zbar_image_first_symbol"),
            symbol_next: sym!("zbar_symbol_next"),
            symbol_get_type: sym!("zbar_symbol_get_type"),
            symbol_get_data: sym!("zbar_symbol_get_data"),
            symbol_get_data_length: sym!("zbar_symbol_get_data_length"),
        })
    })
    .as_ref()
}

/// libzbar can be loaded
pub fn available() -> bool {
    zbar().is_some()
}

/// one decoder; used by one thread (the QR branch's streaming thread)
pub struct Scanner {
    z: &'static Zbar,
    sc: P,
}

unsafe impl Send for Scanner {}

impl Scanner {
    pub fn new() -> Option<Scanner> {
        let z = zbar()?;
        let sc = unsafe { (z.scanner_create)() };
        if sc.is_null() {
            return None;
        }
        unsafe {
            (z.scanner_set_config)(sc, 0, CFG_ENABLE, 0);
            (z.scanner_set_config)(sc, QRCODE, CFG_ENABLE, 1);
        }
        Some(Scanner { z, sc })
    }

    /// the QR codes in a grey (Y800) frame, w x h, as text
    pub fn scan_gray(&mut self, gray: &[u8], w: usize, h: usize) -> Vec<String> {
        let z = self.z;
        let mut found = Vec::new();
        if gray.len() < w * h {
            return found;
        }
        unsafe {
            let im = (z.image_create)();
            if im.is_null() {
                return found;
            }
            (z.image_set_format)(im, Y800);
            (z.image_set_size)(im, w as c_uint, h as c_uint);
            (z.image_set_data)(im, gray.as_ptr() as *const c_void, (w * h) as c_ulong, std::ptr::null_mut());
            if (z.scan_image)(self.sc, im) > 0 {
                let mut sym = (z.first_symbol)(im);
                while !sym.is_null() {
                    if (z.symbol_get_type)(sym) == QRCODE {
                        let p = (z.symbol_get_data)(sym);
                        let n = (z.symbol_get_data_length)(sym) as usize;
                        if !p.is_null() && n > 0 {
                            let b = std::slice::from_raw_parts(p as *const u8, n);
                            found.push(String::from_utf8_lossy(b).into_owned());
                        }
                    }
                    sym = (z.symbol_next)(sym);
                }
            }
            (z.image_destroy)(im);
        }
        found
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        unsafe { (self.z.scanner_destroy)(self.sc) };
    }
}
