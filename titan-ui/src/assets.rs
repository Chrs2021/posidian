//! The shared UI files (titan_water4.asset): /usr/local/share/titan/ui, TITAN_UI_ASSETS overrides.
//!
//!     theme4.css      GTK's own widgets in the TitanWater look (titan_ui4.THEME_CSS)
//!     water4.css      the glass panels (titan_water4.CSS)
//!     droplet.glsl    the droplet's water (titan_water4.SHADER)
//!     vial.glsl       the nav slider's pill (VIAL)
//!     liquid.glsl     the checkbox's liquid (LIQUID)
//!     icons.json      the board's 24-unit stroke icons by name (titan_ui4.ICONS)
//!     wallpapers.json the board's wallpapers: CSS radial washes over a linear base

use std::{collections::HashMap, sync::OnceLock};

/// a shared UI file's text
pub fn asset(name: &str) -> String {
    let dirs = [std::env::var("TITAN_UI_ASSETS").ok(), Some("/usr/local/share/titan/ui".to_string())];
    for d in dirs.iter().flatten() {
        if let Ok(s) = std::fs::read_to_string(std::path::Path::new(d).join(name)) {
            return s;
        }
    }
    panic!("the titan UI file {name} is missing (/usr/local/share/titan/ui, TITAN_UI_ASSETS)");
}

/// the board's icons: name -> 24-unit SVG stroke path
pub fn icons() -> &'static HashMap<String, String> {
    static ICONS: OnceLock<HashMap<String, String>> = OnceLock::new();
    ICONS.get_or_init(|| serde_json::from_str(&asset("icons.json")).expect("icons.json"))
}

/// one icon's path ("" if there's no such icon)
pub fn icon(name: &str) -> &'static str {
    icons().get(name).map(String::as_str).unwrap_or("")
}

/// a wallpaper's recipe: `radial-gradient(RX% RY% at X% Y%, colour 0%, transparent STOP%)` washes
/// (the first is painted on top) over `linear-gradient(ANGLE, stops)`
#[derive(Debug, Clone)]
pub struct Recipe {
    /// (rx, ry, x, y, colour, stop)
    pub washes: Vec<(f64, f64, f64, f64, String, f64)>,
    pub angle: f64,
    /// (offset, colour)
    pub base: Vec<(f64, String)>,
}

pub fn wallpapers() -> &'static HashMap<String, Recipe> {
    static WALLS: OnceLock<HashMap<String, Recipe>> = OnceLock::new();
    WALLS.get_or_init(|| {
        let v: serde_json::Value = serde_json::from_str(&asset("wallpapers.json")).expect("wallpapers.json");
        let mut out = HashMap::new();
        for (name, w) in v.as_object().expect("wallpapers.json: an object") {
            let f = |x: &serde_json::Value| x.as_f64().unwrap_or(0.0);
            let washes = w["washes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| (f(&a[0]), f(&a[1]), f(&a[2]), f(&a[3]), a[4].as_str().unwrap_or("#000").to_string(), f(&a[5])))
                .collect();
            let base = w["base"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| (f(&a[0]), a[1].as_str().unwrap_or("#000").to_string()))
                .collect();
            out.insert(name.clone(), Recipe { washes, angle: f(&w["angle"]), base });
        }
        out
    })
}
