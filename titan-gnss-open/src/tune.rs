//! Following the receiver clock (TITAN_GNSS_TUNE=1). The GPS search term (geometric + term
//! is where the chip searches each satellite, gnss-chip.md §8) is the crystal's frequency error
//! seen through our fixed clock frame, and the crystal moves as it warms: on 2026-11-20 nothing
//! locked any more after ~20 minutes of screen and receiver at the fixed −350 Hz. So:
//!
//! - **The crystal's temperature** is the MT6358's TSX thermistor (`tsx_temp` on the PMIC's
//!   AUXADC, iio "MT6358", raw counts; the count falls as the crystal warms). It is read from
//!   sysfs (`read_tsx`) and is optional: without it the tuner still sweeps and learns per session.
//! - **A model** of the term against that count, from the points each lock teaches (saved per
//!   clock profile): a straight line once the points span MIN_SPAN counts, before that the
//!   point nearest in temperature.
//! - **A sweep** when no GPS satellite has been locked for QUIET s: the unlocked satellites'
//!   term steps through SWEEP (one step DWELL s, the 101 Hz window overlapping its neighbours).
//!   A lock credits the step in use LAG s earlier; a step other than 0 is only taken once a
//!   second GPS satellite locks on it too (the sweep holds the step HOLD s to see), since a
//!   lone lock during a sweep is often a satellite that would have locked anyway (2026-11-20:
//!   single credits of +240 and −240 Hz in one session moved the term ~500 Hz both ways).
//!   Then the term moves there, the model gets the point and the sweep stops. A lock on step 0
//!   gives the model the current point. Locked satellites keep the unswept term (gps_hold).

use std::collections::VecDeque;

pub const SWEEP: [f64; 13] = [0.0, 80.0, -80.0, 160.0, -160.0, 240.0, -240.0, 320.0, -320.0, 400.0, -400.0, 480.0, -480.0];
pub const QUIET: f64 = 12.0;
pub const DWELL: f64 = 5.0;
pub const LAG: f64 = 3.0;
/// counts of TSX the points must span before the line is used
pub const MIN_SPAN: f64 = 100.0;
pub const MIN_POINTS: usize = 4;
pub const KEEP: usize = 80;
/// s a sweep step is held after one satellite locked on it, for a second to agree
pub const HOLD: f64 = 10.0;

/// the iio device and channel of the crystal's thermistor
pub fn tsx_path() -> Option<String> {
    for e in std::fs::read_dir("/sys/bus/iio/devices").ok()?.flatten() {
        let d = e.path();
        for i in 0..16 {
            let label = d.join(format!("in_temp{i}_label"));
            if std::fs::read_to_string(&label).is_ok_and(|l| l.trim() == "tsx_temp") {
                return Some(d.join(format!("in_temp{i}_raw")).to_string_lossy().into_owned());
            }
        }
    }
    None
}

pub fn read_tsx(path: &str) -> Option<f64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// (TSX count, term Hz) points and what they predict
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model {
    pub pts: Vec<(f64, f64)>,
}

impl Model {
    pub fn parse(text: &str) -> Model {
        let pts = text
            .lines()
            .filter_map(|l| {
                let mut f = l.split_whitespace().map(|x| x.parse::<f64>());
                match (f.next(), f.next()) {
                    (Some(Ok(t)), Some(Ok(c))) if t.is_finite() && c.is_finite() => Some((t, c)),
                    _ => None,
                }
            })
            .collect();
        Model { pts }
    }

    pub fn text(&self) -> String {
        self.pts.iter().map(|(t, c)| format!("{t:.0} {c:.1}\n")).collect()
    }

    pub fn add(&mut self, tsx: f64, term: f64) {
        self.pts.push((tsx, term));
        if self.pts.len() > KEEP {
            self.pts.drain(..self.pts.len() - KEEP);
        }
    }

    fn span(&self) -> (f64, f64) {
        self.pts.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p.0), hi.max(p.0)))
    }

    /// (intercept, slope Hz per count) once the points span MIN_SPAN
    pub fn line(&self) -> Option<(f64, f64)> {
        let (lo, hi) = self.span();
        if self.pts.len() < MIN_POINTS || hi - lo < MIN_SPAN {
            return None;
        }
        let n = self.pts.len() as f64;
        let mx = self.pts.iter().map(|p| p.0).sum::<f64>() / n;
        let my = self.pts.iter().map(|p| p.1).sum::<f64>() / n;
        let sxx: f64 = self.pts.iter().map(|p| (p.0 - mx).powi(2)).sum();
        let sxy: f64 = self.pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
        let k = sxy / sxx;
        Some((my - k * mx, k))
    }

    /// the term at this count: the line (not extrapolated more than half its span), or the
    /// nearest point's term
    pub fn predict(&self, tsx: f64) -> Option<f64> {
        if let Some((a, k)) = self.line() {
            let (lo, hi) = self.span();
            let h = (hi - lo) / 2.0;
            return Some(a + k * tsx.clamp(lo - h, hi + h));
        }
        self.pts.iter().min_by(|x, y| (x.0 - tsx).abs().total_cmp(&(y.0 - tsx).abs())).map(|p| p.1)
    }
}

pub struct Tune {
    pub model: Model,
    /// the term with no model point
    default: f64,
    /// this session's correction on top of the model
    bias: f64,
    sweeping: bool,
    step: usize,
    step_t: f64,
    quiet_since: f64,
    /// a sweep step one satellite locked on: (offset, satellite, when)
    pending: Option<(f64, i32, f64)>,
    /// (time a piece runs from, sweep offset in it)
    hist: VecDeque<(f64, f64)>,
}

impl Tune {
    pub fn new(model: Model, default: f64, now: f64) -> Tune {
        Tune { model, default, bias: 0.0, sweeping: false, step: 0, step_t: now, quiet_since: now, pending: None, hist: VecDeque::new() }
    }

    /// the term (unswept) at this crystal temperature
    pub fn base(&self, tsx: Option<f64>) -> f64 {
        tsx.and_then(|t| self.model.predict(t)).unwrap_or(self.default) + self.bias
    }

    /// the sweep's offset for the piece that runs from `at`; `locked`: a GPS satellite is locked
    pub fn offset(&mut self, now: f64, at: f64, locked: bool) -> f64 {
        if self.pending.is_some_and(|p| now - p.2 > HOLD) {
            self.pending = None;
        }
        let off = if let Some(p) = self.pending {
            // hold the step a lone lock found, whatever else is locked
            p.0
        } else if locked || now - self.quiet_since < QUIET {
            if locked {
                self.quiet_since = now;
            }
            self.sweeping = false;
            0.0
        } else {
            if !self.sweeping {
                self.sweeping = true;
                self.step = 0;
                self.step_t = now;
            } else if now - self.step_t >= DWELL {
                self.step += 1;
                self.step_t = now;
            }
            SWEEP[self.step % SWEEP.len()]
        };
        self.hist.push_back((at, off));
        while self.hist.len() > 200 {
            self.hist.pop_front();
        }
        off
    }

    /// GPS satellite `sat` locked (its first lock, or again after a while), its search at the
    /// offset in use LAG s earlier. Step 0: the model learns the current term. Another step:
    /// held for a second satellite; when one agrees, the term moves there and is learnt.
    /// Returns (offset, the term now, whether the term was learnt).
    pub fn credit(&mut self, now: f64, tsx: Option<f64>, sat: i32) -> (f64, f64, bool) {
        let off = self.hist.iter().filter(|(t, _)| *t <= now - LAG).map(|x| x.1).last().unwrap_or(0.0);
        if off != 0.0 {
            match self.pending {
                Some((o, s, _)) if o == off && s != sat => self.pending = None,
                _ => {
                    self.pending = Some((off, sat, now));
                    return (off, self.base(tsx), false);
                }
            }
        }
        let term = self.base(tsx) + off;
        self.learn(tsx, term);
        self.sweeping = false;
        self.quiet_since = now;
        (off, term, true)
    }

    fn learn(&mut self, tsx: Option<f64>, term: f64) {
        match tsx {
            Some(t) => {
                self.model.add(t, term);
                // the term stays where the lock was, whatever the model now says
                self.bias = term - self.model.predict(t).unwrap_or(term);
            }
            None => self.bias = term - self.default,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model() {
        let m = Model::parse("14000 -350.0\nbad line\n14100 -300\n");
        assert_eq!(m.pts, vec![(14000.0, -350.0), (14100.0, -300.0)]);
        // under MIN_POINTS: the nearest point
        assert_eq!(m.predict(14090.0), Some(-300.0));
        assert_eq!(m.line(), None);
        let mut m = Model::default();
        assert_eq!(m.predict(1.0), None);
        // a line of 0.5 Hz a count, 200 counts wide
        for t in [13900.0, 13950.0, 14000.0, 14050.0, 14100.0] {
            m.add(t, -350.0 + 0.5 * (t - 14000.0));
        }
        let (a, k) = m.line().unwrap();
        assert!((k - 0.5).abs() < 1e-9 && (a + 0.5 * 14000.0 + 350.0).abs() < 1e-6);
        assert!((m.predict(14020.0).unwrap() + 340.0).abs() < 1e-9);
        // extrapolated at most half the span (100 counts) past the ends
        assert!((m.predict(13000.0).unwrap() - m.predict(13800.0).unwrap()).abs() < 1e-9);
        assert_eq!(Model::parse(&m.text()), m);
    }

    #[test]
    fn sweeps_when_nothing_locks() {
        let mut t = Tune::new(Model::default(), -350.0, 0.0);
        // quiet for QUIET s: no sweep yet
        assert_eq!(t.offset(5.0, 6.5, false), 0.0);
        assert_eq!(t.offset(12.0, 13.5, false), 0.0);
        // then a step every DWELL s
        assert_eq!(t.offset(13.0, 14.5, false), 0.0);
        assert_eq!(t.offset(18.0, 19.5, false), 80.0);
        assert_eq!(t.offset(23.0, 24.5, false), -80.0);
        assert_eq!(t.offset(28.0, 29.5, false), 160.0);
        // a lock at 33 credits the step that ran from 29.5 (≤ 33 - LAG): +160, held for a second
        assert_eq!(t.credit(33.0, None, 5), (160.0, -350.0, false));
        assert_eq!(t.offset(34.0, 35.5, true), 160.0);
        // the same satellite again doesn't count; another does
        assert_eq!(t.credit(36.0, None, 5), (160.0, -350.0, false));
        assert_eq!(t.offset(37.0, 38.5, true), 160.0);
        assert_eq!(t.credit(41.0, None, 9), (160.0, -190.0, true));
        assert_eq!(t.base(None), -190.0);
        // locked: no sweep
        assert_eq!(t.offset(42.0, 43.5, true), 0.0);
        assert_eq!(t.offset(52.0, 53.5, true), 0.0);
        // a lone lock on a step lapses after HOLD s: back to the term
        let mut u = Tune::new(Model::default(), -350.0, 0.0);
        u.hist.push_back((1.0, -240.0));
        assert_eq!(u.credit(5.0, None, 3).2, false);
        assert_eq!(u.offset(6.0, 7.5, true), -240.0);
        assert_eq!(u.offset(16.0, 17.5, true), 0.0);
        assert_eq!(u.base(None), -350.0);
    }

    #[test]
    fn learns_the_temperature() {
        let mut t = Tune::new(Model::default(), -350.0, 0.0);
        assert_eq!(t.base(Some(14000.0)), -350.0);
        t.offset(0.0, 1.5, true);
        let (_, term, learnt) = t.credit(5.0, Some(14000.0), 7);
        assert_eq!((term, learnt), (-350.0, true));
        // a warmer crystal (lower count): the sweep found +80, two satellites agreeing
        let mut t2 = Tune::new(t.model.clone(), -350.0, 100.0);
        t2.hist.push_back((101.0, 80.0));
        assert!(!t2.credit(110.0, Some(13900.0), 4).2);
        let (off, term, _) = t2.credit(111.0, Some(13900.0), 6);
        assert_eq!((off, term), (80.0, -270.0));
        assert_eq!(t2.base(Some(13900.0)), -270.0);
        // the next session starts from the point nearest its temperature
        let t3 = Tune::new(t2.model.clone(), -350.0, 200.0);
        assert_eq!(t3.base(Some(13910.0)), -270.0);
        assert_eq!(t3.base(Some(14010.0)), -350.0);
    }
}
