//! An app closing back onto Home: launch.rs the other way round.
//!
//! When an app's window goes (the app quit, or closed its window; not one popped in the
//! switcher, which has its own pop), its last frame is drawn into a texture of its own, and the
//! shell is asked where the app's tile is: `closing N NAME...` (N a serial, the names the
//! window's app_id and the file names of its client's command line, kept at its first frame).
//! It answers `dock N X Y W H` (the tile's place, the page Home shows when it comes back: off
//! the screen when the tile is on another page) or `dock N none`, and hides that tile.
//!
//! The frame then shrinks over SHRINK_MS, easing in and out, its corners rounding to the tile's,
//! the content cropped to the shrinking shape about its middle:
//! - into the tile when it's on the page shown, fading only over the last fifth, as the tile
//!   takes over (the shell is told `docked N 1` then and shows it again, with a splash);
//! - toward the side of the screen its page lies on, at the tile's height, fading out;
//! - with no tile (or no shell), up and off the top, fading out.
//!
//! It's drawn where launch.rs draws: over Home, under the overlay layer.

use std::time::Instant;

use smithay::{
    backend::renderer::{
        Renderer,
        element::{Id, Kind, texture::TextureRenderElement},
        gles::{GlesRenderer, GlesTexProgram, GlesTexture, Uniform, element::TextureShaderElement},
    },
    desktop::Window,
    utils::{Buffer, Logical, Rectangle, Size, Transform},
    wayland::compositor::with_states,
};

use crate::{Comp, switcher::ShellElement};

const SHRINK_MS: f64 = 420.0;
const TILE_RADIUS: f64 = 22.0;
/// the shell's answer may take a moment: the shrink waits for it this long at most
const ASK_MS: f64 = 120.0;

/// a window's names, kept at its first frame (its client may be gone when it closes)
pub struct AppNames(pub Vec<String>);

/// a window popped in the switcher: no shrink, the switcher pops it
pub struct Popped;

enum Target {
    /// not answered yet
    Asked,
    Dock(Rectangle<f64, Logical>),
    Side(Rectangle<f64, Logical>),
    Top(Rectangle<f64, Logical>),
}

struct Closing {
    serial: u32,
    snap: (GlesTexture, Size<i32, Buffer>),
    from: Rectangle<f64, Logical>,
    target: Target,
    asked: Instant,
    start: Option<Instant>,
    /// the shell was told it's landing (the tile shows again under its last fade)
    told: bool,
    /// grey at the start (edge.rs: slid off by the left edge), coloured again as it shrinks
    desat: f64,
    /// the shell's tile image (flip.rs): landing in the tile ends in a flip to it
    icon_path: Option<String>,
    icon: Option<(GlesTexture, Size<i32, Buffer>)>,
}

#[derive(Default)]
pub struct Close {
    anims: Vec<Closing>,
    /// the serial of the last `closing` asked (edge.rs asks with these too)
    pub serial: u32,
    program: Option<GlesTexProgram>,
    flip_program: Option<GlesTexProgram>,
}

impl Close {
    /// a window is shrinking back onto Home (or held there)
    pub fn busy(&self) -> bool {
        !self.anims.is_empty()
    }
}

fn ease_in_out(t: f64) -> f64 {
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

impl Comp {
    fn screen_size(&self) -> (f64, f64) {
        self.output
            .as_ref()
            .and_then(|o| o.current_mode())
            .map(|m| (m.size.w as f64, m.size.h as f64))
            .unwrap_or((720.0, 720.0))
    }

    /// up and off the top: a quarter of the window, from its middle
    fn top_target(&self, from: Rectangle<f64, Logical>) -> Rectangle<f64, Logical> {
        let (w, h) = (from.size.w * 0.25, from.size.h * 0.25);
        Rectangle::new((from.loc.x + (from.size.w - w) / 2.0, -h * 1.2).into(), (w, h).into())
    }

    /// a toplevel is going: its last frame, before it's gone, and the shell asked where to
    pub fn close_window(&mut self, w: &Window) {
        let Some(t) = w.toplevel() else { return };
        let surface = t.wl_surface().clone();
        if with_states(&surface, |s| s.data_map.get::<Popped>().is_some()) || self.switcher.visible() || self.lock.locked() {
            return;
        }
        // from where it is (the left edge's swipe holds it slid aside), greyed as it was there
        let from = self.space.element_geometry(w).map_or_else(|| self.window_area(w).to_f64(), |g| g.to_f64());
        let desat = self.edge_close_desat(w);
        let Some(backend) = self.backend.as_mut() else { return };
        let mut slot = None;
        if let Err(e) = crate::launch::snapshot(backend.renderer(), w, &mut slot) {
            tracing::info!("close: no last frame ({e})");
            return;
        }
        let Some(snap) = slot else { return };
        let mut names = vec![crate::shell_ipc::app_id(w)];
        if let Some(n) = with_states(&surface, |s| s.data_map.get::<AppNames>().map(|n| n.0.clone())) {
            names.extend(n);
        }
        names.retain(|n| !n.is_empty() && !n.starts_with('<') && !n.contains(char::is_whitespace));
        self.close.serial = self.close.serial.wrapping_add(1);
        let serial = self.close.serial;
        let asked = !names.is_empty() && self.shell_event(&format!("closing {serial} {}", names.join(" ")));
        let target = if asked { Target::Asked } else { Target::Top(self.top_target(from)) };
        tracing::info!("close: {serial} {names:?} shrinking ({})", if asked { "asked the shell" } else { "to the top" });
        self.close.anims.push(Closing { serial, snap, from, target, asked: Instant::now(), start: None, told: false, desat, icon_path: None, icon: None });
        self.request_redraw();
    }

    /// `dock N X Y W H` or `dock N none`
    pub fn close_docked(&mut self, rest: &str) {
        let w: Vec<&str> = rest.split_whitespace().collect();
        let Some(serial) = w.first().and_then(|s| s.parse::<u32>().ok()) else { return };
        let n: Vec<f64> = w.iter().skip(1).filter_map(|v| v.parse().ok()).collect();
        // the tile's image for the flip (flip.rs): a last word that isn't a number
        let icon_path = w.last().filter(|v| v.parse::<f64>().is_err() && v.starts_with('/')).map(|v| v.to_string());
        // the left edge's swipe asks too (edge.rs)
        let r = (n.len() == 4).then(|| Rectangle::new((n[0], n[1]).into(), (n[2], n[3]).into()));
        if self.edge_docked(serial, r, icon_path.clone()) {
            return;
        }
        let (sw, _) = self.screen_size();
        let Some(i) = self.close.anims.iter().position(|a| a.serial == serial) else { return };
        let from = self.close.anims[i].from;
        let target = if n.len() == 4 {
            let r = Rectangle::new((n[0], n[1]).into(), (n[2], n[3]).into());
            if r.loc.x + r.size.w < 1.0 {
                Target::Side(Rectangle::new((-r.size.w * 0.9, r.loc.y).into(), r.size))
            } else if r.loc.x > sw - 1.0 {
                Target::Side(Rectangle::new((sw - r.size.w * 0.1, r.loc.y).into(), r.size))
            } else {
                Target::Dock(r)
            }
        } else {
            Target::Top(self.top_target(from))
        };
        tracing::info!(
            "close: {serial} {}",
            match &target {
                Target::Dock(_) => "into its tile",
                Target::Side(_) => "toward its page's side",
                _ => "up off the top (no tile)",
            }
        );
        if matches!(target, Target::Dock(_)) {
            self.close.anims[i].icon_path = icon_path;
        }
        self.close.anims[i].target = target;
        self.request_redraw();
    }

    /// this frame's shrinking windows, front first
    pub fn close_elements(&mut self, renderer: &mut GlesRenderer) -> Vec<ShellElement> {
        if self.close.anims.is_empty() {
            return Vec::new();
        }
        let mut done = Vec::new();
        let mut landing = Vec::new();
        let mut held = Vec::new();
        let mut out = Vec::new();
        for a in self.close.anims.iter_mut() {
            if matches!(a.target, Target::Asked) && a.asked.elapsed().as_secs_f64() * 1000.0 > ASK_MS {
                a.target = Target::Top(Rectangle::new(
                    (a.from.loc.x + a.from.size.w * 0.375, -a.from.size.h * 0.3).into(),
                    (a.from.size.w * 0.25, a.from.size.h * 0.25).into(),
                ));
            }
        }
        if self.close.program.is_none() {
            match crate::launch::round_program(renderer) {
                Ok(p) => self.close.program = Some(p),
                Err(e) => {
                    tracing::warn!("close shader: {e}");
                    self.close.anims.clear();
                    return Vec::new();
                }
            }
        }
        let flip = std::env::var("TITAN_COMP_TEX_FLIP").is_ok_and(|v| v == "1");
        let half = crate::flip::HALF_MS;
        for a in self.close.anims.iter_mut().rev() {
            if a.icon.is_none()
                && let Some(path) = a.icon_path.take()
            {
                a.icon = crate::flip::load_tile(renderer, &path);
            }
            let (to, dock) = match a.target {
                Target::Asked => {
                    // the first frame or two: the window where it was
                    (a.from, false)
                }
                Target::Dock(r) => (r, true),
                Target::Side(r) | Target::Top(r) => (r, false),
            };
            let ms = if matches!(a.target, Target::Asked) { 0.0 } else { a.start.get_or_insert_with(Instant::now).elapsed().as_secs_f64() * 1000.0 };
            let t = (ms / SHRINK_MS).min(1.0);
            // into its tile with its image: a flip ends it (flip.rs), the tile shown after
            let flips = dock && a.icon.is_some();
            if flips {
                let f = (ms - SHRINK_MS) / (2.0 * half);
                if f >= 1.0 {
                    if !a.told {
                        a.told = true;
                        landing.push(a.serial);
                        held.push((a.icon.clone(), crate::flip::arr(to)));
                    }
                    done.push((a.serial, a.told));
                    continue;
                }
                if f >= 0.0 {
                    if self.close.flip_program.is_none() {
                        match crate::flip::program(renderer) {
                            Ok(p) => self.close.flip_program = Some(p),
                            Err(e) => tracing::warn!("flip shader: {e}"),
                        }
                    }
                    if let Some(p) = self.close.flip_program.as_ref() {
                        let (second, angle) = crate::flip::phase(f);
                        let (tex, tsize) = if second { a.icon.clone().unwrap() } else { a.snap.clone() };
                        out.push(crate::flip::face(renderer, p, &tex, tsize, true, crate::flip::arr(to), angle, if second { 0.0 } else { TILE_RADIUS }, 0.0, 1.0));
                        continue;
                    }
                }
            }
            // shrinking to where it flips: drawn by the flip's shader (flat) so it looks the same
            // when the turn starts
            if flips && self.close.flip_program.is_none() {
                match crate::flip::program(renderer) {
                    Ok(p) => self.close.flip_program = Some(p),
                    Err(e) => tracing::warn!("flip shader: {e}"),
                }
            }
            if flips && let Some(p) = self.close.flip_program.as_ref() {
                let e = ease_in_out(t);
                let lerp = |x: f64, y: f64| x + (y - x) * e;
                let rect = [
                    lerp(a.from.loc.x, to.loc.x),
                    lerp(a.from.loc.y, to.loc.y),
                    lerp(a.from.size.w, to.size.w).max(1.0),
                    lerp(a.from.size.h, to.size.h).max(1.0),
                ];
                let (tex, tsize) = a.snap.clone();
                out.push(crate::flip::face(renderer, p, &tex, tsize, true, rect, 0.0, TILE_RADIUS * e, a.desat * (1.0 - e), 1.0));
                continue;
            }
            // into its tile: the tile shows again as the frame fades into it
            if dock && !flips && t >= 0.8 && !a.told {
                a.told = true;
                landing.push(a.serial);
            }
            if t >= 1.0 && !flips {
                done.push((a.serial, a.told));
                continue;
            }
            let e = ease_in_out(t);
            let lerp = |x: f64, y: f64| x + (y - x) * e;
            let rect = [
                lerp(a.from.loc.x, to.loc.x),
                lerp(a.from.loc.y, to.loc.y),
                lerp(a.from.size.w, to.size.w).max(1.0),
                lerp(a.from.size.h, to.size.h).max(1.0),
            ];
            // into the tile: it fades only as it lands; elsewhere it fades on the way
            let alpha = if flips {
                1.0
            } else if dock {
                1.0 - ((t - 0.8) / 0.2).clamp(0.0, 1.0)
            } else {
                1.0 - ((t - 0.35) / 0.65).clamp(0.0, 1.0)
            };
            let radius = TILE_RADIUS * e;
            let (tex, tsize) = a.snap.clone();
            let (tw, th) = (tsize.w as f64, tsize.h as f64);
            let (sw, sh) = if rect[2] / rect[3] > tw / th { (tw, tw * rect[3] / rect[2]) } else { (th * rect[2] / rect[3], th) };
            let src = [(tw - sw) / 2.0, (th - sh) / 2.0, sw, sh];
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
            out.push(ShellElement::from(TextureShaderElement::new(
                el,
                self.close.program.clone().unwrap(),
                vec![
                    Uniform::new("uv0", ((src[0] / tw) as f32, (src[1] / th) as f32)),
                    Uniform::new("uv1", (((src[0] + src[2]) / tw) as f32, ((src[1] + src[3]) / th) as f32)),
                    Uniform::new("size", (rect[2] as f32, rect[3] as f32)),
                    Uniform::new("radius", radius as f32),
                    Uniform::new("desat", (a.desat * (1.0 - e)) as f32),
                ],
            )));
        }
        for serial in landing {
            // the tile shows again (with a splash where the app lands)
            self.shell_event(&format!("docked {serial} 1"));
        }
        // the icon face stays until the shell has drawn its tile there
        for (face, rect) in held {
            self.hand_over(face, rect);
        }
        for (serial, told) in done {
            self.close.anims.retain(|a| a.serial != serial);
            if !told {
                self.shell_event(&format!("docked {serial} 0"));
            }
        }
        self.request_redraw();
        out
    }
}
