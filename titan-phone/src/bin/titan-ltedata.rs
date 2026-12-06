//! titan-ltedata: mobile data on the attached modem, as Android's RIL and NetAgent: allow
//! data, set the APN table, activate the PDN, and answer the modem's +EIF report by bringing
//! the interface up. ModemManager's generic plugin cannot do this; it stays on cmd1 and noti.
//!
//!     titan-ltedata [APN] [--default]
//!
//! Without an APN, the SIM's carrier's (titan-carrier: /etc/titan/carrier.conf, then the
//! provider database); the IMS APN beside it likewise.
//!
//! The modem must be registered (mmcli -m any -e). --default also adds a default route
//! behind Wi-Fi and the network's DNS servers. A PDN that is already active gets no second
//! report: restart titan-modem first. Deactivating the only PDN detaches the modem from the
//! network. Addresses are not printed. (tools/modem/ltedata.py is the same in Python, for
//! bring-up work.)
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::process::{exit, Command, Stdio};
use std::time::{Duration, Instant};

const CONF: &str = "type=default,mms,supl,hipri,ia;protocol=IPV4V6;roaming_protocol=IPV4V6;authtype=0;\
carrier_enabled=1;max_conns=0;max_conns_time=0;wait_time=0;bearer_bitmask=0;inactive_timer=0";
const NAMES: [&str; 3] = ["cmd4", "nwurc", "nwcmd"];
const CMD4: usize = 0;
const NWCMD: usize = 2;

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    exit(1);
}

fn ip(args: &[&str]) -> i32 {
    Command::new("ip")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
        .and_then(|s| s.code())
        .unwrap_or(1)
}

/// The modem's IPv6 form, 16 dotted decimal bytes, as an address; anything else unchanged
fn v6(s: &str) -> String {
    let p: Vec<&str> = s.split('.').collect();
    if p.len() != 16 {
        return s.to_string();
    }
    let b: Vec<u8> = p.iter().map(|x| x.trim().parse::<u8>().unwrap_or(0)).collect();
    b.chunks(2).map(|c| format!("{:02x}{:02x}", c[0], c[1])).collect::<Vec<_>>().join(":")
}

fn dots(s: &str) -> usize {
    s.matches('.').count()
}

/// "+EIF: <id>, <word>, <rest>"
fn parse_eif(l: &str) -> Option<(&str, &str, &str)> {
    let r = l.strip_prefix("+EIF: ")?;
    let (id, r) = r.split_once(", ")?;
    let (kind, rest) = r.split_once(", ")?;
    let word = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && word(kind)).then_some((id, kind, rest))
}

/// "+CGEV: ME PDN ACT <cid>..."
fn parse_pdn_act(l: &str) -> Option<&str> {
    let r = l.strip_prefix("+CGEV: ME PDN ACT ")?;
    let n = r.bytes().take_while(|b| b.is_ascii_digit()).count();
    (n > 0).then(|| &r[..n])
}

/// The DNS servers in AT+CGCONTRDP's answer: after the APN and the address fields, the quoted
/// fields that are one address of either family
fn parse_dns(answer: &str) -> Vec<String> {
    answer
        .split('"')
        .skip(1)
        .step_by(2)
        .filter(|x| matches!(dots(x), 3 | 15) && !x.contains('/') && !x.contains("mnc"))
        .map(v6)
        .collect()
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
const POLLIN: i16 = 1;

extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

struct Modem {
    ports: Vec<File>,
    buf: [String; 3],
    last: [Option<String>; 3], // the last OK or ERROR on each port
    dev: Option<String>,
    v4: bool,
    cid: Option<String>,
}

impl Modem {
    fn open() -> Modem {
        const O_NOCTTY: i32 = 0o400;
        const O_NONBLOCK: i32 = 0o4000;
        let ports = NAMES
            .iter()
            .map(|n| {
                let path = format!("/dev/radio/{n}");
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .custom_flags(O_NOCTTY | O_NONBLOCK)
                    .open(&path)
                    .unwrap_or_else(|e| fail(&format!("{path}: {e}")))
            })
            .collect();
        Modem { ports, buf: Default::default(), last: Default::default(), dev: None, v4: false, cid: None }
    }

    fn send(&mut self, port: usize, c: &str) {
        if let Err(e) = self.ports[port].write_all(format!("{c}\r").as_bytes()) {
            fail(&format!("{}: {e}", NAMES[port]));
        }
    }

    /// +EIF: 100, ifup, <type>, <address>[, <address>], ...: type 1 IPv4, 2 IPv6, 3 both
    fn ifup(&mut self, id: &str, rest: &str) {
        let f: Vec<String> = rest.split(',').map(|x| x.trim().trim_matches('"').to_string()).collect();
        let dev = format!("ccmni{}", id.parse::<u32>().unwrap_or(0) % 100);
        self.dev = Some(dev.clone());
        for (k, v) in [("accept_ra", "2"), ("autoconf", "1")] {
            let p = format!("/proc/sys/net/ipv6/conf/{dev}/{k}");
            if let Err(e) = fs::write(&p, v) {
                eprintln!("{p}: {e}");
            }
        }
        ip(&["link", "set", &dev, "up"]);
        for a in &f[1..] {
            let addr = a.split('/').next().unwrap_or("");
            if dots(addr) == 3 {
                ip(&["addr", "add", &format!("{addr}/32"), "dev", &dev]);
                self.v4 = true;
            } else if dots(addr) == 15 || addr.contains(':') {
                ip(&["-6", "addr", "add", &format!("{}/64", v6(addr)), "dev", &dev]);
            }
        }
        self.send(NWCMD, &format!("AT+EIF={id}, \"ifst\", \"up\", {}", f[0]));
        println!("{dev} up, address type {}", f[0]);
    }

    fn line(&mut self, port: usize, l: &str) {
        if l == "OK" || l.contains("ERROR") {
            self.last[port] = Some(l.to_string());
        }
        if let Some(cid) = parse_pdn_act(l) {
            self.cid = Some(cid.to_string());
        }
        match parse_eif(l) {
            Some((id, "ifup", rest)) => self.ifup(id, rest),
            Some((_, "mtu", mtu)) => {
                if let Some(dev) = self.dev.clone() {
                    ip(&["link", "set", &dev, "mtu", mtu.trim()]);
                }
            }
            _ => {}
        }
    }

    /// The modem's reports for `secs`, or until `stop` says so
    fn pump(&mut self, secs: u64, stop: &dyn Fn(&Modem) -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if stop(self) {
                return;
            }
            let mut fds: Vec<PollFd> =
                self.ports.iter().map(|f| PollFd { fd: f.as_raw_fd(), events: POLLIN, revents: 0 }).collect();
            if unsafe { poll(fds.as_mut_ptr(), fds.len() as u64, 100) } <= 0 {
                continue;
            }
            for (i, p) in fds.iter().enumerate() {
                if p.revents & POLLIN == 0 {
                    continue;
                }
                let mut b = [0u8; 4096];
                match self.ports[i].read(&mut b) {
                    Ok(n) if n > 0 => self.buf[i] += &String::from_utf8_lossy(&b[..n]),
                    _ => continue,
                }
                while let Some(k) = self.buf[i].find("\r\n") {
                    let l = self.buf[i][..k].trim().to_string();
                    self.buf[i].drain(..k + 2);
                    self.line(i, &l);
                }
            }
        }
    }

    fn at(&mut self, c: &str, wait: u64) -> String {
        self.last[CMD4] = None;
        self.send(CMD4, c);
        self.pump(wait, &|m| m.last[CMD4].is_some());
        self.last[CMD4].clone().unwrap_or_else(|| "no answer".to_string())
    }

    /// cmd4's raw answer until its OK, at most `secs`
    fn read_answer(&mut self, secs: u64) -> String {
        let mut b = String::new();
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end && !b.contains("OK\r\n") {
            let mut p = PollFd { fd: self.ports[CMD4].as_raw_fd(), events: POLLIN, revents: 0 };
            if unsafe { poll(&mut p, 1, 200) } > 0 {
                let mut r = [0u8; 4096];
                if let Ok(n) = self.ports[CMD4].read(&mut r) {
                    b += &String::from_utf8_lossy(&r[..n]);
                }
            }
        }
        b
    }
}

/// The SIM's carrier (titan-carrier), from its IMSI and EF_AD; neither is printed
fn sim_carrier(m: &mut Modem) -> Option<titan_carrier::Carrier> {
    m.send(CMD4, "AT+CIMI");
    let a = m.read_answer(5);
    let imsi = a.lines().map(str::trim).find(|l| (14..=15).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_digit()))?.to_string();
    m.send(CMD4, titan_carrier::AT_READ_AD);
    let ad = m.read_answer(5);
    titan_carrier::Carrier::from_imsi(&imsi, Some(&ad))
}

fn global_addr(dev: &str) -> bool {
    Command::new("ip")
        .args(["-o", "addr", "show", "dev", dev, "scope", "global"])
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| !o.stdout.is_empty())
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let default = argv.iter().any(|a| a == "--default");
    let mut m = Modem::open();
    m.at("ATE0", 6);
    let carrier = sim_carrier(&mut m);
    let apn = match argv.iter().find(|a| !a.starts_with("--")).cloned().or_else(|| carrier.as_ref().and_then(|c| c.data_apn.clone())) {
        Some(a) => a,
        None => fail("no data APN known for this SIM: name one, or set data_apn in /etc/titan/carrier.conf"),
    };
    let ims_apn = carrier.as_ref().map_or_else(|| "ims".to_string(), |c| c.ims_apn.clone());

    let ims_conf = format!("type=ims;{}", CONF.split_once(';').unwrap().1);
    let setup = [
        "AT+CMEE=1".to_string(),
        "AT+EDALLOW=1".to_string(),
        "AT+EAPNLOCK=1".to_string(),
        "AT+EAPNSET".to_string(),
        format!("AT+EAPNSET=\"{apn}\",1,\"\",\"\""),
        format!("AT+EAPNSET=\"{apn}\",2,\"{CONF}\""),
        format!("AT+EAPNSET=\"{ims_apn}\",1,\"\",\"\""),
        format!("AT+EAPNSET=\"{ims_apn}\",2,\"{ims_conf}\""),
        "AT+EAPNLOCK=0".to_string(),
    ];
    for c in &setup {
        let r = m.at(c, 6);
        if r != "OK" {
            fail(&format!("{}: {r}", c.split('=').next().unwrap()));
        }
    }
    m.send(NWCMD, "ATE0");
    let r = m.at(&format!("AT+EAPNACT=1,\"{apn}\",\"default\",0"), 15);
    if r != "OK" {
        fail(&format!("activation: {r}"));
    }
    m.pump(10, &|m| m.dev.is_some());
    let Some(dev) = m.dev.clone() else { fail("the modem reported no interface") };
    let d = dev.clone();
    m.pump(15, &move |_| global_addr(&d));
    if !global_addr(&dev) {
        fail(&format!("{dev} has no global address"));
    }
    // behind Wi-Fi (metric 600): traffic stays on Wi-Fi while it has a route
    let mut note = String::new();
    if default {
        ip(&["-6", "route", "replace", "default", "dev", &dev, "metric", "1024"]);
        if m.v4 {
            ip(&["-4", "route", "replace", "default", "dev", &dev, "metric", "1024"]);
        }
        let cid = m.cid.clone().unwrap_or_else(|| "0".to_string());
        m.send(CMD4, &format!("AT+CGCONTRDP={cid}"));
        let dns = parse_dns(&m.read_answer(5));
        let mut ok = false;
        if !dns.is_empty() {
            ok = Command::new("resolvectl")
                .arg("dns")
                .arg(&dev)
                .args(&dns)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            let _ = Command::new("resolvectl")
                .args(["default-route", &dev, "yes"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        note = format!(", default route, {} DNS servers{}", dns.len(), if ok { "" } else { " NOT SET" });
        note += if m.v4 { ", IPv4" } else { ", IPv6 only" };
    }
    println!("{dev} ready: global address{note}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports() {
        assert_eq!(parse_eif("+EIF: 101, ifup, 2, \"x\""), Some(("101", "ifup", "2, \"x\"")));
        assert_eq!(parse_eif("+EIF: 101, mtu, 1428"), Some(("101", "mtu", "1428")));
        assert_eq!(parse_eif("+EIF: x, ifup, 2"), None);
        assert_eq!(parse_pdn_act("+CGEV: ME PDN ACT 5,0"), Some("5"));
        assert_eq!(parse_pdn_act("+CGEV: ME PDN ACT x"), None);
    }

    #[test]
    fn addresses() {
        assert_eq!(v6("32.1.13.184.0.0.0.0.0.0.0.0.0.0.0.1"), "2001:0db8:0000:0000:0000:0000:0000:0001");
        assert_eq!(v6("10.0.0.1"), "10.0.0.1");
        let a = "+CGCONTRDP: 1,5,\"apn.mnc260.mcc310.gprs\",\"10.0.0.2.255.255.255.0\",\"\",\
                 \"10.0.0.53\",\"32.1.13.184.0.0.0.0.0.0.0.0.0.0.0.83\"\r\nOK\r\n";
        assert_eq!(parse_dns(a), vec!["10.0.0.53".to_string(), "2001:0db8:0000:0000:0000:0000:0000:0053".to_string()]);
    }
}
