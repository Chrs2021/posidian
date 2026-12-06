//! What both backends share: the per-second stats, the frame callbacks and cleanup after a
//! frame, the switcher's elements and a screenshot taken of the next frame.
use std::time::{Duration, Instant};

use smithay::{
    backend::renderer::{damage::OutputDamageTracker, gles::GlesRenderer},
    reexports::calloop::{
        EventLoop,
        timer::{TimeoutAction, Timer},
    },
    desktop::{Space, Window, layer_map_for_output},
    output::Output,
    utils::{Logical, Point, Rectangle},
    wayland::compositor::{RectangleKind, SurfaceAttributes, with_states},
};

use smithay::{
    backend::renderer::{
        Renderer,
        element::{Element, Id, surface::WaylandSurfaceRenderElement},
        gles::GlesTexture,
        utils::with_renderer_surface_state,
    },
    desktop::space::SpaceRenderElements,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    wayland::compositor::{TraversalAction, with_surface_tree_downward},
};

use crate::{Comp, switcher::ShellElement};

#[derive(Debug)]
pub struct Stats {
    pub enabled: bool,
    pub finish: bool,
    pub frames: u32,
    pub idle: u32,
    pub render_us: u64,
    pub render_max_us: u64,
    pub swap_us: u64,
    pub commits: u64,
    /// windows, and how many were hidden (no frames asked), at the last frame
    pub windows: usize,
    pub hidden: usize,
    /// Home in the last frame: its buffer's size, and its place among the frame's elements (front
    /// first) against the first window's ("no buffer", "not drawn")
    pub home: String,
    pub since: Instant,
}

impl Default for Stats {
    fn default() -> Self {
        Stats {
            enabled: std::env::var("TITAN_COMP_STATS").map_or(true, |v| v != "0"),
            finish: std::env::var("TITAN_COMP_FINISH").is_ok_and(|v| v == "1"),
            frames: 0,
            idle: 0,
            render_us: 0,
            render_max_us: 0,
            swap_us: 0,
            commits: 0,
            windows: 0,
            hidden: 0,
            home: String::new(),
            since: Instant::now(),
        }
    }
}

impl Stats {
    pub fn due(&self) -> bool {
        self.since.elapsed() >= Duration::from_secs(1)
    }

    pub fn tick(&mut self) {
        let dt = self.since.elapsed();
        if dt < Duration::from_secs(1) {
            return;
        }
        if self.enabled && (self.frames > 0 || self.commits > 0) {
            let n = self.frames.max(1) as u64;
            tracing::info!(
                "{:.1} fps, composite {:.2} ms mean {:.2} max{}, swap {:.2} ms, {} client commits, {} idle looks, {}/{} windows hidden{}",
                self.frames as f64 / dt.as_secs_f64(),
                self.render_us as f64 / n as f64 / 1000.0,
                self.render_max_us as f64 / 1000.0,
                if self.finish { " (GPU finished)" } else { "" },
                self.swap_us as f64 / n as f64 / 1000.0,
                self.commits,
                self.idle,
                self.hidden,
                self.windows,
                if self.home.is_empty() { String::new() } else { format!(", home {}", self.home) },
            );
        }
        let (enabled, finish) = (self.enabled, self.finish);
        *self = Stats { enabled, finish, ..Default::default() };
    }
}

/// TITAN_COMP_DEMO=switcher opens the switcher 4 s after start; TITAN_COMP_SCRIPT="SECONDS:STEP;..."
/// runs steps at those times, for screenshots without a finger: the switcher's
/// (switcher_script), `shot=PATH.png` (the next frame, drawn whole), `key=CODE[+CODE...]` (evdev keys
/// pressed in order, released in reverse), `drag=X0,Y0,X1,Y1[,MS[,HOLD_MS[,JITTER[,PRE_MS]]]]` (a
/// finger, through the edge gesture as a real one; held and shaking at the end if asked, and
/// first held PRE_MS where it lands: a hold, then a drag), `shell=LINE` (a line as from the shell)
/// and `quit`
pub fn install_scripts(event_loop: &mut EventLoop<'static, Comp>) -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var("TITAN_COMP_DEMO").is_ok_and(|v| v == "switcher") {
        event_loop.handle().insert_source(Timer::from_duration(Duration::from_secs(4)), |_, _, state| {
            state.switcher_demo_open();
            TimeoutAction::Drop
        })?;
    }
    // TITAN_COMP_SCRIPT="SECONDS:STEP;...": steps at those times after start, for screenshots
    // without a finger: the switcher's (switcher_script), `shot=PATH.png` (the next frame,
    // drawn whole) and `quit`
    if let Ok(script) = std::env::var("TITAN_COMP_SCRIPT") {
        for item in script.split(';').map(str::trim).filter(|x| !x.is_empty()) {
            let Some((t, step)) = item.split_once(':') else { continue };
            let Ok(t) = t.trim().parse::<f64>() else { continue };
            let step = step.trim().to_string();
            event_loop.handle().insert_source(Timer::from_duration(Duration::from_secs_f64(t)), move |_, _, state| {
                tracing::info!("script: {step}");
                if let Some(path) = step.strip_prefix("shot=") {
                    state.shot = Some(path.to_string());
                } else if let Some(path) = step.strip_prefix("grab=") {
                    state.grab = Some(path.to_string());
                } else if step == "quit" {
                    state.loop_signal.stop();
                } else if let Some(line) = step.strip_prefix("shell=") {
                    // a line as from the shell (android show, launch ...)
                    state.shell_command(line);
                } else if let Some(code) = step.strip_prefix("key=") {
                    let codes: Vec<u32> = code.split('+').filter_map(|c| c.trim().parse().ok()).collect();
                    state.script_key(if codes.is_empty() { &[57] } else { &codes });
                } else if let Some(args) = step.strip_prefix("drag=") {
                    // a finger from (x0, y0) to (x1, y1) over ms (default 300), 12 steps
                    let v: Vec<f64> = args.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    // then held hold_ms (default 0) at the end, shaking ±jitter px at 8 Hz (a
                    // tremor), then lifted
                    if v.len() >= 4 {
                        let ms = v.get(4).copied().unwrap_or(300.0);
                        let hold = v.get(5).copied().unwrap_or(0.0);
                        let jitter = v.get(6).copied().unwrap_or(0.0);
                        let pre = v.get(7).copied().unwrap_or(0.0);
                        let mut pts: Vec<(f64, u8, Point<f64, Logical>)> = vec![(0.0, 0, Point::from((v[0], v[1])))];
                        let mut t = 0.0;
                        while t < pre {
                            t += 16.0;
                            let j = jitter * (t / 1000.0 * 8.0 * std::f64::consts::TAU).sin();
                            pts.push((t, 1, Point::from((v[0] + j * 0.3, v[1] + j))));
                        }
                        for i in 1..=12u32 {
                            let k = i as f64 / 12.0;
                            pts.push((pre + ms * k, 1, Point::from((v[0] + (v[2] - v[0]) * k, v[1] + (v[3] - v[1]) * k))));
                        }
                        let mut t = 0.0;
                        while t < hold {
                            t += 16.0;
                            let j = jitter * (t / 1000.0 * 8.0 * std::f64::consts::TAU).sin();
                            pts.push((pre + ms + t, 1, Point::from((v[2] + j * 0.3, v[3] + j))));
                        }
                        let last = pts.last().map(|p| p.2).unwrap();
                        pts.push((pre + ms + hold + 20.0, 2, last));
                        for (at, phase, pos) in pts {
                            let _ = state.handle.insert_source(Timer::from_duration(Duration::from_secs_f64(at / 1000.0)), move |_, _, state| {
                                state.script_touch(phase, pos);
                                TimeoutAction::Drop
                            });
                        }
                    }
                } else {
                    state.switcher_script(&step);
                }
                state.request_redraw();
                TimeoutAction::Drop
            })?;
        }
    }
    Ok(())
}

smithay::backend::renderer::element::render_elements! {
    /// everything a frame draws, front to back
    pub OutputElement<=GlesRenderer>;
    Space=SpaceRenderElements<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>,
    Shell=ShellElement,
    Blur=crate::blur::BlurElement,
}

/// What a frame shows, front to back: the shell's elements (the switcher's bubbles, the falling
/// lock screen) over the space (windows and layer surfaces, a frosted surface with its blur
/// just under it: blur.rs); locked, the lock screen alone (lock.rs)
pub struct Scene {
    pub elements: Vec<OutputElement>,
}

/// The dmabuf formats offered to clients. TITAN_COMP_DMABUF_MODS=linear|tiled|afbc keeps only
/// LINEAR, ARM's 16x16 u-interleaved, or AFBC modifiers (experiments)
pub fn client_formats(formats: smithay::backend::allocator::format::FormatSet) -> smithay::backend::allocator::format::FormatSet {
    use smithay::backend::allocator::Modifier;
    let Ok(keep) = std::env::var("TITAN_COMP_DMABUF_MODS") else { return formats };
    let kept: Vec<_> = formats
        .iter()
        .filter(|f| {
            let m: u64 = f.modifier.into();
            match keep.as_str() {
                "linear" => f.modifier == Modifier::Linear,
                "tiled" => m == 0x0810_0000_0000_0001,
                "afbc" => m >> 56 == 0x08 && (m >> 52) & 0xf == 0,
                _ => true,
            }
        })
        .copied()
        .collect();
    tracing::info!("dmabuf formats for clients: {} of {} ({keep})", kept.len(), formats.iter().count());
    kept.into_iter().collect()
}

/// Draw the scene
pub fn draw<'a>(
    renderer: &mut GlesRenderer,
    fb: &mut smithay::backend::renderer::gles::GlesTarget<'_>,
    age: usize,
    scene: &'a Scene,
    tracker: &'a mut OutputDamageTracker,
) -> Result<smithay::backend::renderer::damage::RenderOutputResult<'a>, String> {
    // TITAN_COMP_FULL_REDRAW=1: every frame drawn whole (age 0), to tell damage bugs from others
    static FULL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let age = if *FULL.get_or_init(|| std::env::var("TITAN_COMP_FULL_REDRAW").is_ok_and(|v| v == "1")) { 0 } else { age };
    tracker.render_output(renderer, fb, age, &scene.elements, [0.0, 0.0, 0.0, 1.0]).map_err(|e| format!("{e:?}"))
}

impl Comp {
    /// the frosted layer surfaces' blurs, each with the ids of its surface's elements
    fn blur_elements(&mut self, renderer: &mut GlesRenderer, output: &Output) -> Vec<(Vec<Id>, crate::blur::BlurElement)> {
        let names = crate::blur::namespaces();
        let origin = self.space.output_geometry(output).map(|g| g.loc).unwrap_or_default();
        let targets: Vec<(WlSurface, Rectangle<i32, Logical>)> = {
            let map = layer_map_for_output(output);
            map.layers()
                .filter(|l| names.iter().any(|n| n == l.namespace()))
                .filter_map(|l| map.layer_geometry(l).map(|g| (l.wl_surface().clone(), Rectangle::new(g.loc + origin, g.size))))
                .collect()
        };
        self.blur.frame(!targets.is_empty());
        let ctx = renderer.context_id();
        let mut out = Vec::new();
        for (surface, geo) in targets {
            let found = with_renderer_surface_state(&surface, |s| (s.texture::<GlesTexture>(ctx.clone()).cloned(), s.buffer_transform()));
            let Some((Some(tex), transform)) = found else { continue };
            let mut ids = Vec::new();
            with_surface_tree_downward(
                &surface,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |s, _, _| ids.push(Id::from_wayland_resource(s)),
                |_, _, _| true,
            );
            if let Some(b) = self.blur.element(renderer, tex, geo.to_physical(1), transform) {
                out.push((ids, b));
            }
        }
        out
    }
}

/// Before a frame: what it shows (the switcher's bubbles, the space with its blurs, or the lock
/// screen), and a screenshot if one is due (the same scene drawn into a texture of its own and
/// read back: reading the output's buffer would disturb it)
pub fn before_frame(state: &mut Comp) -> Scene {
    // the worlds' windows and fades (world.rs)
    state.world_tick();
    let output = state.output.clone().unwrap();
    let mut backend = state.backend.take().unwrap();
    let mut shell = if state.lock.locked() { Vec::new() } else { state.switcher_elements(backend.renderer()) };
    let only = state.lock_elements(backend.renderer(), &mut shell);
    let mut elements: Vec<OutputElement> = shell.into_iter().map(OutputElement::Shell).collect();
    if !only {
        let renderer = backend.renderer();
        let space = smithay::desktop::space::space_render_elements(renderer, [&state.space], &output, 1.0).unwrap_or_default();
        let mut space: Vec<OutputElement> = space.into_iter().map(OutputElement::Space).collect();
        // a full-screen app on top: the bar isn't drawn (fullscreen.rs)
        if state.bar_log() {
            let mut bar = Vec::new();
            for l in layer_map_for_output(&output).layers().filter(|l| l.namespace() == crate::fullscreen::BAR) {
                with_surface_tree_downward(
                    l.wl_surface(),
                    (),
                    |_, _, _| TraversalAction::DoChildren(()),
                    |s, _, _| bar.push(Id::from_wayland_resource(s)),
                    |_, _, _| true,
                );
            }
            space.retain(|e| !bar.contains(e.id()));
        }
        // each blur just under its surface (behind its last element, front to back)
        for (ids, blur) in state.blur_elements(renderer, &output) {
            if let Some(i) = space.iter().rposition(|e| ids.contains(e.id())) {
                space.insert(i + 1, OutputElement::Blur(blur));
            }
        }
        // the left edge's swipe: the app grey, with Home just behind it (edge.rs)
        state.edge_scene(renderer, &mut space);
        // an app growing out of its Home tile (launch.rs), and apps shrinking back onto Home
        // (close.rs): over Home, under the overlay layer
        let mut anims: Vec<_> = state.close_elements(renderer);
        anims.extend(state.launch_element(renderer));
        anims.extend(state.handover_elements(renderer));
        if !anims.is_empty() {
            let mut over = Vec::new();
            for l in layer_map_for_output(&output).layers_on(smithay::wayland::shell::wlr_layer::Layer::Overlay) {
                with_surface_tree_downward(
                    l.wl_surface(),
                    (),
                    |_, _, _| TraversalAction::DoChildren(()),
                    |s, _, _| over.push(Id::from_wayland_resource(s)),
                    |_, _, _| true,
                );
            }
            let at = space.iter().rposition(|e| over.contains(e.id())).map_or(0, |i| i + 1);
            for el in anims.into_iter().rev() {
                space.insert(at, OutputElement::Shell(el));
            }
        }
        // a world over everything, at its fade (world.rs)
        state.world_scene(renderer, &mut space);
        if state.stats.due() {
            state.stats.home = home_report(&output, &state.space, &space);
        }
        elements.extend(space);
    }
    let scene = Scene { elements };
    if let Some(path) = state.shot.take() {
        // what the shot shows (debugging the layers): each layer surface, where, on which layer
        {
            let map = layer_map_for_output(&output); // one lock: it isn't reentrant
            for l in map.layers() {
                tracing::debug!("shot: layer {:?} {:?} at {:?}", l.namespace(), l.layer(), map.layer_geometry(l));
            }
        }
        let size = output.current_mode().map(|m| m.size).unwrap_or_default();
        match save_shot(backend.renderer(), &output, &scene, size, &path) {
            Ok(()) => tracing::info!("screenshot {path}"),
            Err(e) => tracing::warn!("screenshot {path}: {e}"),
        }
    }
    state.backend = Some(backend);
    scene
}

/// a window's opaque area in the space: its surface's opaque region (none if any part of it is
/// cut out: then it isn't relied on), where the window is
fn opaque_area(space: &Space<Window>, w: &Window) -> Vec<Rectangle<i32, Logical>> {
    let Some(t) = w.toplevel() else { return Vec::new() };
    let Some(loc) = space.element_location(w) else { return Vec::new() };
    let origin = loc - w.geometry().loc;
    let region = with_states(t.wl_surface(), |s| s.cached_state.get::<SurfaceAttributes>().current().opaque_region.clone());
    let Some(region) = region else { return Vec::new() };
    if region.rects.iter().any(|(k, _)| matches!(k, RectangleKind::Subtract)) {
        return Vec::new();
    }
    region.rects.iter().map(|(_, r)| Rectangle::new(r.loc + origin, r.size)).collect()
}

/// Home in a frame (for the stats line): no surface, no buffer, or its buffer's size and its
/// element's place (front first) against the top window's
fn home_report(output: &smithay::output::Output, space: &smithay::desktop::Space<Window>, elements: &[OutputElement]) -> String {
    use smithay::backend::renderer::element::Element;
    let map = layer_map_for_output(output);
    let Some(home) = map.layers().find(|l| l.namespace() == "titan-home").cloned() else { return "none".into() };
    drop(map);
    let size = with_renderer_surface_state(home.wl_surface(), |s| s.buffer_size()).flatten();
    let at = elements.iter().position(|e| *e.id() == Id::from_wayland_resource(home.wl_surface()));
    let top = space.elements().last().and_then(|w| w.toplevel().map(|t| Id::from_wayland_resource(t.wl_surface())));
    let win = top.and_then(|id| elements.iter().position(|e| *e.id() == id));
    format!(
        "{} at {} (top window at {})",
        size.map_or("no buffer".into(), |s| format!("{}x{}", s.w, s.h)),
        at.map_or("-".into(), |i| i.to_string()),
        win.map_or("-".into(), |i| i.to_string())
    )
}

/// the windows (bottom to top in the space) whose whole area one opaque window above covers
pub fn hidden_windows(space: &Space<Window>) -> Vec<Window> {
    let ws: Vec<Window> = space.elements().cloned().collect();
    let opaque: Vec<Vec<Rectangle<i32, Logical>>> = ws.iter().map(|w| opaque_area(space, w)).collect();
    let mut hidden = Vec::new();
    for (i, w) in ws.iter().enumerate() {
        let Some(geo) = space.element_geometry(w) else { continue };
        if opaque[i + 1..].iter().flatten().any(|r| r.contains_rect(geo)) {
            hidden.push(w.clone());
        }
    }
    hidden
}

/// Frame callbacks to windows (with their popups), layer surfaces and the lock screen: locked,
/// only the lock screen; a window an opaque one above covers whole isn't asked (it would draw
/// what no one sees; the switcher shows them all: then all are; TITAN_COMP_HIDE=0 asks them all,
/// to compare). Returns how many windows were left out.
pub fn send_frames(state: &mut Comp, throttle: Option<Duration>) -> usize {
    let output = state.output.clone().unwrap();
    let now = state.start_time.elapsed();
    let hide = std::env::var("TITAN_COMP_HIDE").map_or(true, |v| v != "0");
    let hidden = if state.switcher.visible() || !hide { Vec::new() } else { hidden_windows(&state.space) };
    let locked = state.lock.locked();
    for w in state.space.elements() {
        if !locked && !hidden.contains(w) {
            w.send_frame(&output, now, throttle, |_, _| Some(output.clone()));
        }
    }
    if !locked {
        for l in layer_map_for_output(&output).layers() {
            l.send_frame(&output, now, throttle, |_, _| Some(output.clone()));
        }
    }
    state.lock_frame_done(&output, now);
    hidden.len()
}

/// The presentation feedback of what a frame drew (windows with their popups, layer surfaces),
/// for wp_presentation: given `presented` when the frame is on screen
pub fn take_feedback(
    state: &Comp,
    states: &smithay::backend::renderer::element::RenderElementStates,
) -> smithay::desktop::utils::OutputPresentationFeedback {
    use smithay::desktop::utils::{OutputPresentationFeedback, surface_presentation_feedback_flags_from_states};
    let output = state.output.as_ref().unwrap();
    let mut fb = OutputPresentationFeedback::new(output);
    for w in state.space.elements() {
        w.take_presentation_feedback(&mut fb, |_, _| Some(output.clone()), |s, _| surface_presentation_feedback_flags_from_states(s, None, states));
    }
    for l in layer_map_for_output(output).layers() {
        l.take_presentation_feedback(&mut fb, |_, _| Some(output.clone()), |s, _| surface_presentation_feedback_flags_from_states(s, None, states));
    }
    fb
}

/// A frame's feedback: on screen now (`seq` counts the frames)
pub fn presented(fb: &mut smithay::desktop::utils::OutputPresentationFeedback, output: &Output, seq: u64) {
    use smithay::{
        reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
        utils::{Clock, Monotonic},
        wayland::presentation::Refresh,
    };
    let refresh = output
        .current_mode()
        .map(|m| Refresh::fixed(Duration::from_secs_f64(1000.0 / m.refresh.max(1) as f64)))
        .unwrap_or(Refresh::Unknown);
    fb.presented::<_, Monotonic>(Clock::<Monotonic>::new().now(), refresh, seq, Kind::Vsync);
}

/// After a frame: frame callbacks, cleanup, the clients flushed, the stats
pub fn after_frame(state: &mut Comp) {
    let output = state.output.clone().unwrap();
    let hidden = send_frames(state, Some(Duration::from_millis(16)));
    state.space.refresh();
    state.popups.cleanup();
    layer_map_for_output(&output).cleanup();
    let _ = state.display_handle.flush_clients();
    if state.stats.due() {
        state.stats.hidden = hidden;
        state.stats.windows = state.space.elements().count();
    }
    state.stats.tick();
}

/// The scene drawn into an offscreen texture and read back from the GPU, as an RGB PNG
fn save_shot(
    renderer: &mut GlesRenderer,
    output: &Output,
    scene: &Scene,
    size: smithay::utils::Size<i32, smithay::utils::Physical>,
    path: &str,
) -> Result<(), String> {
    use smithay::backend::{
        allocator::Fourcc,
        renderer::{Bind, Offscreen, gles::GlesTexture},
    };
    let mut tex: GlesTexture =
        renderer.create_buffer(Fourcc::Abgr8888, (size.w, size.h).into()).map_err(|e| format!("{e:?}"))?;
    let mut fb = renderer.bind(&mut tex).map_err(|e| format!("{e:?}"))?;
    let mut tracker = OutputDamageTracker::from_output(output);
    draw(renderer, &mut fb, 0, scene, &mut tracker)?;
    write_png(renderer, &fb, output, size, path)
}

/// The output's frame as drawn (partial redraws and all), read back from its buffer as an RGB
/// PNG: after a frame, before it's queued (TITAN_COMP_SCRIPT `grab=`, /run/titan/comp.grab)
pub fn grab_frame(
    renderer: &mut GlesRenderer,
    fb: &smithay::backend::renderer::gles::GlesTarget<'_>,
    output: &Output,
    path: &str,
) -> Result<(), String> {
    let size = output.current_mode().map(|m| m.size).unwrap_or_default();
    write_png(renderer, fb, output, size, path)
}

/// A framebuffer read back as an RGB PNG
fn write_png(
    renderer: &mut GlesRenderer,
    fb: &smithay::backend::renderer::gles::GlesTarget<'_>,
    output: &Output,
    size: smithay::utils::Size<i32, smithay::utils::Physical>,
    path: &str,
) -> Result<(), String> {
    use smithay::backend::{allocator::Fourcc, renderer::{ExportMem, TextureMapping}};
    let (w, h) = (size.w as usize, size.h as usize);
    let region = smithay::utils::Rectangle::from_size((size.w, size.h).into());
    let mapping = renderer.copy_framebuffer(fb, region, Fourcc::Abgr8888).map_err(|e| format!("{e:?}"))?;
    // the readback's rows run bottom up when the mapping says flipped; the nested output is drawn
    // flipped already (Flipped180, for GL's origin), the display's isn't (Normal)
    let flipped = mapping.flipped() != (output.current_transform() == smithay::utils::Transform::Normal);
    let data = renderer.map_texture(&mapping).map_err(|e| format!("{e:?}"))?;
    let mut rgb = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        let r = if flipped { h - 1 - row } else { row };
        for px in data[r * w * 4..(r + 1) * w * 4].chunks_exact(4) {
            rgb.extend_from_slice(&px[..3]);
        }
    }
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().and_then(|mut wr| wr.write_image_data(&rgb)).map_err(|e| e.to_string())
}
