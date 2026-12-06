//! The boot splash's hand-over (titan-splash; docs/desktop.md, "The boot logo"). The splash draws
//! the logo with its moving water on the framebuffer (the DRM driver's fbdev emulation, /dev/fb0)
//! with the console in graphics mode, until a compositor turns the console's keyboard off. So that
//! nothing else shows between its last frame and ours:
//! - the display is taken without turning it off first (drm.rs: the fbdev plane, the splash,
//!   stays on until our first page flip replaces it; systemd leaves the console in graphics mode:
//!   TTYReset=no in titan-comp.service);
//! - the first frame waits for the shell to have drawn (Home and the top bar, or the lock screen),
//!   up to HOLD, and only then is the console taken: the water moves until then;
//! - that frame starts from the splash's last one, read back from /dev/fb0, fading into the
//!   desktop over FADE.
//! A start with the console in text mode (no splash: a restart) does the first two and no fade.

use std::{
    fs::File,
    os::{fd::AsRawFd, unix::fs::FileExt},
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            ImportMem, Renderer,
            element::{Id, Kind, texture::TextureRenderElement},
            gles::{GlesRenderer, GlesTexture},
            utils::with_renderer_surface_state,
        },
    },
    desktop::layer_map_for_output,
    utils::Transform,
};

use crate::{Comp, switcher::ShellElement};

/// the longest the first frame waits for the shell
pub const HOLD: Duration = Duration::from_secs(6);
/// the splash's last frame fading into the desktop
const FADE: Duration = Duration::from_millis(450);
/// after the console is taken, before the framebuffer is read: the splash draws a frame in a few
/// ms and looks at the console every 33 ms, so by then it has stopped mid-frame or not at all
pub const SETTLE: Duration = Duration::from_millis(40);

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;

/// the shell's first look is ready: Home and the top bar drawn (or the lock screen, locked)
pub fn shell_drawn(state: &Comp) -> bool {
    let has_buffer = |s: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface| {
        with_renderer_surface_state(s, |st| st.buffer_size()).flatten().is_some()
    };
    if state.lock.locked() {
        return state.lock.surface().is_some_and(|l| has_buffer(l.wl_surface()));
    }
    let Some(output) = state.output.as_ref() else { return false };
    let map = layer_map_for_output(output);
    let drawn = |ns: &str| map.layers().any(|l| l.namespace() == ns && has_buffer(l.wl_surface()));
    drawn("titan-home") && drawn("titan-panel")
}

/// the picture on /dev/fb0's visible page as RGBA, with its size
fn read_fb0() -> Result<(Vec<u8>, usize, usize), String> {
    let fb = File::open("/dev/fb0").map_err(|e| format!("/dev/fb0: {e}"))?;
    let (mut var, mut fix) = ([0u8; 160], [0u8; 80]);
    unsafe {
        if libc::ioctl(fb.as_raw_fd(), FBIOGET_VSCREENINFO as _, var.as_mut_ptr()) < 0
            || libc::ioctl(fb.as_raw_fd(), FBIOGET_FSCREENINFO as _, fix.as_mut_ptr()) < 0
        {
            return Err(format!("/dev/fb0: {}", std::io::Error::last_os_error()));
        }
    }
    // struct fb_var_screeninfo and fb_fix_screeninfo (linux/fb.h, a 64-bit kernel)
    let u = |b: &[u8], at: usize| u32::from_ne_bytes(b[at..at + 4].try_into().unwrap()) as usize;
    let (w, h, xoff, yoff, bpp) = (u(&var, 0), u(&var, 4), u(&var, 16), u(&var, 20), u(&var, 24));
    let shift = [u(&var, 32), u(&var, 44), u(&var, 56)];
    let (len, stride) = (u(&fix, 24), u(&fix, 48));
    let at = yoff * stride + xoff * 4;
    if bpp != 32 || w == 0 || h == 0 || stride < w * 4 || at + stride * h > len || shift.iter().any(|s| *s > 24) {
        return Err(format!("/dev/fb0: {w}x{h} {bpp} bpp, stride {stride}, {len} bytes"));
    }
    let mut page = vec![0u8; stride * h];
    fb.read_exact_at(&mut page, at as u64).map_err(|e| format!("/dev/fb0: {e}"))?;
    let mut rgba = vec![255u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let p = u32::from_ne_bytes(page[y * stride + x * 4..][..4].try_into().unwrap());
            let o = (y * w + x) * 4;
            for (i, s) in shift.iter().enumerate() {
                rgba[o + i] = (p >> s) as u8;
            }
        }
    }
    Ok((rgba, w, h))
}

/// the splash's last frame, fading out over the desktop
pub struct Fade {
    tex: GlesTexture,
    start: Instant,
}

impl Fade {
    /// the splash's last frame from /dev/fb0, as a texture
    pub fn new(renderer: &mut GlesRenderer) -> Result<Fade, String> {
        let (rgba, w, h) = read_fb0()?;
        let tex = renderer
            .import_memory(&rgba, Fourcc::Abgr8888, (w as i32, h as i32).into(), false)
            .map_err(|e| format!("splash texture: {e:?}"))?;
        Ok(Fade { tex, start: Instant::now() })
    }

    /// its element at this frame (over everything; a new id each frame, so each frame draws it
    /// whole), or None once it has faded
    pub fn element(&self, renderer: &GlesRenderer) -> Option<ShellElement> {
        let t = self.start.elapsed().as_secs_f64() / FADE.as_secs_f64();
        if t >= 1.0 {
            return None;
        }
        let alpha = 1.0 - t * t * (3.0 - 2.0 * t); // smoothstep: eases out of the splash and in
        Some(ShellElement::Label(TextureRenderElement::from_static_texture(
            Id::new(),
            renderer.context_id(),
            (0.0, 0.0),
            self.tex.clone(),
            1,
            Transform::Normal,
            Some(alpha as f32),
            None,
            None,
            None,
            Kind::Unspecified,
        )))
    }
}
