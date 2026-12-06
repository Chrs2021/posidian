//! The phone's position for an emergency call: a fix from gpsd (titan-gnss-open feeds it) as a
//! PIDF-LO (RFC 4119, RFC 5491: a circle of the fix's uncertainty), carried by value in the
//! INVITE (RFC 6442: Geolocation: <cid:...>). The network also places the call by its cell
//! (P-Access-Network-Info), so a call never waits long for a fix. Without a GPS fix in time the
//! coarse position from the cells the modem hears (titan-cellloc, from the tower database on
//! the phone) goes instead, its radius the estimate's accuracy and its method "Cell". For the
//! whole emergency session the receiver is held on (HOLD), so fixes keep coming while the
//! call and its callback window last (titan-gnss-open otherwise runs only while an app asks).
//!
//! Positions are never logged or written anywhere: only whether there was one and how old.
use crate::util::{log, parse_json, run_t, J};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

const GPSD: &str = "127.0.0.1:2947";
const GNSS_UNIT: &str = "titan-gnss-open.service";
pub const CONTENT_ID: &str = "loc@titanpocket";
/// titan-cellloc's estimate: {"time", "lat", "lon", "accuracy" (m), ...}
const CELLLOC: &str = "/run/titan-cellloc.json";
/// s: an older cell estimate isn't used
const CELL_FRESH: f64 = 1800.0;
/// while this exists titan-gnss-open runs its receiver with no gpsd client
const HOLD: &str = "/run/titan-gnss-open.hold";

#[derive(Debug, Clone, PartialEq)]
pub struct Fix {
    pub lat: f64,
    pub lon: f64,
    pub radius_m: f64,
    pub time: String, // ISO 8601
    /// how it was found (PIDF-LO's gp:method): "GPS", or "Cell" for the towers' estimate
    pub method: String,
}

/// Location on for the call if the user had it off (every phone does this for an emergency
/// call); true when this started it, so the caller turns it off again afterwards
pub fn location_on() -> bool {
    let (code, _) = run_t(&["systemctl", "is-active", "--quiet", GNSS_UNIT], 5);
    if code == 0 {
        return false;
    }
    let (code, _) = run_t(&["systemctl", "start", GNSS_UNIT], 20);
    log(&format!("emergency: location {}", if code == 0 { "turned on for the call" } else { "could not be turned on" }));
    code == 0
}

pub fn location_off() {
    run_t(&["systemctl", "stop", GNSS_UNIT], 20);
    log("emergency: location off again");
}

/// gpsd's current fix, waiting at most `wait` for one (2D or better)
pub fn fix(wait: Duration) -> Option<Fix> {
    let end = Instant::now() + wait;
    let mut s = TcpStream::connect_timeout(&GPSD.parse().ok()?, Duration::from_secs(1)).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
    s.write_all(b"?WATCH={\"enable\":true,\"json\":true};\n").ok()?;
    let mut buf = Vec::new();
    while Instant::now() < end {
        let mut b = [0u8; 4096];
        match s.read(&mut b) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&b[..n]),
            Err(_) => continue,
        }
        while let Some(i) = buf.iter().position(|&c| c == b'\n') {
            let line = String::from_utf8_lossy(&buf[..i]).into_owned();
            buf.drain(..=i);
            if let Some(f) = parse_tpv(&line) {
                log("emergency: a position fix for the call");
                return Some(f);
            }
        }
    }
    log("emergency: no position fix in time; the network places the call by its cell");
    None
}

/// A gpsd TPV report with a 2D or 3D fix
pub fn parse_tpv(line: &str) -> Option<Fix> {
    let d = parse_json(line)?;
    let num = |k: &str| match d.get(k) {
        Some(J::Num(n)) => Some(*n),
        _ => None,
    };
    if !matches!(d.get("class"), Some(J::Str(c)) if c == "TPV") || num("mode")? < 2.0 {
        return None;
    }
    let (lat, lon) = (num("lat")?, num("lon")?);
    // gpsd's 95% horizontal error estimates; 50 m when it gives none
    let radius_m = num("eph").or_else(|| Some(num("epx")?.hypot(num("epy")?))).unwrap_or(50.0).max(5.0);
    let time = match d.get("time") {
        Some(J::Str(t)) => t.clone(),
        _ => String::new(),
    };
    Some(Fix { lat, lon, radius_m, time, method: "GPS".into() })
}

/// the cells' estimate from titan-cellloc's file, if fresh
pub fn parse_cell(text: &str, now: f64) -> Option<Fix> {
    let d = parse_json(text)?;
    let num = |k: &str| match d.get(k) {
        Some(J::Num(n)) => Some(*n),
        _ => None,
    };
    let (lat, lon) = (num("lat")?, num("lon")?);
    let t = num("time").unwrap_or(0.0);
    if now - t > CELL_FRESH || (lat == 0.0 && lon == 0.0) || lat.abs() > 90.0 || lon.abs() > 180.0 {
        return None;
    }
    let time = if t > 0.0 { iso_utc(t as i64) } else { String::new() };
    Some(Fix { lat, lon, radius_m: num("accuracy").unwrap_or(5000.0).max(50.0), time, method: "Cell".into() })
}

/// Unix seconds as ISO 8601 UTC (the civil date from the day count, Howard Hinnant's method)
fn iso_utc(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

pub fn cell_fix() -> Option<Fix> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64();
    parse_cell(&std::fs::read_to_string(CELLLOC).ok()?, now)
}

/// a GPS fix within `wait`, else the cells' estimate
pub fn best(wait: Duration) -> Option<Fix> {
    fix(wait).or_else(|| {
        let c = cell_fix();
        match &c {
            Some(f) => log(&format!("emergency: the cell towers' estimate instead (to about {:.0} m)", f.radius_m)),
            None => log("emergency: no estimate from the cell towers either"),
        }
        c
    })
}

/// keep the receiver running (an emergency session) or let it rest
pub fn hold(on: bool) {
    if on {
        let _ = std::fs::write(HOLD, b"titan-ims emergency\n");
    } else {
        let _ = std::fs::remove_file(HOLD);
    }
}

/// The PIDF-LO document for a fix
pub fn pidf(f: &Fix, entity: &str) -> String {
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n",
            "<presence xmlns=\"urn:ietf:params:xml:ns:pidf\" xmlns:gp=\"urn:ietf:params:xml:ns:pidf:geopriv10\" ",
            "xmlns:gml=\"http://www.opengis.net/gml\" xmlns:gs=\"http://www.opengis.net/pidflo/1.0\" ",
            "xmlns:dm=\"urn:ietf:params:xml:ns:pidf:data-model\" entity=\"{entity}\">\r\n",
            "<dm:device id=\"phone\"><gp:geopriv><gp:location-info>",
            "<gs:Circle srsName=\"urn:ogc:def:crs:EPSG::4326\"><gml:pos>{lat:.6} {lon:.6}</gml:pos>",
            "<gs:radius uom=\"urn:ogc:def:uom:EPSG::9001\">{r:.0}</gs:radius></gs:Circle>",
            "</gp:location-info><gp:usage-rules/><gp:method>{method}</gp:method></gp:geopriv>",
            "{ts}</dm:device>\r\n</presence>\r\n"
        ),
        entity = entity,
        lat = f.lat,
        lon = f.lon,
        r = f.radius_m,
        method = f.method,
        ts = if f.time.is_empty() { String::new() } else { format!("<dm:timestamp>{}</dm:timestamp>", f.time) },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_tpv() {
        let l = r#"{"class":"TPV","device":"x","mode":3,"time":"2026-11-19T23:00:00.000Z","lat":1.5,"lon":-2.25,"eph":12.0}"#;
        let f = parse_tpv(l).unwrap();
        assert_eq!((f.lat, f.lon, f.radius_m), (1.5, -2.25, 12.0));
        assert!(parse_tpv(r#"{"class":"TPV","mode":1}"#).is_none());
        assert!(parse_tpv(r#"{"class":"SKY"}"#).is_none());
    }

    #[test]
    fn pidf_shape() {
        let f = Fix { lat: 1.5, lon: -2.25, radius_m: 12.0, time: "T".into(), method: "GPS".into() };
        let x = pidf(&f, "pres:anonymous@anonymous.invalid");
        assert!(x.contains("<gml:pos>1.500000 -2.250000</gml:pos>"));
        assert!(x.contains(">12</gs:radius>"));
        assert!(x.contains("<dm:timestamp>T</dm:timestamp>"));
        assert!(x.contains("<gp:method>GPS</gp:method>"));
    }

    #[test]
    fn cell_estimate() {
        let t = r#"{"time":1795180000,"lat":40.5,"lon":-74.25,"accuracy":1500,"cells_used":3,"cells_seen":5,"source":"db"}"#;
        let f = parse_cell(t, 1795180600.0).unwrap();
        assert_eq!((f.lat, f.lon, f.radius_m, f.method.as_str()), (40.5, -74.25, 1500.0, "Cell"));
        assert_eq!(f.time, "2026-11-20T13:06:40Z");
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert!(pidf(&f, "pres:x@y").contains("<gp:method>Cell</gp:method>"));
        // stale, or nowhere
        assert!(parse_cell(t, 1795180000.0 + CELL_FRESH + 1.0).is_none());
        assert!(parse_cell(r#"{"time":1795180000,"lat":0,"lon":0}"#, 1795180000.0).is_none());
    }
}
