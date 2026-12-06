//! The switcher's bubbles: the lock screen's water membrane (titan-weston.patch, `struct drop`,
//! `drop_poke`, `drop_step`) and the GL shaders that draw a live app through a bubble.

use std::f64::consts::PI;

/// Points around the rim (DROP_N)
pub const N: usize = 40;
const K: f64 = 250.0; // spring to the rest shape (DROP_K)
const T: f64 = 200.0; // surface tension between neighbours (DROP_T)
const D: f64 = 9.0; // damping (DROP_D)
const MAX_IN: f64 = 0.45; // a dent at most this deep (fraction of r)
const MAX_OUT: f64 = 0.35;
const MAX_PULL: f64 = 0.95; // pulled, it may bulge this far (the lock bubble's "further")

/// A droplet's skin: N radial offsets (fractions of r) on springs, coupled, damped. A press toward
/// the rim dents it there and the rest bulges to keep the volume; toward the middle it pushes the
/// drop down and it spreads; a pull bulges it toward the finger. It never breaks by itself.
#[derive(Debug, Clone)]
pub struct Membrane {
    o: [f64; N],
    v: [f64; N],
    poking: bool,
    ang: f64,
    depth: f64,
    sigma: f64,
    spread: f64,
    max_out: f64,
}

impl Default for Membrane {
    fn default() -> Self {
        Membrane { o: [0.0; N], v: [0.0; N], poking: false, ang: 0.0, depth: 0.0, sigma: 0.5, spread: 0.0, max_out: MAX_OUT }
    }
}

impl Membrane {
    /// a finger at (x, y) from the centre of a drop of radius r (drop_poke)
    pub fn poke(&mut self, x: f64, y: f64, r: f64) {
        let dist = ((x * x + y * y).sqrt() / r).min(1.0);
        // 0 in the middle (pushed down) .. 1 toward the rim (dented there)
        let mut w = ((dist - 0.12) / 0.63).clamp(0.0, 1.0);
        w = w * w * (3.0 - 2.0 * w);
        self.poking = true;
        self.ang = y.atan2(x);
        self.depth = (0.12 + 0.26 * dist) * w;
        self.sigma = 0.55 - 0.18 * dist;
        self.spread = 0.14 * (1.0 - w);
    }

    /// pulled toward angle `ang` (screen, y down) by `amount` (fraction of r): it bulges there
    pub fn pull(&mut self, ang: f64, amount: f64) {
        self.poking = true;
        self.ang = ang;
        self.depth = -amount.min(MAX_PULL);
        self.sigma = 0.75;
        self.spread = 0.0;
        self.max_out = MAX_PULL;
    }

    pub fn release(&mut self) {
        self.poking = false;
    }

    /// advance dt seconds (in small steps: the springs are stiff); whether it still moves
    pub fn step(&mut self, dt: f64) -> bool {
        let mut left = dt.min(0.1);
        let mut active = false;
        while left > 0.0 {
            let h = left.min(1.0 / 240.0);
            active = self.substep(h);
            left -= h;
        }
        if !active && !self.poking {
            self.max_out = MAX_OUT;
        }
        active
    }

    fn substep(&mut self, dt: f64) -> bool {
        let mut tgt = [0.0; N];
        let mut active = self.poking;
        if self.poking {
            let mut mean = 0.0;
            for (k, t) in tgt.iter_mut().enumerate() {
                let a = 2.0 * PI * k as f64 / N as f64 - self.ang;
                let a = a.sin().atan2(a.cos());
                *t = -self.depth * (-a * a / (2.0 * self.sigma * self.sigma)).exp();
                mean += *t;
            }
            mean /= N as f64;
            for t in tgt.iter_mut() {
                *t += self.spread - mean; // keep the volume; pushed down, spread
            }
        }
        for k in 0..N {
            let lap = self.o[(k + N - 1) % N] + self.o[(k + 1) % N] - 2.0 * self.o[k];
            self.v[k] += (K * (tgt[k] - self.o[k]) - D * self.v[k] + T * lap) * dt;
        }
        for k in 0..N {
            self.o[k] = (self.o[k] + self.v[k] * dt).clamp(-MAX_IN, self.max_out);
            if self.o[k].abs() > 0.0008 || self.v[k].abs() > 0.002 {
                active = true;
            }
        }
        active
    }

    /// the outline as a Fourier series for the shader: a0, then (a_k, b_k) for k = 1..7
    pub fn harmonics(&self) -> [f32; 15] {
        let mut h = [0.0f32; 15];
        h[0] = (self.o.iter().sum::<f64>() / N as f64) as f32;
        for k in 1..=7 {
            let (mut a, mut b) = (0.0, 0.0);
            for (j, o) in self.o.iter().enumerate() {
                let t = 2.0 * PI * (k * j) as f64 / N as f64;
                a += o * t.cos();
                b += o * t.sin();
            }
            h[2 * k - 1] = (2.0 * a / N as f64) as f32;
            h[2 * k] = (2.0 * b / N as f64) as f32;
        }
        h
    }
}

/// A live app through a bubble (a Smithay texture shader: `tex` is the app rendered offscreen):
/// with `air` 0 the lock screen's water droplet, with `air` 1 an air bubble under water (the
/// switcher: the app small inside a silvery skin). The outline turns from the app's rectangle (a squircle, `morph` 0: the app as it
/// is) into a circle with the membrane (`morph` 1). Inside, the lens of the lock screen's
/// bubble: the middle magnified, the edge squeezed into the rim, red/green/blue bent a little
/// apart there, a body brightening toward the rim, a rim line, a shine up left and a caustic down
/// right. `pop` bursts it: it swells, whitens and fades.
pub const BUBBLE_SHADER: &str = r#"#version 100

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

uniform vec2 half_size;     // the element's half extent in rest radii
uniform float morph;        // 0 the app's rectangle .. 1 a bubble
uniform float aa;           // one pixel in rest radii
uniform float pop;          // 0 .. 1 bursting
uniform float ysign;        // screen y against texture y
uniform float frame;        // the rim line on the app's own rectangle too
uniform float air;          // 0 a water droplet (magnifies) .. 1 an air bubble in water (shrinks)
uniform vec4 m0;            // the membrane: a0 a1 b1 a2
uniform vec4 m1;            // b2 a3 b3 a4
uniform vec4 m2;            // b4 a5 b5 a6
uniform vec4 m3;            // b6 a7 b7 -

float membrane(float a) {
    return m0.x
        + m0.y * cos(a) + m0.z * sin(a) + m0.w * cos(2.0 * a)
        + m1.x * sin(2.0 * a) + m1.y * cos(3.0 * a) + m1.z * sin(3.0 * a) + m1.w * cos(4.0 * a)
        + m2.x * sin(4.0 * a) + m2.y * cos(5.0 * a) + m2.z * sin(5.0 * a) + m2.w * cos(6.0 * a)
        + m3.x * sin(6.0 * a) + m3.y * cos(7.0 * a) + m3.z * sin(7.0 * a);
}

vec3 app(vec2 uv) {
    // past the app's edge: a droplet smears the edge pixels on, an air bubble shows water
    vec2 inside = step(vec2(0.0), uv) * step(uv, vec2(1.0));
    vec3 c = texture2D(tex, clamp(uv, 0.002, 0.998)).rgb;
    return mix(c, mix(c, vec3(0.08, 0.30, 0.40), air), 1.0 - inside.x * inside.y);
}

void main() {
    vec2 q = (v_coords - 0.5) * 2.0 * half_size;    // rest radii, texture orientation
    vec2 qs = vec2(q.x, q.y * ysign);               // screen orientation (y down)
    float a = atan(qs.y, qs.x);
    float n = mix(14.0, 2.0, morph);
    vec2 cs = abs(vec2(cos(a), sin(a))) + 1e-4;
    float base = pow(pow(cs.x, n) + pow(cs.y, n), -1.0 / n);
    float rim = base * (1.0 + morph * membrane(a)) * (1.0 + 0.3 * pop);
    float s = length(q) / rim;
    float edge = 1.0 - smoothstep(1.0 - aa / rim, 1.0, s);
    if (edge <= 0.0)
        discard;

    // the lens: a droplet magnifies the middle and squeezes the edge into the rim; an air
    // bubble in water bends the other way, so the app sits small inside it
    float e = s * s * s * s;
    float k = mix(mix(1.0, 0.70 + 0.45 * e, morph), 1.18 + 0.55 * e, air * morph);
    float fringe = 0.03 * e * morph;
    vec3 c;
    c.r = app(0.5 + 0.5 * q * k * (1.0 - fringe)).r;
    c.g = app(0.5 + 0.5 * q * k).g;
    c.b = app(0.5 + 0.5 * q * k * (1.0 + fringe)).b;

    // a droplet: a body brightening toward the rim, the rim line, a shine and a caustic
    vec3 glass = mix(c, vec3(1.0), morph * (0.03 + 0.31 * e));
    float ring = smoothstep(0.90, 0.975, s) * (1.0 - smoothstep(0.975, 1.0, s));
    glass += max(morph, frame) * 0.55 * ring;
    vec2 h = qs - vec2(-0.40, -0.48);
    glass += morph * 0.85 * exp(-dot(h, h) * 30.0);
    vec2 g = qs - vec2(0.36, 0.52);
    glass += morph * 0.35 * exp(-dot(g, g) * 18.0) * vec3(1.0, 0.95, 0.85);

    // an air bubble: silver toward the rim (total reflection), a dark line inside it, and
    // small sharp lights
    float fres = smoothstep(0.55, 1.0, s);
    vec3 bub = mix(c, vec3(0.86, 0.94, 1.0), 0.85 * fres * fres);
    bub *= 1.0 - 0.3 * exp(-pow((s - 0.8) * 12.0, 2.0));
    vec2 h2 = qs - vec2(-0.36, -0.44);
    bub += 1.1 * exp(-dot(h2, h2) * 85.0);
    vec2 g2 = qs - vec2(0.30, 0.42);
    bub += 0.45 * exp(-dot(g2, g2) * 60.0) * vec3(0.8, 0.95, 1.0);

    c = mix(glass, bub, air * morph);
    c = mix(c, vec3(1.0), 0.45 * pop);

    vec4 color = vec4(min(c, vec3(1.0)), 1.0) * edge * alpha * (1.0 - pop);
#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif
    gl_FragColor = color;
}
"#;

/// The sea under the squished app, as a GLSL function: `ocean(px, size, time)` is the colour at
/// pixel `px` of an area `size` (y down): open water lit from above, light shafts swaying,
/// deepening downward, faint caustics drifting, a few specks twinkling.
pub const OCEAN_FN: &str = r#"
// bright threads where four travelling waves cancel: the net of light under rippled water
float caustic(vec2 p, float t) {
    float w = sin(p.x + t) + sin(p.y * 1.3 - t * 0.8) + sin((p.x + p.y) * 0.7 + t * 0.6)
            + sin(length(p - vec2(4.0, 1.5)) * 1.4 - t * 1.1);
    float l = max(0.0, 1.0 - abs(w) * 0.6);
    return l * l * l * l * l;
}

vec3 ocean(vec2 px, vec2 sz, float time) {
    float y = clamp(px.y / sz.y, 0.0, 1.0);
    vec3 c = mix(vec3(0.06, 0.38, 0.47), vec3(0.01, 0.07, 0.17), smoothstep(0.0, 1.0, y));
    float sway = sin(px.x * 0.006 + time * 0.13) * 1.6;
    float rays = (0.5 + 0.5 * sin(px.x * 0.021 + sway + time * 0.21))
               * (0.5 + 0.5 * sin(px.x * 0.0083 - time * 0.09));
    c += vec3(0.05, 0.13, 0.13) * rays * (1.1 - y);
    float ca = caustic(px * vec2(0.030, 0.045), time * 0.9);
    c += vec3(0.45, 0.70, 0.72) * ca * 0.06 * (1.0 - 0.6 * y);
    vec2 cell = floor(px / 37.0);
    float rnd = fract(sin(dot(cell, vec2(12.9898, 78.233))) * 43758.5453);
    vec2 at = (cell + vec2(fract(rnd * 7.0), fract(rnd * 13.0))) * 37.0;
    float sp = smoothstep(1.6, 0.0, length(px - at)) * step(0.7, rnd);
    c += vec3(0.5, 0.65, 0.65) * sp * (0.5 + 0.5 * sin(time * (1.0 + rnd * 2.0) + rnd * 6.0));
    return min(c, vec3(1.0));
}
"#;

/// The backdrop: the sea over the whole work area (a Smithay pixel shader; `time` in seconds)
pub fn ocean_shader() -> String {
    format!(
        "precision highp float;\nuniform vec2 size;\nuniform float alpha;\nuniform float time;\nvarying vec2 v_coords;\n{OCEAN_FN}\nvoid main() {{ gl_FragColor = vec4(ocean(v_coords * size, size, time), 1.0) * alpha; }}\n"
    )
}

/// An app in the switcher: the lock screen's bubble (titan-weston.patch, `lens_fs` and
/// draw_droplet) refracting the real scene behind it (a Smithay texture shader; `tex` is the
/// scene, the sea and the squished app, drawn offscreen this frame; the element's source is the
/// bubble's square of it, `uv0`..`uv1` in the texture). Clear: what's behind comes through near
/// the middle a touch magnified and from further and further out toward the rim (1.65 radii
/// there), red, green and blue bent a little apart; a body of white brightening toward the
/// edge, a thin bright rim, a shine up left and a soft glow down right. The skin is the membrane
/// (harmonics); `pop` bursts it. The element is HALF (2) radii each way.
pub const REFRACT_SHADER: &str = r#"#version 100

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
uniform float rpx;          // the rest radius in pixels
uniform float pop;
uniform float ysign;
uniform vec4 m0;
uniform vec4 m1;
uniform vec4 m2;
uniform vec4 m3;

float membrane(float a) {
    return m0.x
        + m0.y * cos(a) + m0.z * sin(a) + m0.w * cos(2.0 * a)
        + m1.x * sin(2.0 * a) + m1.y * cos(3.0 * a) + m1.z * sin(3.0 * a) + m1.w * cos(4.0 * a)
        + m2.x * sin(4.0 * a) + m2.y * cos(5.0 * a) + m2.z * sin(5.0 * a) + m2.w * cos(6.0 * a)
        + m3.x * sin(6.0 * a) + m3.y * cos(7.0 * a) + m3.z * sin(7.0 * a);
}

vec3 behind(vec2 q) {
    return texture2D(tex, clamp(uv0 + q * (uv1 - uv0), 0.0, 1.0)).rgb;
}

void main() {
    vec2 q = (v_coords - uv0) / (uv1 - uv0);        // 0..1 across the element
    vec2 d = (q - 0.5) * 4.0;                       // rest radii
    vec2 ds = vec2(d.x, d.y * ysign);               // screen orientation (y down)
    float r = length(d);
    float a = atan(ds.y, ds.x);
    float rim = (1.0 + membrane(a)) * (1.0 + 0.3 * pop);
    float s = r / rim;
    float edge = 1.0 - smoothstep(1.0 - 1.5 / (rpx * rim), 1.0, s);
    if (edge <= 0.0)
        discard;
    float e = s * s * s * s;
    vec2 dir = r > 0.0001 ? d / r : vec2(1.0, 0.0);
    float far = r * (0.9 + 0.75 * e) / 4.0;         // back in element units
    vec3 col;
    col.r = behind(0.5 + dir * far * 0.94).r;
    col.g = behind(0.5 + dir * far).g;
    col.b = behind(0.5 + dir * far * 1.07).b;
    col = mix(col, vec3(1.0), 0.03 + 0.31 * e);
    float line = 1.0 - smoothstep(0.0, 1.3, abs(s - 0.985) * rim * rpx);
    col = mix(col, vec3(1.0), 0.62 * line);
    vec2 hs = ds - vec2(-0.42, -0.45);
    col += 0.75 * exp(-dot(hs, hs) * 20.0);
    vec2 hg = ds - vec2(0.38, 0.48);
    col += 0.30 * exp(-dot(hg, hg) * 14.0) * vec3(1.0, 0.9, 0.95);
    col = mix(col, vec3(1.0), 0.4 * pop);
    vec4 color = vec4(min(col, vec3(1.0)), 1.0) * edge * alpha * (1.0 - pop);
#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif
    gl_FragColor = color;
}
"#;

/// The active app squished like jelly (a Smithay texture shader over the app's whole area):
/// its height down to `sy`, the bottom edge bowing down by `bow` in the middle, the bottom
/// corners drawn in by `pinch`; the content squeezes with it. Squeezed (`squash`), it darkens
/// toward the thick bottom and catches light along its lower rim.
pub const SQUISH_SHADER: &str = r#"#version 100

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

uniform float sy;
uniform float bow;
uniform float pinch;
uniform float squash;
uniform float aa;           // one pixel, as a fraction of the height
uniform float ysign;

void main() {
    float ys = ysign > 0.0 ? v_coords.y : 1.0 - v_coords.y;     // screen: 0 top .. 1 bottom
    float cx = v_coords.x * 2.0 - 1.0;
    float bottom = sy + bow * (1.0 - cx * cx);
    float t = ys / bottom;
    float hw = 1.0 - pinch * pow(clamp(t, 0.0, 1.0), 6.0);
    float a = (1.0 - smoothstep(bottom - aa, bottom, ys))
            * (1.0 - smoothstep(hw - 1.5 * aa, hw, abs(cx)));
    if (a <= 0.0)
        discard;
    vec2 tuv = vec2(0.5 + 0.5 * clamp(cx / hw, -1.0, 1.0), clamp(t, 0.0, 1.0));
    if (ysign < 0.0)
        tuv.y = 1.0 - tuv.y;
    vec3 c = texture2D(tex, tuv).rgb;
    c *= 1.0 - 0.22 * squash * t * t * t;
    float rim = exp(-pow((t - 0.985) * 45.0, 2.0)) + 0.4 * smoothstep(0.9, 1.0, abs(cx / hw));
    c += squash * (0.32 * rim + 0.10 * smoothstep(0.8, 1.0, t)) * vec3(0.85, 0.95, 1.0);
    vec4 color = vec4(min(c, vec3(1.0)), 1.0) * a * alpha;
#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif
    gl_FragColor = color;
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poke_settles_and_keeps_volume() {
        let mut m = Membrane::default();
        m.poke(40.0, 0.0, 60.0);
        for _ in 0..30 {
            m.step(1.0 / 60.0);
        }
        let h = m.harmonics();
        assert!(h[1] < -0.02, "dented toward +x: a1 {}", h[1]); // dent at angle 0
        assert!(h[0].abs() < 0.02, "volume kept: a0 {}", h[0]);
        m.release();
        let mut t = 0;
        while m.step(1.0 / 60.0) {
            t += 1;
            assert!(t < 600, "never settles");
        }
        assert!(t < 120, "settles in about 2 s, took {t} frames");
    }

    #[test]
    fn pull_bulges_toward_the_finger() {
        let mut m = Membrane::default();
        m.pull(PI / 2.0, 0.6);
        for _ in 0..60 {
            m.step(1.0 / 60.0);
        }
        let h = m.harmonics();
        assert!(h[2] > 0.1, "bulges toward +y (down): b1 {}", h[2]);
    }
}

/// The lock screen's pop (titan-weston.patch, titan_lock_redraw_handler; titan-shell lock.rs) for
/// a bubble in the switcher: a pixel shader drawing, in its element's square, `kind` 0 a droplet
/// of the spray (a white disc of radius `rad` at half opacity with a bright highlight up left) or
/// `kind` 1 the ring the skin leaves (radius `rad`, line width `lw`). Premultiplied white.
pub const SPRAY_SHADER: &str = "precision highp float;
uniform vec2 size;
uniform float alpha;
uniform float kind;
uniform float rad;
uniform float lw;
varying vec2 v_coords;
void main() {
    vec2 p = (v_coords - 0.5) * size;
    float d = length(p);
    float a;
    if (kind < 0.5) {
        float body = clamp(rad - d + 0.5, 0.0, 1.0) * 0.5;
        float shine = clamp(0.35 * rad - length(p + 0.3 * rad) + 0.5, 0.0, 1.0) * 0.9;
        a = 1.0 - (1.0 - body) * (1.0 - shine);
    } else {
        a = clamp(lw * 0.5 - abs(d - rad) + 0.5, 0.0, 1.0);
    }
    gl_FragColor = vec4(a) * alpha;
}
";

