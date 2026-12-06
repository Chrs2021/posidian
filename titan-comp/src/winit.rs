//! Milestone 0's backend: a window in the host compositor (Smithay's winit backend, GLES).
//!
//! Each redraw composites the space (windows, their popups, the layer surfaces) with damage
//! tracking. A frame with damage is submitted, which waits for the host's frame (60 Hz); one
//! without looks again 5 ms later. Stats (render.rs) each second: frames, the composite's CPU
//! time, the swap (with TITAN_COMP_FINISH=1 a glFinish after it: then the GPU's time too), and
//! client commits.
use std::time::{Duration, Instant};

use smithay::{
    backend::{
        renderer::{
            ImportDma, damage::OutputDamageTracker, gles::GlesRenderer,
        },
        winit::{self, WinitEvent},
    },
    desktop::layer_map_for_output,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{
            EventLoop, LoopHandle,
            timer::{TimeoutAction, Timer},
        },
        winit::{dpi::LogicalSize, window::WindowAttributes},
    },
    utils::Transform,
    wayland::dmabuf::{DmabufFeedbackBuilder, DmabufState},
};

use crate::{Comp, state::Backend};

pub fn init_winit(event_loop: &mut EventLoop<'static, Comp>, state: &mut Comp) -> Result<(), Box<dyn std::error::Error>> {
    // TITAN_COMP_SIZE=WxH (default the phone's area under Weston's panel)
    let (w, h) = std::env::var("TITAN_COMP_SIZE")
        .ok()
        .and_then(|v| v.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))))
        .unwrap_or((720.0, 688.0));
    let attributes = WindowAttributes::default()
        .with_surface_size(LogicalSize::new(w, h))
        .with_title("titan-comp")
        .with_visible(true);
    let (mut backend, winit) = winit::init_from_attributes::<GlesRenderer>(attributes)?;

    let mode = Mode { size: backend.window_size(), refresh: 60_000 };
    let output = Output::new(
        "nested".to_string(),
        PhysicalProperties {
            size: (56, 56).into(), // the panel's millimetres
            subpixel: Subpixel::Unknown,
            make: "Titan Pocket".into(),
            model: "titan-comp nested".into(),
            serial_number: "0".into(),
        },
    );
    let _global = output.create_global::<Comp>(&state.display_handle);
    // the winit backend draws upside down (GL's origin); Flipped180 puts it right
    output.change_current_state(Some(mode), Some(Transform::Flipped180), None, Some((0, 0).into()));
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));
    state.output = Some(output.clone());

    // linux-dmabuf, so GTK renders with GL (Mesa needs v4 feedback or wl_drm)
    let formats = backend.renderer().dmabuf_formats();
    let formats = crate::render::client_formats(formats);
    let node = crate::drm::render_node(backend.renderer().egl_context().display());
    let mut dmabuf_state = DmabufState::new();
    let global = match node.and_then(|n| DmabufFeedbackBuilder::new(n.dev_id(), formats.clone()).build().ok()) {
        Some(feedback) => {
            tracing::info!("dmabuf v4 on render node {:?}", node);
            dmabuf_state.create_global_with_default_feedback::<Comp>(&state.display_handle, &feedback)
        }
        None => {
            tracing::warn!("no render node: dmabuf v3");
            dmabuf_state.create_global::<Comp>(&state.display_handle, formats)
        }
    };
    state.dmabuf_state = Some((dmabuf_state, global));

    state.damage_tracker = Some(OutputDamageTracker::from_output(&output));
    state.backend = Some(Backend::Winit(backend));

    let handle = event_loop.handle();
    event_loop.handle().insert_source(winit, move |event, _, state| match event {
        WinitEvent::Resized { size, .. } => {
            let output = state.output.clone().unwrap();
            output.change_current_state(Some(Mode { size, refresh: 60_000 }), None, None, None);
            layer_map_for_output(&output).arrange();
            state.place_windows();
            tracing::info!("output {}x{}", size.w, size.h);
        }
        WinitEvent::Input(event) => state.process_input_event(event),
        WinitEvent::Redraw => redraw(state, &handle),
        WinitEvent::CloseRequested => state.loop_signal.stop(),
        _ => {}
    })?;
    state.request_redraw();
    Ok(())
}

fn redraw(state: &mut Comp, handle: &LoopHandle<'static, Comp>) {
    if state.screen.off {
        // dark: no frames (screen.rs); look again later
        let _ = handle.insert_source(Timer::from_duration(Duration::from_millis(100)), |_, _, state| {
            state.request_redraw();
            TimeoutAction::Drop
        });
        return;
    }
    let mut submitted = false;
    let mut presented = None;
    {
        let t0 = Instant::now();
        let scene = crate::render::before_frame(state);
        let Some(Backend::Winit(backend)) = state.backend.as_mut() else { return };
        let tracker = state.damage_tracker.as_mut().unwrap();
        // the buffer's age can be asked only with the window's surface current (else
        // EGL_BAD_SURFACE): offscreen passes (the switcher's, a screenshot's) and client buffer
        // imports leave the context on no surface; then the frame is drawn whole (age 0)
        // imports leave the context on no surface: made current again first, so partial redraws
        // run nested too, as on the display (always drawing whole hid their bugs)
        let surface: *const smithay::backend::egl::EGLSurface = backend.egl_surface();
        // SAFETY: the surface is the backend's own, alive for this call; only the context is mutated
        let _ = unsafe { backend.renderer().egl_context().make_current_with_surface(&*surface) };
        let age = if backend.egl_surface().is_current() { backend.buffer_age().unwrap_or(0) } else { 0 };
        let output = state.output.clone().unwrap();
        let grab = state.grab.take();
        let mut states = None;
        let damage = match backend.bind() {
            Ok((renderer, mut fb)) => {
                let result = crate::render::draw(renderer, &mut fb, age, &scene, tracker);
                if let Some(path) = grab {
                    match crate::render::grab_frame(renderer, &fb, &output, &path) {
                        Ok(()) => tracing::info!("grab {path} (age {age})"),
                        Err(e) => tracing::warn!("grab {path}: {e}"),
                    }
                }
                match result {
                    Ok(r) => {
                        states = Some(r.states);
                        r.damage.cloned()
                    }
                    Err(e) => {
                        tracing::warn!("render: {e}");
                        None
                    }
                }
            }
            Err(e) => {
                tracing::warn!("bind: {e:?}");
                None
            }
        };
        let render_us = t0.elapsed().as_micros() as u64;
        if let Some(damage) = damage {
            // a grab's readback leaves the context on no surface: current again, or the swap fails
            let _ = unsafe { backend.renderer().egl_context().make_current_with_surface(&*surface) };
            let t1 = Instant::now();
            match backend.submit(Some(&damage)) {
                Ok(()) => {
                    submitted = true;
                    presented = states;
                }
                Err(e) => tracing::warn!("submit: {e:?}"),
            }
            // the GPU's time too (TITAN_COMP_FINISH): after the swap, since with_context leaves
            // the context on no surface and a swap then fails (EGL_BAD_SURFACE)
            if state.stats.finish {
                let _ = backend.renderer().with_context(|gl| unsafe { gl.Finish() });
            }
            state.stats.frames += 1;
            state.stats.render_us += render_us;
            state.stats.render_max_us = state.stats.render_max_us.max(render_us);
            state.stats.swap_us += t1.elapsed().as_micros() as u64;
        } else {
            state.stats.idle += 1;
        }
    }
    // nested, the swap waits for the host's frame: on screen as good as now
    if let Some(states) = presented {
        let mut fb = crate::render::take_feedback(state, &states);
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        crate::render::presented(&mut fb, state.output.as_ref().unwrap(), seq);
    }
    crate::render::after_frame(state);

    if submitted {
        // the swap waited for the host's frame: draw again at once
        state.request_redraw();
    } else {
        let _ = handle.insert_source(Timer::from_duration(Duration::from_millis(5)), |_, _, state| {
            state.request_redraw();
            TimeoutAction::Drop
        });
    }
}
