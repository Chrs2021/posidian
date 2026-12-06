//! The port against the Python daemon's outputs (tests/vectors.json, made by
//! tests/gen_vectors.py from public broadcast orbits and a made-up receiver
//! in the open Atlantic: no capture, no position of the phone).

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::eph::{self, Key, Table};
use crate::json::{self, Val};
use crate::*;

fn dir() -> String {
    format!("{}/tests", env!("CARGO_MANIFEST_DIR"))
}

fn vectors() -> Val {
    json::parse(&std::fs::read_to_string(format!("{}/vectors.json", dir())).unwrap()).unwrap()
}

fn table() -> Table {
    eph::load(&format!("{}/data/brdc-excerpt.rnx", dir()), false).unwrap()
}

fn f(v: &Val, k: &str) -> f64 {
    v.get(k).unwrap_or_else(|| panic!("no {k}")).num().unwrap()
}

fn arr<'a>(v: &'a Val, k: &str) -> &'a Vec<Val> {
    match v.get(k).unwrap_or_else(|| panic!("no {k}")) {
        Val::Arr(a) => a,
        _ => panic!("{k} not an array"),
    }
}

fn list(v: &Val) -> &Vec<Val> {
    match v {
        Val::Arr(a) => a,
        _ => panic!("not an array"),
    }
}

fn xyz(v: &Val) -> [f64; 3] {
    let a = list(v);
    [a[0].num().unwrap(), a[1].num().unwrap(), a[2].num().unwrap()]
}

fn key(v: &Val) -> Key {
    let a = list(v);
    (a[0].str().unwrap().chars().next().unwrap(), a[1].num().unwrap() as i32)
}

fn strings(v: &Val) -> Vec<String> {
    list(v).iter().map(|x| x.str().unwrap().to_string()).collect()
}

fn dist(a: &[f64; 3], b: &[f64; 3]) -> f64 {
    eph::norm(&[a[0] - b[0], a[1] - b[1], a[2] - b[2]])
}

#[test]
fn orbits_and_doppler() {
    let v = vectors();
    let t = table();
    let rx = xyz(v.get("rx").unwrap());
    let (lat, lon) = (f(&v, "lat"), f(&v, "lon"));
    let n = v.get("n_keys").unwrap();
    for s in ["G", "C", "R"] {
        assert_eq!(t.keys().filter(|k| k.0.to_string() == s).count(), f(n, s) as usize, "{s} satellites");
    }
    let ll = list(v.get("latlon").unwrap());
    let (la, lo) = eph::ecef_latlon(&rx);
    assert!((la - ll[0].num().unwrap()).abs() < 1e-12 && (lo - ll[1].num().unwrap()).abs() < 1e-12);
    for o in arr(&v, "orbits") {
        let k: Key = (o.get("sys").unwrap().str().unwrap().chars().next().unwrap(), f(o, "num") as i32);
        let tt = f(o, "t");
        let e = eph::nearest(&t[&k], tt);
        assert_eq!(e.t_toe, f(o, "toe"), "{k:?}");
        let p = eph::position_any(e, tt).unwrap();
        // GLONASS: integrated from a different state than Python's, by RK4 in 60 s steps
        let tol = if k.0 == 'R' { 1e-2 } else { 1e-6 };
        assert!(dist(&p, &xyz(o.get("pos").unwrap())) < tol, "{k:?} position off by {}", dist(&p, &xyz(o.get("pos").unwrap())));
        let (d, el) = eph::look_any(e, tt, &rx, lat, lon).unwrap();
        assert!((d - f(o, "doppler")).abs() < 1e-4, "{k:?} Doppler {d} {}", f(o, "doppler"));
        assert!((el - f(o, "el")).abs() < 1e-8, "{k:?} elevation");
        assert!((snapfix::sat_clock(e, tt) - f(o, "clock")).abs() < 1e-15, "{k:?} clock");
    }
}

#[test]
fn session_script() {
    let v = vectors();
    for (name, bs) in [
        ("cycles_modem", vec![-200.0, -199.5, -198.5, -150.4, 0.5, 1.5, 300.0]),
        ("cycles_preloader", vec![27390.0; 20]),
    ] {
        let clock = session::clock(if name.ends_with("modem") { "modem" } else { "preloader" }).unwrap();
        let mut c = session::Cycles::new(clock);
        let mut bs = bs.into_iter().chain(std::iter::repeat(-201.0));
        for (i, cyc) in arr(&v, name).iter().enumerate() {
            let a = list(cyc);
            let b = if i == 0 { None } else { bs.next() };
            let (t, lines) = c.next(b);
            assert_eq!(t, a[0].num().unwrap() as i64, "{name} cycle {i}");
            assert_eq!(lines, strings(&a[1]), "{name} cycle {i}");
        }
    }
}

#[test]
fn regenerate_and_visible() {
    let v = vectors();
    let t = table();
    let rx = xyz(v.get("rx").unwrap());
    let (lat, lon, t0) = (f(&v, "lat"), f(&v, "lon"), f(&v, "T"));
    let vis = own02::visible(&t, &rx, lat, lon, t0, 5.0).unwrap();
    let want = arr(&v, "visible");
    assert_eq!(vis.len(), want.len());
    for (a, b) in vis.iter().zip(want) {
        let b = list(b);
        assert!((a.0 - b[0].num().unwrap()).abs() < 1e-8);
        assert_eq!((a.1 as f64, a.2 as f64), (b[1].num().unwrap(), b[2].num().unwrap()));
    }
    let mut cache = own02::Cache::default();
    for p in arr(&v, "regen") {
        let k = f(p, "k") as i64;
        let hold = p.get("hold").filter(|h| **h != Val::Null).map(|h| {
            let h = list(h);
            (list(&h[0]).iter().map(|x| x.num().unwrap() as i32).collect::<HashSet<i32>>(), h[1].num().unwrap())
        });
        let per: HashMap<(u8, i32), (f64, Option<i64>)> = arr(p, "per")
            .iter()
            .map(|x| {
                let x = list(x);
                ((x[0].num().unwrap() as u8, x[1].num().unwrap() as i32), (x[2].num().unwrap(), Some(x[3].num().unwrap() as i64)))
            })
            .collect();
        let tracked = (p.get("tracked") == Some(&Val::Bool(true))).then(|| HashMap::from([((0x01u8, 9), true), ((0x10u8, 10), false)]));
        let aim = own02::Aim {
            offset: -350.0,
            clock_ppm: 0.0,
            tracked,
            gps_window: Some(101),
            gps_offset: Some((-351 + k) as f64),
            gps_hold: hold,
            per_sat: per,
        };
        let (out, done, up) = own02::regenerate(&strings(p.get("in").unwrap()), &t, &rx, lat, lon, t0, &aim, &mut cache).unwrap();
        let want = strings(p.get("out").unwrap());
        assert_eq!((done, up), (f(p, "done") as usize, f(p, "up") as usize), "piece {k}");
        assert_eq!(out.len(), want.len(), "piece {k}");
        for (a, b) in out.iter().zip(&want) {
            if a == b {
                continue;
            }
            // a GLONASS Doppler may differ in its last units (the integration's path)
            let (fa, fb): (Vec<&str>, Vec<&str>) = (a.split(' ').collect(), b.split(' ').collect());
            assert_eq!((fa[0], fa[1]), (fb[0], fb[1]), "piece {k}: {a} / {b}");
            let (pa, pb) = (util::parse_hex(fa[2]).unwrap(), util::parse_hex(fb[2]).unwrap());
            assert_eq!(fa[1], "02", "piece {k}: {a} / {b}");
            assert_eq!(pa[1], 0x10, "piece {k}: {a} / {b}");
            assert_eq!((&pa[..8], &pa[12..]), (&pb[..8], &pb[12..]), "piece {k}: {a} / {b}");
            let da = i32::from_le_bytes(pa[8..12].try_into().unwrap());
            let db = i32::from_le_bytes(pb[8..12].try_into().unwrap());
            assert!((da - db).abs() < 70, "piece {k}: GLONASS Doppler {da} / {db}");
        }
    }
}

#[test]
fn records() {
    let v = vectors();
    for r in arr(&v, "records") {
        let p = util::parse_hex(r.get("hex").unwrap().str().unwrap()).unwrap();
        let got = meas::record(&p).unwrap();
        assert_eq!(got.sat, key(r.get("sat").unwrap()));
        assert_eq!(got.cn0 as f64, f(r, "cn0"));
        assert_eq!(got.codephase as f64, f(r, "codephase"));
        assert_eq!(got.chips as f64, f(r, "chips"));
        assert_eq!(got.doppler, f(r, "doppler"));
    }
}

#[test]
fn gps_subframes() {
    let v = vectors();
    let n = v.get("nav").unwrap();
    let lines = strings(n.get("lines").unwrap());
    let prn = f(n, "prn") as i32;
    let got = navsub::from_lines(&lines, Some(f(&v, "T")));
    let e = &got[&prn][0];
    let want = n.get("eph").unwrap();
    let Val::Obj(fields) = want else { panic!() };
    let mine = json::parse(&format!("{{{}}}", {
        let names = [
            ("week", e.week), ("sva", e.sva), ("svh", e.svh), ("iodc", e.iodc), ("tgd", e.tgd), ("toc", e.toc.unwrap()),
            ("af2", e.af2), ("af1", e.af1), ("af0", e.af0), ("iode", e.iode), ("crs", e.crs), ("dn", e.dn), ("m0", e.m0),
            ("cuc", e.cuc), ("e", e.e), ("cus", e.cus), ("sqrta", e.sqrta), ("toe", e.toe), ("fit", e.fit), ("cic", e.cic),
            ("omega0", e.omega0), ("cis", e.cis), ("i0", e.i0), ("crc", e.crc), ("w", e.w), ("omegadot", e.omegadot),
            ("idot", e.idot), ("t_toe", e.t_toe),
        ];
        names.iter().map(|(k, x)| format!("\"{k}\": {x:?}")).collect::<Vec<_>>().join(", ")
    }))
    .unwrap();
    for (k, x) in fields {
        assert_eq!(mine.get(k).and_then(|m| m.num()), x.num(), "{k}");
    }
    assert_eq!(navsub::rinex(prn, e), n.get("rinex").unwrap().str().unwrap());
    // the record reads back
    let text = format!("{:60}END OF HEADER\n{}\n", "", navsub::rinex(prn, e));
    let back = eph::parse(&text, true).unwrap();
    let b = &back[&('G', prn)][0];
    assert_eq!((b.iode, b.toe, b.t_toe), (e.iode, e.toe, e.t_toe));
    assert!((b.sqrta - e.sqrta).abs() < 1e-9 && (b.m0 - e.m0).abs() < 1e-12);
    let (_, _, _, words) = navsub::decode(&util::parse_hex(lines[3].split(' ').nth(3).unwrap()).unwrap()).unwrap();
    let k = navsub::iono(&words).unwrap();
    let want: Vec<f64> = arr(n, "iono").iter().map(|x| x.num().unwrap()).collect();
    assert_eq!(k.to_vec(), want);
}

fn sets(sc: &Val) -> Vec<(i64, Vec<snapfix::Meas>)> {
    arr(sc, "batches")
        .iter()
        .map(|b| {
            let b = list(b);
            let l = list(&b[1])
                .iter()
                .map(|m| {
                    let m = list(m);
                    ((m[0].str().unwrap().chars().next().unwrap(), m[1].num().unwrap() as i32), m[2].num().unwrap())
                })
                .collect();
            (b[0].num().unwrap() as i64, l)
        })
        .collect()
}

#[test]
fn snapshot_fixes() {
    let v = vectors();
    let t = table();
    for sc in arr(&v, "fixes") {
        let name = sc.get("name").unwrap().str().unwrap();
        let atmo = snapfix::Atmo {
            iono: sc.get("iono").filter(|x| **x != Val::Null).map(|x| {
                let a: Vec<f64> = list(x).iter().map(|y| y.num().unwrap()).collect();
                a.try_into().unwrap()
            }),
        };
        let b = sets(sc);
        let view: Vec<(i64, &Vec<snapfix::Meas>)> = b.iter().map(|(ms, l)| (*ms, l)).collect();
        let seed = xyz(sc.get("seed").unwrap());
        let rule = snapfix::Rule {
            window: 60.0,
            height: Some((0.0, 300.0)),
            quick: sc.get("quick") == Some(&Val::Bool(true)),
            clock: f(sc, "clock"),
            motion: sc.get("motion") == Some(&Val::Bool(true)),
            min_batch: f(sc, "min_batch") as usize,
            max_dt: sc.get("max_dt").and_then(|x| x.num()),
        };
        let got = snapfix::fix_from(&atmo, &view, f(sc, "ms") as i64, f(sc, "t_start"), &t, &seed, &rule).unwrap();
        let want = sc.get("fix").unwrap();
        match (got, want) {
            (None, Val::Null) => {}
            (Some(g), w @ Val::Obj(_)) => {
                let d = dist(&g.rx, &xyz(w.get("rx").unwrap()));
                assert!(d < 1e-3, "{name}: {d} m from Python's fix");
                assert_eq!(g.used as f64, f(w, "used"), "{name}");
                // GLONASS orbits are integrated from other states than Python's: millimetres
                let tol = if name.contains("glo") { 1e-3 } else { 1e-6 };
                assert!((g.rms - f(w, "rms")).abs() < tol, "{name}: rms {} / {}", g.rms, f(w, "rms"));
                assert!((g.dt - f(w, "dt")).abs() < tol * 1e-3, "{name}: dt {} / {}", g.dt, f(w, "dt"));
                let kind = if g.kind == snapfix::Kind::Full { "full" } else { "quick" };
                assert_eq!(kind, w.get("kind").unwrap().str().unwrap(), "{name}");
                let sats: BTreeSet<String> = g.sats.iter().map(|k| format!("{}{}", k.0, k.1)).collect();
                assert_eq!(sats, strings(w.get("sats").unwrap()).into_iter().collect::<BTreeSet<_>>(), "{name}");
                match (g.vel, w.get("vel").unwrap()) {
                    (None, Val::Null) => {}
                    (Some(a), b @ Val::Arr(_)) => assert!(dist(&a, &xyz(b)) < 1e-6, "{name} velocity"),
                    (a, b) => panic!("{name}: velocity {a:?} / {b:?}"),
                }
            }
            (g, w) => panic!("{name}: {:?} / {w:?}", g.map(|x| x.kind)),
        }
        let j = sc.get("joint_t").unwrap();
        let s: Vec<snapfix::Set> =
            b.iter().map(|(ms, l)| (f(sc, "t_start") + *ms as f64 / 1000.0, l.clone())).collect::<Vec<_>>();
        let s = &s[s.len().saturating_sub(80)..];
        let (rx, used, rms, dt) = snapfix::solve_joint_t(&atmo, s, &t, &seed, Some((0.0, 300.0)), None).unwrap();
        assert!(dist(&rx, &xyz(j.get("rx").unwrap())) < 1e-3, "{name} joint");
        assert_eq!(used as f64, f(j, "used"));
        let tol = if name.contains("glo") { 1e-3 } else { 1e-6 };
        assert!((rms - f(j, "rms")).abs() < tol && (dt - f(j, "dt")).abs() < tol * 1e-3, "{name} joint");
    }
}

#[test]
fn nmea_sentences() {
    let v = vectors();
    let n = v.get("nmea").unwrap();
    let view: View = arr(n, "view")
        .iter()
        .map(|x| {
            let x = list(x);
            ((x[0].str().unwrap().chars().next().unwrap(), x[1].num().unwrap() as i32), (x[2].num().unwrap(), x[3].num().unwrap()))
        })
        .collect();
    let used: BTreeSet<Key> = arr(n, "used").iter().map(key).collect();
    let heard: HashMap<Key, (i32, f64)> = arr(n, "heard")
        .iter()
        .map(|x| {
            let x = list(x);
            ((x[0].str().unwrap().chars().next().unwrap(), x[1].num().unwrap() as i32), (x[2].num().unwrap() as i32, x[3].num().unwrap()))
        })
        .collect();
    let dop = dops(&view, &used).unwrap();
    let want: Vec<f64> = arr(n, "dop").iter().map(|x| x.num().unwrap()).collect();
    assert!((dop.0 - want[0]).abs() < 1e-9 && (dop.1 - want[1]).abs() < 1e-9 && (dop.2 - want[2]).abs() < 1e-9);
    assert_eq!(sky_nmea(&view, &heard, &BTreeSet::new(), None, 1003.0), n.get("sky_none").unwrap().str().unwrap());
    let extra = sky_nmea(&view, &heard, &used, Some(dop), 1003.0);
    let utc = util::Utc { year: 2026, month: 3, day: 4, hour: 5, minute: 6, second: 7, micro: 891234 };
    let s = fix_nmea(f(n, "lat"), f(n, "lon"), 51.26, used.len(), &utc, dop.1, &extra, 3.21, 271.4);
    assert_eq!(s, n.get("fix").unwrap().str().unwrap());
}

#[test]
fn sky_matches_view() {
    let v = vectors();
    let t = table();
    let rx = xyz(v.get("rx").unwrap());
    let view = sky(&t, f(&v, "T"), &rx, f(&v, "lat"), f(&v, "lon"));
    let want = arr(v.get("nmea").unwrap(), "view");
    assert_eq!(view.len(), want.len());
    for w in want {
        let w = list(w);
        let k = (w[0].str().unwrap().chars().next().unwrap(), w[1].num().unwrap() as i32);
        let (el, az) = view[&k];
        assert!((el - w[2].num().unwrap()).abs() < 1e-6 && (az - w[3].num().unwrap()).abs() < 1e-6, "{k:?}");
    }
}

#[test]
fn orbit_file_check() {
    let v = vectors();
    let raw = std::fs::read(format!("{}/data/brdc-excerpt.rnx", dir())).unwrap();
    let n = f(v.get("valid").unwrap(), "gps") as usize;
    let mut gz = std::process::Command::new("gzip")
        .arg("-c")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = gz.stdin.take().unwrap();
    let r2 = raw.clone();
    let w = std::thread::spawn(move || stdin.write_all(&r2).unwrap());
    let out = gz.wait_with_output().unwrap().stdout;
    w.join().unwrap();
    assert_eq!(state::valid_orbits(&out, n).as_deref(), Some(&raw[..]));
    assert!(state::valid_orbits(&out, n + 1).is_none());
    assert!(state::valid_orbits(b"<html>login</html>", 1).is_none());
    assert!(state::valid_orbits(&out[..out.len() / 2], 1).is_none());
}

#[test]
fn chip_gnss_json() {
    let t = table();
    let bds = t.iter().find(|(k, _)| k.0 == 'C').map(|(k, l)| (*k, l[0].clone())).unwrap();
    let glo = t.iter().find(|(k, _)| k.0 == 'R').map(|(k, l)| (*k, l[0].clone())).unwrap();
    for (k, e) in [bds, glo] {
        let s = state::eph_to_json(&e, k.1);
        let (k2, e2) = state::eph_from_json(&json::parse(&s).unwrap()).unwrap();
        assert_eq!(k2, k);
        let tt = e.t_toe + 300.0;
        assert_eq!(eph::position_any(&e2, tt).unwrap(), eph::position_any(&e, tt).unwrap());
        assert_eq!((e2.freq, e2.k, e2.prn, e2.aode), (e.freq, e.k, e.prn, e.aode));
    }
    // a file the Python daemon wrote, with GLONASS's integration state in it
    let py = r#"[{"vx": 1.0, "ax": 0.0, "x": 20000.0, "vy": 2.0, "ay": 0.0, "y": 10000.0, "svh": 0, "gamma": 0.0, "vz": 0.5, "az": 0.0, "z": 5000.0, "mtaun": 1e-05, "age": 0, "slot": 3, "k": -4, "tk": 100.0, "t_toe": 1478700000.0, "sys": "R", "freq": 1599750000.0, "_last": [1478700100.0, [1, 2, 3, 4, 5, 6]], "num": 3}]"#;
    let Val::Arr(rows) = json::parse(py).unwrap() else { panic!() };
    let (k, e) = state::eph_from_json(&rows[0]).unwrap();
    assert_eq!((k, e.k, e.slot, e.freq), (('R', 3), -4, 3, 1599750000.0));
}

#[test]
fn iso_and_batches() {
    let t = parse_iso("2026-11-15T00:55:44.470352").unwrap();
    let u = util::Utc::from_unix(t);
    assert_eq!((u.year, u.month, u.day, u.hour, u.minute, u.second, u.micro), (2026, 11, 15, 0, 55, 44, 470352));
    let mut b = Batches::default();
    b.entry(('G', vec![1], 1), 400).push((('G', 1), 1.0));
    b.entry(('G', vec![2], 2), 800).push((('G', 2), 1.0));
    b.entry(('G', vec![1], 1), 400).push((('G', 3), 1.0));
    b.prune(60_500, 60_000.0);
    assert_eq!(b.view().iter().map(|(ms, l)| (*ms, l.len())).collect::<Vec<_>>(), vec![(800, 1)]);
}

/// The session's record handling against the Python daemon's on a recorded
/// probe log, when one is there (local only: TITAN_GNSS_REPLAY_DIR with
/// session.log, brdc.rnx, position and python-fixes.jsonl made by
/// tests/replay_py.py). Distances only.
#[test]
fn replay_against_python() {
    let Ok(d) = std::env::var("TITAN_GNSS_REPLAY_DIR") else { return };
    let out = format!("{d}/rust-fixes.jsonl");
    let args: Vec<String> =
        [format!("{d}/session.log"), format!("{d}/brdc.rnx"), format!("{d}/position"), out.clone()].into_iter().collect();
    assert_eq!(replay(&args), std::process::ExitCode::SUCCESS);
    let read = |p: &str| -> Vec<(i64, [f64; 3], String)> {
        std::fs::read_to_string(p)
            .unwrap()
            .lines()
            .map(|l| {
                let v = json::parse(l).unwrap();
                (f(&v, "ms") as i64, [f(&v, "x"), f(&v, "y"), f(&v, "z")], v.get("kind").unwrap().str().unwrap().to_string())
            })
            .collect()
    };
    let (r, p) = (read(&out), read(&format!("{d}/python-fixes.jsonl")));
    let pm: HashMap<i64, ([f64; 3], String)> = p.iter().map(|(ms, x, k)| (*ms, (*x, k.clone()))).collect();
    let mut far = 0;
    let mut worst: f64 = 0.0;
    for (ms, x, k) in &r {
        match pm.get(ms) {
            Some((y, k2)) if k2 == k => worst = worst.max(dist(x, y)),
            _ => far += 1,
        }
    }
    eprintln!("replay: {} Rust fixes, {} Python, {} unmatched, largest distance {:.3} m", r.len(), p.len(), far, worst);
    assert!(r.len() == p.len() && far == 0 && worst < 0.01);
}

/// an almanac page (subframe 5, SV ID prn) made from a broadcast ephemeris,
/// at t_oa = the ephemeris' toe rounded to 4096 s: the fields quantized as
/// IS-GPS-200 20.3.3.5.1.2 sends them
fn almanac_page(prn: i32, e: &eph::Eph) -> ([u32; 10], f64) {
    let pi = 3.1415926535898;
    let q = |v: f64, sc: i32, bits: u32| -> u32 {
        let x = (v / 2f64.powi(sc)).round() as i64;
        (x & ((1i64 << bits) - 1)) as u32
    };
    let toa = (e.toe / 4096.0).round() * 4096.0;
    let n = (eph::MU / e.sqrta.powi(6)).sqrt() + e.dn;
    let m0 = e.m0 + n * (toa - e.toe);
    let m0 = (m0 + pi).rem_euclid(2.0 * pi) - pi;
    let af0 = q(e.af0, -20, 11);
    let mut w = [0u32; 10];
    w[1] = 5 << 2; // HOW: subframe 5
    w[2] = 1 << 22 | (prn as u32) << 16 | q(e.e, -21, 16);
    w[3] = q(toa, 12, 8) << 16 | q(e.i0 / pi - 0.30, -19, 16);
    w[4] = q(e.omegadot / pi, -38, 16) << 8;
    w[5] = q(e.sqrta, -11, 24);
    w[6] = q(e.omega0 / pi, -23, 24);
    w[7] = q(e.w / pi, -23, 24);
    w[8] = q(m0 / pi, -23, 24);
    w[9] = (af0 >> 3) << 16 | q(e.af1, -38, 11) << 5 | (af0 & 7) << 2;
    (w, toa)
}

#[test]
fn gps_almanac() {
    let t = table();
    let mut n = 0;
    let mut worst: f64 = 0.0;
    let mut alm = std::collections::BTreeMap::new();
    for ((sys, prn), l) in &t {
        if *sys != 'G' {
            continue;
        }
        let e = &l[0];
        let (words, toa) = almanac_page(*prn, e);
        let (sv, a) = navsub::almanac(&words, e.t_toe + 86400.0).expect("an almanac page");
        assert_eq!(sv, *prn);
        assert_eq!(a.toe, toa);
        assert!((a.t_toe - (e.t_toe - e.toe + toa)).abs() < 1.0, "G{prn:02} week");
        assert!((a.sqrta - e.sqrta).abs() < 1e-3 && (a.e - e.e).abs() < 1e-6);
        assert!((a.af0 - e.af0).abs() < 1e-6 && a.iode == -1.0 && a.svh == 0.0);
        // over the ephemeris' own 4 h fit: the almanac's missing corrections
        // (dn, idot, the harmonics) and its quantization cost a few km at most
        for dt in [-7200.0, -3600.0, 0.0, 3600.0, 7200.0] {
            let d = dist(&eph::position(e, e.t_toe + dt), &eph::position(&a, e.t_toe + dt));
            worst = worst.max(d);
        }
        alm.insert(sv, std::rc::Rc::new(a));
        n += 1;
    }
    eprintln!("almanac: {n} satellites, largest distance from the ephemeris {:.0} m", worst);
    assert!(n >= 20 && worst < 10e3);
    // other pages, and an empty slot, are not almanacs
    let (mut w, _) = almanac_page(1, &t[&('G', 1)][0]);
    w[2] = (w[2] & !(0x3F << 16)) | 51 << 16;
    assert!(navsub::almanac(&w, 0.0).is_none());
    let mut z = [0u32; 10];
    z[2] = 7 << 16;
    assert!(navsub::almanac(&z, 0.0).is_none());
    // three days on, the ephemeris aims nothing and the almanac still does
    // (own02::visible with each; the made-up receiver of vectors.json)
    let v = vectors();
    let rx = xyz(v.get("rx").unwrap());
    let (lat, lon, t0) = (f(&v, "lat"), f(&v, "lon"), f(&v, "T"));
    let gps: Table = t.iter().filter(|(k, _)| k.0 == 'G').map(|(k, l)| (*k, l.clone())).collect();
    let later = t0 + 3.0 * 86400.0;
    assert!(own02::visible(&gps, &rx, lat, lon, later, 5.0).unwrap().is_empty());
    let mut both = gps.clone();
    for (prn, a) in &alm {
        eph::add_issue(&mut both, ('G', *prn), a);
    }
    let up = own02::visible(&both, &rx, lat, lon, later, 5.0).unwrap();
    assert!(up.len() >= 6, "{} satellites up from the almanac", up.len());
    // and where both are in range, the ephemeris is used as before
    let now = own02::visible(&gps, &rx, lat, lon, t0, 5.0).unwrap();
    assert_eq!(now, own02::visible(&both, &rx, lat, lon, t0, 5.0).unwrap());
    // through STATE/almanac.rnx and back
    let d = std::env::temp_dir().join(format!("titan-gnss-alm-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let st = state::State { dir: d.to_string_lossy().into_owned() };
    st.save_almanac(&alm);
    let back = st.almanac_all();
    assert_eq!(back.len(), alm.len());
    for (prn, a) in &alm {
        let b = &back[prn];
        assert!((a.t_toe - b.t_toe).abs() < 1e-6, "G{prn:02} reference time");
        assert!(dist(&eph::position(a, a.t_toe + 3600.0), &eph::position(b, a.t_toe + 3600.0)) < 0.01);
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn subframe_time_and_leap() {
    let mut w = [0u32; 10];
    // HOW: TOW count 100799 (the last subframe of the week ends at 604794 s), subframe 4
    w[1] = 100799 << 7 | 4 << 2;
    assert_eq!(navsub::how_tow(&w), 604794.0);
    assert!(navsub::leap(&w).is_none(), "not page 18");
    // subframe 4 page 18 (SV ID 56): delta t_LS = 18 in word 9's first byte
    w[2] = 1 << 22 | 56 << 16;
    w[8] = 18 << 16 | 0x0A << 8 | 0x07;
    assert_eq!(navsub::leap(&w), Some(18.0));
    w[8] = 0xF0 << 16; // negative: not a real value
    assert!(navsub::leap(&w).is_none());
}

#[test]
fn health_accuracy_and_messages() {
    assert_eq!(navsub::ura_m(0.0), Some(2.4));
    assert_eq!(navsub::ura_m(6.0), Some(24.0));
    assert_eq!(navsub::ura_m(15.0), None);
    // page 17: "HELLO FROM THE SKY" padded to 22
    let text = b"HELLO FROM THE SKY    ";
    let mut w = [0u32; 10];
    w[1] = 4 << 2;
    w[2] = 1 << 22 | 55 << 16 | (text[0] as u32) << 8 | text[1] as u32;
    for i in 0..6 {
        let c = &text[2 + 3 * i..5 + 3 * i];
        w[3 + i] = (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
    }
    w[9] = (text[20] as u32) << 16 | (text[21] as u32) << 8;
    assert_eq!(navsub::special_message(&w).as_deref(), Some("HELLO FROM THE SKY"));
    let mut blank = w;
    for x in &mut blank[3..10] {
        *x = 0x202020;
    }
    blank[2] = 1 << 22 | 55 << 16 | 0x2020;
    assert!(navsub::special_message(&blank).is_none());
    w[2] = (w[2] & !(0x3F << 16)) | 56 << 16;
    assert!(navsub::special_message(&w).is_none(), "page 18 is not a message");
    // unhealthy records: parse leaves them out, unhealthy() names them (the newest decides)
    let excerpt = std::fs::read_to_string(format!("{}/data/brdc-excerpt.rnx", dir())).unwrap();
    let healthy = eph::parse(&excerpt, false).unwrap();
    let path = std::env::temp_dir().join(format!("titan-gnss-sick-{}.rnx", std::process::id()));
    // mark G01's records unhealthy: the health field is line 7's second value
    let mut out = Vec::new();
    let mut in_g01 = 0;
    for line in excerpt.lines() {
        if line.starts_with("G01 ") {
            in_g01 = 1;
        } else if in_g01 > 0 {
            in_g01 += 1;
        }
        if in_g01 == 7 {
            let mut l = line.to_string();
            l.replace_range(23..42, &format!("{:>19}", "1.000000000000E+00"));
            out.push(l);
            in_g01 = 0;
            continue;
        }
        if !line.starts_with("    ") && !line.starts_with("G01 ") {
            in_g01 = 0;
        }
        out.push(line.to_string());
    }
    std::fs::write(&path, out.join("\n") + "\n").unwrap();
    let sick = eph::unhealthy(path.to_str().unwrap());
    let _ = std::fs::remove_file(&path);
    assert!(healthy.contains_key(&('G', 1)));
    assert!(sick.contains(&('G', 1)), "G01 marked unhealthy");
    assert!(!sick.contains(&('G', 2)));
}

/// GPS seconds at log ms 0 of a recording: from a "start" line, else from its
/// first clean GPS subframe's time of week (the week nearest `near`)
fn log_start(lines: &[String], near: f64) -> f64 {
    if let Some(s) = lines.first().and_then(|l| l.strip_prefix("start ")) {
        let d: Vec<f64> = s.split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).map(|x| x.parse().unwrap()).collect();
        let days = crate::util::days_from_civil(d[0] as i64, d[1] as i64, d[2] as i64) as f64;
        let unix = days * 86400.0 + d[3] * 3600.0 + d[4] * 60.0 + d[5] + d.get(6).map_or(0.0, |u| u / 1e6);
        return crate::util::gps_seconds(unix);
    }
    for l in lines {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() != 4 || f[1] != "2b" {
            continue;
        }
        let Some(p) = crate::util::parse_hex(f[3]) else { continue };
        let Some((_, sf, st, w)) = navsub::decode(&p) else { continue };
        if st != 0 || (w[1] >> 2) & 7 != sf as u32 {
            continue;
        }
        let tow = navsub::how_tow(&w);
        let wk = (near / 604800.0).floor();
        let t_end = [wk - 1.0, wk, wk + 1.0].into_iter().map(|x| x * 604800.0 + tow).min_by(|a, b| (a - near).abs().total_cmp(&(b - near).abs())).unwrap();
        return t_end - f[0].parse::<f64>().unwrap() / 1000.0;
    }
    panic!("no start time in the log");
}

/// The BeiDou and GLONASS almanacs decoded from a recording against the
/// broadcast orbits of the same time: position and velocity differences (no
/// receiver involved). Local recordings only (they locate the phone):
///   TITAN_NAV_LOG=... TITAN_NAV_BRDC=... TITAN_NAV_NEAR=<unix s> cargo test almanacs_vs_broadcast -- --ignored --nocapture
#[test]
#[ignore]
fn almanacs_vs_broadcast() {
    let lines: Vec<String> = std::fs::read_to_string(std::env::var("TITAN_NAV_LOG").unwrap()).unwrap().lines().map(str::to_string).collect();
    let brdc = eph::load(&std::env::var("TITAN_NAV_BRDC").unwrap(), false).unwrap();
    let near = crate::util::gps_seconds(std::env::var("TITAN_NAV_NEAR").unwrap().parse().unwrap());
    let t0 = log_start(&lines, near);
    let last_ms: f64 = lines.iter().rev().find_map(|l| l.split_whitespace().next()?.parse().ok()).unwrap();
    let t = t0 + last_ms / 2000.0;
    let mut alm: Vec<(Key, eph::Eph)> = Vec::new();
    let once = std::env::var("TITAN_NAV_ONCE").is_ok();
    for (slot, e) in navsub::glo_almanac_from_lines(&lines, t0, once) {
        alm.push((('R', slot), e));
    }
    for (prn, e) in navsub::bds_almanac_from_lines(&lines, t0) {
        alm.push((('C', prn), e));
    }
    println!("log start {t0:.1} (GPS s), comparing at +{:.0} s; {} almanac entries", last_ms / 2000.0, alm.len());
    for (key, a) in &alm {
        let Some(l) = brdc.get(key) else {
            println!("{}{:02}: no broadcast orbit", key.0, key.1);
            continue;
        };
        let b = eph::nearest(l, t);
        if (t - b.t_toe).abs() > if key.0 == 'R' { 3600.0 } else { 4.0 * 3600.0 } {
            println!("{}{:02}: broadcast orbit {:.0} s away", key.0, key.1, t - b.t_toe);
            continue;
        }
        let pa = eph::position_any(a, t).unwrap();
        let pb = eph::position_any(b, t).unwrap();
        let va = eph::position_any(a, t + 0.5).unwrap();
        let vb = eph::position_any(b, t + 0.5).unwrap();
        let pa0 = eph::position_any(a, t - 0.5).unwrap();
        let pb0 = eph::position_any(b, t - 0.5).unwrap();
        let dv = [(va[0] - pa0[0]) - (vb[0] - pb0[0]), (va[1] - pa0[1]) - (vb[1] - pb0[1]), (va[2] - pa0[2]) - (vb[2] - pb0[2])];
        let dvn = eph::norm(&dv);
        println!(
            "{}{:02}: {:7.2} km apart, velocity {:6.2} m/s apart (at most {:5.1} Hz of Doppler); almanac ref {:+.1} h",
            key.0,
            key.1,
            dist(&pa, &pb) / 1000.0,
            dvn,
            dvn * a.freq / eph::C,
            (a.t_toe - t) / 3600.0
        );
    }
}

/// 224 information bits of a BeiDou D1 almanac page (subframe fra, page pnum)
/// encoded from a broadcast ephemeris, quantized as sent; its t_oa the
/// ephemeris' toe rounded to 4096 s
fn bds_almanac_page(fra: u8, pnum: i64, e: &eph::Eph) -> (Vec<u8>, f64) {
    let mut info = vec![0u8; 224];
    let mut put = |start: usize, n: usize, v: i64| {
        for i in 0..n {
            info[start + i] = ((v >> (n - 1 - i)) & 1) as u8;
        }
    };
    let q = |x: f64, e2: i32| (x / 2f64.powi(e2)).round() as i64;
    let pi = 3.1415926535898;
    put(0, 11, 0x712);
    put(15, 3, fra as i64);
    put(39, 7, pnum);
    put(46, 24, q(e.sqrta, -11));
    put(70, 11, q(e.af1, -38));
    put(81, 11, q(e.af0, -20));
    put(92, 24, q(e.omega0 / pi, -23));
    put(116, 17, q(e.e, -21));
    let base = if eph::bds_geo(e.prn) { 0.0 } else { 0.30 };
    put(133, 16, q(e.i0 / pi - base, -19));
    let toa = (e.toe / 4096.0).round() * 4096.0;
    put(149, 8, (toa / 4096.0) as i64);
    put(157, 17, q(e.omegadot / pi, -38));
    put(174, 24, q(e.w / pi, -23));
    // the mean anomaly carried to t_oa
    let a = e.sqrta * e.sqrta;
    let m = e.m0 + ((eph::MU_BDS / (a * a * a)).sqrt() + e.dn) * (toa - e.toe);
    let m = (m / pi + 1.0).rem_euclid(2.0) - 1.0;
    put(198, 24, q(m, -23));
    (info, toa)
}

#[test]
fn bds_almanac() {
    let t = table();
    let mut n = 0;
    let mut worst: f64 = 0.0;
    for ((sys, prn), l) in &t {
        if *sys != 'C' || !(6..=30).contains(prn) {
            continue;
        }
        let e = &l[0];
        let (fra, pnum) = if *prn <= 24 { (4u8, *prn as i64) } else { (5u8, *prn as i64 - 24) };
        let (info, toa) = bds_almanac_page(fra, pnum, e);
        assert!(navsub::bds_page_ok(fra, 0, &info));
        let (p, a) = navsub::bds_almanac(fra, &info, e.t_toe + 86400.0).expect("an almanac page");
        assert_eq!(p, *prn);
        assert_eq!(a.toe, toa);
        assert!((a.t_toe - (e.t_toe + toa - e.toe)).abs() < 1.0, "C{prn:02} week");
        for dt in [-7200.0, 0.0, 7200.0] {
            let tt = e.t_toe + dt;
            worst = worst.max(dist(&eph::position_any(e, tt).unwrap(), &eph::position_any(&a, tt).unwrap()));
        }
        n += 1;
    }
    eprintln!("BeiDou almanac: {n} satellites, largest distance from the ephemeris {worst:.0} m");
    assert!(n >= 10 && worst < 10e3);
    // the extended pages (subframe 5, 11-23) are PRN 31-43; others aren't almanacs
    let e = &t[&('C', 25)][0];
    let (info, _) = bds_almanac_page(5, 13, e);
    assert_eq!(navsub::bds_almanac(5, &info, e.t_toe).unwrap().0, 33);
    let (info, _) = bds_almanac_page(5, 8, e);
    assert!(navsub::bds_almanac(5, &info, e.t_toe).is_none());
    assert!(navsub::bds_almanac(4, &vec![0u8; 224], e.t_toe).is_none());
}

/// a GLONASS string's bits 80..1 from (hi, lo, value) fields (sign-magnitude
/// for negative values)
fn glo_string(fields: &[(u32, u32, f64)]) -> u128 {
    let mut v: u128 = 0;
    for &(hi, lo, x) in fields {
        let n = hi - lo + 1;
        let mag = x.abs().round() as u128;
        let w = if x < 0.0 { mag | 1u128 << (n - 1) } else { mag };
        v |= (w & ((1u128 << n) - 1)) << (lo - 1);
    }
    v
}

#[test]
fn glo_almanac() {
    let p = |e: i32| 2f64.powi(e);
    // day 330 of 2026 (a four-year interval from 2024: 366 + 365 + 330)
    let na = 366.0 + 365.0 + 330.0;
    let t_gps = crate::util::gps_seconds(crate::util::days_from_civil(2026, 11, 26) as f64 * 86400.0);
    let even = glo_string(&[(80, 80, 1.0), (79, 78, 1.0), (77, 73, 7.0), (72, 63, -12.0), (62, 42, -0.25 / p(-20)), (41, 24, 0.0123 / p(-20)), (23, 9, 0.0011 / p(-20))]);
    let odd = glo_string(&[(80, 65, 0.6 / p(-15)), (64, 44, 3600.0 / p(-5)), (43, 22, -2655.5 / p(-9)), (21, 15, 3.0), (14, 10, 30.0), (9, 9, 0.0)]);
    let (slot, e) = navsub::glo_almanac(even, odd, na, t_gps).expect("an almanac pair");
    assert_eq!(slot, 7);
    assert_eq!(e.k, -2, "H 30 is channel -2");
    assert_eq!(e.iode, -1.0);
    let a = e.glo_alm.unwrap();
    assert!((a.tdr - (43200.0 - 2655.5)).abs() < 0.01 && (a.tdr_dot - 3.0 * p(-14)).abs() < 1e-9);
    assert!((a.lambda + 0.25 * std::f64::consts::PI).abs() < 1e-6 && (a.e - 0.0011).abs() < 1e-6);
    // 01:00 Moscow time on 26 November 2026 is 22:00 UTC on the 25th
    let want = crate::util::gps_seconds(crate::util::days_from_civil(2026, 11, 25) as f64 * 86400.0 + 22.0 * 3600.0);
    assert!((a.t_node - want).abs() < 1e-6, "node time {} vs {}", a.t_node, want);
    // the model: at a node passage the satellite crosses the equator going
    // north at the node's longitude, about 25 500 km out
    let node_lon = |tt: f64| {
        let r = eph::glo_alm_position(&a, tt);
        let r2 = eph::glo_alm_position(&a, tt + 1.0);
        (r, r2[2] - r[2])
    };
    let (r, vz) = node_lon(a.t_node);
    assert!(r[2].abs() < 1.0 && vz > 1000.0, "at the node");
    assert!((eph::norm(&r) - 25.5e6).abs() < 0.3e6, "radius {}", eph::norm(&r));
    assert!((r[1].atan2(r[0]) - a.lambda).abs() < 1e-6);
    // twelve orbits on (four days and a half): at the node again
    let t12 = a.t_node + 12.0 * a.tdr + 144.0 * a.tdr_dot;
    let (r, vz) = node_lon(t12);
    assert!(r[2].abs() < 1.0 && vz > 1000.0, "twelve orbits on: z {}", r[2]);
    // unusable, an empty slot, a period that isn't GLONASS's: none
    let sick = glo_string(&[(80, 80, 0.0), (77, 73, 7.0)]);
    assert!(navsub::glo_almanac(sick, odd, na, t_gps).is_none());
    let zero = glo_string(&[(80, 80, 1.0)]);
    assert!(navsub::glo_almanac(zero, odd, na, t_gps).is_none());
    assert!(navsub::glo_almanac(even, 0, na, t_gps).is_none());
    // the pairing: string 5 gives the day; a pair counts the second time it comes
    let s5 = glo_string(&[(80, 70, na)]);
    let mut c = navsub::GloAlmanacs::default();
    assert!(c.push(3, 5, s5, 0, t_gps).is_none());
    assert!(c.push(3, 8, even, 1000, t_gps).is_none());
    assert!(c.push(3, 9, odd, 3000, t_gps).is_none(), "once is not enough");
    assert!(c.push(5, 8, even, 9000, t_gps).is_none());
    assert!(c.push(5, 9, odd, 11000, t_gps).is_some(), "twice");
    assert!(c.push(5, 11, odd, 13000, t_gps).is_none(), "an odd string without its even one");
    // kept on file and read back the same
    let back = state::almanac_from_json(&json::parse(&state::almanac_to_json(&('R', 7), &e)).unwrap()).unwrap();
    assert_eq!(back.0, ('R', 7));
    assert_eq!(back.1.glo_alm, e.glo_alm);
    assert_eq!(back.1.k, -2);
    let c25 = &table()[&('C', 25)][0];
    let (info, _) = bds_almanac_page(5, 1, c25);
    let (_, b) = navsub::bds_almanac(5, &info, c25.t_toe).unwrap();
    let back = state::almanac_from_json(&json::parse(&state::almanac_to_json(&('C', 25), &b)).unwrap()).unwrap();
    assert_eq!(back.0, ('C', 25));
    assert!(dist(&eph::position_any(&b, c25.t_toe).unwrap(), &eph::position_any(&back.1, c25.t_toe).unwrap()) < 1e-3);
    // an almanac entry aims for weeks, a GLONASS broadcast orbit for hours
    assert_eq!(own02::aim_age('R', &e), state::ALMANAC_MAX_AGE);
}
