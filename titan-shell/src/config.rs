//! The desktop's settings, still in Weston's config (the Display app writes them there):
//! `[shell]` keys (home-wallpaper, lock-wallpaper, clock-format, background-image, ...) and the
//! apps, `[dock-item]` and `[drawer-item]` sections (name, icon, path, settings), in file order.
//! $XDG_CONFIG_HOME/weston.ini (else ~/.config/weston.ini) if there is one, else
//! /etc/xdg/weston/weston.ini; TITAN_SHELL_CONFIG names another. Home watches those files
//! (watched()) and reads the apps again when they change.

use std::path::PathBuf;

fn path() -> PathBuf {
    if let Ok(p) = std::env::var("TITAN_SHELL_CONFIG") {
        return p.into();
    }
    let dir = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"));
    let user = dir.join("weston.ini");
    if user.exists() { user } else { "/etc/xdg/weston/weston.ini".into() }
}

/// the files whose change can change the config: the one read, and the user's one that would
/// take its place
pub fn watched() -> Vec<PathBuf> {
    if let Ok(p) = std::env::var("TITAN_SHELL_CONFIG") {
        return vec![p.into()];
    }
    let dir = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"));
    vec![dir.join("weston.ini"), "/etc/xdg/weston/weston.ini".into()]
}

/// the sections in order: (name, keys)
pub fn sections() -> Vec<(String, Vec<(String, String)>)> {
    parse(&std::fs::read_to_string(path()).unwrap_or_default())
}

fn parse(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('#') || t.is_empty() {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            out.push((t[1..t.len() - 1].trim().to_string(), Vec::new()));
        } else if let Some((k, v)) = t.split_once('=')
            && let Some(last) = out.last_mut()
        {
            last.1.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    out
}

pub fn shell_key(key: &str) -> Option<String> {
    sections().into_iter().filter(|(s, _)| s == "shell").flat_map(|(_, kv)| kv).find(|(k, _)| k == key).map(|(_, v)| v)
}

#[derive(Debug, PartialEq)]
pub struct App {
    pub name: String,
    pub command: String,
    pub icon: Option<String>,
    /// the settings key: -1 unset (then the design decides), 0 no, 1 on the Settings page
    pub settings: i32,
}

/// the apps, as Weston's apps_load reads them (an icon and a path each; the first of a name)
pub fn apps() -> Vec<App> {
    apps_in(sections())
}

fn apps_in(sections: Vec<(String, Vec<(String, String)>)>) -> Vec<App> {
    let mut apps: Vec<App> = Vec::new();
    for (sec, kv) in sections {
        if sec != "dock-item" && sec != "drawer-item" {
            continue;
        }
        let get = |k: &str| kv.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        let (Some(icon), Some(path)) = (get("icon"), get("path")) else { continue };
        let name = get("name").unwrap_or_else(|| path.clone());
        if apps.iter().any(|a| a.name == name) {
            continue;
        }
        apps.push(App { name, command: path, icon: Some(icon), settings: get("settings").and_then(|s| s.parse().ok()).unwrap_or(-1) });
    }
    apps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_in_file_order() {
        let ini = "[shell]\nhome=true\n\n[drawer-item]\nname=Clock\nicon=/i/clock.png\npath=/bin/clock\n\n\
                   # a comment\n[dock-item]\nname=Clock\nicon=/i/other.png\npath=/bin/other\n\n\
                   [drawer-item]\nname=No icon\npath=/bin/x\n\n\
                   [drawer-item]\nname=Touchpad\nicon=/i/touchpad.png\npath=/bin/titan-touchpad\nsettings=0\n";
        let apps = apps_in(parse(ini));
        assert_eq!(apps, vec![
            App { name: "Clock".into(), command: "/bin/clock".into(), icon: Some("/i/clock.png".into()), settings: -1 },
            App { name: "Touchpad".into(), command: "/bin/titan-touchpad".into(), icon: Some("/i/touchpad.png".into()), settings: 0 },
        ]);
    }
}
