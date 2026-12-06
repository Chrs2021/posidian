//! The card flip between an app and its Home tile: the two are the faces of one card, turned
//! about its upright axis with some perspective. Closing (close.rs, edge.rs), the app shrinks to
//! its tile, turns edge-on and the icon face comes round; launching (launch.rs), the icon turns
//! edge-on and the app comes round from its back as it grows.
//!
//! The icon face is the shell's own tile image: with its `dock N X Y W H PATH` and
//! `launch ID X Y W H PATH` it writes the tile (the cell, without its shadow) to PATH as raw
//! pixels: "TTL1", width, height and stride (u32, little endian), then Cairo's ARGB32 rows
//! (premultiplied, B G R A in memory). It's read once and the file removed.
//!
//! The shader draws a quad a little larger than the card (EXPAND_X, EXPAND_Y: the near edge grows
//! as it turns) and maps each pixel back onto the card: a card of half-width 1 turned by `angle`
//! seen from DIST half-widths away. Its face darkens a little as it turns away from the light.

use std::{f64::consts::FRAC_PI_2, time::Instant};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            ImportMem, Renderer,
            element::{Id, Kind, texture::TextureRenderElement},
            gles::{GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType, element::TextureShaderElement},
        },
    },
    utils::{Buffer, Logical, Rectangle, Size, Transform},
};

use crate::switcher::ShellElement;

/// the quad around the card, as a factor of its size (the near edge's growth at DIST)
const EXPAND_X: f64 = 1.15;
const EXPAND_Y: f64 = 1.5;
/// half of a flip (one face edge-on), ms
pub const HALF_MS: f64 = 170.0;
/// The hand-over between the card and the shell's own tile (`flipping`, `docked N 1`): the card
/// stays, flat, until Home has committed this many frames since the message (the first can be one
/// drawn before the shell read it), or for HANDOVER_MAX at most
pub const HANDOVER_COMMITS: u64 = 2;
pub const HANDOVER_MAX: std::time::Duration = std::time::Duration::from_millis(200);

const FLIP_SHADER: &str = r#"#version 100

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
uniform float angle;
uniform vec2 expand;
uniform float premul;

const float DIST = 3.0;

void main() {
    // this pixel in card half-widths about the card's middle, then back onto the turned card
    vec2 p = (v_coords - 0.5) * 2.0 * expand;
    float s = sin(angle);
    float c = cos(angle);
    float den = DIST * c - p.x * s;
    if (den <= 0.0001) {
        gl_FragColor = vec4(0.0);
        return;
    }
    float x = p.x * DIST / den;
    float y = p.y * (DIST + x * s) / DIST;
    if (abs(x) > 1.0 || abs(y) > 1.0) {
        gl_FragColor = vec4(0.0);
        return;
    }
    vec2 cu = vec2(x, y) * 0.5 + 0.5;
    // rounded corners, in the card's pixels
    vec2 l = cu * size;
    vec2 q = abs(l - size * 0.5) - (size * 0.5 - vec2(radius));
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    float m = clamp(0.5 - d, 0.0, 1.0);
    vec4 col = texture2D(tex, mix(uv0, uv1, cu));
#if defined(NO_ALPHA)
    col.a = 1.0;
#endif
    // straight colour either way (the shell's tile is premultiplied)
    if (premul > 0.5 && col.a > 0.0)
        col.rgb /= col.a;
    col.rgb = mix(col.rgb, vec3(dot(col.rgb, vec3(0.299, 0.587, 0.114))), desat);
    col.rgb *= 1.0 - 0.35 * abs(s);
    gl_FragColor = vec4(col.rgb, 1.0) * col.a * m * alpha;
#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        gl_FragColor = vec4(0.0, 0.2, 0.0, 0.2) + gl_FragColor * 0.8;
#endif
}
"#;

pub fn program(renderer: &mut GlesRenderer) -> Result<GlesTexProgram, String> {
    let u = |n: &'static str, t| UniformName::new(n, t);
    renderer
        .compile_custom_texture_shader(
            FLIP_SHADER,
            &[
                u("uv0", UniformType::_2f),
                u("uv1", UniformType::_2f),
                u("size", UniformType::_2f),
                u("radius", UniformType::_1f),
                u("desat", UniformType::_1f),
                u("angle", UniformType::_1f),
                u("expand", UniformType::_2f),
                u("premul", UniformType::_1f),
            ],
        )
        .map_err(|e| format!("{e:?}"))
}

/// the shell's tile image (see the module's notes), uploaded; the file removed
pub fn load_tile(renderer: &mut GlesRenderer, path: &str) -> Option<(GlesTexture, Size<i32, Buffer>)> {
    let data = std::fs::read(path).ok()?;
    let _ = std::fs::remove_file(path);
    if data.len() < 16 || &data[0..4] != b"TTL1" {
        tracing::warn!("flip: {path}: not a tile image");
        return None;
    }
    let word = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().unwrap()) as usize;
    let (w, h, stride) = (word(4), word(8), word(12));
    if w == 0 || h == 0 || stride < w * 4 || data.len() < 16 + stride * h {
        tracing::warn!("flip: {path}: bad size {w}x{h} stride {stride}");
        return None;
    }
    let mut px = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        px.extend_from_slice(&data[16 + row * stride..16 + row * stride + w * 4]);
    }
    let size: Size<i32, Buffer> = (w as i32, h as i32).into();
    match renderer.import_memory(&px, Fourcc::Argb8888, size, false) {
        Ok(t) => Some((t, size)),
        Err(e) => {
            tracing::warn!("flip: upload: {e:?}");
            None
        }
    }
}

/// One face of the card at `rect` (logical), turned by `angle` (-π/2..π/2; 0 flat), its
/// texture cropped about its middle to the card's shape.
#[allow(clippy::too_many_arguments)]
pub fn face(
    renderer: &mut GlesRenderer,
    program: &GlesTexProgram,
    tex: &GlesTexture,
    tsize: Size<i32, Buffer>,
    premultiplied: bool,
    rect: [f64; 4],
    angle: f64,
    radius: f64,
    desat: f64,
    alpha: f64,
) -> ShellElement {
    let angle = angle.clamp(-FRAC_PI_2 + 0.001, FRAC_PI_2 - 0.001);
    let (tw, th) = (tsize.w as f64, tsize.h as f64);
    let (sw, sh) = if rect[2] / rect[3] > tw / th { (tw, tw * rect[3] / rect[2]) } else { (th * rect[2] / rect[3], th) };
    let src = [(tw - sw) / 2.0, (th - sh) / 2.0, sw, sh];
    // the quad: the card grown about its middle
    let (qw, qh) = (rect[2] * EXPAND_X, rect[3] * EXPAND_Y);
    let (qx, qy) = (rect[0] - (qw - rect[2]) / 2.0, rect[1] - (qh - rect[3]) / 2.0);
    let flip = std::env::var("TITAN_COMP_TEX_FLIP").is_ok_and(|v| v == "1");
    let el = TextureRenderElement::from_static_texture(
        Id::new(),
        renderer.context_id(),
        (qx, qy),
        tex.clone(),
        1,
        if flip { Transform::Flipped180 } else { Transform::Normal },
        Some(alpha as f32),
        // the whole texture (left out, the source defaults to the element's size: 1:1 texels)
        Some(Rectangle::from_size((tw, th).into())),
        Some(Size::from((qw.round().max(1.0) as i32, qh.round().max(1.0) as i32))),
        None,
        Kind::Unspecified,
    );
    ShellElement::from(TextureShaderElement::new(
        el,
        program.clone(),
        vec![
            Uniform::new("uv0", ((src[0] / tw) as f32, (src[1] / th) as f32)),
            Uniform::new("uv1", (((src[0] + src[2]) / tw) as f32, ((src[1] + src[3]) / th) as f32)),
            Uniform::new("size", (rect[2] as f32, rect[3] as f32)),
            Uniform::new("radius", radius as f32),
            Uniform::new("desat", desat as f32),
            Uniform::new("angle", angle as f32),
            Uniform::new("expand", (EXPAND_X as f32, EXPAND_Y as f32)),
            Uniform::new("premul", if premultiplied { 1.0f32 } else { 0.0f32 }),
        ],
    ))
}

/// Where a flip is (0..1 over its two halves): the face showing and its angle. The first face
/// turns away (0 → π/2), the second comes round (-π/2 → 0).
pub fn phase(f: f64) -> (bool, f64) {
    let f = f.clamp(0.0, 1.0);
    if f < 0.5 { (false, f * 2.0 * FRAC_PI_2) } else { (true, (f * 2.0 - 2.0) * FRAC_PI_2) }
}

/// a rect as the [x, y, w, h] the faces take
pub fn arr(r: Rectangle<f64, Logical>) -> [f64; 4] {
    [r.loc.x, r.loc.y, r.size.w, r.size.h]
}

/// A flip's last face held flat where it ended until the shell has drawn its own tile there
/// (HANDOVER_COMMITS): without it a frame of Home without either shows
pub struct Handover {
    tex: GlesTexture,
    tsize: Size<i32, Buffer>,
    rect: [f64; 4],
    at: u64,
    when: Instant,
}

#[derive(Default)]
pub struct Handovers {
    list: Vec<Handover>,
    program: Option<GlesTexProgram>,
}

impl Handovers {
    /// a closed app's face is still held over its tile
    pub fn busy(&self) -> bool {
        !self.list.is_empty()
    }
}

impl crate::Comp {
    /// hold `face` at `rect` from now (the shell just told `docked N 1`)
    pub fn hand_over(&mut self, face: Option<(GlesTexture, Size<i32, Buffer>)>, rect: [f64; 4]) {
        let Some((tex, tsize)) = face else { return };
        let at = self.home_commits;
        self.handovers.list.push(Handover { tex, tsize, rect, at, when: Instant::now() });
        self.request_redraw();
    }

    /// this frame's held faces (render.rs: with close.rs's and launch.rs's)
    pub fn handover_elements(&mut self, renderer: &mut GlesRenderer) -> Vec<ShellElement> {
        let commits = self.home_commits;
        self.handovers.list.retain(|h| commits < h.at + HANDOVER_COMMITS && h.when.elapsed() < HANDOVER_MAX);
        if self.handovers.list.is_empty() {
            return Vec::new();
        }
        if self.handovers.program.is_none() {
            match program(renderer) {
                Ok(p) => self.handovers.program = Some(p),
                Err(e) => {
                    tracing::warn!("flip shader: {e}");
                    self.handovers.list.clear();
                    return Vec::new();
                }
            }
        }
        self.request_redraw();
        let p = self.handovers.program.clone().unwrap();
        self.handovers.list.iter().map(|h| face(renderer, &p, &h.tex, h.tsize, true, h.rect, 0.0, 0.0, 0.0, 1.0)).collect()
    }
}
