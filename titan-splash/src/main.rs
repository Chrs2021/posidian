//! titan-splash: the boot splash. Early in boot (titan-splash.service, before sysinit.target)
//! it draws pOSidian's logo, centred on black, on the framebuffer (the DRM driver's fbdev
//! emulation, /dev/fb0) and puts the console under it in graphics mode, so neither the kernel's
//! messages nor systemd's status lines are drawn over it. The water in the logo moves (water.rs:
//! the logo without its water, *-dry.png, and the water's numbers, *-water.json, both from
//! gen-logo.py), redrawn where it is, about 30 times a second, until the compositor (titan-comp,
//! or Weston) takes the console (it turns the console's keyboard off: K_OFF; the console is
//! opened again when systemd's hang-up of it for the compositor's service closes ours), a SIGTERM, or
//! MAX_SECONDS; the last frame stays until the compositor's first. Without the water files, the
//! still picture (splash.png, the same logo at t = 0) and exit. The compositor gives the console
//! back in text mode when it stops.
//!   titan-splash [--image PNG] [--dry PNG --water JSON | --still] [--fb DEV] [--vt TTY | --no-vt]
//!   titan-splash --frame T --png OUT [--dry PNG --water JSON]     the logo at T s, as a PNG
//!   titan-splash --image PNG --out FILE --size WxH[xSTRIDE]     the page into a file (a test)
//!   titan-splash --info [--fb DEV]     the framebuffer's geometry, nothing drawn
//!   titan-splash --text [--vt TTY]     the console back in text mode (before the console's
//!                                      login takes tty1, when neither desktop could start)
//! The defaults: /usr/local/share/titan/splash{,-dry}.png and splash-water.json, /dev/fb0,
//! /dev/tty1. It never fails the boot: anything wrong is a line on stderr and exit status 1.

mod water;

use std::{
    fs::File,
    io::Write,
    os::fd::AsRawFd,
    os::unix::fs::FileExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use water::{Scene, Water};

const IMAGE: &str = "/usr/local/share/titan/splash.png";
const DRY: &str = "/usr/local/share/titan/splash-dry.png";
const WATER: &str = "/usr/local/share/titan/splash-water.json";
const FB: &str = "/dev/fb0";
const VT: &str = "/dev/tty1";
/// the longest it animates, if nothing takes the console (the boot reaches the desktop in ~10 s)
const MAX_SECONDS: f32 = 90.0;
const FRAME: Duration = Duration::from_millis(33);

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;
const KDSETMODE: libc::c_ulong = 0x4B3A;
const KDGETMODE: libc::c_ulong = 0x4B3B;
const KD_TEXT: libc::c_int = 0;
const KD_GRAPHICS: libc::c_int = 1;
const KDGKBMODE: libc::c_ulong = 0x4B44;
const K_OFF: libc::c_int = 4;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Bitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

/// struct fb_var_screeninfo (linux/fb.h)
#[repr(C)]
#[derive(Default)]
struct VarInfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
    transp: Bitfield,
    rest: [u32; 20],
}

/// struct fb_fix_screeninfo (linux/fb.h), on a 64-bit kernel
#[repr(C)]
struct FixInfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

/// where and how the pixels go: a 32-bit framebuffer's geometry and channel positions
#[derive(Debug, Clone, Copy, PartialEq)]
struct Geometry {
    w: usize,
    h: usize,
    stride: usize,
    /// the byte offset of the visible page (yoffset rows down)
    at: u64,
    /// the red, green, blue bit offsets in a pixel
    shift: [u32; 3],
}

/// an RGBA picture (straight alpha)
#[derive(Clone)]
struct Picture {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

fn load(path: &Path) -> Result<Picture, String> {
    let f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut dec = png::Decoder::new(f);
    dec.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut r = dec.read_info().map_err(|e| format!("{}: {e}", path.display()))?;
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).map_err(|e| format!("{}: {e}", path.display()))?;
    let (w, h) = (info.width as usize, info.height as usize);
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..w * h * 4].to_vec(),
        png::ColorType::GrayscaleAlpha => buf[..w * h * 2].chunks(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        c => return Err(format!("{}: colour type {c:?}", path.display())),
    };
    Ok(Picture { w, h, rgba })
}

/// the picture's rectangle (x0, y0, x1, y1, in its pixels) onto the page: centred on it, cropped
/// to it, alpha over black
fn blit(page: &mut [u8], g: &Geometry, p: &Picture, (rx0, ry0, rx1, ry1): (usize, usize, usize, usize)) {
    let ox = (g.w as isize - p.w as isize) / 2;
    let oy = (g.h as isize - p.h as isize) / 2;
    for py in ry0..ry1.min(p.h) {
        let y = oy + py as isize;
        if y < 0 || y >= g.h as isize {
            continue;
        }
        for px in rx0..rx1.min(p.w) {
            let x = ox + px as isize;
            if x < 0 || x >= g.w as isize {
                continue;
            }
            let s = &p.rgba[(py * p.w + px) * 4..][..4];
            let a = s[3] as u32;
            let mut v = 0u32;
            for c in 0..3 {
                v |= (s[c] as u32 * a / 255) << g.shift[c];
            }
            let o = y as usize * g.stride + x as usize * 4;
            page[o..o + 4].copy_from_slice(&v.to_ne_bytes());
        }
    }
}

/// the visible page: black, the picture centred on it
fn compose(g: &Geometry, p: &Picture) -> Vec<u8> {
    let mut out = vec![0u8; g.stride * g.h];
    blit(&mut out, g, p, (0, 0, p.w, p.h));
    out
}

/// the logo drawn without its water, and the water on it
struct Animation {
    dry: Picture,
    waters: Vec<Water>,
}

impl Animation {
    fn load(dry: &str, water: &str) -> Result<Animation, String> {
        let dry = load(Path::new(dry))?;
        let json = std::fs::read_to_string(water).map_err(|e| format!("{water}: {e}"))?;
        let waters = Scene::parse(&json)?.fit(dry.w as f32, dry.h as f32);
        Ok(Animation { dry, waters })
    }

    /// the whole logo at t
    fn frame(&self, t: f32) -> Picture {
        let mut p = self.dry.clone();
        for w in &self.waters {
            w.paint(&mut p.rgba, p.w, p.h, p.w * 4, t);
        }
        p
    }

    /// into work (a copy of the logo), the water redrawn at t; its rectangles
    fn redraw(&self, work: &mut Picture, t: f32) -> Vec<(usize, usize, usize, usize)> {
        let rects: Vec<_> = self.waters.iter().map(|w| w.bounds(work.w, work.h)).collect();
        for &(x0, y0, x1, y1) in &rects {
            for y in y0..y1 {
                let r = (y * work.w + x0) * 4..(y * work.w + x1) * 4;
                work.rgba[r.clone()].copy_from_slice(&self.dry.rgba[r]);
            }
        }
        for w in &self.waters {
            w.paint(&mut work.rgba, work.w, work.h, work.w * 4, t);
        }
        rects
    }
}

fn save_png(p: &Picture, out: &str) -> Result<(), String> {
    let f = File::create(out).map_err(|e| format!("{out}: {e}"))?;
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), p.w as u32, p.h as u32);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    let mut w = e.write_header().map_err(|e| format!("{out}: {e}"))?;
    w.write_image_data(&p.rgba).map_err(|e| format!("{out}: {e}"))
}

fn fb_geometry(fb: &File) -> Result<Geometry, String> {
    let mut v = VarInfo::default();
    let mut f: FixInfo = unsafe { std::mem::zeroed() };
    unsafe {
        if libc::ioctl(fb.as_raw_fd(), FBIOGET_VSCREENINFO as _, &mut v) < 0
            || libc::ioctl(fb.as_raw_fd(), FBIOGET_FSCREENINFO as _, &mut f) < 0
        {
            return Err(format!("framebuffer info: {}", std::io::Error::last_os_error()));
        }
    }
    if v.bits_per_pixel != 32 {
        return Err(format!("{} bits per pixel, not 32", v.bits_per_pixel));
    }
    let g = Geometry {
        w: v.xres as usize,
        h: v.yres as usize,
        stride: f.line_length as usize,
        at: v.yoffset as u64 * f.line_length as u64 + v.xoffset as u64 * 4,
        shift: [v.red.offset, v.green.offset, v.blue.offset],
    };
    if g.stride < g.w * 4 || g.at + (g.stride * g.h) as u64 > f.smem_len as u64 {
        return Err(format!("odd geometry {g:?}, {} bytes", f.smem_len));
    }
    Ok(g)
}

/// the framebuffer, mapped
struct Mapped {
    ptr: *mut u8,
    len: usize,
}

impl Mapped {
    fn new(fb: &File, len: usize) -> Result<Mapped, String> {
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fb.as_raw_fd(), 0) };
        if ptr == libc::MAP_FAILED {
            return Err(format!("mmap: {}", std::io::Error::last_os_error()));
        }
        Ok(Mapped { ptr: ptr as *mut u8, len })
    }

    fn bytes(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr as _, self.len) };
    }
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// the console's keyboard mode: a compositor turns it off (K_OFF) when it takes the console
fn kb_mode(t: &File) -> Option<libc::c_int> {
    let mut m: libc::c_int = 0;
    (unsafe { libc::ioctl(t.as_raw_fd(), KDGKBMODE as _, &mut m) } == 0).then_some(m)
}

/// the console under the splash, watched for a compositor taking it
struct Console {
    path: String,
    file: File,
}

impl Console {
    /// whether a compositor has the console: its keyboard is off. A service started on the
    /// console may hang it up first (systemd setting the console up for it), after which this
    /// open file only answers EIO: then the console is opened again and asked through the new file
    fn taken(&mut self) -> bool {
        if let Some(m) = kb_mode(&self.file) {
            return m == K_OFF;
        }
        match open_tty(&self.path) {
            Ok(f) => {
                self.file = f;
                kb_mode(&self.file) == Some(K_OFF)
            }
            Err(_) => false,
        }
    }
}

fn open_tty(vt: &str) -> Result<File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(vt)
        .map_err(|e| format!("{vt}: {e}"))
}

impl Console {
    /// the console put back in text mode under the splash (systemd's TTYReset= for a service on
    /// the console: the kernel's console has drawn itself over the picture): graphics mode again,
    /// and true, for the whole picture to be drawn again
    fn regained(&mut self) -> bool {
        let mut m: libc::c_int = 0;
        let fd = self.file.as_raw_fd();
        if unsafe { libc::ioctl(fd, KDGETMODE as _, &mut m) } != 0 || m != KD_TEXT {
            return false;
        }
        unsafe { libc::ioctl(fd, KDSETMODE as _, KD_GRAPHICS) == 0 }
    }
}

/// the water moving on the framebuffer until the console is taken, a signal or MAX_SECONDS
fn animate(fb: &File, g: &Geometry, a: &Animation, mut tty: Option<Console>) -> Result<(), String> {
    let mut map = Mapped::new(fb, g.at as usize + g.stride * g.h)?;
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    let start = Instant::now();
    let mut work = a.frame(0.0);
    let at = g.at as usize;
    blit(&mut map.bytes()[at..], g, &work, (0, 0, work.w, work.h));
    let mut frames = 0u32;
    let mut next = start + FRAME;
    let why = loop {
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        }
        next += FRAME;
        if STOP.load(Ordering::Relaxed) {
            break "a signal";
        }
        if tty.as_mut().is_some_and(|c| c.taken()) {
            break "the console was taken";
        }
        let t = start.elapsed().as_secs_f32();
        if t > MAX_SECONDS {
            break "time";
        }
        let regained = tty.as_mut().is_some_and(|c| c.regained());
        for r in a.redraw(&mut work, t) {
            blit(&mut map.bytes()[at..], g, &work, r);
        }
        if regained {
            eprintln!("titan-splash: the console was back in text mode; graphics again");
            let page = compose(g, &work); // the border too: the console drew there as well
            map.bytes()[at..at + page.len()].copy_from_slice(&page);
        }
        frames += 1;
    };
    eprintln!("titan-splash: {frames} frames in {:.1} s, stopped by {why}", start.elapsed().as_secs_f32());
    Ok(())
}

/// the console in graphics mode (the kernel's console stops drawing on the framebuffer) or back
/// in text mode; the console, kept open
fn kd_mode(vt: &str, mode: libc::c_int) -> Result<File, String> {
    let t = open_tty(vt)?;
    if unsafe { libc::ioctl(t.as_raw_fd(), KDSETMODE as _, mode) } < 0 {
        return Err(format!("{vt}: KDSETMODE: {}", std::io::Error::last_os_error()));
    }
    Ok(t)
}

/// WxH or WxHxSTRIDE, a framebuffer laid out as XRGB8888 (the phone's)
fn parse_size(s: &str) -> Option<Geometry> {
    let n: Vec<usize> = s.split('x').map(|v| v.parse().ok()).collect::<Option<_>>()?;
    let (w, h) = (*n.first()?, *n.get(1)?);
    let stride = n.get(2).copied().unwrap_or(w * 4);
    (n.len() <= 3 && w > 0 && h > 0 && stride >= w * 4).then_some(Geometry { w, h, stride, at: 0, shift: [16, 8, 0] })
}

fn run(args: &[String]) -> Result<(), String> {
    let (mut image, mut dry, mut water, mut fb) = (IMAGE.to_string(), DRY.to_string(), WATER.to_string(), FB.to_string());
    let (mut vt, mut out, mut size, mut png, mut frame) = (Some(VT.to_string()), None, None, None, None);
    let (mut info, mut text, mut still) = (false, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--image" => image = val()?,
            "--dry" => dry = val()?,
            "--water" => water = val()?,
            "--still" => still = true,
            "--fb" => fb = val()?,
            "--vt" => vt = Some(val()?),
            "--no-vt" => vt = None,
            "--info" => info = true,
            "--text" => text = true,
            "--out" => out = Some(val()?),
            "--size" => size = Some(parse_size(&val()?).ok_or("--size WxH[xSTRIDE]")?),
            "--png" => png = Some(val()?),
            "--frame" => frame = Some(val()?.parse::<f32>().map_err(|_| "--frame SECONDS")?),
            _ => return Err(format!("not {a}: see the top of userspace/titan-splash/src/main.rs")),
        }
    }
    if text {
        return kd_mode(vt.as_deref().unwrap_or(VT), KD_TEXT).map(|_| ());
    }
    if info {
        let f = File::open(&fb).map_err(|e| format!("{fb}: {e}"))?;
        println!("{:?}", fb_geometry(&f)?);
        return Ok(());
    }
    if let Some(png) = png {
        let a = Animation::load(&dry, &water)?;
        return save_png(&a.frame(frame.unwrap_or(0.0)), &png);
    }
    if let Some(out) = out {
        let g = size.ok_or("--out needs --size")?;
        let pic = load(Path::new(&image))?;
        return File::create(&out).and_then(|mut f| f.write_all(&compose(&g, &pic))).map_err(|e| format!("{out}: {e}"));
    }
    // the water if its files are there, else the still picture
    let anim = if still { Err(String::new()) } else { Animation::load(&dry, &water) };
    if let Err(e) = &anim {
        if !e.is_empty() {
            eprintln!("titan-splash: {e}; the still picture");
        }
    }
    let pic = match &anim {
        Ok(_) => None,
        Err(_) => Some(load(Path::new(&image))?),
    };
    let f = std::fs::OpenOptions::new().read(true).write(true).open(&fb).map_err(|e| format!("{fb}: {e}"))?;
    let g = fb_geometry(&f)?;
    // the console first, so nothing draws over the picture once it's there
    let tty = vt.and_then(|vt| match kd_mode(&vt, KD_GRAPHICS) {
        Ok(file) => Some(Console { path: vt, file }),
        Err(e) => {
            eprintln!("titan-splash: {e}");
            None
        }
    });
    match (anim, pic) {
        (Ok(a), _) => animate(&f, &g, &a, tty),
        (_, Some(pic)) => f.write_all_at(&compose(&g, &pic), g.at).map_err(|e| format!("{fb}: {e}")),
        _ => unreachable!(),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("titan-splash: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("720x720").unwrap().stride, 2880);
        assert_eq!(parse_size("4x2x32").unwrap().stride, 32);
        assert!(parse_size("4x2x8").is_none());
        assert!(parse_size("0x2").is_none());
        assert!(parse_size("4").is_none());
    }

    #[test]
    fn centred_and_premultiplied() {
        // a 2x1 picture (opaque red, half-transparent white) on a 4x3 XRGB page with padding
        let p = Picture { w: 2, h: 1, rgba: vec![255, 0, 0, 255, 255, 255, 255, 128] };
        let g = parse_size("4x3x20").unwrap();
        let out = compose(&g, &p);
        assert_eq!(out.len(), 60);
        let px = |x: usize, y: usize| u32::from_ne_bytes(out[y * 20 + x * 4..][..4].try_into().unwrap());
        assert_eq!(px(1, 1), 0x00ff_0000);
        assert_eq!(px(2, 1), 0x0080_8080);
        assert_eq!(px(0, 1), 0);
        assert_eq!(px(1, 0), 0);
        assert!(out[16..20].iter().all(|&b| b == 0));
    }

    #[test]
    fn cropped_when_larger() {
        let p = Picture { w: 3, h: 3, rgba: [0u8, 0, 255, 255].repeat(9) };
        let g = parse_size("1x1").unwrap();
        assert_eq!(compose(&g, &p), 0xffu32.to_ne_bytes().to_vec());
    }

    #[test]
    fn redraw_matches_a_whole_frame() {
        let dry = Picture { w: 40, h: 45, rgba: [10u8, 20, 30, 255].repeat(40 * 45) };
        let json = r#"{"viewbox":[0,0,40,45],"waters":[{"cx":20,"cy":20,"r":8,"layers":[
            {"base":20,"peak":2,"period":16,"x0":10,"speed":0.5,"opacity":0.9,"top":18,"bottom":30,
             "stops":[[0,[255,0,0]],[1,[0,0,255]]]}]}]}"#;
        let waters = Scene::parse(json).unwrap().fit(40.0, 45.0);
        let a = Animation { dry, waters };
        let mut work = a.frame(0.0);
        a.redraw(&mut work, 0.7);
        assert!(work.rgba == a.frame(0.7).rgba);
        assert!(work.rgba != a.frame(0.0).rgba);
    }

    #[test]
    fn struct_sizes() {
        // linux/fb.h on arm64: fb_var_screeninfo is 160 bytes, fb_fix_screeninfo 80
        assert_eq!(std::mem::size_of::<VarInfo>(), 160);
        assert_eq!(std::mem::size_of::<FixInfo>(), 80);
    }
}
