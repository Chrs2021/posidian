//! Home and the lock screen on the GPU: GTK's render nodes instead of one full-screen Cairo
//! drawing a frame. What is still at rest (the wallpaper and the static layer, the clock's cards,
//! the tiles and the pills, the bubble's skin) is drawn once with Cairo, as before, and uploaded
//! once as a texture; a frame is then a list of textures, moves, fades and clips that the GL
//! renderer composites on the Mali, plus the lock bubble's lens as a shader (lens.glsl). Cairo
//! still draws, into small nodes of their own, only what changes shape from frame to frame (a
//! tile or pill under the finger, a card mid-flip, the page cube's sides, the pop's spray).

use gtk::{
    cairo::{Context, Format, ImageSurface},
    gdk, glib, graphene, gsk,
    prelude::*,
};
use std::collections::HashMap;

/// Textures made from Cairo surfaces, each uploaded once. Keyed by the surface; an entry holds
/// its surface, so the key can't be reused by another while it's here. Entries no frame used for
/// KEEP frames go (sweep): the tiles of another page stay up through a turn. A surface must not
/// be drawn into again after it has been shown: the caches here always make a new one.
#[derive(Default)]
pub struct Textures {
    map: HashMap<usize, (ImageSurface, gdk::Texture, u64)>,
    frame: u64,
}

const KEEP: u64 = 120;

impl Textures {
    pub fn get(&mut self, s: &ImageSurface) -> gdk::Texture {
        let key = s.to_raw_none() as usize;
        if let Some(e) = self.map.get_mut(&key) {
            e.2 = self.frame;
            return e.1.clone();
        }
        let t = texture(s);
        self.map.insert(key, (s.clone(), t.clone(), self.frame));
        t
    }

    /// the end of a frame: what hasn't been used for KEEP frames goes
    pub fn sweep(&mut self) {
        let f = self.frame;
        self.map.retain(|_, e| f.saturating_sub(e.2) < KEEP);
        self.frame += 1;
    }
}

/// A shader (ours, in the source; titan_ui::gl runs it, on any GTK 4), set up on first use; when
/// it can't run (no GL: GTK's Cairo renderer) the caller draws on the CPU instead
pub struct Shader {
    sh: gsk::GLShader,
    u: HashMap<String, usize>,
    size: usize,
    ok: Option<bool>,
}

impl Shader {
    pub fn new(src: &'static str) -> Shader {
        let sh = gsk::GLShader::from_bytes(&glib::Bytes::from_static(src.as_bytes()));
        let (u, size) = uniforms_of(&sh);
        Shader { sh, u, size, ok: None }
    }

    pub fn ready<W: IsA<gtk::Widget>>(&mut self, widget: &W) -> bool {
        if let Some(ok) = self.ok {
            return ok;
        }
        let ok = titan_ui::gl::available(widget, &self.sh);
        if !ok {
            eprintln!("titan-shell: no shader (drawn on the CPU)");
        }
        self.ok = Some(ok);
        ok
    }

    /// the argument block: each uniform (all vec4) by name
    pub fn args(&self, vals: &[(&str, [f32; 4])]) -> Vec<f32> {
        let mut a = vec![0f32; self.size];
        for (name, v) in vals {
            if let Some(&k) = self.u.get(*name) {
                a[k..k + 4].copy_from_slice(v);
            }
        }
        a
    }

    pub fn shader(&self) -> &gsk::GLShader {
        &self.sh
    }
}

/// a Cairo image as a texture (ARGB32 is premultiplied BGRA in memory on the phone; RGB24 the
/// same with the alpha byte unset, so it's set)
pub fn texture(s: &ImageSurface) -> gdk::Texture {
    s.flush();
    let (w, h, stride) = (s.width(), s.height(), s.stride() as usize);
    let opaque = s.format() == Format::Rgb24;
    let mut bytes = Vec::new();
    let _ = s.with_data(|d| {
        bytes = d.to_vec();
        if opaque {
            for px in bytes.chunks_exact_mut(4) {
                px[3] = 0xff;
            }
        }
    });
    if bytes.len() < stride * h.max(0) as usize {
        bytes.resize(stride * h.max(0) as usize, 0);
    }
    gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::B8g8r8a8Premultiplied, &glib::Bytes::from_owned(bytes), stride).upcast()
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, w as f32, h as f32)
}

/// a surface at (x, y), its own size, `alpha` opaque
pub fn image(s: &gtk::Snapshot, tex: &mut Textures, img: &ImageSurface, x: f64, y: f64, alpha: f64) {
    if alpha <= 0.0 {
        return;
    }
    let t = tex.get(img);
    if alpha < 1.0 {
        s.push_opacity(alpha);
    }
    s.append_texture(&t, &rect(x, y, img.width() as f64, img.height() as f64));
    if alpha < 1.0 {
        s.pop();
    }
}

/// a Cairo node over (x, y, w, h), whole pixels out: its context draws in the snapshot's own
/// coordinates and is clipped to the box
pub fn cairo(s: &gtk::Snapshot, x: f64, y: f64, w: f64, h: f64) -> Context {
    let (x0, y0) = (x.floor(), y.floor());
    let (x1, y1) = ((x + w).ceil(), (y + h).ceil());
    s.append_cairo(&rect(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0)))
}

/// draw::shadow on the GPU: a rounded box's shadow `dy` px down, blurred `blur` px (draw::shadow's
/// three box blurs of radius blur/2 come to a Gaussian of about that blur radius), only outside
/// the box
#[allow(clippy::too_many_arguments)]
pub fn shadow(s: &gtk::Snapshot, x: f64, y: f64, w: f64, h: f64, r: f64, dy: f64, blur: f64, alpha: f64) {
    let rr = gsk::RoundedRect::from_rect(rect(x, y, w, h), r as f32);
    s.append_outset_shadow(&rr, &gdk::RGBA::new(0.0, 0.0, 0.0, alpha as f32), 0.0, dy as f32, 0.0, blur as f32);
}

/// a filled circle (the page dots)
pub fn dot(s: &gtk::Snapshot, cx: f64, cy: f64, r: f64, rgba: gdk::RGBA) {
    let b = rect(cx - r, cy - r, 2.0 * r, 2.0 * r);
    s.push_rounded_clip(&gsk::RoundedRect::from_rect(b, r as f32));
    s.append_color(&rgba, &b);
    s.pop();
}

/// a GLShader's uniforms: name -> float index into its argument block, and the block's size
pub fn uniforms_of(sh: &gsk::GLShader) -> (HashMap<String, usize>, usize) {
    let mut m = HashMap::new();
    for i in 0..sh.n_uniforms() {
        m.insert(sh.uniform_name(i).to_string(), sh.uniform_offset(i) as usize / 4);
    }
    (m, sh.args_size() / 4)
}
