//! The water in pOSidian's logo, moving: the discs of water gen-logo.py describes (its
//! *-water.json: each a clip circle holding waves, drawn in order), painted over the logo drawn
//! without them (*-dry), at a time t. A wave is a sine, y = base - peak sin(2 pi (x - x0) /
//! period + 2 pi speed t), filled down to the disc's bottom with a vertical gradient (crest to
//! bottom) at an opacity; t = 0 is the still logo. Shared by titan-splash and titan-about
//! (#[path]), so this needs only serde_json.

use std::f32::consts::TAU;

#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub base: f32,
    pub peak: f32,
    pub period: f32,
    pub x0: f32,
    pub speed: f32,
    pub opacity: f32,
    pub top: f32,
    pub bottom: f32,
    pub stops: Vec<(f32, [f32; 3])>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Water {
    pub cx: f32,
    pub cy: f32,
    pub r: f32,
    pub layers: Vec<Layer>,
}

/// the waters, in the coordinates of a viewBox
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub viewbox: [f32; 4],
    pub waters: Vec<Water>,
}

fn num(v: &serde_json::Value, k: &str) -> Result<f32, String> {
    v.get(k).and_then(|x| x.as_f64()).map(|x| x as f32).ok_or(format!("water: no number {k}"))
}

impl Scene {
    pub fn parse(json: &str) -> Result<Scene, String> {
        let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("water: {e}"))?;
        let vb: Vec<f32> = v["viewbox"].as_array().ok_or("water: no viewbox")?.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
        let viewbox: [f32; 4] = vb.try_into().map_err(|_| "water: viewbox is 4 numbers")?;
        let mut waters = Vec::new();
        for w in v["waters"].as_array().ok_or("water: no waters")? {
            let mut layers = Vec::new();
            for l in w["layers"].as_array().ok_or("water: no layers")? {
                let mut stops = Vec::new();
                for s in l["stops"].as_array().ok_or("water: no stops")? {
                    let o = s[0].as_f64().ok_or("water: stop offset")? as f32;
                    let c = s[1].as_array().ok_or("water: stop colour")?;
                    let ch = |i: usize| c.get(i).and_then(|x| x.as_f64()).map(|x| x as f32 / 255.0).ok_or("water: stop colour");
                    stops.push((o, [ch(0)?, ch(1)?, ch(2)?]));
                }
                if stops.is_empty() {
                    return Err("water: a wave without colours".into());
                }
                layers.push(Layer {
                    base: num(l, "base")?,
                    peak: num(l, "peak")?,
                    period: num(l, "period")?,
                    x0: num(l, "x0")?,
                    speed: num(l, "speed")?,
                    opacity: num(l, "opacity")?,
                    top: num(l, "top")?,
                    bottom: num(l, "bottom")?,
                    stops,
                });
            }
            waters.push(Water { cx: num(w, "cx")?, cy: num(w, "cy")?, r: num(w, "r")?, layers });
        }
        Ok(Scene { viewbox, waters })
    }

    /// the waters on a w x h picture of the viewBox (scaled to fit and centred, as an SVG's
    /// default preserveAspectRatio draws it)
    pub fn fit(&self, w: f32, h: f32) -> Vec<Water> {
        let [vx, vy, vw, vh] = self.viewbox;
        let k = (w / vw).min(h / vh);
        let (dx, dy) = ((w - vw * k) / 2.0 - vx * k, (h - vh * k) / 2.0 - vy * k);
        self.waters
            .iter()
            .map(|wt| Water {
                cx: wt.cx * k + dx,
                cy: wt.cy * k + dy,
                r: wt.r * k,
                layers: wt
                    .layers
                    .iter()
                    .map(|l| Layer {
                        base: l.base * k + dy,
                        peak: l.peak * k,
                        period: l.period * k,
                        x0: l.x0 * k + dx,
                        top: l.top * k + dy,
                        bottom: l.bottom * k + dy,
                        ..l.clone()
                    })
                    .collect(),
            })
            .collect()
    }
}

impl Layer {
    fn colour(&self, y: f32) -> [f32; 3] {
        let g = ((y - self.top) / (self.bottom - self.top).max(1e-3)).clamp(0.0, 1.0);
        let s = &self.stops;
        if g <= s[0].0 {
            return s[0].1;
        }
        for p in s.windows(2) {
            if g <= p[1].0 {
                let f = (g - p[0].0) / (p[1].0 - p[0].0).max(1e-6);
                return [0, 1, 2].map(|i| p[0].1[i] + (p[1].1[i] - p[0].1[i]) * f);
            }
        }
        s[s.len() - 1].1
    }
}

impl Water {
    /// the pixels it can cover: x0, y0, x1, y1 (exclusive), within w x h; from its highest crest
    /// down (nothing above that ever changes)
    pub fn bounds(&self, w: usize, h: usize) -> (usize, usize, usize, usize) {
        let c = |v: f32, n: usize| (v.max(0.0) as usize).min(n);
        let crest = self.layers.iter().map(|l| l.base - l.peak).fold(f32::MAX, f32::min);
        (
            c((self.cx - self.r).floor() - 1.0, w),
            c((self.cy - self.r).max(crest).floor() - 2.0, h),
            c((self.cx + self.r).ceil() + 1.0, w),
            c((self.cy + self.r).ceil() + 1.0, h),
        )
    }

    /// paint it at time t (seconds) over a straight-alpha RGBA picture, w x h at stride bytes a
    /// row; only inside bounds()
    pub fn paint(&self, rgba: &mut [u8], w: usize, h: usize, stride: usize, t: f32) {
        let (x0, y0, x1, y1) = self.bounds(w, h);
        for l in &self.layers {
            // the gradient's colour by row
            let cols: Vec<[f32; 3]> = (y0..y1).map(|y| l.colour(y as f32 + 0.5)).collect();
            // the phase in whole turns first: exact at each period, precise however long t runs
            let ph = TAU * (l.speed * t).rem_euclid(1.0);
            let k = TAU / l.period;
            for x in x0..x1 {
                let xc = x as f32 + 0.5;
                let a = k * (xc - l.x0) + ph;
                let yw = l.base - l.peak * a.sin();
                // the edge's softness: one pixel across the wave, whatever its slope
                let norm = (1.0 + (l.peak * k * a.cos()).powi(2)).sqrt();
                let start = ((yw - 1.0).floor().max(y0 as f32) as usize).max(y0);
                for y in start..y1 {
                    let yc = y as f32 + 0.5;
                    let cw = ((yc - yw) / norm + 0.5).clamp(0.0, 1.0);
                    let d = self.r - ((xc - self.cx).powi(2) + (yc - self.cy).powi(2)).sqrt();
                    let cc = (d + 0.5).clamp(0.0, 1.0);
                    let sa = l.opacity * cw * cc;
                    if sa <= 0.0 {
                        continue;
                    }
                    let col = cols[y - y0];
                    let p = &mut rgba[y * stride + x * 4..][..4];
                    // source over, straight alpha
                    let da = p[3] as f32 / 255.0;
                    let oa = sa + da * (1.0 - sa);
                    for i in 0..3 {
                        let dc = p[i] as f32 / 255.0;
                        let v = (col[i] * sa + dc * da * (1.0 - sa)) / oa.max(1e-6);
                        p[i] = (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                    }
                    p[3] = (oa * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JSON: &str = r#"{"viewbox":[0,10,100,50],"waters":[{"cx":20,"cy":30,"r":8,"layers":[
        {"base":30,"peak":2,"period":16,"x0":10,"speed":0.5,"opacity":1,"top":28,"bottom":40,
         "stops":[[0,[255,0,0]],[1,[0,0,255]]]}]}]}"#;

    #[test]
    fn parses_and_fits() {
        let s = Scene::parse(JSON).unwrap();
        assert_eq!(s.viewbox, [0.0, 10.0, 100.0, 50.0]);
        // 200 x 200: twice the size, centred down by 50, the viewBox's y of 10 taken off
        let w = &s.fit(200.0, 200.0)[0];
        assert_eq!((w.cx, w.cy, w.r), (40.0, 90.0, 16.0));
        assert_eq!((w.layers[0].base, w.layers[0].period, w.layers[0].x0), (90.0, 32.0, 20.0));
        assert!(Scene::parse("{}").is_err());
    }

    #[test]
    fn fills_below_the_wave_inside_the_disc() {
        let w = &Scene::parse(JSON).unwrap().fit(100.0, 50.0)[0]; // the viewBox's own size
        let (wd, ht) = (40, 45);
        let mut px = vec![0u8; wd * ht * 4];
        w.paint(&mut px, wd, ht, wd * 4, 0.0);
        let at = |x: usize, y: usize| &px[(y * wd + x) * 4..][..4];
        // the centre, below the wave: opaque, between red and blue
        let c = at(20, 25);
        assert_eq!(c[3], 255);
        assert!(c[0] > 0 && c[2] > 0);
        // above the wave and outside the disc: untouched
        assert_eq!(at(20, 14), [0, 0, 0, 0]);
        assert_eq!(at(20, 29), [0, 0, 0, 0]);
        assert_eq!(at(10, 26), [0, 0, 0, 0]);
    }

    #[test]
    fn moves_and_loops() {
        let w = &Scene::parse(JSON).unwrap().fit(100.0, 50.0)[0];
        let draw = |t: f32| {
            let mut px = vec![0u8; 40 * 45 * 4];
            w.paint(&mut px, 40, 45, 160, t);
            px
        };
        // speed 0.5: a period every 2 s
        assert_ne!(draw(0.0), draw(0.5));
        assert_eq!(draw(0.0), draw(2.0));
    }
}
