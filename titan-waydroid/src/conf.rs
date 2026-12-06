//! Paths, and the daemon's settings file (key=value lines, /var/lib/waydroid/titan-waydroid.conf)

use std::{collections::BTreeMap, fs, path::Path};

/// Waydroid's own layout (its tools/config: work, images, rootfs, overlays, lxc)
pub const WORK: &str = "/var/lib/waydroid";
pub const IMAGES: &str = "/var/lib/waydroid/images";
pub const ROOTFS: &str = "/var/lib/waydroid/rootfs";
pub const OVERLAY: &str = "/var/lib/waydroid/overlay";
pub const OVERLAY_RW: &str = "/var/lib/waydroid/overlay_rw";
pub const OVERLAY_WORK: &str = "/var/lib/waydroid/overlay_work";
pub const LXC: &str = "/var/lib/waydroid/lxc";
pub const HOST_PERMS: &str = "/var/lib/waydroid/host-permissions";
pub const CONF: &str = "/var/lib/waydroid/titan-waydroid.conf";
/// what the container sees as /proc/cmdline (the host's without its androidboot.* settings) and
/// as the device tree's firmware/android (empty): Android reads them as ro.boot.*, and on this
/// phone they carry its hardware serial number, which Google's services would report
pub const CMDLINE: &str = "/var/lib/waydroid/cmdline";
pub const EMPTY_DIR: &str = "/var/lib/waydroid/empty";
/// the radio's resource overlay (build-rro.sh; build-slim.sh installs it); another with
/// TITAN_WAYDROID_RADIO_OVERLAY, for a test before the image has it
pub const RADIO_OVERLAY: &str = "/usr/share/titan-waydroid/titan-radio-overlay.apk";

/// Debian's APNs in Android's format (mobile-broadband-provider-info), for Android's radio
pub const HOST_APNS: &str = "/usr/share/mobile-broadband-provider-info/apns-conf.xml";

pub fn radio_overlay() -> String {
    std::env::var("TITAN_WAYDROID_RADIO_OVERLAY").unwrap_or_else(|_| RADIO_OVERLAY.into())
}

/// the netfilter Android's netd sets up (kernel #18's titanpocket.config), loaded before the
/// container starts: the container can't load modules itself
pub const ANDROID_MODULES: &[&str] = &[
    "iptable_filter", "iptable_mangle", "iptable_nat", "iptable_raw", "ip6table_filter", "ip6table_mangle",
    "ip6table_nat", "ip6table_raw", "ipt_REJECT", "ip6t_REJECT", "ip6t_rpfilter", "xt_bpf", "xt_comment",
    "xt_connlimit", "xt_connmark", "xt_conntrack", "xt_ecn", "xt_hashlimit", "xt_helper", "xt_hl", "xt_iprange",
    "xt_length", "xt_limit", "xt_mac", "xt_mark", "xt_owner", "xt_pkttype", "xt_policy", "xt_quota", "xt_socket",
    "xt_state", "xt_statistic", "xt_string", "xt_time", "xt_u32", "xt_tcpudp", "xt_MASQUERADE", "xt_nat",
    "xt_CLASSIFY", "xt_CT", "xt_IDLETIMER", "xt_NFLOG", "xt_NFQUEUE", "xt_TCPMSS", "xt_TPROXY", "xt_TRACE",
    "xt_NETMAP", "xt_REDIRECT", "nfnetlink_log", "nfnetlink_queue", "af_key", "xfrm_interface", "veth", "bridge",
];

/// the host's kernel command line without what Android would take as its own (androidboot.*),
/// and Android's own serial number instead of the phone's
pub fn container_cmdline(host: &str, serial: &str) -> String {
    let mut w: Vec<&str> = host.split_whitespace().filter(|w| !w.starts_with("androidboot.")).collect();
    let s = format!("androidboot.serialno={serial}");
    w.push(&s);
    w.join(" ") + "\n"
}

/// a serial number as phones have them: 12 of 0-9 A-Z, from the kernel's random numbers
pub fn random_serial() -> std::io::Result<String> {
    const SET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut f = fs::File::open("/dev/urandom")?;
    let mut out = String::new();
    while out.len() < 12 {
        let mut one = [0u8; 1];
        std::io::Read::read_exact(&mut f, &mut one)?;
        // 252 = 7 * 36: bytes from it up are drawn again, so every character is as likely
        if one[0] < 252 {
            out.push(SET[(one[0] % 36) as usize] as char);
        }
    }
    Ok(out)
}

/// Android's serial number: made at its first start and kept in the settings file
/// (`serialno`); erasing Android's data (manage.rs wipe-data) drops it, so a reset Android gets
/// a new one
pub fn android_serial() -> Result<String, String> {
    let mut c = Conf::load();
    if let Some(s) = c.get("serialno").filter(|s| s.len() == 12 && s.chars().all(|ch| ch.is_ascii_alphanumeric())) {
        return Ok(s.to_string());
    }
    let s = random_serial().map_err(|e| format!("/dev/urandom: {e}"))?;
    c.set("serialno", &s);
    c.save().map_err(|e| format!("{CONF}: {e}"))?;
    Ok(s)
}

/// `n` random decimal digits from the kernel's random numbers (bytes from 250 up drawn again)
pub fn random_digits(n: usize) -> std::io::Result<String> {
    let mut f = fs::File::open("/dev/urandom")?;
    let mut out = String::new();
    while out.len() < n {
        let mut one = [0u8; 1];
        std::io::Read::read_exact(&mut f, &mut one)?;
        if one[0] < 250 {
            out.push((b'0' + one[0] % 10) as char);
        }
    }
    Ok(out)
}

/// `digits` with its Luhn check digit (IMEI, ICCID)
pub fn with_luhn(digits: &str) -> String {
    let sum: u32 = digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = (b - b'0') as u32;
            if i % 2 == 0 {
                let x = d * 2;
                x / 10 + x % 10
            } else {
                d
            }
        })
        .sum();
    format!("{digits}{}", (10 - sum % 10) % 10)
}

/// Android's radio identities (ril.rs): an IMEI, an ICCID and the IMSI's subscriber part, made
/// at Android's first start and kept in the settings file (`ril_imei`, `ril_iccid`, `ril_msin`)
/// like its serial number, and dropped with its data. None of them is the phone's
pub fn android_ril_ids() -> Result<(String, String, String), String> {
    let mut c = Conf::load();
    let ok = |k: &str, n: usize| c.get(k).filter(|s| s.len() == n && s.bytes().all(|b| b.is_ascii_digit())).map(str::to_string);
    if let (Some(a), Some(b), Some(m)) = (ok("ril_imei", 15), ok("ril_iccid", 19), ok("ril_msin", 10)) {
        return Ok((a, b, m));
    }
    let r = |n| random_digits(n).map_err(|e| format!("/dev/urandom: {e}"));
    // an IMEI's type allocation code starts 35 (BABT, as most phones'); an ICCID 89 (telecom), 01
    let imei = with_luhn(&format!("35{}", r(12)?));
    let iccid = with_luhn(&format!("8901{}", r(14)?));
    let msin = r(10)?;
    c.set("ril_imei", &imei);
    c.set("ril_iccid", &iccid);
    c.set("ril_msin", &msin);
    c.save().map_err(|e| format!("{CONF}: {e}"))?;
    Ok((imei, iccid, msin))
}

/// the daemon's control socket (group titan)
pub const SOCK: &str = "/run/titan/waydroid.sock";

/// binderfs and the three nodes the container gets as /dev/binder, vndbinder, hwbinder
pub const BINDERFS: &str = "/dev/binderfs";
pub const BINDER: &str = "anbox-binder";
pub const VNDBINDER: &str = "anbox-vndbinder";
pub const HWBINDER: &str = "anbox-hwbinder";

/// where the container sees the session's runtime directory, Wayland and Pulse sockets
pub const CONTAINER_XDG: &str = "/run/xdg";
pub const CONTAINER_WAYLAND: &str = "wayland-0";

/// Waydroid's release this is a port of (Android reads it: waydroid.tools_version)
pub const TOOLS_VERSION: &str = "1.6.3";

/// the OTA channels and image types (Waydroid's channels: lineage, GAPPS, MAINLINE vendor)
pub const SYSTEM_CHANNEL: &str = "https://ota.waydro.id/system";
pub const VENDOR_CHANNEL: &str = "https://ota.waydro.id/vendor";

pub fn sock_path() -> String {
    std::env::var("TITAN_WAYDROID_SOCK").unwrap_or_else(|_| SOCK.into())
}

#[derive(Debug, Default, Clone)]
pub struct Conf(pub BTreeMap<String, String>);

impl Conf {
    pub fn load() -> Conf {
        Conf::parse(&fs::read_to_string(CONF).unwrap_or_default())
    }

    pub fn parse(text: &str) -> Conf {
        Conf(
            text.lines()
                .filter(|l| !l.trim_start().starts_with('#'))
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .collect(),
        )
    }

    pub fn get(&self, k: &str) -> Option<&str> {
        self.0.get(k).map(|s| s.as_str()).filter(|s| !s.is_empty())
    }

    pub fn get_or<'a>(&'a self, k: &str, d: &'a str) -> &'a str {
        self.get(k).unwrap_or(d)
    }

    pub fn set(&mut self, k: &str, v: &str) {
        self.0.insert(k.into(), v.into());
    }

    pub fn text(&self) -> String {
        self.0.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
    }

    pub fn save(&self) -> std::io::Result<()> {
        // before the first `init` there's no work directory yet
        fs::create_dir_all(WORK)?;
        let tmp = format!("{CONF}.new");
        fs::write(&tmp, self.text())?;
        fs::rename(tmp, CONF)
    }
}

/// a property from a build.prop-style file
pub fn file_prop(path: &Path, key: &str) -> Option<String> {
    fs::read_to_string(path).ok()?.lines().map(str::trim).filter(|l| !l.starts_with('#')).find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k == key).then(|| v.to_string())
    })
}

/// Waydroid's binder and service manager protocols for an Android API level (its
/// helpers/protocol.py set_aidl_version)
pub fn protocols(api: u32) -> (&'static str, &'static str) {
    match api {
        0..28 => ("aidl", "aidl"),
        28..30 => ("aidl2", "aidl2"),
        30 => ("aidl3", "aidl3"),
        31..33 => ("aidl4", "aidl3"),
        33..35 => ("aidl3", "aidl3"),
        35 => ("aidl3", "aidl5"),
        _ => ("aidl3", "aidl6"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_text() {
        let c = Conf::parse("# x\na=1\n b = two \nempty=\n");
        assert_eq!(c.get("a"), Some("1"));
        assert_eq!(c.get("b"), Some("two"));
        assert_eq!(c.get("empty"), None);
        assert_eq!(c.get_or("none", "d"), "d");
        assert_eq!(Conf::parse(&c.text()).0, c.0);
    }

    #[test]
    fn cmdline_without_android() {
        let h = "console=tty0 androidboot.serialno=ABC123 titan.root androidboot.hardware=mt6771 quiet\n";
        assert_eq!(container_cmdline(h, "ZX81SERIAL00"), "console=tty0 titan.root quiet androidboot.serialno=ZX81SERIAL00\n");
        assert!(!container_cmdline(h, "X").contains("ABC123"));
        let (a, b) = (random_serial().unwrap(), random_serial().unwrap());
        assert_eq!(a.len(), 12);
        assert!(a.chars().all(|c| c.is_ascii_digit() || c.is_ascii_uppercase()));
        assert_ne!(a, b);
    }

    #[test]
    fn protocol_table() {
        assert_eq!(protocols(30), ("aidl3", "aidl3")); // Android 11 (LineageOS 18.1)
        assert_eq!(protocols(33), ("aidl3", "aidl3")); // Android 13 (LineageOS 20)
        assert_eq!(protocols(32), ("aidl4", "aidl3"));
        assert_eq!(protocols(35), ("aidl3", "aidl5"));
        assert_eq!(protocols(36), ("aidl3", "aidl6"));
        assert_eq!(protocols(27), ("aidl", "aidl"));
    }
}
