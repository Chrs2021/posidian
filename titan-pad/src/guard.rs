//! Phantom touches: telling the touchpad controller's ghosts from fingers (titan-padguard).
//!
//! The controller's baseline goes bad after a while (docs/drivers/touchpad.md, "Phantom
//! touches"), and then it reports contacts nobody makes, parked at the edge of its surface: at
//! (720, 0) for one report in every 2-4, or a wide one at x 22-30 in most reports, measured with
//! the phone flat on a table. Fingers swiping the pad stay within x 101-683, y 120-360. So a
//! ghost is a spot in the edge band (EDGE_X, EDGE_TOP) that holds a contact in at least
//! GHOST_SHARE of the reports over GHOST_SECS (and GHOST_MIN_REPORTS of them), all within
//! SPOT_MM of where it was first seen. The controller reports anything from ~7 to ~87 times a
//! second (it sends only what changed), so the count is low; a spot with no contact for
//! FORGET_SECS is forgotten.
//! Re-baselining then waits until no contact away from the edges has been seen for QUIET_SECS,
//! so a finger on the pad isn't taken into the new baseline.

use crate::pad::{Contact, Frame, Geometry};

/// the edge bands, in the device's units (of 720 x 360)
pub const EDGE_X: i32 = 60;
pub const EDGE_TOP: i32 = 40;
/// how long and how often a spot must hold a contact to be a ghost
pub const GHOST_SECS: f64 = 3.0;
pub const GHOST_SHARE: f64 = 0.25;
pub const GHOST_MIN_REPORTS: usize = 10;
pub const FORGET_SECS: f64 = 2.0;
/// how far (mm) a ghost's reports stray from its spot
pub const SPOT_MM: f64 = 4.0;
/// no finger away from the edges for this long before re-baselining
pub const QUIET_SECS: f64 = 1.0;

/// the contact is in the edge band, where fingers swiping the pad don't go
pub fn at_edge(c: &Contact, g: &Geometry) -> bool {
    c.x <= g.x.min + EDGE_X || c.x >= g.x.max - EDGE_X || c.y <= g.y.min + EDGE_TOP
}

#[derive(Default)]
pub struct Detector {
    /// the edge spot being watched, since when, and when it last held a contact
    spot: Option<(i32, i32, f64)>,
    last_hit: f64,
    /// reports since the spot was first seen, and how many had a contact on it
    reports: usize,
    on_spot: usize,
    /// the last report with a contact away from the edges
    last_finger: Option<f64>,
}

impl Detector {
    /// a report: whether the pad now looks haunted (and is quiet enough to re-baseline)
    pub fn feed(&mut self, f: &Frame, g: &Geometry) -> bool {
        let (mx, my) = (g.x.span() as f64 / g.width_mm(), g.y.span() as f64 / g.height_mm()); // units per mm
        let near = |c: &Contact, (x, y): (i32, i32)| {
            (((c.x - x) as f64 / mx).powi(2) + ((c.y - y) as f64 / my).powi(2)).sqrt() <= SPOT_MM
        };
        if f.contacts.iter().any(|c| !at_edge(c, g)) {
            self.last_finger = Some(f.time);
        }
        self.reports += 1;
        let edge: Vec<&Contact> = f.contacts.iter().filter(|c| at_edge(c, g)).collect();
        match self.spot {
            Some((x, y, _)) if edge.iter().any(|c| near(c, (x, y))) => {
                self.on_spot += 1;
                self.last_hit = f.time;
            }
            Some(_) if edge.is_empty() => {}
            // a contact at the edge somewhere else: watch that spot instead
            _ => {
                if let Some(c) = edge.first() {
                    self.spot = Some((c.x, c.y, f.time));
                    self.last_hit = f.time;
                    self.reports = 1;
                    self.on_spot = 1;
                }
            }
        }
        let Some((_, _, since)) = self.spot else { return false };
        let haunted = f.time - since >= GHOST_SECS
            && self.on_spot >= GHOST_MIN_REPORTS
            && self.on_spot as f64 >= GHOST_SHARE * self.reports as f64;
        let quiet = self.last_finger.is_none_or(|t| f.time - t >= QUIET_SECS);
        // a spot that faded out: forget it
        if f.time - self.last_hit >= FORGET_SECS {
            self.spot = None;
        }
        haunted && quiet
    }

    /// after re-baselining (or losing the device): start over
    pub fn reset(&mut self) {
        *self = Detector::default();
    }

    /// the spot being watched, for the log
    pub fn spot(&self) -> Option<(i32, i32)> {
        self.spot.map(|(x, y, _)| (x, y))
    }
}

/// at most this many re-baselines in REBASE_WINDOW s, at least REBASE_GAP s apart
pub const REBASE_GAP: f64 = 30.0;
pub const REBASE_MAX: usize = 6;
pub const REBASE_WINDOW: f64 = 600.0;

/// when re-baselining is allowed (times in s)
#[derive(Default)]
pub struct Limiter {
    done: Vec<f64>,
}

impl Limiter {
    pub fn allowed(&mut self, now: f64) -> bool {
        self.done.retain(|&t| now - t < REBASE_WINDOW);
        self.done.last().is_none_or(|&t| now - t >= REBASE_GAP) && self.done.len() < REBASE_MAX
    }

    pub fn record(&mut self, now: f64) {
        self.done.push(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: Geometry = Geometry::DEFAULT;

    fn c(id: i32, x: i32, y: i32) -> Contact {
        Contact { slot: 0, id, x, y, pressure: 200, major: 9 }
    }

    /// reports every 11.5 ms for `secs`, each from `at(i)`
    fn run(d: &mut Detector, t0: f64, secs: f64, at: impl Fn(usize) -> Vec<Contact>) -> Option<f64> {
        let n = (secs / 0.0115) as usize;
        (0..n).find_map(|i| {
            let f = Frame { time: t0 + i as f64 * 0.0115, contacts: at(i) };
            d.feed(&f, &G).then_some(f.time - t0)
        })
    }

    #[test]
    fn flickering_corner_ghost() {
        // (720, 0) in one report of three, a new id each time: as captured on the phone
        let mut d = Detector::default();
        let t = run(&mut d, 0.0, 10.0, |i| if i % 3 == 0 { vec![c(i as i32, 720, 0)] } else { vec![] });
        let t = t.expect("found");
        assert!((GHOST_SECS..GHOST_SECS + 0.1).contains(&t), "after {t} s");
    }

    #[test]
    fn steady_edge_ghost_with_jitter() {
        // the wide one at the left edge, wandering a few units
        let mut d = Detector::default();
        let t = run(&mut d, 0.0, 10.0, |i| vec![c(7, 22 + (i % 9) as i32, 155 + (i % 23) as i32)]);
        assert!(t.is_some());
    }

    #[test]
    fn swiping_is_not_a_ghost() {
        let mut d = Detector::default();
        // a finger swiping back and forth across the pad, through the edge bands too
        let t = run(&mut d, 0.0, 20.0, |i| {
            let p = (i % 200) as i32;
            let x = if p < 100 { p * 7 } else { (200 - p) * 7 };
            vec![c((i / 200) as i32, x.clamp(0, 720), 250)]
        });
        assert_eq!(t, None);
    }

    #[test]
    fn waits_for_the_finger_to_lift() {
        let mut d = Detector::default();
        // a ghost and a finger in the middle: not while the finger is there
        let busy = run(&mut d, 0.0, 6.0, |i| vec![c(1, 720, 0), c(2, 300 + (i % 50) as i32, 250)]);
        assert_eq!(busy, None);
        // the finger lifts: 1 s on, it's re-baselined
        let t = run(&mut d, 6.0, 3.0, |_| vec![c(1, 720, 0)]).expect("then");
        assert!((QUIET_SECS - 0.02..QUIET_SECS + 0.05).contains(&t), "{t}");
    }

    #[test]
    fn sparse_ghost() {
        // ~7 reports a second, half with the wide one at the left edge (as on the phone)
        let mut d = Detector::default();
        let t = (0..100).find_map(|i| {
            let time = i as f64 * 0.14;
            let contacts = if i % 2 == 0 { vec![c(i, 28, 165)] } else { vec![] };
            d.feed(&Frame { time, contacts }, &G).then_some(time)
        });
        assert!(t.is_some_and(|t| t < 4.0), "{t:?}");
    }

    #[test]
    fn a_ghost_that_fades_is_forgotten() {
        let mut d = Detector::default();
        // a few edge reports, then nothing at all for a while
        assert_eq!(run(&mut d, 0.0, 0.3, |_| vec![c(1, 0, 200)]), None);
        assert_eq!(run(&mut d, 0.3, 3.0, |_| vec![]), None);
        assert_eq!(d.spot(), None);
    }

    #[test]
    fn limiter() {
        let mut l = Limiter::default();
        assert!(l.allowed(0.0));
        l.record(0.0);
        assert!(!l.allowed(10.0), "30 s apart");
        for k in 1..REBASE_MAX {
            let t = k as f64 * REBASE_GAP;
            assert!(l.allowed(t));
            l.record(t);
        }
        assert!(!l.allowed(REBASE_MAX as f64 * REBASE_GAP), "at most 6 in 10 min");
        assert!(l.allowed(REBASE_WINDOW + 1.0));
    }
}
