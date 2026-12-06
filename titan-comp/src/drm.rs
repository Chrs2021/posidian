//! Milestone 1's backend: the phone's own display and input, with no other compositor.
//!
//! The panel is the DSI connector of mediatek-drm (`/dev/dri/card0`; TITAN_COMP_DRM_DEVICE
//! overrides). Buffers come from GBM on that device: Mesa's kmsro driver allocates them
//! scanout-capable and renders them with Panfrost (the Mali-G72, `renderD128`), as Weston does.
//! Frames are drawn on demand: a client's commit, input, or the switcher's animation asks for one
//! (schedule); a frame with damage is queued for the next page flip (GbmBufferedSurface) and its
//! vblank brings the next look. A look without damage looks again a frame later only while
//! clients are still committing or the switcher is up, so an idle screen costs nothing.
//!
//! Input is libinput over udev, the devices opened directly: titan-comp runs as root, as our
//! Weston does (no seat daemon; the sysroot has no libseat). The touchscreen is the pointer;
//! the QWERTY touchpad scrolls (input.rs) and doesn't click (tapping is turned off).
//!
//! The tty (stdin when it's one, else /dev/tty1) is put in graphics mode with its keyboard off,
//! so keys don't reach the console under the compositor; both are restored on exit (SIGTERM and
//! SIGINT stop the loop: main.rs). That happens at the first frame, which waits for the shell to
//! have drawn, and the display is taken as it is (not turned off first), so the boot splash moves
//! until that frame and fades into it (splash.rs).

use std::{
    os::{
        fd::{FromRawFd, OwnedFd, RawFd},
        unix::fs::OpenOptionsExt,
    },
    path::Path,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::{
            Fourcc,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, GbmBufferedSurface, NodeType},
        egl::{EGLContext, EGLDevice, EGLDisplay},
        input::InputEvent,
        libinput::LibinputInputBackend,
        renderer::{Bind, ImportDma, damage::OutputDamageTracker, gles::GlesRenderer},
    },
    desktop::layer_map_for_output,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{
            EventLoop,
            timer::{TimeoutAction, Timer},
        },
        drm::control::{Device as ControlDevice, ModeTypeFlags, connector},
        input::{Libinput, LibinputInterface},
    },
    utils::{DeviceFd, Transform},
    wayland::dmabuf::{DmabufFeedbackBuilder, DmabufState},
};

use crate::{Comp, state::Backend};

/// the console under the compositor: graphics mode, keyboard off (take); restored when dropped
struct Vt {
    fd: RawFd,
    kb_mode: libc::c_int,
    taken: bool,
}

const KDSETMODE: libc::c_ulong = 0x4B3A;
const KDGETMODE: libc::c_ulong = 0x4B3B;
const KDGKBMODE: libc::c_ulong = 0x4B44;
const KDSKBMODE: libc::c_ulong = 0x4B45;
const KD_TEXT: libc::c_int = 0;
const KD_GRAPHICS: libc::c_int = 1;
const K_OFF: libc::c_int = 4;

impl Vt {
    fn open() -> Option<Vt> {
        let fd = if unsafe { libc::isatty(0) } == 1 {
            0
        } else {
            let tty = std::env::var("TITAN_COMP_TTY").unwrap_or_else(|_| "/dev/tty1".into());
            let c = std::ffi::CString::new(tty).ok()?;
            let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
            if fd < 0 {
                return None;
            }
            fd
        };
        Some(Vt { fd, kb_mode: 0, taken: false })
    }

    /// the console in graphics mode already: a picture on the framebuffer (the boot splash's)
    fn graphics(&self) -> bool {
        let mut mode: libc::c_int = 0;
        unsafe { libc::ioctl(self.fd, KDGETMODE as _, &mut mode) >= 0 && mode == KD_GRAPHICS }
    }

    fn take(&mut self) {
        if self.taken {
            return;
        }
        unsafe {
            libc::ioctl(self.fd, KDGKBMODE as _, &mut self.kb_mode);
            if libc::ioctl(self.fd, KDSETMODE as _, KD_GRAPHICS) < 0 {
                tracing::warn!("tty: KDSETMODE: {}", std::io::Error::last_os_error());
            }
            libc::ioctl(self.fd, KDSKBMODE as _, K_OFF);
        }
        self.taken = true;
    }
}

impl Drop for Vt {
    fn drop(&mut self) {
        if !self.taken {
            return;
        }
        unsafe {
            libc::ioctl(self.fd, KDSKBMODE as _, self.kb_mode);
            libc::ioctl(self.fd, KDSETMODE as _, KD_TEXT);
        }
        tracing::info!("tty restored");
    }
}

/// libinput opens the input devices itself: we're root
struct Direct;

impl LibinputInterface for Direct {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| libc::EINVAL)?;
        let fd = unsafe { libc::open(c.as_ptr(), flags | libc::O_CLOEXEC) };
        if fd < 0 {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO))
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        drop(fd);
    }
}

pub struct Drm {
    pub renderer: GlesRenderer,
    surface: GbmBufferedSurface<GbmAllocator<DrmDeviceFd>, ()>,
    _device: DrmDevice,
    _gbm: GbmDevice<DrmDeviceFd>,
    /// a frame is queued: its vblank brings the next
    pending: bool,
    /// a frame is asked for (idle callback)
    scheduled: bool,
    /// client commits at the last look
    last_commits: u64,
    /// what the queued frame drew, told when it's on screen (wp_presentation)
    feedback: Option<smithay::desktop::utils::OutputPresentationFeedback>,
    /// frames shown
    seq: u64,
    /// the CRTC is off (screen off): the next frame's page flip turns it on again
    dark: bool,
    vt: Option<Vt>,
    /// until the first frame: when it goes anyway, and whether the splash is on the display
    first: Option<(Instant, bool)>,
    /// the splash's last frame fading out (splash.rs)
    fade: Option<crate::splash::Fade>,
}

fn err<E: std::fmt::Debug>(what: &str) -> impl FnOnce(E) -> Box<dyn std::error::Error> + '_ {
    move |e| format!("{what}: {e:?}").into()
}

pub fn init_drm(event_loop: &mut EventLoop<'static, Comp>, state: &mut Comp) -> Result<(), Box<dyn std::error::Error>> {
    let vt = Vt::open();
    let splash = vt.as_ref().is_some_and(|v| v.graphics());

    // the display device
    let path = std::env::var("TITAN_COMP_DRM_DEVICE").unwrap_or_else(|_| "/dev/dri/card0".into());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(&path)
        .map_err(err(&path))?;
    let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
    // the display as it is (the splash on the fbdev plane, splash.rs): our first frame's flip
    // replaces it, with no dark frames between
    let (mut device, notifier) = DrmDevice::new(fd.clone(), false).map_err(err("drm device"))?;
    let gbm = GbmDevice::new(fd.clone()).map_err(err("gbm"))?;
    let display = unsafe { EGLDisplay::new(gbm.clone()) }.map_err(err("egl display"))?;
    let context = EGLContext::new(&display).map_err(err("egl context"))?;
    let renderer = unsafe { GlesRenderer::new(context) }.map_err(err("gles"))?;

    // the panel: the connected connector, its preferred mode, a CRTC its encoders can drive
    let res = device.resource_handles().map_err(err("drm resources"))?;
    let (conn, info) = res
        .connectors()
        .iter()
        .filter_map(|c| device.get_connector(*c, false).ok().map(|i| (*c, i)))
        .find(|(_, i)| i.state() == connector::State::Connected)
        .ok_or("no connected display")?;
    let mode = info
        .modes()
        .iter()
        .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
        .or_else(|| info.modes().first())
        .copied()
        .ok_or("the display has no mode")?;
    let crtc = info
        .encoders()
        .iter()
        .filter_map(|e| device.get_encoder(*e).ok())
        .flat_map(|e| res.filter_crtcs(e.possible_crtcs()))
        .next()
        .ok_or("no CRTC for the display")?;
    let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
    let (w, h) = mode.size();
    tracing::info!("{path}: {name} {}x{}@{} on {crtc:?}", w, h, mode.vrefresh());
    let drm_surface = device.create_surface(crtc, mode, &[conn]).map_err(err("drm surface"))?;
    let allocator = GbmAllocator::new(gbm.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
    let render_formats = renderer.egl_context().dmabuf_render_formats().clone();
    let surface = GbmBufferedSurface::new(drm_surface, allocator, &[Fourcc::Argb8888, Fourcc::Xrgb8888], render_formats)
        .map_err(err("gbm surface"))?;

    // the output
    let (mw, mh) = info.size().unwrap_or((0, 0));
    let output = Output::new(
        name,
        PhysicalProperties {
            size: (mw as i32, mh as i32).into(),
            subpixel: Subpixel::Unknown,
            make: "Titan Pocket".into(),
            model: "R63308 panel".into(),
            serial_number: "0".into(),
        },
    );
    let _global = output.create_global::<Comp>(&state.display_handle);
    let omode = Mode { size: (w as i32, h as i32).into(), refresh: mode.vrefresh() as i32 * 1000 };
    output.change_current_state(Some(omode), Some(Transform::Normal), None, Some((0, 0).into()));
    output.set_preferred(omode);
    state.space.map_output(&output, (0, 0));
    state.output = Some(output.clone());
    state.damage_tracker = Some(OutputDamageTracker::from_output(&output));

    // linux-dmabuf v4: clients render on the GPU's render node (Panfrost)
    let formats = renderer.dmabuf_formats();
    let formats = crate::render::client_formats(formats);
    let node = render_node(renderer.egl_context().display());
    let mut dmabuf_state = DmabufState::new();
    let global = match node.and_then(|n| DmabufFeedbackBuilder::new(n.dev_id(), formats.clone()).build().ok()) {
        Some(feedback) => {
            tracing::info!("dmabuf v4 on {:?}", node);
            dmabuf_state.create_global_with_default_feedback::<Comp>(&state.display_handle, &feedback)
        }
        None => {
            tracing::warn!("no render node: dmabuf v3");
            dmabuf_state.create_global::<Comp>(&state.display_handle, formats)
        }
    };
    state.dmabuf_state = Some((dmabuf_state, global));
    layer_map_for_output(&output).arrange();

    state.backend = Some(Backend::Drm(Box::new(Drm {
        renderer,
        surface,
        _device: device,
        _gbm: gbm,
        pending: false,
        scheduled: false,
        last_commits: 0,
        feedback: None,
        seq: 0,
        dark: false,
        vt,
        first: Some((Instant::now() + crate::splash::HOLD, splash)),
        fade: None,
    })));
    tracing::info!("first frame: waiting for the shell{}", if splash { " (the splash on the display)" } else { "" });
    // the first frame goes by then whatever the shell has drawn
    event_loop.handle().insert_source(Timer::from_duration(crate::splash::HOLD), |_, _, state| {
        schedule(state);
        TimeoutAction::Drop
    })?;

    // a flip done: the queued buffer is on screen, the next frame can go
    event_loop.handle().insert_source(notifier, |event, _, state| match event {
        DrmEvent::VBlank(_) => {
            if let Some(Backend::Drm(d)) = state.backend.as_mut() {
                if let Err(e) = d.surface.frame_submitted() {
                    tracing::warn!("frame_submitted: {e:?}");
                }
                d.pending = false;
                d.seq += 1;
                if let Some(mut fb) = d.feedback.take()
                    && let Some(output) = state.output.as_ref()
                {
                    crate::render::presented(&mut fb, output, d.seq);
                }
            }
            if state.screen.off {
                display_off(state); // the flip that was in flight is done
            } else {
                render(state);
            }
        }
        DrmEvent::Error(e) => tracing::warn!("drm: {e:?}"),
    })?;

    // input
    let mut libinput = Libinput::new_with_udev(Direct);
    if libinput.udev_assign_seat("seat0").is_err() {
        tracing::warn!("libinput: no seat0");
    }
    let input = LibinputInputBackend::new(libinput);
    event_loop.handle().insert_source(input, |event, _, state| {
        if let InputEvent::DeviceAdded { device } = &event {
            let mut d = device.clone();
            tracing::info!("input: {}", d.name());
            // the touchpad scrolls; a tap must not click the middle of the screen
            if d.config_tap_finger_count() > 0 {
                let _ = d.config_tap_set_enabled(false);
            }
        }
        state.process_input_event(event);
    })?;

    schedule(state);
    Ok(())
}

/// written (with a path, or empty) to have the next frame read back (render)
const GRAB_FLAG: &str = "/run/titan/comp.grab";

/// The screen went dark (screen.rs): the CRTC off, DPMS off and the planes disabled, so the
/// panel and the display path stop and their power domain can go down (the SoC's deep idle
/// needs it off). With a flip still queued this waits for its vblank. The first frame after the
/// screen comes back turns the CRTC on again through its page flip; its buffers count as new so
/// that frame draws everything.
pub fn display_off(state: &mut Comp) {
    let Some(Backend::Drm(d)) = state.backend.as_mut() else { return };
    if d.dark || d.pending {
        return;
    }
    match d.surface.surface().clear() {
        Ok(()) => {
            d.dark = true;
            d.surface.reset_buffer_ages();
            tracing::info!("display off");
        }
        Err(e) => tracing::warn!("display off: {e:?}"),
    }
}

/// a frame soon (unless one is queued: its vblank brings the next)
pub fn schedule(state: &mut Comp) {
    if state.screen.off {
        return; // dark: no frames (screen.rs)
    }
    let Some(Backend::Drm(d)) = state.backend.as_mut() else { return };
    if d.pending || d.scheduled {
        return;
    }
    d.scheduled = true;
    state.handle.insert_idle(|state| {
        if let Some(Backend::Drm(d)) = state.backend.as_mut() {
            d.scheduled = false;
        }
        render(state);
    });
}

fn render(state: &mut Comp) {
    if state.screen.off || matches!(state.backend.as_ref(), Some(Backend::Drm(d)) if d.pending) {
        return;
    }
    // the first frame: once the shell has drawn (or HOLD is up); then the console is taken (the
    // splash stops) and the splash's last frame read back to fade from (splash.rs)
    if let Some(Backend::Drm(d)) = state.backend.as_ref()
        && let Some((until, splash)) = d.first
    {
        let ready = crate::splash::shell_drawn(state);
        if !ready && Instant::now() < until {
            return;
        }
        let Some(Backend::Drm(d)) = state.backend.as_mut() else { return };
        d.first = None;
        if let Some(vt) = d.vt.as_mut() {
            vt.take();
        }
        if splash {
            std::thread::sleep(crate::splash::SETTLE);
            match crate::splash::Fade::new(&mut d.renderer) {
                Ok(f) => d.fade = Some(f),
                Err(e) => tracing::warn!("{e}"),
            }
        }
        tracing::info!("first frame: {}{}", if ready { "the shell drawn" } else { "the shell not drawn in time" }, if d.fade.is_some() { ", fading from the splash" } else { "" });
    }
    let t0 = Instant::now();
    let mut scene = crate::render::before_frame(state);
    let Some(Backend::Drm(d)) = state.backend.as_mut() else { return };
    // the splash fading, over everything
    if let Some(f) = d.fade.as_ref() {
        match f.element(&d.renderer) {
            Some(e) => scene.elements.insert(0, crate::render::OutputElement::Shell(e)),
            None => {
                d.fade = None;
                tracing::info!("splash faded");
            }
        }
    }
    let tracker = state.damage_tracker.as_mut().unwrap();
    // the frame as drawn, read back (TITAN_COMP_SCRIPT `grab=`, or /run/titan/comp.grab naming
    // where to save it): what partial redraws leave on the display
    let grab = state.grab.take().or_else(|| {
        let p = std::fs::read_to_string(GRAB_FLAG).ok()?;
        let _ = std::fs::remove_file(GRAB_FLAG);
        let p = p.trim();
        Some(if p.is_empty() { "/run/titan/comp-grab.png".to_string() } else { p.to_string() })
    });
    let output = state.output.clone().unwrap();
    let mut drawn = None;
    let queued = match d.surface.next_buffer() {
        Ok((mut dmabuf, age)) => {
            let result = d.renderer.bind(&mut dmabuf).map_err(|e| format!("bind: {e:?}")).and_then(|mut fb| {
                let r = crate::render::draw(&mut d.renderer, &mut fb, age as usize, &scene, tracker)
                    .map(|r| (r.damage.cloned(), r.sync, r.states))
                    .map_err(|e| format!("render: {e}"));
                if let Some(path) = grab.as_deref() {
                    match crate::render::grab_frame(&mut d.renderer, &fb, &output, path) {
                        Ok(()) => tracing::info!("grab {path} (age {age})"),
                        Err(e) => tracing::warn!("grab {path}: {e}"),
                    }
                }
                r
            });
            match result {
                Ok((Some(damage), sync, states)) => match d.surface.queue_buffer(Some(sync), Some(damage), ()) {
                    Ok(()) => {
                        drawn = Some(states);
                        true
                    }
                    Err(e) => {
                        tracing::warn!("queue: {e:?}");
                        false
                    }
                },
                Ok((None, _, _)) => false,
                Err(e) => {
                    tracing::warn!("{e}");
                    false
                }
            }
        }
        Err(e) => {
            tracing::warn!("next buffer: {e:?}");
            false
        }
    };
    let render_us = t0.elapsed().as_micros() as u64;
    if let Some(states) = drawn {
        let fb = crate::render::take_feedback(state, &states);
        if let Some(Backend::Drm(d)) = state.backend.as_mut() {
            d.feedback = Some(fb);
        }
    }
    let Some(Backend::Drm(d)) = state.backend.as_mut() else { return };
    if queued {
        if d.dark {
            d.dark = false;
            tracing::info!("display on");
        }
        d.pending = true;
        if state.stats.finish {
            let _ = d.renderer.with_context(|gl| unsafe { gl.Finish() });
        }
        state.stats.frames += 1;
        state.stats.render_us += render_us;
        state.stats.render_max_us = state.stats.render_max_us.max(render_us);
    } else {
        state.stats.idle += 1;
    }
    crate::render::after_frame(state);
    if !queued {
        // nothing new on screen: look again a frame later only while clients still commit (one
        // may be drawing what hasn't shown yet) or the switcher moves
        let Some(Backend::Drm(d)) = state.backend.as_mut() else { return };
        let busy = state.switcher.visible() || state.commit_count != d.last_commits;
        d.last_commits = state.commit_count;
        if busy {
            let _ = state.handle.insert_source(Timer::from_duration(Duration::from_millis(16)), |_, _, state| {
                schedule(state);
                TimeoutAction::Drop
            });
        }
    } else if let Some(Backend::Drm(d)) = state.backend.as_mut() {
        d.last_commits = state.commit_count;
    }
}

/// The GPU's render node, for clients to allocate on: the EGL display's if it has one, else the
/// first /dev/dri/renderD* (TITAN_COMP_RENDER_NODE). On the phone the display (mediatek-drm,
/// card0) has none: Mesa's kmsro pairs it with Panfrost's renderD128. Offered card0, a client's
/// Mesa allocates linear scanout buffers on the display device, slow for the GPU to draw into
/// and to read back as textures.
pub fn render_node(display: &EGLDisplay) -> Option<DrmNode> {
    if let Some(n) = EGLDevice::device_for_display(display).ok().and_then(|d| d.try_get_render_node().ok().flatten())
        && n.ty() == NodeType::Render
    {
        return Some(n);
    }
    let path = std::env::var("TITAN_COMP_RENDER_NODE").ok().or_else(|| {
        let mut nodes: Vec<String> = std::fs::read_dir("/dev/dri")
            .ok()?
            .flatten()
            .map(|e| e.path().to_string_lossy().to_string())
            .filter(|p| p.contains("renderD"))
            .collect();
        nodes.sort();
        nodes.into_iter().next()
    })?;
    DrmNode::from_path(&path).ok()
}
