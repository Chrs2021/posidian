//! The world clock's cities: every time zone in the system's tzdb (`zone1970.tab`, named by its
//! city: America/New_York is "New York"), and big cities that share another's zone (San
//! Francisco is America/Los_Angeles). The chosen ones are kept in the app's cities file (cities_path).

use jiff::{Timestamp, Zoned, tz::TimeZone};
use std::path::Path;

pub const ZONE_TAB: &str = "/usr/share/zoneinfo/zone1970.tab";
/// the chosen cities: ~/.config/titan-clock/cities.json
pub fn cities_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/root".into())).join(".config/titan-clock/cities.json")
}

/// cities that aren't a zone's name: (name, zone)
const ALIASES: &[(&str, &str)] = &[
    ("San Francisco", "America/Los_Angeles"),
    ("San Diego", "America/Los_Angeles"),
    ("Seattle", "America/Los_Angeles"),
    ("Las Vegas", "America/Los_Angeles"),
    ("Portland", "America/Los_Angeles"),
    ("Salt Lake City", "America/Denver"),
    ("Dallas", "America/Chicago"),
    ("Houston", "America/Chicago"),
    ("Austin", "America/Chicago"),
    ("Minneapolis", "America/Chicago"),
    ("New Orleans", "America/Chicago"),
    ("Washington", "America/New_York"),
    ("Boston", "America/New_York"),
    ("Philadelphia", "America/New_York"),
    ("Atlanta", "America/New_York"),
    ("Miami", "America/New_York"),
    ("Montreal", "America/Toronto"),
    ("Ottawa", "America/Toronto"),
    ("Rio de Janeiro", "America/Sao_Paulo"),
    ("Edinburgh", "Europe/London"),
    ("Manchester", "Europe/London"),
    ("Barcelona", "Europe/Madrid"),
    ("Milan", "Europe/Rome"),
    ("Munich", "Europe/Berlin"),
    ("Frankfurt", "Europe/Berlin"),
    ("Hamburg", "Europe/Berlin"),
    ("Geneva", "Europe/Zurich"),
    ("St Petersburg", "Europe/Moscow"),
    ("Tel Aviv", "Asia/Jerusalem"),
    ("Abu Dhabi", "Asia/Dubai"),
    ("Mumbai", "Asia/Kolkata"),
    ("Delhi", "Asia/Kolkata"),
    ("New Delhi", "Asia/Kolkata"),
    ("Bangalore", "Asia/Kolkata"),
    ("Beijing", "Asia/Shanghai"),
    ("Shenzhen", "Asia/Shanghai"),
    ("Guangzhou", "Asia/Shanghai"),
    ("Osaka", "Asia/Tokyo"),
    ("Kyoto", "Asia/Tokyo"),
    ("Hanoi", "Asia/Bangkok"),
    ("Canberra", "Australia/Sydney"),
    ("Cape Town", "Africa/Johannesburg"),
    ("Wellington", "Pacific/Auckland"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct City {
    pub name: String,
    pub zone: String,
}

impl City {
    /// "America / New York": the zone, readable
    pub fn region(&self) -> String {
        self.zone.replace('_', " ").split('/').collect::<Vec<_>>().join(" / ")
    }
}

/// a zone's city: the last part, spaces for underscores
pub fn zone_city(zone: &str) -> String {
    zone.rsplit('/').next().unwrap_or(zone).replace('_', " ")
}

/// every city: the tzdb's zones (from `tab`, zone1970.tab's text) and the aliases, by name
pub fn all_from(tab: &str) -> Vec<City> {
    let mut v: Vec<City> = tab
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split('\t').nth(2))
        .filter(|z| z.contains('/'))
        .map(|z| City { name: zone_city(z), zone: z.to_string() })
        .collect();
    v.extend(ALIASES.iter().map(|(n, z)| City { name: n.to_string(), zone: z.to_string() }));
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.zone.cmp(&b.zone)));
    v.dedup();
    v
}

pub fn all() -> Vec<City> {
    all_from(&std::fs::read_to_string(ZONE_TAB).unwrap_or_default())
}

/// those whose name or zone has every word of `q` (no case), names starting with it first
pub fn search<'a>(all: &'a [City], q: &str) -> Vec<&'a City> {
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return all.iter().collect();
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut hits: Vec<&City> = all
        .iter()
        .filter(|c| {
            let hay = format!("{} {}", c.name.to_lowercase(), c.zone.to_lowercase().replace('_', " "));
            words.iter().all(|w| hay.contains(w))
        })
        .collect();
    hits.sort_by_key(|c| !c.name.to_lowercase().starts_with(&q));
    hits
}

pub fn load(path: &Path) -> Vec<City> {
    let Some(v) = std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) else { return Vec::new() };
    v["cities"]
        .as_array()
        .map(|a| a.iter().filter_map(|c| Some(City { name: c["name"].as_str()?.to_string(), zone: c["zone"].as_str()?.to_string() })).collect())
        .unwrap_or_default()
}

pub fn save(path: &Path, cities: &[City]) -> std::io::Result<()> {
    let v = serde_json::json!({ "cities": cities.iter().map(|c| serde_json::json!({ "name": c.name, "zone": c.zone })).collect::<Vec<_>>() });
    crate::alarms::write_atomic(path, v.to_string().as_bytes())
}

/// a city's clock against here, at `now`: its time ("14:05"), and "Today, +6 h" / "Tomorrow, +13 h 30 min" / "Yesterday, −5 h"
pub fn describe(zone: &str, now: Timestamp, here: &TimeZone) -> Option<(String, String)> {
    let tz = TimeZone::get(zone).ok()?;
    let there: Zoned = now.to_zoned(tz);
    let local: Zoned = now.to_zoned(here.clone());
    let day = match there.date().cmp(&local.date()) {
        std::cmp::Ordering::Less => "Yesterday",
        std::cmp::Ordering::Equal => "Today",
        std::cmp::Ordering::Greater => "Tomorrow",
    };
    let d = there.offset().seconds() - local.offset().seconds();
    let diff = if d == 0 {
        "same time".to_string()
    } else {
        let (h, m) = (d.abs() / 3600, (d.abs() % 3600) / 60);
        let sign = if d > 0 { "+" } else { "\u{2212}" };
        if m == 0 { format!("{sign}{h} h") } else { format!("{sign}{h} h {m} min") }
    };
    Some((format!("{}:{:02}", there.hour(), there.minute()), format!("{day}, {diff}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAB: &str = "# comment\nUS\t+404251-0740023\tAmerica/New_York\tEastern (most areas)\nJP\t+353916+1394441\tAsia/Tokyo\nIN\t+2232+08822\tAsia/Kolkata\n";

    #[test]
    fn cities_and_search() {
        let all = all_from(TAB);
        assert!(all.iter().any(|c| c.name == "New York" && c.zone == "America/New_York"));
        assert!(all.iter().any(|c| c.name == "San Francisco"));
        let hits = search(&all, "tok");
        assert_eq!(hits[0].name, "Tokyo");
        let hits = search(&all, "asia kol");
        assert_eq!(hits[0].zone, "Asia/Kolkata");
        assert_eq!(all[0].region(), all[0].zone.replace('_', " ").replace('/', " / "));
    }

    #[test]
    fn describes() {
        let here = TimeZone::get("America/New_York").unwrap();
        let now: Timestamp = "2026-11-16T23:30:00Z".parse().unwrap(); // 18:30 in New York
        let (t, d) = describe("Asia/Tokyo", now, &here).unwrap();
        assert_eq!((t.as_str(), d.as_str()), ("8:30", "Tomorrow, +14 h"));
        let (t, d) = describe("Asia/Kolkata", now, &here).unwrap();
        assert_eq!((t.as_str(), d.as_str()), ("5:00", "Tomorrow, +10 h 30 min"));
        let (_, d) = describe("America/Los_Angeles", now, &here).unwrap();
        assert_eq!(d, "Today, \u{2212}3 h");
        let (_, d) = describe("America/New_York", now, &here).unwrap();
        assert_eq!(d, "Today, same time");
    }

    #[test]
    fn file_round_trip() {
        let p = std::env::temp_dir().join(format!("titan-cities-test-{}.json", std::process::id()));
        let c = vec![City { name: "Tokyo".into(), zone: "Asia/Tokyo".into() }];
        save(&p, &c).unwrap();
        assert_eq!(load(&p), c);
        std::fs::remove_file(&p).unwrap();
    }
}
