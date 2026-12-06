//! What plays (titan-music's /run/titan/nowplaying, docs/desktop.md "Music"): read for the lock
//! screen's player bar, and its buttons sent back on the player's control socket.

use std::{io::Write, os::unix::net::UnixStream, path::Path, time::Duration};

pub const NOW: &str = "/run/titan/nowplaying";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Now {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// a local image of the artwork, when there is one
    pub art: String,
    /// the player's control socket
    pub ctl: String,
}

pub fn parse(text: &str) -> Option<Now> {
    let mut n = Now::default();
    for line in text.lines() {
        match line.split_once('=') {
            Some(("title", v)) => n.title = v.chars().take(120).collect(),
            Some(("artist", v)) => n.artist = v.chars().take(120).collect(),
            Some(("playing", v)) => n.playing = v.trim() == "1",
            Some(("art", v)) => n.art = v.trim().to_string(),
            Some(("ctl", v)) => n.ctl = v.trim().to_string(),
            _ => {}
        }
    }
    (!n.title.is_empty() || !n.artist.is_empty()).then_some(n)
}

pub fn read() -> Option<Now> {
    parse(&std::fs::read_to_string(NOW).ok()?)
}

/// a command for the player: toggle, next, prev; only to a socket under /run
pub fn send(ctl: &str, cmd: &str) {
    if !ctl.starts_with("/run/") || ctl.contains("..") || !Path::new(ctl).exists() {
        return;
    }
    if let Ok(mut s) = UnixStream::connect(ctl) {
        let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
        let _ = s.write_all(format!("{cmd}\n").as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let n = parse("app=titan-music\ntitle=Song\nartist=Band\nplaying=1\nart=\nctl=/run/titan/music.sock\n").unwrap();
        assert_eq!(n.title, "Song");
        assert!(n.playing);
        assert!(n.art.is_empty());
        assert_eq!(n.ctl, "/run/titan/music.sock");
        assert!(parse("app=x\n").is_none());
    }
}

/// a ringing alarm (titan-alarmd's /run/titan-alarm): its time, label, whether it snoozes,
/// and where Snooze and Stop go
pub const ALARM: &str = "/run/titan-alarm";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Alarm {
    pub time: String,
    pub label: String,
    pub snooze: bool,
    pub ctl: String,
}

pub fn parse_alarm(text: &str) -> Option<Alarm> {
    let mut a = Alarm::default();
    let mut ringing = false;
    for line in text.lines() {
        match line.split_once('=') {
            Some(("ringing", v)) => ringing = v.trim() == "1",
            Some(("time", v)) => a.time = v.chars().take(8).collect(),
            Some(("label", v)) => a.label = v.chars().take(60).collect(),
            Some(("snooze", v)) => a.snooze = v.trim().parse::<u32>().unwrap_or(0) > 0,
            Some(("ctl", v)) => a.ctl = v.trim().to_string(),
            _ => {}
        }
    }
    ringing.then_some(a)
}

pub fn read_alarm() -> Option<Alarm> {
    parse_alarm(&std::fs::read_to_string(ALARM).ok()?)
}

#[cfg(test)]
mod alarm_tests {
    use super::*;

    #[test]
    fn parses_alarm() {
        let a = parse_alarm("ringing=1\nid=3\nlabel=Work\ntime=7:00\nsnooze=9\nctl=/run/titan-alarm.sock\n").unwrap();
        assert_eq!((a.time.as_str(), a.label.as_str(), a.snooze), ("7:00", "Work", true));
        assert!(parse_alarm("ringing=0\n").is_none());
    }
}
