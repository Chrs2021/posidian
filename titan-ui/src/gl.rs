//! Shader nodes on every GTK 4: the water (droplet.glsl, vial.glsl, liquid.glsl) and the shell's
//! lens. GTK 4.8 ran our GLSL as GskGLShader nodes; GTK 4.16 deprecated them and 4.18 (Debian 13)
//! removed the renderer that ran them, so there the water fell back to its CSS look. Here a shader
//! runs in a GL context of our own (one per display: GDK has every context share textures with
//! its renderer's), drawn into a texture the size of its node, and the node is that texture (a
//! GdkGLTexture, in GTK since 4.0). The GLSL is unchanged: a prelude stands in for GSK's
//! (mainImage, fragCoord top-down in node px, uv counting up, GskTexture on u_source).
//!
//! What a shader sees through it (GSK's child texture, u_source) is described, not drawn: a
//! texture placed in the widget (the wallpaper, the lock screen's back) and up to LAYERS layers over
//! it (fills, rounded fills and gradients, inset lines, borders), which the prelude composites
//! wherever the shader samples, so a node is one pass and no offscreen child.
//!
//! TITAN_UI_GSK_SHADERS=1 takes the old path (GskGLShader, GTK 4.8 only), to compare the two.

use glow::HasContext;
use gtk::{gdk, glib, graphene, gsk, prelude::*};
use std::{cell::RefCell, collections::HashMap, num::NonZeroU32, rc::Rc};

/// the most layers a Behind holds
pub const LAYERS: usize = 6;

/// One layer of what shows through a shader node, in the widget's coordinates (as the old child
/// closures drew it). Rounded rectangles have one radius (their first corner's).
#[derive(Clone, Debug)]
pub enum Layer {
    /// a colour over the whole node
    Fill(gdk::RGBA),
    /// a colour within a rounded rectangle
    Rounded(gdk::RGBA, gsk::RoundedRect),
    /// a vertical gradient (top, bottom colour) within a rounded rectangle, over its height
    Gradient(gdk::RGBA, gdk::RGBA, gsk::RoundedRect),
    /// an inset shadow with no blur or spread: the rounded rectangle, less itself moved by (dx, dy)
    Inset(gdk::RGBA, gsk::RoundedRect, f32, f32),
    /// a border of this width inside the rounded rectangle
    Border(gdk::RGBA, gsk::RoundedRect, f32),
}

/// What shows through a shader node (GSK's child): a texture where it lies in the widget, then
/// the layers over it, in order. Empty: nothing (see-through by alpha).
#[derive(Clone, Debug, Default)]
pub struct Behind {
    pub back: Option<(gdk::Texture, graphene::Rect)>,
    pub layers: Vec<Layer>,
}

impl Behind {
    pub fn texture(tex: gdk::Texture, at: graphene::Rect) -> Behind {
        Behind { back: Some((tex, at)), layers: Vec::new() }
    }

    pub fn layer(mut self, l: Layer) -> Behind {
        self.layers.push(l);
        self
    }

    /// as render nodes, clipped to the shader's bounds (the old path's child)
    pub fn snapshot(&self, s: &gtk::Snapshot, bounds: &graphene::Rect) {
        s.push_clip(bounds);
        if let Some((tex, at)) = &self.back {
            s.append_texture(tex, at);
        }
        for l in &self.layers {
            match l {
                Layer::Fill(c) => s.append_color(c, bounds),
                Layer::Rounded(c, rr) => {
                    s.push_rounded_clip(rr);
                    s.append_color(c, rr.bounds());
                    s.pop();
                }
                Layer::Gradient(top, bottom, rr) => {
                    let b = rr.bounds();
                    s.push_rounded_clip(rr);
                    s.append_linear_gradient(
                        b,
                        &graphene::Point::new(b.x(), b.y()),
                        &graphene::Point::new(b.x(), b.y() + b.height()),
                        &[gsk::ColorStop::new(0.0, *top), gsk::ColorStop::new(1.0, *bottom)],
                    );
                    s.pop();
                }
                Layer::Inset(c, rr, dx, dy) => s.append_inset_shadow(rr, c, *dx, *dy, 0.0, 0.0),
                Layer::Border(c, rr, w) => s.append_border(rr, &[*w; 4], &[*c; 4]),
            }
        }
        s.pop();
    }
}

/// the old path, GskGLShader (TITAN_UI_GSK_SHADERS=1)
fn gsk_path() -> bool {
    thread_local!(static ON: bool = std::env::var("TITAN_UI_GSK_SHADERS").is_ok_and(|v| v == "1"));
    ON.with(|o| *o)
}

/// Draw a shader node: `sh` holds the GLSL and its uniforms (all vec4; `args` is its argument
/// block, in floats, as for push_gl_shader), over `bounds` (widget px), `behind` what shows
/// through it. False when no shader can run (GTK's Cairo renderer, no GL): the caller draws its
/// fallback.
pub fn push(s: &gtk::Snapshot, widget: &impl IsA<gtk::Widget>, sh: &gsk::GLShader, bounds: &graphene::Rect, args: &[f32], behind: &Behind) -> bool {
    if gsk_path() {
        return push_gsk(s, widget, sh, bounds, args, behind);
    }
    if bounds.width() <= 0.0 || bounds.height() <= 0.0 {
        return true;
    }
    let scale = widget.scale_factor().max(1);
    let tex = STATE.with(|st| {
        let mut st = st.borrow_mut();
        if st.is_none() {
            *st = Some(Gl::new(&widget.display()));
        }
        match st.as_mut().unwrap() {
            Ok(g) => g.draw(sh, bounds, scale, args, behind),
            Err(_) => None,
        }
    });
    let Some(tex) = tex else { return false };
    s.append_texture(&tex, bounds);
    true
}

/// whether shaders run here at all (the first use sets up the GL context and says)
pub fn available(widget: &impl IsA<gtk::Widget>, sh: &gsk::GLShader) -> bool {
    if gsk_path() {
        return gsk_compiled(widget, sh);
    }
    STATE.with(|st| {
        let mut st = st.borrow_mut();
        if st.is_none() {
            *st = Some(Gl::new(&widget.display()));
        }
        match st.as_mut().unwrap() {
            Ok(g) => g.program(sh).is_some(),
            Err(_) => false,
        }
    })
}

fn gsk_compiled(widget: &impl IsA<gtk::Widget>, sh: &gsk::GLShader) -> bool {
    thread_local!(static DONE: RefCell<HashMap<usize, bool>> = RefCell::new(HashMap::new()));
    let key = sh.as_ptr() as usize;
    if let Some(ok) = DONE.with(|d| d.borrow().get(&key).copied()) {
        return ok;
    }
    let Some(r) = widget.native().and_then(|n| n.renderer()) else { return false };
    #[allow(deprecated)]
    let ok = sh.compile(&r).is_ok();
    DONE.with(|d| d.borrow_mut().insert(key, ok));
    ok
}

#[allow(deprecated)]
fn push_gsk(s: &gtk::Snapshot, widget: &impl IsA<gtk::Widget>, sh: &gsk::GLShader, bounds: &graphene::Rect, args: &[f32], behind: &Behind) -> bool {
    if !gsk_compiled(widget, sh) {
        return false;
    }
    let bytes = glib::Bytes::from_owned(args.iter().flat_map(|v| v.to_ne_bytes()).collect::<Vec<u8>>());
    s.push_gl_shader(sh, bounds, bytes);
    if sh.n_textures() > 0 {
        behind.snapshot(s, bounds);
        s.gl_shader_pop_texture();
    }
    s.pop();
    true
}

thread_local! {
    static STATE: RefCell<Option<Result<Gl, ()>>> = const { RefCell::new(None) };
}

struct Program {
    prog: glow::Program,
    /// each of the shader's uniforms: its location and its float offset in the argument block
    args: Vec<(Option<glow::UniformLocation>, usize)>,
    size: Option<glow::UniformLocation>,
    scale: Option<glow::UniformLocation>,
    origin: Option<glow::UniformLocation>,
    back: Option<glow::UniformLocation>,
    source: Option<glow::UniformLocation>,
    nlay: Option<glow::UniformLocation>,
    lcol: Option<glow::UniformLocation>,
    lcol2: Option<glow::UniformLocation>,
    lrect: Option<glow::UniformLocation>,
    lpar: Option<glow::UniformLocation>,
}

struct Gl {
    ctx: gdk::GLContext,
    gl: glow::Context,
    es: bool,
    /// by the GLShader (ours live as long as the program): None when it didn't compile
    programs: HashMap<usize, Option<Program>>,
    /// textures behind the shaders (the wallpaper, the lock screen's back), each uploaded once
    backs: Vec<(glib::WeakRef<gdk::Texture>, glow::Texture)>,
    /// 1x1 transparent: u_source when there is nothing behind
    empty: glow::Texture,
    fbo: glow::Framebuffer,
    vao: Option<glow::VertexArray>,
    /// node textures GTK has let go of (id, width, height), to be used again
    free: Rc<RefCell<Vec<(u32, i32, i32)>>>,
    _lib: libloading::Library,
}

const VERTEX: &str = "
void main()
{
  /* one triangle over the whole viewport */
  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
";

/// GSK's side of the GLSL, ours: what shows through (u_source and Behind's layers), GskTexture
const PRELUDE: &str = "
uniform vec2 titan_size;
uniform float titan_scale;
uniform vec2 titan_origin;
uniform vec4 titan_back;
uniform sampler2D u_source;
uniform int titan_nlay;
uniform vec4 titan_lcol[6];
uniform vec4 titan_lcol2[6];
uniform vec4 titan_lrect[6];
uniform vec4 titan_lpar[6];
out vec4 titan_out;

float titan_rr(vec2 p, vec4 r, float rad)
{
  vec2 h = r.zw * 0.5;
  vec2 q = abs(p - (r.xy + h)) - h + rad;
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - rad;
}

float titan_cover(float d)
{
  return clamp(0.5 - d, 0.0, 1.0);
}

/* what shows through at p (widget px), premultiplied */
vec4 titan_behind(vec2 p)
{
  vec4 c = vec4(0.0);
  if (titan_back.z > 0.0) {
    vec2 t = (p - titan_back.xy) / titan_back.zw;
    if (t.x >= 0.0 && t.y >= 0.0 && t.x <= 1.0 && t.y <= 1.0)
      c = texture(u_source, t);
  }
  for (int i = 0; i < 6; i++) {
    if (i >= titan_nlay)
      break;
    vec4 r = titan_lrect[i], par = titan_lpar[i];
    vec4 col = titan_lcol[i];
    float rad = par.x, kind = par.y, cov = 1.0;
    if (kind > 0.5) {
      float inside = titan_cover(titan_rr(p, r, rad));
      if (kind < 1.5) {
        cov = inside;
      } else if (kind < 2.5) {
        float k = clamp((p.y - r.y) / max(r.w, 1.0), 0.0, 1.0);
        col = mix(col, titan_lcol2[i], k);
        cov = inside;
      } else if (kind < 3.5) {
        cov = inside * (1.0 - titan_cover(titan_rr(p - par.zw, r, rad)));
      } else {
        float w = par.z;
        cov = inside * (1.0 - titan_cover(titan_rr(p, r + vec4(w, w, -2.0 * w, -2.0 * w), max(rad - w, 0.0))));
      }
    }
    c = col * cov + c * (1.0 - col.a * cov);
  }
  return c;
}

/* GSK's: the child at t (0..1 over the node, counting up from its bottom) */
vec4 GskTexture(sampler2D s, vec2 t)
{
  return titan_behind(titan_origin + vec2(t.x, 1.0 - t.y) * titan_size);
}
";

/// after the shader: GSK's main. The node's texture is drawn upside down in GL's terms, its first
/// row the top (GTK reads a GL texture that way), so gl_FragCoord counts down from the top.
const MAIN: &str = "
void main()
{
  vec2 fragCoord = gl_FragCoord.xy / titan_scale;
  vec2 uv = vec2(fragCoord.x / titan_size.x, 1.0 - fragCoord.y / titan_size.y);
  vec4 c;
  mainImage(c, fragCoord, titan_size, uv);
  titan_out = c;
}
";

fn premul(c: &gdk::RGBA) -> [f32; 4] {
    let a = c.alpha();
    [c.red() * a, c.green() * a, c.blue() * a, a]
}

impl Gl {
    /// the display's own GL context, its functions through libepoxy (which GTK uses)
    fn new(display: &gdk::Display) -> Result<Gl, ()> {
        let fail = |what: &str| eprintln!("titan-ui: shaders off: {what} (the water draws its CSS look)");
        let ctx = display.create_gl_context().map_err(|e| fail(&e.to_string()))?;
        ctx.realize().map_err(|e| fail(&e.to_string()))?;
        ctx.make_current();
        let lib = unsafe { libloading::Library::new("libepoxy.so.0") }.map_err(|e| fail(&e.to_string()))?;
        // libepoxy's entry points are variables named epoxy_glFoo holding the function
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                let sym = format!("epoxy_{name}\0");
                match lib.get::<*const *const std::ffi::c_void>(sym.as_bytes()) {
                    Ok(p) => **p,
                    Err(_) => std::ptr::null(),
                }
            })
        };
        let es = ctx.uses_es();
        unsafe {
            let empty = gl.create_texture().map_err(|e| fail(&e))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(empty));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, 1, 1, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&[0u8; 4])));
            let fbo = gl.create_framebuffer().map_err(|e| fail(&e))?;
            let vao = gl.create_vertex_array().ok();
            Ok(Gl { ctx, gl, es, programs: HashMap::new(), backs: Vec::new(), empty, fbo, vao, free: Rc::default(), _lib: lib })
        }
    }

    fn program(&mut self, sh: &gsk::GLShader) -> Option<&Program> {
        let key = sh.as_ptr() as usize;
        if !self.programs.contains_key(&key) {
            self.ctx.make_current();
            let p = self.build(sh);
            self.programs.insert(key, p);
        }
        self.programs.get(&key).unwrap().as_ref()
    }

    #[allow(deprecated)]
    fn build(&self, sh: &gsk::GLShader) -> Option<Program> {
        let src = String::from_utf8_lossy(&sh.source()).to_string();
        let head = if self.es { "#version 300 es\nprecision highp float;\nprecision highp int;\n" } else { "#version 150\n" };
        let gl = &self.gl;
        unsafe {
            let compile = |kind: u32, text: &str| -> Option<glow::Shader> {
                let s = gl.create_shader(kind).ok()?;
                gl.shader_source(s, text);
                gl.compile_shader(s);
                if !gl.get_shader_compile_status(s) {
                    eprintln!("titan-ui: shader: {}", gl.get_shader_info_log(s));
                    gl.delete_shader(s);
                    return None;
                }
                Some(s)
            };
            let vs = compile(glow::VERTEX_SHADER, &format!("{head}{VERTEX}"))?;
            let fs = compile(glow::FRAGMENT_SHADER, &format!("{head}{PRELUDE}\n#line 1\n{src}\n{MAIN}"))?;
            let prog = gl.create_program().ok()?;
            gl.attach_shader(prog, vs);
            gl.attach_shader(prog, fs);
            gl.link_program(prog);
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            if !gl.get_program_link_status(prog) {
                eprintln!("titan-ui: shader: {}", gl.get_program_info_log(prog));
                return None;
            }
            let at = |n: &str| gl.get_uniform_location(prog, n);
            let args = (0..sh.n_uniforms()).map(|i| (at(sh.uniform_name(i).as_str()), sh.uniform_offset(i) as usize / 4)).collect();
            Some(Program {
                prog,
                args,
                size: at("titan_size"),
                scale: at("titan_scale"),
                origin: at("titan_origin"),
                back: at("titan_back"),
                source: at("u_source"),
                nlay: at("titan_nlay"),
                lcol: at("titan_lcol"),
                lcol2: at("titan_lcol2"),
                lrect: at("titan_lrect"),
                lpar: at("titan_lpar"),
            })
        }
    }

    /// the GL texture for a texture behind a shader, uploaded on first use; textures that have
    /// gone are dropped here
    fn back(&mut self, tex: &gdk::Texture) -> Option<glow::Texture> {
        let gl = &self.gl;
        self.backs.retain(|(w, t)| {
            let live = w.upgrade().is_some();
            if !live {
                unsafe { gl.delete_texture(*t) };
            }
            live
        });
        if let Some((_, t)) = self.backs.iter().find(|(w, _)| w.upgrade().as_ref() == Some(tex)) {
            return Some(*t);
        }
        let (w, h) = (tex.width(), tex.height());
        let stride = 4 * w as usize;
        let mut px = vec![0u8; stride * h as usize];
        // GDK's default format: premultiplied B, G, R, A bytes; GL wants R, G, B, A
        tex.download(&mut px, stride);
        for p in px.chunks_exact_mut(4) {
            p.swap(0, 2);
        }
        unsafe {
            let t = gl.create_texture().ok()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w, h, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&px)));
            for (k, v) in [(glow::TEXTURE_MIN_FILTER, glow::LINEAR), (glow::TEXTURE_MAG_FILTER, glow::LINEAR), (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE), (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE)] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
            }
            self.backs.push((tex.downgrade(), t));
            Some(t)
        }
    }

    /// a texture for a node's drawing: one GTK let go of, of the same size, or a new one
    fn target(&mut self, w: i32, h: i32) -> Option<glow::Texture> {
        let gl = &self.gl;
        let mut free = self.free.borrow_mut();
        if let Some(i) = free.iter().position(|&(_, fw, fh)| (fw, fh) == (w, h)) {
            let (id, _, _) = free.swap_remove(i);
            return Some(glow::NativeTexture(NonZeroU32::new(id)?));
        }
        // more kept than a screen's worth of nodes: sizes no longer drawn go
        while free.len() > 48 {
            let (id, _, _) = free.remove(0);
            if let Some(n) = NonZeroU32::new(id) {
                unsafe { gl.delete_texture(glow::NativeTexture(n)) };
            }
        }
        unsafe {
            let t = gl.create_texture().ok()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w, h, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            for (k, v) in [(glow::TEXTURE_MIN_FILTER, glow::LINEAR), (glow::TEXTURE_MAG_FILTER, glow::LINEAR)] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
            }
            Some(t)
        }
    }

    fn draw(&mut self, sh: &gsk::GLShader, bounds: &graphene::Rect, scale: i32, args: &[f32], behind: &Behind) -> Option<gdk::Texture> {
        self.program(sh)?;
        self.ctx.make_current();
        let back = match &behind.back {
            Some((t, at)) => self.back(t).map(|g| (g, *at)),
            None => None,
        };
        let (w, h) = ((bounds.width() * scale as f32).ceil() as i32, (bounds.height() * scale as f32).ceil() as i32);
        let out = self.target(w, h)?;
        let p = self.programs.get(&(sh.as_ptr() as usize))?.as_ref()?;
        let gl = &self.gl;
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(out), 0);
            gl.viewport(0, 0, w, h);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.use_program(Some(p.prog));
            if self.vao.is_some() {
                gl.bind_vertex_array(self.vao);
            }
            for (loc, off) in &p.args {
                if loc.is_some() && off + 4 <= args.len() {
                    gl.uniform_4_f32_slice(loc.as_ref(), &args[*off..off + 4]);
                }
            }
            gl.uniform_2_f32(p.size.as_ref(), bounds.width(), bounds.height());
            gl.uniform_1_f32(p.scale.as_ref(), scale as f32);
            gl.uniform_2_f32(p.origin.as_ref(), bounds.x(), bounds.y());
            gl.active_texture(glow::TEXTURE0);
            match back {
                Some((t, at)) => {
                    gl.bind_texture(glow::TEXTURE_2D, Some(t));
                    gl.uniform_4_f32(p.back.as_ref(), at.x(), at.y(), at.width(), at.height());
                }
                None => {
                    gl.bind_texture(glow::TEXTURE_2D, Some(self.empty));
                    gl.uniform_4_f32(p.back.as_ref(), 0.0, 0.0, 0.0, 0.0);
                }
            }
            gl.uniform_1_i32(p.source.as_ref(), 0);
            let n = behind.layers.len().min(LAYERS);
            let (mut col, mut col2, mut rect, mut par) = ([0f32; 4 * LAYERS], [0f32; 4 * LAYERS], [0f32; 4 * LAYERS], [0f32; 4 * LAYERS]);
            let rr = |r: &gsk::RoundedRect| {
                let b = r.bounds();
                ([b.x(), b.y(), b.width(), b.height()], r.corner()[0].width())
            };
            for (i, l) in behind.layers.iter().take(n).enumerate() {
                let (c, c2, r, kind, rad, a, b) = match l {
                    Layer::Fill(c) => (premul(c), [0.0; 4], [0.0; 4], 0.0, 0.0, 0.0, 0.0),
                    Layer::Rounded(c, x) => {
                        let (r, rad) = rr(x);
                        (premul(c), [0.0; 4], r, 1.0, rad, 0.0, 0.0)
                    }
                    Layer::Gradient(t, bo, x) => {
                        let (r, rad) = rr(x);
                        (premul(t), premul(bo), r, 2.0, rad, 0.0, 0.0)
                    }
                    Layer::Inset(c, x, dx, dy) => {
                        let (r, rad) = rr(x);
                        (premul(c), [0.0; 4], r, 3.0, rad, *dx, *dy)
                    }
                    Layer::Border(c, x, bw) => {
                        let (r, rad) = rr(x);
                        (premul(c), [0.0; 4], r, 4.0, rad, *bw, 0.0)
                    }
                };
                col[4 * i..4 * i + 4].copy_from_slice(&c);
                col2[4 * i..4 * i + 4].copy_from_slice(&c2);
                rect[4 * i..4 * i + 4].copy_from_slice(&r);
                par[4 * i..4 * i + 4].copy_from_slice(&[rad, kind, a, b]);
            }
            gl.uniform_1_i32(p.nlay.as_ref(), n as i32);
            gl.uniform_4_f32_slice(p.lcol.as_ref(), &col);
            gl.uniform_4_f32_slice(p.lcol2.as_ref(), &col2);
            gl.uniform_4_f32_slice(p.lrect.as_ref(), &rect);
            gl.uniform_4_f32_slice(p.lpar.as_ref(), &par);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            // GTK's renderer samples it from its own context: what's drawn has to be sent
            gl.flush();
        }
        let id = out.0.get();
        let free = self.free.clone();
        let tex = unsafe { gdk::GLTexture::with_release_func(&self.ctx, id, w, h, move || free.borrow_mut().push((id, w, h))) };
        Some(tex.upcast())
    }
}
