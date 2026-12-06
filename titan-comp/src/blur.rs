//! Looking through a glass of water (or frosted glass): the scene behind some layer surfaces,
//! refracted (Weston frosted its panel, dock, drawer and power menu in its gl-renderer; this is a
//! render element).
//!
//! A layer surface whose namespace is in TITAN_COMP_BLUR (comma-separated; default
//! "titan-power,titan-quick", the shell's power menu and quick settings) gets a BlurElement
//! drawn just under it. When the frame reaches it, everything beneath is already in the
//! framebuffer:
//! 1. the framebuffer is copied to a texture (glCopyTexSubImage2D);
//! 2. it is blurred with dual Kawase on the GPU: three halvings to 1/8 size, then back up to 1/2
//!    (OFFSET sets the spread);
//! 3. it is drawn back only where the surface itself has alpha (its own texture is the mask:
//!    smoothstep 0..0.5 of its alpha), so it follows the surface's shape and fades in and out
//!    with its glass. As a glass of water (the default): the sharp copy, seen through a surface
//!    of three slow crossing waves (300, 210 and 140 px long, bending the light up to 7, 5 and
//!    3.5 px), a touch magnified (1.04x about the middle), red and blue bent a little apart
//!    (0.92x and 1.10x: faint fringes), 22 % of the blurred copy for wetness, caustics (light
//!    where the crests meet) and a faint green-blue. Its level tips with the phone (up to
//!    LEVEL_PX, a damped spring: it sways and settles) and the waves grow when the phone is moved
//!    (sensors.rs's motion: a tremor is filtered out). TITAN_COMP_GLASS=frost: frosted glass
//!    instead (the blurred copy, Weston's 1.35x saturation boost). It moves, so while it shows
//!    every frame is drawn.
//! The surface then draws over it as usual. The blurred copy is read by screen position
//! (gl_FragCoord), so no texture orientation is involved. While such a surface shows, its whole
//! area is damaged every frame (the blur depends on what's beneath).
//!
//! Not done (Weston had it): the rim refraction near a blurred surface's edges.

use std::{cell::RefCell, rc::Rc};

use smithay::{
    backend::renderer::{
        Texture,
        element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
        gles::{
            GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType, ffi,
        },
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    utils::{Buffer, Physical, Rectangle, Scale, Transform},
};

const OFFSET: f32 = 2.0;
const LEVELS: usize = 3; // halvings

/// The composite: the blurred copy where the surface has alpha (a Smithay texture shader:
/// `tex` is the surface's own buffer)
const COMPOSITE: &str = r#"#version 100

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

uniform sampler2D blurred;  // the scene beneath, blurred (1/2 size)
uniform sampler2D scene;    // the scene beneath, sharp
uniform vec2 fb_origin;
uniform vec2 fb_size;
uniform float water;        // 1 a glass of water, 0 frosted glass
uniform float time;         // s
uniform vec2 level;         // px: the water's level tipped by the tilt (a prism's shift)
uniform float amp;          // the waves' height: 1 calm, more when shaken

// a wave crossing the water: its phase at p (px), and the light it bends (px along dir)
float ph(vec2 p, vec2 dir, float len, float speed, float off) {
    return dot(p, dir) * 6.2831853 / len - time * speed + off;
}

void main() {
#if defined(NO_ALPHA)
    float a = 1.0;
#else
    float a = texture2D(tex, v_coords).a;
#endif
    float m = smoothstep(0.0, 0.5, a) * alpha;
    vec2 p = gl_FragCoord.xy - fb_origin;
    vec3 frost = texture2D(blurred, p / fb_size).rgb;
    vec3 col;
    if (water < 0.5) {
        col = frost;
        float l = dot(col, vec3(0.2126, 0.7152, 0.0722));
        col = clamp(mix(vec3(l), col, 1.35), 0.0, 1.0);
    } else {
        // three slow waves, crossing; the surface's slope bends the light passing through
        vec2 d1 = vec2(0.80, 0.60), d2 = vec2(-0.55, 0.83), d3 = vec2(0.96, -0.28);
        float p1 = ph(p, d1, 300.0, 0.7, 0.0);
        float p2 = ph(p, d2, 210.0, 1.1, 1.7);
        float p3 = ph(p, d3, 140.0, 1.5, 4.1);
        vec2 disp = (d1 * 7.0 * cos(p1) + d2 * 5.0 * cos(p2) + d3 * 3.5 * cos(p3)) * amp + level;
        // looked at through the water, a touch magnified about the middle
        vec2 c = fb_size * 0.5;
        vec2 q = c + (p - c) / 1.04;
        // red bends least, blue most: faint fringes where the surface curves
        vec3 sharp = vec3(
            texture2D(scene, (q + disp * 0.92) / fb_size).r,
            texture2D(scene, (q + disp) / fb_size).g,
            texture2D(scene, (q + disp * 1.10) / fb_size).b);
        // wet, not frosted: a little of the soft copy
        col = mix(sharp, texture2D(blurred, (q + disp) / fb_size).rgb, 0.22);
        // caustics: light gathered where the crests meet
        float crest = sin(p1) + sin(p2) + sin(p3);
        col += vec3(0.85, 0.95, 1.0) * smoothstep(1.5, 2.7, crest) * 0.10;
        // the water's faint green-blue
        col *= vec3(0.94, 1.0, 1.03);
        col = clamp(col, 0.0, 1.0);
    }
    gl_FragColor = vec4(col * m, m);
#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        gl_FragColor = vec4(0.0, 0.2, 0.0, 0.2) + gl_FragColor * 0.8;
#endif
}
"#;

const VERT: &str = "#version 100
attribute vec2 pos;
varying vec2 uv;
void main() {
    uv = pos * 0.5 + 0.5;
    gl_Position = vec4(pos, 0.0, 1.0);
}
";

// dual Kawase (Bjørge, SIGGRAPH 2015); halfpixel is half a texel of the target
const DOWN: &str = "#version 100
precision mediump float;
uniform sampler2D tex;
uniform vec2 halfpixel;
uniform float offset;
varying vec2 uv;
void main() {
    vec4 sum = texture2D(tex, uv) * 4.0;
    sum += texture2D(tex, uv - halfpixel * offset);
    sum += texture2D(tex, uv + halfpixel * offset);
    sum += texture2D(tex, uv + vec2(halfpixel.x, -halfpixel.y) * offset);
    sum += texture2D(tex, uv - vec2(halfpixel.x, -halfpixel.y) * offset);
    gl_FragColor = sum / 8.0;
}
";

const UP: &str = "#version 100
precision mediump float;
uniform sampler2D tex;
uniform vec2 halfpixel;
uniform float offset;
varying vec2 uv;
void main() {
    vec2 h = halfpixel * offset;
    vec4 sum = texture2D(tex, uv + vec2(-h.x * 2.0, 0.0));
    sum += texture2D(tex, uv + vec2(-h.x, h.y)) * 2.0;
    sum += texture2D(tex, uv + vec2(0.0, h.y * 2.0));
    sum += texture2D(tex, uv + vec2(h.x, h.y)) * 2.0;
    sum += texture2D(tex, uv + vec2(h.x * 2.0, 0.0));
    sum += texture2D(tex, uv + vec2(h.x, -h.y)) * 2.0;
    sum += texture2D(tex, uv + vec2(0.0, -h.y * 2.0));
    sum += texture2D(tex, uv + vec2(-h.x, -h.y)) * 2.0;
    gl_FragColor = sum / 12.0;
}
";

const POS_ATTRIB: u32 = 5; // a location Smithay's programs don't use

struct Pass {
    prog: u32,
    tex: i32,
    halfpixel: i32,
    offset: i32,
}

/// The GL side: programs, and per size the copy and the levels (texture + framebuffer each)
#[derive(Default)]
pub struct Kawase {
    down: Option<Pass>,
    up: Option<Pass>,
    size: (i32, i32),
    /// [0] the copy, full size; [1..=LEVELS] down; then up to 1/2
    tex: Vec<(u32, u32, i32, i32)>,
    broken: bool,
}

unsafe fn compile(gl: &ffi::Gles2, kind: u32, src: &str) -> Option<u32> {
    unsafe {
        let s = gl.CreateShader(kind);
        let c = std::ffi::CString::new(src).ok()?;
        gl.ShaderSource(s, 1, &c.as_ptr(), std::ptr::null());
        gl.CompileShader(s);
        let mut ok = 0;
        gl.GetShaderiv(s, ffi::COMPILE_STATUS, &mut ok);
        if ok == 0 {
            let mut log = vec![0u8; 1024];
            let mut n = 0;
            gl.GetShaderInfoLog(s, 1024, &mut n, log.as_mut_ptr() as *mut _);
            tracing::warn!("blur shader: {}", String::from_utf8_lossy(&log[..n.max(0) as usize]));
            gl.DeleteShader(s);
            return None;
        }
        Some(s)
    }
}

unsafe fn program(gl: &ffi::Gles2, frag: &str) -> Option<Pass> {
    unsafe {
        let v = compile(gl, ffi::VERTEX_SHADER, VERT)?;
        let f = compile(gl, ffi::FRAGMENT_SHADER, frag)?;
        let p = gl.CreateProgram();
        gl.AttachShader(p, v);
        gl.AttachShader(p, f);
        gl.BindAttribLocation(p, POS_ATTRIB, c"pos".as_ptr());
        gl.LinkProgram(p);
        gl.DeleteShader(v);
        gl.DeleteShader(f);
        let mut ok = 0;
        gl.GetProgramiv(p, ffi::LINK_STATUS, &mut ok);
        if ok == 0 {
            tracing::warn!("blur program: link failed");
            return None;
        }
        Some(Pass {
            prog: p,
            tex: gl.GetUniformLocation(p, c"tex".as_ptr()),
            halfpixel: gl.GetUniformLocation(p, c"halfpixel".as_ptr()),
            offset: gl.GetUniformLocation(p, c"offset".as_ptr()),
        })
    }
}

unsafe fn target(gl: &ffi::Gles2, w: i32, h: i32) -> (u32, u32, i32, i32) {
    unsafe {
        let mut t = 0;
        gl.GenTextures(1, &mut t);
        gl.BindTexture(ffi::TEXTURE_2D, t);
        gl.TexImage2D(ffi::TEXTURE_2D, 0, ffi::RGBA as i32, w, h, 0, ffi::RGBA, ffi::UNSIGNED_BYTE, std::ptr::null());
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as i32);
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as i32);
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as i32);
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as i32);
        let mut f = 0;
        gl.GenFramebuffers(1, &mut f);
        gl.BindFramebuffer(ffi::FRAMEBUFFER, f);
        gl.FramebufferTexture2D(ffi::FRAMEBUFFER, ffi::COLOR_ATTACHMENT0, ffi::TEXTURE_2D, t, 0);
        (t, f, w, h)
    }
}

impl Kawase {
    /// Blur what's in the bound framebuffer now; the blurred texture (1/2 size, covering the
    /// viewport), the sharp copy, and the viewport (x, y, w, h). The GL state Smithay relies on is put back.
    unsafe fn run(&mut self, gl: &ffi::Gles2) -> Option<(u32, u32, [i32; 4])> {
        if self.broken {
            return None;
        }
        unsafe {
            let mut vp = [0i32; 4];
            gl.GetIntegerv(ffi::VIEWPORT, vp.as_mut_ptr());
            let (w, h) = (vp[2], vp[3]);
            if w < 16 || h < 16 {
                return None;
            }
            let mut fb = 0;
            gl.GetIntegerv(ffi::FRAMEBUFFER_BINDING, &mut fb);
            let mut prog = 0;
            gl.GetIntegerv(ffi::CURRENT_PROGRAM, &mut prog);
            let mut active = 0;
            gl.GetIntegerv(ffi::ACTIVE_TEXTURE, &mut active);
            gl.ActiveTexture(ffi::TEXTURE0);
            let mut tex0 = 0;
            gl.GetIntegerv(ffi::TEXTURE_BINDING_2D, &mut tex0);
            let mut abuf = 0;
            gl.GetIntegerv(ffi::ARRAY_BUFFER_BINDING, &mut abuf);
            let blend = gl.IsEnabled(ffi::BLEND) != 0;
            let scissor = gl.IsEnabled(ffi::SCISSOR_TEST) != 0;

            if self.down.is_none() {
                self.down = program(gl, DOWN);
                self.up = program(gl, UP);
                if self.down.is_none() || self.up.is_none() {
                    self.broken = true;
                    return None;
                }
            }
            if self.size != (w, h) {
                for (t, f, _, _) in self.tex.drain(..) {
                    gl.DeleteTextures(1, &t);
                    gl.DeleteFramebuffers(1, &f);
                }
                self.tex.push(target(gl, w, h));
                for i in 1..=LEVELS {
                    self.tex.push(target(gl, (w >> i).max(1), (h >> i).max(1)));
                }
                for i in (1..LEVELS).rev() {
                    self.tex.push(target(gl, (w >> i).max(1), (h >> i).max(1)));
                }
                self.size = (w, h);
                gl.BindFramebuffer(ffi::FRAMEBUFFER, fb as u32);
            }

            // 1. the scene so far
            gl.BindTexture(ffi::TEXTURE_2D, self.tex[0].0);
            gl.CopyTexSubImage2D(ffi::TEXTURE_2D, 0, 0, 0, vp[0], vp[1], w, h);

            // 2. down, then up
            gl.Disable(ffi::BLEND);
            gl.Disable(ffi::SCISSOR_TEST);
            gl.BindBuffer(ffi::ARRAY_BUFFER, 0);
            let quad: [f32; 8] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
            gl.EnableVertexAttribArray(POS_ATTRIB);
            gl.VertexAttribPointer(POS_ATTRIB, 2, ffi::FLOAT, ffi::FALSE, 0, quad.as_ptr() as *const _);
            let n = self.tex.len();
            for i in 1..n {
                let pass = if i <= LEVELS { self.down.as_ref().unwrap() } else { self.up.as_ref().unwrap() };
                let (src, (_, dfb, dw, dh)) = (self.tex[i - 1].0, self.tex[i]);
                gl.BindFramebuffer(ffi::FRAMEBUFFER, dfb);
                gl.Viewport(0, 0, dw, dh);
                gl.UseProgram(pass.prog);
                gl.BindTexture(ffi::TEXTURE_2D, src);
                gl.Uniform1i(pass.tex, 0);
                gl.Uniform2f(pass.halfpixel, 0.5 / dw as f32, 0.5 / dh as f32);
                gl.Uniform1f(pass.offset, OFFSET);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            }
            gl.DisableVertexAttribArray(POS_ATTRIB);

            // Smithay's state back
            gl.BindFramebuffer(ffi::FRAMEBUFFER, fb as u32);
            gl.Viewport(vp[0], vp[1], vp[2], vp[3]);
            gl.UseProgram(prog as u32);
            gl.BindBuffer(ffi::ARRAY_BUFFER, abuf as u32);
            gl.BindTexture(ffi::TEXTURE_2D, tex0 as u32);
            if blend {
                gl.Enable(ffi::BLEND);
            }
            if scissor {
                gl.Enable(ffi::SCISSOR_TEST);
            }
            gl.ActiveTexture(active as u32);
            Some((self.tex[n - 1].0, self.tex[0].0, vp))
        }
    }
}

/// The water's state this frame, for the shader
#[derive(Clone, Copy, Default)]
pub struct Water {
    /// 1 a glass of water, 0 frosted glass (TITAN_COMP_GLASS=frost)
    water: f32,
    time: f32,
    level: [f32; 2],
    amp: f32,
}

/// The glass of water's slosh: its level tips with the phone (the tilt's "up", a damped spring,
/// so it sways and settles) and it gets choppier when the phone moves (sensors.rs: a tremor is
/// filtered out there)
#[derive(Default)]
struct Slosh {
    motion: crate::sensors::Motion,
    on: bool,
    level: [f64; 2],
    vel: [f64; 2],
    energy: f64,
    last: Option<std::time::Instant>,
}

const LEVEL_PX: f64 = 14.0; // the shift at a full tilt (on edge)
const SLOSH_K: f64 = 22.0; // the level's spring
const SLOSH_D: f64 = 3.2; // and its damping: it sways a little and settles

impl Slosh {
    fn step(&mut self) -> ([f64; 2], f64) {
        if !self.on {
            self.motion.start();
            self.on = true;
            self.last = None;
        }
        let now = std::time::Instant::now();
        let dt = self.last.map_or(0.0, |t| now.duration_since(t).as_secs_f64()).min(0.05);
        self.last = Some(now);
        let feel = self.motion.feel(dt.max(0.001));
        // the up vector's sideways part tips the level (screen x right, y down; the framebuffer's
        // y is up, so y turns over)
        let target = [feel.up[0] * LEVEL_PX, feel.up[1] * LEVEL_PX + LEVEL_PX];
        for i in 0..2 {
            let a = SLOSH_K * (target[i] - self.level[i]) - SLOSH_D * self.vel[i] - feel.shove[i] * 2.0;
            self.vel[i] += a * dt;
            self.level[i] += self.vel[i] * dt;
        }
        // shaken: choppier, calming over a second or so
        let push = (feel.shove[0].hypot(feel.shove[1]) + feel.spin.abs() * 3.0) * dt;
        self.energy = (self.energy * (-dt / 1.2).exp() + push * 0.8).min(2.0);
        ([self.level[0], -self.level[1]], 1.0 + self.energy)
    }

    fn stop(&mut self) {
        if self.on {
            self.motion.stop();
            self.on = false;
        }
    }
}

/// what the blur needs across frames
#[derive(Default)]
pub struct Blur {
    program: Option<GlesTexProgram>,
    kawase: Rc<RefCell<Kawase>>,
    failed: bool,
    slosh: Slosh,
    water: Water,
    start: Option<std::time::Instant>,
}

impl Blur {
    /// once a frame, before its elements: the water's step (frosted surfaces showing or not)
    pub fn frame(&mut self, showing: bool) {
        if !showing {
            self.slosh.stop();
            return;
        }
        let frost = std::env::var("TITAN_COMP_GLASS").is_ok_and(|v| v == "frost");
        let start = *self.start.get_or_insert_with(std::time::Instant::now);
        let (level, amp) = if frost { ([0.0, 0.0], 1.0) } else { self.slosh.step() };
        self.water = Water {
            water: if frost { 0.0 } else { 1.0 },
            time: start.elapsed().as_secs_f32() % 3600.0,
            level: [level[0] as f32, level[1] as f32],
            amp: amp as f32,
        };
    }

    /// the blur for a surface's texture at dst on the output (None: the shader didn't compile)
    pub fn element(&mut self, renderer: &mut GlesRenderer, mask: GlesTexture, dst: Rectangle<i32, Physical>, transform: Transform) -> Option<BlurElement> {
        if self.failed {
            return None;
        }
        if self.program.is_none() {
            let u = |n: &'static str, t| UniformName::new(n, t);
            match renderer.compile_custom_texture_shader(
                COMPOSITE,
                &[
                    u("blurred", UniformType::_1i),
                    u("scene", UniformType::_1i),
                    u("fb_origin", UniformType::_2f),
                    u("fb_size", UniformType::_2f),
                    u("water", UniformType::_1f),
                    u("time", UniformType::_1f),
                    u("level", UniformType::_2f),
                    u("amp", UniformType::_1f),
                ],
            ) {
                Ok(p) => self.program = Some(p),
                Err(e) => {
                    tracing::warn!("blur: {e:?}");
                    self.failed = true;
                    return None;
                }
            }
        }
        Some(BlurElement {
            id: Id::new(),
            commit: CommitCounter::default(),
            dst,
            src: Rectangle::from_size(mask.size().to_f64()),
            mask,
            transform,
            program: self.program.clone().unwrap(),
            kawase: self.kawase.clone(),
            water: self.water,
        })
    }
}

/// namespaces whose layer surfaces are frosted (TITAN_COMP_BLUR)
pub fn namespaces() -> Vec<String> {
    std::env::var("TITAN_COMP_BLUR")
        .unwrap_or_else(|_| "titan-power,titan-quick".into())
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub struct BlurElement {
    id: Id,
    commit: CommitCounter,
    dst: Rectangle<i32, Physical>,
    src: Rectangle<f64, Buffer>,
    mask: GlesTexture,
    transform: Transform,
    program: GlesTexProgram,
    kawase: Rc<RefCell<Kawase>>,
    water: Water,
}

impl Element for BlurElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.src
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.dst
    }

    fn transform(&self) -> Transform {
        self.transform
    }

    /// all of it, every frame: what's beneath may have changed
    fn damage_since(&self, _scale: Scale<f64>, _commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        DamageSet::from_slice(&[Rectangle::from_size(self.dst.size)])
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for BlurElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        _cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        let k = self.kawase.clone();
        let Some((blurred, sharp, vp)) = frame.with_context(|gl| unsafe { k.borrow_mut().run(gl) })? else {
            return Ok(()); // no blur: the surface alone
        };
        frame.with_context(|gl| unsafe {
            let mut active = 0;
            gl.GetIntegerv(ffi::ACTIVE_TEXTURE, &mut active);
            gl.ActiveTexture(ffi::TEXTURE1);
            gl.BindTexture(ffi::TEXTURE_2D, blurred);
            gl.ActiveTexture(ffi::TEXTURE2);
            gl.BindTexture(ffi::TEXTURE_2D, sharp);
            gl.ActiveTexture(active as u32);
        })?;
        frame.render_texture_from_to(
            &self.mask,
            src,
            dst,
            damage,
            opaque_regions,
            self.transform,
            1.0,
            Some(&self.program),
            &[
                Uniform::new("blurred", 1i32),
                Uniform::new("scene", 2i32),
                Uniform::new("fb_origin", (vp[0] as f32, vp[1] as f32)),
                Uniform::new("fb_size", (vp[2] as f32, vp[3] as f32)),
                Uniform::new("water", self.water.water),
                Uniform::new("time", self.water.time),
                Uniform::new("level", (self.water.level[0], self.water.level[1])),
                Uniform::new("amp", self.water.amp),
            ],
        )
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}
