//! The container's LXC configuration and commands (Waydroid's helpers/lxc.py): the base config
//! with this LXC's snippets, the device nodes, and the session's binds.

use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
    process::{Command, Stdio},
};

use crate::conf;

const BASE: &str = include_str!("../data/config_base");
const V3: &str = include_str!("../data/config_3");
const V4: &str = include_str!("../data/config_4");
const SECCOMP: &str = include_str!("../data/waydroid.seccomp");

/// the session titan-comp's child asks for (Waydroid's session dict)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Session {
    pub user_name: String,
    pub uid: u32,
    pub gid: u32,
    pub xdg_runtime_dir: String,
    pub wayland_display: String,
    pub pulse_runtime_path: String,
    pub waydroid_data: String,
    pub lcd_density: u32,
}

impl Session {
    pub fn to_json(&self) -> String {
        serde_json::json!({
            "user_name": self.user_name, "uid": self.uid, "gid": self.gid,
            "xdg_runtime_dir": self.xdg_runtime_dir, "wayland_display": self.wayland_display,
            "pulse_runtime_path": self.pulse_runtime_path, "waydroid_data": self.waydroid_data,
            "lcd_density": self.lcd_density,
        })
        .to_string()
    }

    pub fn from_json(s: &str) -> Result<Session, String> {
        let v: serde_json::Value = serde_json::from_str(s).map_err(|e| format!("session: {e}"))?;
        let st = |k: &str| v[k].as_str().map(str::to_string).ok_or(format!("session: no {k}"));
        let n = |k: &str| v[k].as_u64().map(|x| x as u32).ok_or(format!("session: no {k}"));
        Ok(Session {
            user_name: st("user_name")?,
            uid: n("uid")?,
            gid: n("gid")?,
            xdg_runtime_dir: st("xdg_runtime_dir")?,
            wayland_display: st("wayland_display")?,
            pulse_runtime_path: st("pulse_runtime_path")?,
            waydroid_data: st("waydroid_data")?,
            lcd_density: n("lcd_density").unwrap_or(0),
        })
    }
}

/// LXC's major version (lxc-info --version)
pub fn version() -> u32 {
    Command::new("lxc-info")
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().split('.').next().and_then(|v| v.parse().ok()))
        .unwrap_or(0)
}

/// the base config with the snippets for `lxc_ver` (Waydroid's set_lxc_config)
/// the container's second interface, for Android's mobile data (ril.rs: a data call is this
/// interface at its MOBILE_ADDR), on the same bridge as eth0
const MOBILE_NET: &str = "lxc.net.1.type = veth
lxc.net.1.flags = up
lxc.net.1.link = waydroid0
lxc.net.1.name = rmnet0
lxc.net.1.hwaddr = 00:16:3e:f9:d3:04
lxc.net.1.mtu = 1500
";

pub fn base_config(lxc_ver: u32, arch: &str) -> String {
    let mut s = String::from(BASE);
    s.push_str(MOBILE_NET);
    if lxc_ver >= 3 {
        s.push_str(V3);
    }
    if lxc_ver >= 4 {
        s.push_str(V4);
    }
    s.replace("LXCARCH", arch)
}

fn entry(src: &str, dist: &str, mnt_type: &str, options: &str) -> String {
    format!("lxc.mount.entry = {src} {dist} {mnt_type} {options}")
}

/// the device nodes' entries (Waydroid's generate_nodes_lxc_config, for a MAINLINE vendor):
/// `exists` says which host paths there are, so it can be tested
pub fn nodes_config(exists: &dyn Fn(&str) -> bool, globbed: &[String], render: Option<&str>) -> Vec<String> {
    let mut n = Vec::new();
    let mut node = |src: &str, dist: Option<&str>, opts: &str| {
        if exists(src) {
            n.push(entry(src, dist.unwrap_or(&src[1..]), "none", opts));
        }
    };
    let file = "bind,create=file,optional 0 0";
    let dir = "bind,create=dir,optional 0 0";
    for d in ["/dev/zero", "/dev/null", "/dev/full", "/dev/ashmem", "/dev/fuse", "/dev/ion", "/dev/tty"] {
        node(d, None, file);
    }
    node("/dev/char", None, dir);
    for d in ["/dev/kgsl-3d0", "/dev/mali0", "/dev/pvr_sync", "/dev/pmsg0", "/dev/dxg"] {
        node(d, None, file);
    }
    if let Some(r) = render {
        node(r, None, file);
    }
    for g in globbed {
        node(g, None, file);
    }
    node("/dev/uhid", None, file);
    node("/dev/net/tun", Some("dev/tun"), file);
    node("/sys/module/lowmemorykiller", None, dir);
    node("/dev/sw_sync", None, file);
    node("/sys/kernel/debug", None, "rbind,create=dir,optional 0 0");
    node("/sys/class/leds/vibrator", None, dir);
    node("/sys/devices/virtual/timed_output/vibrator", None, dir);
    let mut out = vec![entry("tmpfs", "dev", "tmpfs", "nosuid 0 0")];
    out.extend(n);
    // binder: binderfs's nodes as the container's own
    for (node, name) in [(conf::BINDER, "binder"), (conf::VNDBINDER, "vndbinder"), (conf::HWBINDER, "hwbinder")] {
        out.push(entry(&format!("{}/{node}", conf::BINDERFS), &format!("dev/{name}"), "none", file));
    }
    out.push(entry("none", "dev/pts", "devpts", "defaults,mode=644,ptmxmode=666,create=dir 0 0"));
    out.push(entry(conf::HOST_PERMS, "vendor/etc/host-permissions", "none", "bind,optional 0 0"));
    out.push(entry("tmpfs", "mnt_extra", "tmpfs", "nodev 0 0"));
    for d in ["tmp", "var", "run"] {
        out.push(entry("tmpfs", d, "tmpfs", "nodev 0 0"));
    }
    // the phone's identity kept from Android: a command line without androidboot.*, and no
    // firmware/android in the device tree (conf::CMDLINE). Not read-only: first-stage init
    // chmods /proc/cmdline to 0440 and aborts if it can't (the file is rewritten each start)
    out.push(entry(conf::CMDLINE, "proc/cmdline", "none", "bind 0 0"));
    out.push(entry(conf::EMPTY_DIR, "sys/firmware/devicetree/base/firmware/android", "none", "bind,ro,optional 0 0"));
    out
}

/// the session's binds (Waydroid's generate_session_lxc_config): its runtime directory as
/// /run/xdg, its Wayland and Pulse sockets there, its Android data as /data. Each host path must
/// be the session user's.
pub fn session_config(s: &Session, owner: &dyn Fn(&str) -> Option<u32>) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let x = conf::CONTAINER_XDG.trim_start_matches('/');
    out.push(entry("tmpfs", x, "tmpfs", "create=dir 0 0"));
    let mut bind = |src: String, dist: String, opts: &str, needed: bool| -> Result<(), String> {
        if src.contains(['\n', '\r', ' ']) {
            return Err(format!("{src:?}: not a path for a mount entry"));
        }
        match owner(&src) {
            Some(u) if u == s.uid => {
                out.push(entry(&src, &dist, "none", opts));
                Ok(())
            }
            _ if !needed => Ok(()),
            Some(u) => Err(format!("{src}: owned by {u}, not the session's {}", s.uid)),
            None => Err(format!("{src}: missing")),
        }
    };
    let wayland = format!("{}/{}", s.xdg_runtime_dir, s.wayland_display);
    bind(wayland, format!("{x}/{}", conf::CONTAINER_WAYLAND), "rbind,create=file 0 0", true)?;
    bind(format!("{}/native", s.pulse_runtime_path), format!("{x}/pulse/native"), "rbind,create=file 0 0", false)?;
    bind(s.waydroid_data.clone(), "data".into(), "rbind 0 0", true)?;
    Ok(out)
}

/// owner of a path (following links)
pub fn owner_of(p: &str) -> Option<u32> {
    fs::metadata(p).ok().map(|m| m.uid())
}

/// write config, config_nodes, config_session and the seccomp profile into LXC/waydroid
pub fn write_config(session: &Session) -> Result<(), String> {
    let dir = Path::new(conf::LXC).join("waydroid");
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let v = version();
    if v == 0 {
        return Err("LXC is not installed (lxc-info)".into());
    }
    let w = |name: &str, text: String| fs::write(dir.join(name), text).map_err(|e| format!("{name}: {e}"));
    let host = fs::read_to_string("/proc/cmdline").map_err(|e| format!("/proc/cmdline: {e}"))?;
    let serial = conf::android_serial()?;
    fs::write(conf::CMDLINE, conf::container_cmdline(&host, &serial)).map_err(|e| format!("{}: {e}", conf::CMDLINE))?;
    fs::create_dir_all(conf::EMPTY_DIR).map_err(|e| format!("{}: {e}", conf::EMPTY_DIR))?;
    w("config", base_config(v, std::env::consts::ARCH))?;
    w("waydroid.seccomp", SECCOMP.to_string())?;
    let mut globbed = Vec::new();
    for (d, prefix) in [("/dev", "fb"), ("/dev", "video"), ("/dev/dma_heap", "")] {
        if let Ok(rd) = fs::read_dir(d) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with(prefix) {
                    let path = format!("{d}/{name}");
                    // video nodes: only those Android's camera HAL can use (camera.rs)
                    if prefix == "video" && !crate::camera::for_android(&path) {
                        continue;
                    }
                    globbed.push(path);
                }
            }
        }
    }
    globbed.sort();
    let render = crate::daemon::render_node();
    let nodes = nodes_config(&|p| Path::new(p).exists(), &globbed, render.as_deref());
    w("config_nodes", nodes.join("\n") + "\n")?;
    w("config_session", session_config(session, &owner_of)?.join("\n") + "\n")?;
    Ok(())
}

fn lxc(cmd: &str, args: &[&str]) -> Result<String, String> {
    let o = Command::new(cmd)
        .args(["-P", conf::LXC, "-n", "waydroid"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{cmd}: {e}"))?;
    if !o.status.success() {
        return Err(format!("{cmd}: {}", String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// RUNNING, STOPPED, FROZEN, ...
pub fn status() -> String {
    lxc("lxc-info", &["-sH"]).unwrap_or_else(|_| "STOPPED".into())
}

/// lxc-start in the foreground as a child (its log in WORK), then up to 10 s for RUNNING
pub fn start() -> Result<std::process::Child, String> {
    let log = fs::File::create(format!("{}/lxc-start.log", conf::WORK)).map_err(|e| e.to_string())?;
    let child = Command::new("lxc-start")
        .args(["-P", conf::LXC, "-F", "-n", "waydroid", "--", "/init"])
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .map_err(|e| format!("lxc-start: {e}"))?;
    for _ in 0..100 {
        if status() == "RUNNING" {
            return Ok(child);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(format!("the container didn't start (see {}/lxc-start.log)", conf::WORK))
}

/// the container's init, as the host sees it
pub fn init_pid() -> Result<String, String> {
    let p = lxc("lxc-info", &["-pH"])?;
    let p = p.trim();
    if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("no init pid ({p:?})"));
    }
    Ok(p.to_string())
}

pub fn stop() -> Result<(), String> {
    lxc("lxc-stop", &["-k"]).map(|_| ())
}

pub fn unfreeze() -> Result<(), String> {
    lxc("lxc-unfreeze", &[]).map(|_| ())
}

/// Android's environment for a command run in the container (Waydroid's ANDROID_ENV)
const ANDROID_ENV: &[(&str, &str)] = &[
    ("PATH", "/product/bin:/apex/com.android.runtime/bin:/apex/com.android.art/bin:/system_ext/bin:/system/bin:/system/xbin:/odm/bin:/vendor/bin:/vendor/xbin"),
    ("ANDROID_ROOT", "/system"),
    ("ANDROID_DATA", "/data"),
    ("ANDROID_STORAGE", "/storage"),
    ("ANDROID_ART_ROOT", "/apex/com.android.art"),
    ("ANDROID_I18N_ROOT", "/apex/com.android.i18n"),
    ("ANDROID_TZDATA_ROOT", "/apex/com.android.tzdata"),
    ("ANDROID_RUNTIME_ROOT", "/apex/com.android.runtime"),
];

/// a command in the container, as root with Android's environment (and its CLASSPATH, which
/// `cmd`, `input`, `wm` need); its output
pub fn attach(argv: &[&str]) -> Result<String, String> {
    let mut env: Vec<String> = ANDROID_ENV.iter().map(|(k, v)| format!("{k}={v}")).collect();
    if let Ok(cp) = lxc("lxc-attach", &["--clear-env", "--", "/system/bin/cat", "/data/system/environ/classpath"]) {
        for line in cp.lines() {
            // "export CLASSPATH value"
            let mut it = line.splitn(3, ' ');
            if let (Some(_), Some(k), Some(v)) = (it.next(), it.next(), it.next()) {
                if k.contains("CLASSPATH") || k.contains("SYSTEMSERVER") {
                    env.push(format!("{k}={v}"));
                }
            }
        }
    }
    let mut args: Vec<String> = vec!["--clear-env".into()];
    for e in &env {
        args.push("--set-var".into());
        args.push(e.clone());
    }
    args.push("--".into());
    args.extend(argv.iter().map(|s| s.to_string()));
    let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    lxc("lxc-attach", &a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sess() -> Session {
        Session {
            user_name: "pocket".into(),
            uid: 1000,
            gid: 1000,
            xdg_runtime_dir: "/run/user/1000".into(),
            wayland_display: "wayland-1".into(),
            pulse_runtime_path: "/run/user/1000/pulse".into(),
            waydroid_data: "/home/pocket/.local/share/waydroid/data".into(),
            lcd_density: 0,
        }
    }

    #[test]
    fn config_snippets() {
        let c = base_config(6, "aarch64");
        assert!(c.contains("lxc.arch = aarch64"));
        assert!(c.contains("lxc.net.0.link = waydroid0"));
        assert!(c.contains("lxc.net.1.name = rmnet0"));
        assert!(c.contains("lxc.seccomp.allow_nesting = 1")); // config_4
        assert!(!base_config(2, "aarch64").contains("allow_nesting"));
    }

    #[test]
    fn nodes_only_where_present() {
        let have = |p: &str| matches!(p, "/dev/null" | "/dev/zero" | "/dev/dri/renderD128" | "/dev/fb0");
        let n = nodes_config(&have, &["/dev/fb0".into()], Some("/dev/dri/renderD128"));
        assert_eq!(n[0], "lxc.mount.entry = tmpfs dev tmpfs nosuid 0 0");
        assert!(n.contains(&"lxc.mount.entry = /dev/null dev/null none bind,create=file,optional 0 0".to_string()));
        assert!(n.contains(&"lxc.mount.entry = /dev/dri/renderD128 dev/dri/renderD128 none bind,create=file,optional 0 0".to_string()));
        assert!(n.contains(&"lxc.mount.entry = /dev/binderfs/anbox-binder dev/binder none bind,create=file,optional 0 0".to_string()));
        assert!(!n.iter().any(|e| e.contains("/dev/ashmem")));
    }

    #[test]
    fn session_binds_checked() {
        let s = sess();
        let mine = |_: &str| Some(1000);
        let c = session_config(&s, &mine).unwrap();
        assert_eq!(c[0], "lxc.mount.entry = tmpfs run/xdg tmpfs create=dir 0 0");
        assert!(c.contains(&"lxc.mount.entry = /run/user/1000/wayland-1 run/xdg/wayland-0 none rbind,create=file 0 0".to_string()));
        assert!(c.contains(&"lxc.mount.entry = /home/pocket/.local/share/waydroid/data data none rbind 0 0".to_string()));
        // someone else's data: refused; no Pulse socket: left out
        let other = |p: &str| if p.ends_with("/data") { Some(0) } else { Some(1000) };
        assert!(session_config(&s, &other).is_err());
        let nopulse = |p: &str| if p.ends_with("native") { None } else { Some(1000) };
        assert_eq!(session_config(&s, &nopulse).unwrap().len(), 3);
        let mut bad = s.clone();
        bad.waydroid_data = "/tmp/a b".into();
        assert!(session_config(&bad, &mine).is_err());
    }

    #[test]
    fn session_json_round_trip() {
        let s = sess();
        assert_eq!(Session::from_json(&s.to_json()).unwrap(), s);
        assert!(Session::from_json("{}").is_err());
    }
}
