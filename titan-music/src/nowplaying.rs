//! What plays, for the rest of the phone: the lock screen shows it and its buttons (titan-shell,
//! media.rs), so the app says what plays in a file and takes commands on a socket.
//!
//! - NOW (`/run/titan/nowplaying`), key=value lines, while something is loaded: `app`, `title`,
//!   `artist`, `playing` (1 or 0), `art` (a local JPEG of the artwork, once fetched), `ctl` (the
//!   socket). Written whole (a rename) when any of them changes, removed when nothing is
//!   loaded or the app quits.
//! - CTL (`/run/titan/music.sock`, root only): a line per command, `toggle`, `next` or `prev`.

use std::{
    io::{BufRead, BufReader, Read},
    os::unix::{fs::PermissionsExt, net::UnixListener},
};

pub const NOW: &str = "/run/titan/nowplaying";
pub const CTL: &str = "/run/titan/music.sock";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Now {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub art: Option<String>,
}

/// one line: no newlines, at most 120 characters
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(120).collect()
}

pub fn encode(n: &Now) -> String {
    format!(
        "app=titan-music\ntitle={}\nartist={}\nplaying={}\nart={}\nctl={CTL}\n",
        clean(&n.title),
        clean(&n.artist),
        if n.playing { 1 } else { 0 },
        n.art.as_deref().map(clean).unwrap_or_default()
    )
}

pub fn write(n: &Now) {
    let tmp = format!("{NOW}.part");
    if std::fs::write(&tmp, encode(n)).is_ok() {
        let _ = std::fs::rename(&tmp, NOW);
    }
}

pub fn remove() {
    let _ = std::fs::remove_file(NOW);
}

/// listen on CTL; cmd(line) runs on the listener's thread for each known command
pub fn listen<F: Fn(String) + Send + Sync + 'static>(cmd: F) -> std::io::Result<()> {
    let _ = std::fs::remove_file(CTL);
    let l = UnixListener::bind(CTL)?;
    std::fs::set_permissions(CTL, std::fs::Permissions::from_mode(0o600))?;
    std::thread::Builder::new().name("ctl".into()).spawn(move || {
        for conn in l.incoming().flatten() {
            let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            for line in BufReader::new(conn.take(256)).lines().map_while(Result::ok) {
                let c = line.trim();
                if matches!(c, "toggle" | "play" | "pause" | "next" | "prev") {
                    cmd(c.to_string());
                }
            }
        }
    })?;
    Ok(())
}

pub fn unlisten() {
    let _ = std::fs::remove_file(CTL);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_one_line_each() {
        let n = Now { title: "A\nB".into(), artist: "C".into(), playing: true, art: Some("/x.jpg".into()) };
        let s = encode(&n);
        assert_eq!(s, "app=titan-music\ntitle=AB\nartist=C\nplaying=1\nart=/x.jpg\nctl=/run/titan/music.sock\n");
    }
}
