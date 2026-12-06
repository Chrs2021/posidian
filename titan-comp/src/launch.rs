//! An app opening from Home (the shell's tile): the second half of the transition.
//!
//! The shell floats the tile up to the middle of the screen, enlarged, and says where it hovers:
//! `launch ID X Y W H` (shell_ipc.rs). When that app is there (raised by `activate ID`, or a new
//! window of it has drawn its first frame) and the float has had FLOAT_MS, its frame grows out of
//! the tile: drawn over Home (just under the overlay layer: the top bar, the power menu), from
//! the tile's rounded square to the window's area over EXPAND_MS, easing out, its corners going
//! from the tile's radius to square, the app's content cropped to the growing shape and fading in
//! over the first quarter. Then the shell is told `expanded ID` and takes Home away at once; the
//! last frame stays until Home is gone (HOLD_MAX at most), so nothing of Home flashes. A launch
//! that no window answers within FORGET is dropped.

use std::time::{Duration, Instant};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Color32F, Frame, Offscreen, Renderer,
            element::{
                AsRenderElements, Element, Id, Kind, RenderElement, surface::WaylandSurfaceRenderElement,
                texture::TextureRenderElement,
            },
            gles::{GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType, element::TextureShaderElement},
        },
    },
    desktop::{Window, layer_map_for_output},
    utils::{Buffer, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
};

use crate::{Comp, switcher::ShellElement};

const FLOAT_MS: f64 = 420.0; // the shell's float (it takes 380): the expand starts after
const EXPAND_MS: f64 = 340.0;
const HOLD_MAX: Duration = Duration::from_millis(400);
const FORGET: Duration = Duration::from_secs(12);
const TILE_RADIUS: f64 = 22.0 * 1.8; // the tile's corners, enlarged as it hovers

/// rounded corners on the app's frame: `uv0`..`uv1` its part of the texture, `size` its size and
/// `radius` its corners in px
const ROUND_SHADER: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

uniform vec2 uv0;
uniform vec2 uv1;
uniform vec2 size;
uniform float radius;
uniform float desat;

void main() {
    vec2 l = (v_coords - uv0) / (uv1 - uv0) * size;
    vec2 q = abs(l - size * 0.5) - (size * 0.5 - vec2(radius));
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    float m = clamp(0.5 - d, 0.0, 1.0);
    vec4 c = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    c.a = 1.0;
#endif
    // greyed toward its luma (edge.rs: an app slid off by the left edge)
    c.rgb = mix(c.rgb, vec3(dot(c.rgb, vec3(0.299, 0.587, 0.114))), desat);
    gl_FragColor = vec4(c.rgb, 1.0) * c.a * m * alpha;
#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        gl_FragColor = vec4(0.0, 0.2, 0.0, 0.2) + gl_FragColor * 0.8;
#endif
}
"#;

pub struct Pending {
    id: String,
    from: Rectangle<f64, Logical>,
    asked: Instant,
    window: Option<Window>,
    start: Option<Instant>,
    told: Option<Instant>,
    /// the shell's tile image (flip.rs): the icon turns over and the app comes from its back
    icon_path: Option<String>,
    icon: Option<(GlesTexture, Size<i32, Buffer>)>,
    /// `flipping` sent: Home's commit count then, and when
    flipping_told: Option<(u64, Instant)>,
}

#[derive(Default)]
pub struct Launch {
    pending: Option<Pending>,
    program: Option<GlesTexProgram>,
    flip_program: Option<GlesTexProgram>,
    snap: Option<(GlesTexture, Size<i32, Buffer>)>,
}

impl Launch {
    /// an app is growing out of its tile
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
}

fn ease_out(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}

/// the window drawn into a texture of its own at full size (close.rs too)
pub(crate) fn snapshot(renderer: &mut GlesRenderer, w: &Window, slot: &mut Option<(GlesTexture, Size<i32, Buffer>)>) -> Result<(), String> {
    let geo = w.geometry();
    let bsize: Size<i32, Buffer> = (geo.size.w.max(1), geo.size.h.max(1)).into();
    if slot.as_ref().is_none_or(|(_, s)| *s != bsize) {
        let tex: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, bsize).map_err(|e| format!("{e:?}"))?;
        *slot = Some((tex, bsize));
    }
    let loc: Point<i32, Physical> = (-geo.loc.x, -geo.loc.y).into();
    // a host's shown page over it (page.rs)
    let mut elements = crate::page::page_elements(renderer, w, loc, Scale::from(1.0));
    elements.extend(w.render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(renderer, loc, Scale::from(1.0), 1.0));
    if elements.is_empty() {
        return Err("nothing to draw".into());
    }
    let (tex, _) = slot.as_mut().unwrap();
    let mut fb = renderer.bind(tex).map_err(|e| format!("{e:?}"))?;
    let out = Size::from((bsize.w, bsize.h));
    let mut frame = renderer.render(&mut fb, out, Transform::Normal).map_err(|e| format!("{e:?}"))?;
    frame.clear(Color32F::new(0.0, 0.0, 0.0, 0.0), &[Rectangle::from_size(out)]).map_err(|e| format!("{e:?}"))?;
    for e in elements.iter().rev() {
        let dst = e.geometry(Scale::from(1.0));
        e.draw(&mut frame, e.src(), dst, &[Rectangle::from_size(dst.size)], &[], None).map_err(|e| format!("{e:?}"))?;
    }
    let _ = frame.finish().map_err(|e| format!("{e:?}"))?;
    Ok(())
}

/// the rounded-corner shader, greyed by `desat` (close.rs and edge.rs too)
pub(crate) fn round_program(renderer: &mut GlesRenderer) -> Result<GlesTexProgram, String> {
    let u = |n: &'static str, t| UniformName::new(n, t);
    renderer
        .compile_custom_texture_shader(
            ROUND_SHADER,
            &[
                u("uv0", UniformType::_2f),
                u("uv1", UniformType::_2f),
                u("size", UniformType::_2f),
                u("radius", UniformType::_1f),
                u("desat", UniformType::_1f),
            ],
        )
        .map_err(|e| format!("{e:?}"))
}

impl Comp {
    /// `launch ID X Y W H`: the shell's tile hovers there, waiting for that app
    pub fn launch_asked(&mut self, id: &str, from: Rectangle<f64, Logical>, icon_path: Option<String>) {
        self.launch.pending = Some(Pending {
            id: id.to_string(),
            from,
            asked: Instant::now(),
            window: None,
            start: None,
            told: None,
            icon_path,
            icon: None,
            flipping_told: None,
        });
    }

    /// a window is there (raised, or its first frame): the one the launch waits for?
    pub fn launch_window(&mut self, w: &Window, id_matches: bool) {
        if let Some(p) = self.launch.pending.as_mut()
            && p.window.is_none()
            && id_matches
        {
            p.window = Some(w.clone());
            self.request_redraw();
        }
    }

    pub fn launch_id(&self) -> Option<String> {
        self.launch.pending.as_ref().filter(|p| p.window.is_none()).map(|p| p.id.clone())
    }

    /// this frame's element of the transition (just under the overlay layer), if one runs
    pub fn launch_element(&mut self, renderer: &mut GlesRenderer) -> Option<ShellElement> {
        let p = self.launch.pending.as_ref()?;
        if p.window.is_none() {
            if p.asked.elapsed() > FORGET {
                self.launch.pending = None;
            }
            return None;
        }
        let w = p.window.clone().unwrap();
        if !w.alive() {
            self.launch.pending = None;
            return None;
        }
        // the float's time first
        if p.start.is_none() {
            if p.asked.elapsed().as_secs_f64() * 1000.0 < FLOAT_MS {
                self.request_redraw();
                return None;
            }
            self.launch.pending.as_mut().unwrap().start = Some(Instant::now());
        }
        // the tile's image: the launch flips (flip.rs)
        if let Some(p) = self.launch.pending.as_mut()
            && p.icon.is_none()
            && let Some(path) = p.icon_path.take()
        {
            p.icon = crate::flip::load_tile(renderer, &path);
        }
        let half = crate::flip::HALF_MS;
        let flips = self.launch.pending.as_ref().is_some_and(|p| p.icon.is_some());
        if flips && self.launch.flip_program.is_none() {
            match crate::flip::program(renderer) {
                Ok(pr) => self.launch.flip_program = Some(pr),
                Err(e) => tracing::warn!("flip shader: {e}"),
            }
        }
        let flips = flips && self.launch.flip_program.is_some();
        let p = self.launch.pending.as_ref().unwrap();
        let ms = p.start.unwrap().elapsed().as_secs_f64() * 1000.0;
        if flips && p.flipping_told.is_none() {
            // the shell's lifted tile goes: the card turning is the tile now
            let id = p.id.clone();
            self.launch.pending.as_mut().unwrap().flipping_told = Some((self.home_commits, Instant::now()));
            self.shell_event(&format!("flipping {id}"));
        }
        let p = self.launch.pending.as_ref().unwrap();
        if flips && let Some((at, when)) = p.flipping_told
            && self.home_commits < at + crate::flip::HANDOVER_COMMITS
            && when.elapsed() < crate::flip::HANDOVER_MAX
        {
            // the icon flat over the shell's tile until Home is drawn without it (else it shows
            // behind the card as it turns); the flip's clock starts after
            self.launch.pending.as_mut().unwrap().start = Some(Instant::now());
            self.request_redraw();
            let p = self.launch.pending.as_ref().unwrap();
            let (tex, tsize) = p.icon.clone()?;
            return Some(crate::flip::face(renderer, self.launch.flip_program.as_ref().unwrap(), &tex, tsize, true, crate::flip::arr(p.from), 0.0, 0.0, 0.0, 1.0));
        }
        if flips && ms < 2.0 * half {
            // the whole flip where the tile hovers, its size: the icon turning away, then the app
            // coming round from its back
            let (second, angle) = crate::flip::phase(ms / (2.0 * half));
            let from = crate::flip::arr(p.from);
            let face = if second {
                if let Err(err) = snapshot(renderer, &w, &mut self.launch.snap) {
                    tracing::warn!("launch: {err}");
                }
                self.launch.snap.clone()
            } else {
                p.icon.clone()
            };
            self.request_redraw();
            let (tex, tsize) = face?;
            let radius = if second { TILE_RADIUS } else { 0.0 };
            return Some(crate::flip::face(renderer, self.launch.flip_program.as_ref().unwrap(), &tex, tsize, true, from, angle, radius, 0.0, 1.0));
        }
        // then it grows out from the middle
        let ms = if flips { ms - 2.0 * half } else { ms };
        let t = (ms / EXPAND_MS).min(1.0);
        if t >= 1.0 {
            // done: the shell takes Home away; the last frame stays until it has
            let home = self.output.as_ref().is_some_and(|o| layer_map_for_output(o).layers().any(|l| l.namespace() == "titan-home"));
            let first = p.told.is_none();
            let id = p.id.clone();
            let told = *self.launch.pending.as_mut().unwrap().told.get_or_insert_with(Instant::now);
            if first {
                tracing::info!("launch: {id} expanded");
                self.shell_event(&format!("expanded {id}"));
            }
            if !home || told.elapsed() > HOLD_MAX {
                self.launch.pending = None;
                self.request_redraw();
                return None;
            }
        }
        let p = self.launch.pending.as_ref().unwrap();
        let e = ease_out(t);
        let area = self.window_area(&w).to_f64();
        let lerp = |a: f64, b: f64| a + (b - a) * e;
        let rect = [
            lerp(p.from.loc.x, area.loc.x),
            lerp(p.from.loc.y, area.loc.y),
            lerp(p.from.size.w, area.size.w),
            lerp(p.from.size.h, area.size.h),
        ];
        let radius = TILE_RADIUS * (1.0 - e);
        let alpha = if flips { 1.0 } else { (t / 0.25).min(1.0) };
        if self.launch.program.is_none() {
            match round_program(renderer) {
                Ok(pr) => self.launch.program = Some(pr),
                Err(err) => {
                    tracing::warn!("launch shader: {err:?}");
                    self.launch.pending = None;
                    return None;
                }
            }
        }
        if let Err(err) = snapshot(renderer, &w, &mut self.launch.snap) {
            tracing::warn!("launch: {err}");
            return None;
        }
        let (tex, tsize) = self.launch.snap.clone().unwrap();
        if flips {
            // flat now, growing out from the middle (the same shader as the flip: no change of look)
            self.request_redraw();
            return Some(crate::flip::face(renderer, self.launch.flip_program.as_ref().unwrap(), &tex, tsize, true, rect, 0.0, radius, 0.0, 1.0));
        }
        // the app cropped to the shape's proportions about its middle
        let (tw, th) = (tsize.w as f64, tsize.h as f64);
        let (sw, sh) = if rect[2] / rect[3] > tw / th { (tw, tw * rect[3] / rect[2]) } else { (th * rect[2] / rect[3], th) };
        let src = [(tw - sw) / 2.0, (th - sh) / 2.0, sw, sh];
        let flip = std::env::var("TITAN_COMP_TEX_FLIP").is_ok_and(|v| v == "1");
        let el = TextureRenderElement::from_static_texture(
            Id::new(),
            renderer.context_id(),
            (rect[0], rect[1]),
            tex,
            1,
            if flip { Transform::Flipped180 } else { Transform::Normal },
            Some(alpha as f32),
            Some(Rectangle::new((src[0], src[1]).into(), (src[2], src[3]).into())),
            Some(Size::from((rect[2].round().max(1.0) as i32, rect[3].round().max(1.0) as i32))),
            None,
            Kind::Unspecified,
        );
        self.request_redraw();
        Some(ShellElement::from(TextureShaderElement::new(
            el,
            self.launch.program.clone().unwrap(),
            vec![
                Uniform::new("uv0", ((src[0] / tw) as f32, (src[1] / th) as f32)),
                Uniform::new("uv1", (((src[0] + src[2]) / tw) as f32, ((src[1] + src[3]) / th) as f32)),
                Uniform::new("size", (rect[2] as f32, rect[3] as f32)),
                Uniform::new("radius", radius as f32),
                Uniform::new("desat", 0.0f32),
            ],
        )))
    }
}
