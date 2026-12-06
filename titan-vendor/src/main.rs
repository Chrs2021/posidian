//! titan-vendor-files: the phone's own vendor files into /var/lib/titan-vendor/firmware (lib.rs
//! says which and how), from the Android vendor partition inside `super`, mounted read-only
//! without journal replay so it's never changed.
//!
//!     titan-vendor-files boot     at boot (titan-vendor-files.service): copy what's missing;
//!                                 never fails the boot
//!     titan-vendor-files copy     copy them all again (root; the first-boot setup's "Copy again")
//!     titan-vendor-files status   each file, what it's for and whether it's there, as JSON
//!     ... --vendor DIR            from a vendor tree already mounted or copied (tests, builders)
//!     ... --dest DIR              somewhere else than /var/lib/titan-vendor/firmware

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    time::{SystemTime, UNIX_EPOCH},
};
use titan_vendor as tv;

const MNT: &str = "/run/titan-vendor-mnt";

/// the vendor partition mounted read-only at MNT, for `f`
fn with_vendor<T>(f: impl FnOnce(&Path) -> T) -> Result<T, String> {
    let sup = tv::partition("super").ok_or("this phone has no super partition")?;
    let (off, len) = tv::vendor_extent(&mut fs::File::open(&sup).map_err(|e| format!("{}: {e}", sup.display()))?)
        .map_err(|e| e.to_string())?;
    fs::create_dir_all(MNT).map_err(|e| e.to_string())?;
    let opts = format!("ro,noload,loop,offset={off},sizelimit={len}");
    let st = Command::new("mount").args(["-t", "ext4", "-o", &opts]).arg(&sup).arg(MNT).status().map_err(|e| e.to_string())?;
    if !st.success() {
        return Err(format!("couldn't mount the vendor partition ({opts})"));
    }
    let r = f(Path::new(MNT));
    let _ = Command::new("umount").arg(MNT).status();
    let _ = fs::remove_dir(MNT);
    Ok(r)
}

fn copy(vendor: Option<&Path>, dest: &Path) -> Result<Vec<tv::Got>, String> {
    let got = match vendor {
        Some(v) => tv::copy_all(v, dest),
        None => with_vendor(|v| tv::copy_all(v, dest))?,
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    fs::write(dest.join(tv::MANIFEST), tv::manifest_json(&got, now)).map_err(|e| e.to_string())?;
    Ok(got)
}

fn report(got: &[tv::Got]) -> bool {
    let mut ok = true;
    for g in got {
        match &g.result {
            Ok(n) => {
                let note = match g.checked {
                    Some(false) => " (not the tables this project checked: another vendor build)",
                    _ => "",
                };
                println!("{}: {n} bytes{note}", g.name);
            }
            Err(e) => {
                ok = false;
                println!("{}: not copied: {e}", g.name);
            }
        }
    }
    ok
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opt = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).map(PathBuf::from);
    let vendor = opt("--vendor");
    let dest = opt("--dest").unwrap_or_else(|| PathBuf::from(tv::DEST));
    match args.first().map(String::as_str) {
        Some("status") => {
            let items: Vec<serde_json::Value> = tv::status(&dest)
                .into_iter()
                .map(|(n, p, there)| serde_json::json!({ "name": n, "purpose": p, "there": there }))
                .collect();
            let manifest = fs::read_to_string(dest.join(tv::MANIFEST)).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
            println!("{}", serde_json::json!({ "files": items, "last": manifest }));
            ExitCode::SUCCESS
        }
        Some("boot") => {
            if tv::status(&dest).iter().all(|(_, _, there)| *there) {
                return ExitCode::SUCCESS;
            }
            if let Err(e) = fs::create_dir_all(&dest) {
                eprintln!("titan-vendor-files: {}: {e}", dest.display());
                return ExitCode::SUCCESS;
            }
            match copy(vendor.as_deref(), &dest) {
                Ok(got) => {
                    report(&got);
                }
                Err(e) => eprintln!("titan-vendor-files: {e}"),
            }
            ExitCode::SUCCESS
        }
        Some("copy") => {
            if let Err(e) = fs::create_dir_all(&dest) {
                eprintln!("titan-vendor-files: {}: {e}", dest.display());
                return ExitCode::FAILURE;
            }
            match copy(vendor.as_deref(), &dest) {
                Ok(got) => {
                    if report(&got) {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(2)
                    }
                }
                Err(e) => {
                    eprintln!("titan-vendor-files: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("usage: titan-vendor-files boot|copy|status [--vendor DIR] [--dest DIR]");
            ExitCode::from(64)
        }
    }
}
