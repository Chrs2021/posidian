//! titan-waydroid: Android (Waydroid's LXC container) on the Titan Pocket, a Rust port of
//! Waydroid 1.6.3's host side (private/waydroid.md):
//!
//!     titan-waydroid init [GAPPS|VANILLA] [VERSION]  (root) the images, from Waydroid's OTA (the
//!                                           newest LineageOS, or VERSION: 17.1, 18.1, 20.0)
//!     titan-waydroid daemon                 (root) the container's side, on /run/titan/waydroid.sock
//!     titan-waydroid session                titan-comp's child: binder services, the container started
//!     titan-waydroid ctl LINE               one line to the daemon (status, pids, headless on|off;
//!                                           the settings app's commands: manage.rs)
//!     titan-waydroid tile                   Home's Android tile: titan-comp does the rest

mod camera;
mod conf;
mod daemon;
mod gbinder;
mod images;
mod lxc;
mod manage;
mod parcel;
mod ril;
#[rustfmt::skip]
mod ril_tables;
mod session;
use titan_radio_bridge::smspdu;

/// Home's tile for Android (titan-comp's android.rs)
pub const TILE: &str = "titan-android";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // as titan-android (Home's tile command): nothing to do, titan-comp fades Android in
    let argv0 = args.first().map(|a| a.rsplit('/').next().unwrap_or("").to_string()).unwrap_or_default();
    if argv0 == TILE {
        return;
    }
    let r = match args.get(1).map(|s| s.as_str()) {
        Some("init") => images::init(args.get(2).map(|s| s.as_str()).unwrap_or("GAPPS"), args.get(3).map(|s| s.as_str())),
        Some("daemon") => daemon::main(),
        Some("session") => session::main(),
        Some("ctl") => ctl(&args[2..].join(" ")),
        Some("tile") => Ok(()),
        _ => Err("usage: titan-waydroid init [GAPPS|VANILLA] [VERSION] | daemon | session | ctl LINE".into()),
    };
    if let Err(e) = r {
        eprintln!("titan-waydroid: {e}");
        std::process::exit(1);
    }
}

fn ctl(line: &str) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};
    let p = conf::sock_path();
    let mut s = std::os::unix::net::UnixStream::connect(&p).map_err(|e| format!("{p}: {e}"))?;
    writeln!(s, "{line}").map_err(|e| e.to_string())?;
    let mut a = String::new();
    BufReader::new(s).read_line(&mut a).map_err(|e| e.to_string())?;
    println!("{}", a.trim());
    Ok(())
}
