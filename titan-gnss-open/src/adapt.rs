//! Adaptive search windows (TITAN_GNSS_STEER=adaptive), after libmnl (gnss-chip.md §8): a
//! GPS satellite the chip reports (any state, from TRACK_CN0) has its `02` window narrowed in
//! stages while the reports keep coming, so the chip dwells on its signal; the centre stays
//! the geometric Doppler plus the common term. A satellite not reported for LOST s goes back
//! to the full search window, and from then on narrows one stage less than where it was lost
//! (a centre off by more than a narrow window loses the satellite: the narrowing adapts to how
//! well each satellite's centre is known).

use std::collections::HashMap;

/// (constellation byte, 02 satellite byte)
pub type Sat = (u8, i32);

/// (s since the satellite was first reported, window Hz); libmnl: 101, 96, 12, 7, 4 Hz over ~5 s
pub const STAGES: [(f64, i64); 3] = [(1.0, 46), (2.0, 24), (3.0, 12)];
/// s without a report that ends a run
pub const LOST: f64 = 3.0;

/// "1:46,2:24,3:12" (TITAN_GNSS_STEER_STAGES): ascending times, positive windows
pub fn parse_stages(s: &str) -> Option<Vec<(f64, i64)>> {
    let mut v = Vec::new();
    for p in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, w) = p.split_once(':')?;
        let (a, w): (f64, i64) = (a.trim().parse().ok()?, w.trim().parse().ok()?);
        if w <= 0 || !a.is_finite() || v.last().is_some_and(|l: &(f64, i64)| a <= l.0) {
            return None;
        }
        v.push((a, w));
    }
    (!v.is_empty()).then_some(v)
}

#[derive(Debug, Clone, Copy)]
struct Run {
    first: f64,
    last: f64,
    /// the narrowest stage given so far (-1: none)
    reached: i32,
}

/// a satellite lost while narrowed: (satellite, window it had, stages it may reach from now)
pub type Loss = (Sat, i64, i32);

pub struct Adapt {
    stages: Vec<(f64, i64)>,
    runs: HashMap<Sat, Run>,
    /// the last stage a satellite may reach (after losses; missing: all of them)
    cap: HashMap<Sat, i32>,
    /// runs that reached a narrowed window, and those lost while narrowed
    pub narrowed: usize,
    pub lost: usize,
}

impl Adapt {
    pub fn new(stages: Vec<(f64, i64)>) -> Adapt {
        Adapt { stages, runs: HashMap::new(), cap: HashMap::new(), narrowed: 0, lost: 0 }
    }

    /// the chip reported the satellite at `now`
    pub fn report(&mut self, k: Sat, now: f64) {
        let r = self.runs.entry(k).or_insert(Run { first: now, last: now, reached: -1 });
        r.last = now;
    }

    /// the narrowed windows for a piece that runs from `at` (written at `now`); runs not reported
    /// for LOST s end, and the losses are returned
    pub fn windows(&mut self, now: f64, at: f64) -> (Vec<(Sat, i64)>, Vec<Loss>) {
        let mut losses = Vec::new();
        let gone: Vec<Sat> = self.runs.iter().filter(|(_, r)| now - r.last > LOST).map(|(k, _)| *k).collect();
        for k in gone {
            let r = self.runs.remove(&k).unwrap();
            if r.reached >= 0 {
                self.lost += 1;
                let c = r.reached - 1;
                self.cap.insert(k, c);
                losses.push((k, self.stages[r.reached as usize].1, c + 1));
            }
        }
        let n = self.stages.len() as i32;
        let mut out = Vec::new();
        for (k, r) in self.runs.iter_mut() {
            let age = at - r.first;
            let stage = (self.stages.iter().filter(|(a, _)| age >= *a).count() as i32 - 1).min(*self.cap.get(k).unwrap_or(&(n - 1)));
            if stage < 0 {
                continue;
            }
            if r.reached < 0 {
                self.narrowed += 1;
            }
            r.reached = r.reached.max(stage);
            out.push((*k, self.stages[stage as usize].1));
        }
        out.sort();
        (out, losses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G5: Sat = (0x01, 5);
    const G9: Sat = (0x01, 9);

    fn win(a: &mut Adapt, now: f64, k: Sat) -> Option<i64> {
        a.windows(now, now + 1.5).0.iter().find(|x| x.0 == k).map(|x| x.1)
    }

    #[test]
    fn stages() {
        assert_eq!(parse_stages("1:46, 2:24,3:12"), Some(STAGES.to_vec()));
        assert_eq!(parse_stages("2:46,1:24"), None);
        assert_eq!(parse_stages("1:0"), None);
        assert_eq!(parse_stages(""), None);
        assert_eq!(parse_stages("x"), None);
    }

    #[test]
    fn narrows_while_reported() {
        let mut a = Adapt::new(STAGES.to_vec());
        a.report(G5, 100.0);
        // the piece written at 100 runs from 101.5: 1.5 s after the first report
        assert_eq!(win(&mut a, 100.0, G5), Some(46));
        a.report(G5, 100.5);
        assert_eq!(win(&mut a, 100.6, G5), Some(24));
        for t in [101.0, 102.0, 103.0, 104.0] {
            a.report(G5, t);
        }
        assert_eq!(win(&mut a, 104.0, G5), Some(12));
        assert_eq!(win(&mut a, 104.0, G9), None);
        assert_eq!((a.narrowed, a.lost), (1, 0));
    }

    #[test]
    fn a_loss_narrows_less() {
        let mut a = Adapt::new(STAGES.to_vec());
        for t in [0.0, 1.0, 2.0, 3.0] {
            a.report(G5, t);
            a.windows(t, t + 1.5);
        }
        // reached 12 Hz, then silent for over LOST s: back to the search window
        let (w, l) = a.windows(7.0, 8.5);
        assert!(w.is_empty());
        assert_eq!(l, vec![(G5, 12, 2)]);
        // heard again: narrows only to 24 Hz now
        for t in [10.0, 11.0, 12.0, 13.0, 14.0] {
            a.report(G5, t);
        }
        assert_eq!(win(&mut a, 14.0, G5), Some(24));
        // lost at 24: only to 46 from then on; lost at 46: never narrowed again
        let (_, l) = a.windows(20.0, 21.5);
        assert_eq!(l, vec![(G5, 24, 1)]);
        for t in [30.0, 33.0] {
            a.report(G5, t);
        }
        assert_eq!(win(&mut a, 33.0, G5), Some(46));
        a.windows(40.0, 41.5);
        for t in [50.0, 51.0, 52.0, 53.0, 54.0] {
            a.report(G5, t);
        }
        assert_eq!(win(&mut a, 54.0, G5), None);
        assert_eq!((a.narrowed, a.lost), (3, 3));
    }

    #[test]
    fn a_short_run_is_no_loss() {
        // a single report, gone before its first stage: nothing learned
        let mut a = Adapt::new(STAGES.to_vec());
        a.report(G9, 0.0);
        assert_eq!(a.windows(0.0, 0.5).0, vec![]);
        let (_, l) = a.windows(5.0, 6.5);
        assert!(l.is_empty());
        assert_eq!(a.lost, 0);
    }
}
