//! titan-radio-bridge SOCKET [--world NAME] [--identity FILE] [--mwi]
//!
//! The bridge as a program: a world's modem on SOCKET (its radio control socket) to titan-ims,
//! until the emulator goes away. NAME names it in the log and in text tags (default `world`);
//! FILE keeps its made-up identities (default ~/.local/share/titan-NAME/identity); --mwi passes
//! voicemail counts on (`MWI new=N`) to a modem that takes them.

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut sock = None;
    let mut world = "world".to_string();
    let mut identity = None;
    let mut mwi = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--world" => {
                i += 1;
                world = args.get(i).cloned().unwrap_or(world);
            }
            "--identity" => {
                i += 1;
                identity = args.get(i).map(PathBuf::from);
            }
            "--mwi" => mwi = true,
            "-h" | "--help" => {
                println!("usage: titan-radio-bridge SOCKET [--world NAME] [--identity FILE] [--mwi]");
                return;
            }
            s => sock = Some(PathBuf::from(s)),
        }
        i += 1;
    }
    let Some(sock) = sock else {
        eprintln!("usage: titan-radio-bridge SOCKET [--world NAME] [--identity FILE] [--mwi]");
        std::process::exit(2);
    };
    let identity = identity.unwrap_or_else(|| {
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(format!(".local/share/titan-{world}/identity"))
    });
    let (imei, msin) = titan_radio_bridge::identity::load(&identity);
    titan_radio_bridge::bridge::run(sock, imei, msin, &world, mwi);
}
