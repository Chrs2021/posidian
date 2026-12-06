//! The modem side: AT channels, the SIM's ISIM over AT+CGLA, the IMS bearer (PDN) and the
//! identities. The SIM performs its own authentication; this code only relays APDUs to it and
//! reads back what it returns, exactly as the Python did.
use crate::net::readable;
use crate::util::{log, run, unhex};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::Ipv6Addr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

const APN_CONF: &str = "protocol=IPV4V6;roaming_protocol=IPV4V6;authtype=0;carrier_enabled=1;max_conns=0;\
max_conns_time=0;wait_time=0;bearer_bitmask=0;inactive_timer=0";
const ISIM_AID: &str = "A0000000871004";
/// The emergency PDN's APN entry, as MediaTek's RIL builds it (type=emergency, authtype 2)
const APN_SOS: &str = "sos";
const APN_SOS_CONF: &str = "type=emergency;protocol=IPV4V6;roaming_protocol=IPV4V6;authtype=2;carrier_enabled=1;max_conns=0;\
max_conns_time=0;wait_time=0;bearer_bitmask=0;inactive_timer=0";

/// The SIM's carrier (titan-carrier), from its IMSI and EF_AD; neither is logged
pub fn sim_carrier(at: &mut At) -> Option<titan_carrier::Carrier> {
    let imsi = at.cmd("AT+CIMI", 8.0).into_iter().find(|x| x.len() >= 14 && x.len() <= 15 && x.bytes().all(|b| b.is_ascii_digit()))?;
    let ad = at.cmd(titan_carrier::AT_READ_AD, 8.0).join("\n");
    titan_carrier::Carrier::from_imsi(&imsi, Some(&ad))
}

/// One AT channel, replies to a command kept apart from other channels' reports
pub struct At {
    f: File,
    buf: String,
}

impl At {
    pub fn open(name: &str) -> std::io::Result<At> {
        const O_NOCTTY: i32 = 0o400;
        const O_NONBLOCK: i32 = 0o4000;
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_NOCTTY | O_NONBLOCK)
            .open(format!("/dev/radio/{name}"))?;
        let mut at = At { f, buf: String::new() };
        at.cmd("ATE0", 3.0);
        Ok(at)
    }

    /// An AT channel on any file (tests: a socket that answers OK)
    #[cfg(test)]
    pub fn from_file(f: File) -> At {
        At { f, buf: String::new() }
    }

    pub fn lines(&mut self, secs: f64) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        let end = Instant::now() + Duration::from_secs_f64(secs);
        while Instant::now() < end {
            if !readable(&[self.f.as_raw_fd()], 100).is_empty() {
                let mut b = [0u8; 8192];
                match self.f.read(&mut b) {
                    Ok(n) if n > 0 => self.buf += &String::from_utf8_lossy(&b[..n]),
                    _ => {}
                }
            }
            while let Some(i) = self.buf.find("\r\n") {
                let line = self.buf[..i].trim().to_string();
                self.buf.drain(..i + 2);
                if !line.is_empty() {
                    out.push(line);
                }
            }
            if out.last().is_some_and(|l| l == "OK" || l.contains("ERROR")) {
                break;
            }
        }
        out
    }

    pub fn cmd(&mut self, c: &str, secs: f64) -> Vec<String> {
        let _ = self.f.write_all(format!("{c}\r").as_bytes());
        self.lines(secs)
    }

    pub fn ok(&mut self, c: &str, secs: f64) -> bool {
        self.cmd(c, secs).last().is_some_and(|l| l == "OK")
    }
}

/// What the SIM returned for an AKA challenge
pub enum Aka {
    /// the SIM accepted it: RES, CK, IK (all computed by the SIM)
    Ok { res: Vec<u8>, ck: Vec<u8>, ik: Vec<u8> },
    /// the SIM asks the network to resynchronise
    Resync(Vec<u8>),
}

/// The SIM's IMS application over AT+CGLA. Everything read here is an identity or a key the
/// SIM itself produced; nothing is logged.
pub struct Isim {
    ch: u32,
}

impl Isim {
    pub fn open(at: &mut At) -> Result<Isim, String> {
        for x in at.cmd(&format!("AT+CCHO=\"{ISIM_AID}\""), 8.0) {
            let v = x.strip_prefix("+CCHO:").map(|r| r.trim()).unwrap_or(&x);
            if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) {
                return Ok(Isim { ch: v.parse().map_err(|_| "no ISIM".to_string())? });
            }
        }
        Err("no ISIM".into())
    }

    pub fn close(&self, at: &mut At) {
        if self.ch != 0 {
            at.cmd(&format!("AT+CCHC={}", self.ch), 8.0);
        }
    }

    /// A placeholder (no channel), for swapping out the real one at shutdown
    pub fn none() -> Isim {
        Isim { ch: 0 }
    }

    /// (data, status word), the channel in the class byte; follows the SIM's T=0 GET RESPONSE
    fn apdu(&self, at: &mut At, hexstr: &str) -> Result<(Vec<u8>, String), String> {
        let cla = format!("{:02X}", if self.ch < 4 { self.ch } else { 0x40 + self.ch - 4 });
        let mut a = format!("{cla}{hexstr}");
        for _ in 0..4 {
            let r = at.cmd(&format!("AT+CGLA={},{},\"{}\"", self.ch, a.len(), a), 8.0);
            let out = r
                .iter()
                .find(|x| x.starts_with("+CGLA"))
                .and_then(|x| x.split('"').nth(1))
                .ok_or("the SIM refused a command")?
                .to_uppercase();
            let (data, sw) = out.split_at(out.len().saturating_sub(4));
            if let Some(rest) = sw.strip_prefix("61") {
                a = format!("{cla}C00000{rest}"); // more data to fetch
            } else if let Some(rest) = sw.strip_prefix("6C") {
                a = format!("{}{}", &a[..a.len() - 2], rest); // wrong length, retry with Le
            } else {
                return Ok((unhex(data).unwrap_or_default(), sw.to_string()));
            }
        }
        Err("the SIM did not answer".into())
    }

    fn select(&self, at: &mut At, fid: &str) -> bool {
        matches!(self.apdu(at, &format!("A4000402{fid}")).map(|(_, sw)| sw[..2.min(sw.len())].to_string()).as_deref(), Ok("90") | Ok("91"))
    }

    /// The value of a TLV that starts with tag 0x80
    fn tlv80(data: &[u8]) -> Option<String> {
        if data.len() < 2 || data[0] != 0x80 {
            return None;
        }
        let n = data[1] as usize;
        Some(String::from_utf8_lossy(&data[2..(2 + n).min(data.len())]).into_owned())
    }

    pub fn read_binary(&self, at: &mut At, fid: &str) -> Option<String> {
        if !self.select(at, fid) {
            return None;
        }
        let (d, sw) = self.apdu(at, "B0000000").ok()?;
        (sw == "9000").then(|| Self::tlv80(&d)).flatten()
    }

    pub fn read_record(&self, at: &mut At, fid: &str, n: u8) -> Option<String> {
        if !self.select(at, fid) {
            return None;
        }
        let (d, sw) = self.apdu(at, &format!("B2{n:02X}0400")).ok()?;
        (sw == "9000").then(|| Self::tlv80(&d)).flatten()
    }

    /// Hand the SIM the network's RAND and AUTN; it returns RES/CK/IK or asks to resync. We
    /// compute nothing — the SIM card does the AKA. None if it refuses.
    pub fn auth(&self, at: &mut At, rand: &[u8], autn: &[u8]) -> Option<Aka> {
        let mut body = vec![16u8];
        body.extend_from_slice(rand);
        body.push(16);
        body.extend_from_slice(autn);
        let (d, sw) = self.apdu(at, &format!("880081{:02X}{}", body.len(), crate::util::hex(&body).to_uppercase())).ok()?;
        if sw != "9000" || d.is_empty() {
            log(&format!("SIM authentication: status {sw}")); // a status word identifies nothing
            return None;
        }
        if d[0] == 0xDB {
            // success: length-prefixed RES, CK, IK
            let n = d[1] as usize;
            let res = d[2..2 + n].to_vec();
            let mut i = 2 + n;
            let ck = d[i + 1..i + 1 + d[i] as usize].to_vec();
            i += 1 + d[i] as usize;
            let ik = d[i + 1..i + 1 + d[i] as usize].to_vec();
            Some(Aka::Ok { res, ck, ik })
        } else if d[0] == 0xDC {
            let n = d[1] as usize;
            Some(Aka::Resync(d[2..2 + n].to_vec()))
        } else {
            None
        }
    }
}

/// AT's dotted-decimal IPv6 address (16 bytes), or None
pub fn dotted(s: &str) -> Option<Ipv6Addr> {
    let p: Vec<&str> = s.split('.').collect();
    if p.len() != 16 {
        return None;
    }
    let mut b = [0u8; 16];
    for (i, part) in p.iter().enumerate() {
        b[i] = part.trim().parse().ok()?;
    }
    Some(Ipv6Addr::from(b))
}

/// The IMS PDN: a ccmni interface with a global address, and the P-CSCFs
pub struct Pdn {
    pub dev: String,
    pub addr: Ipv6Addr,
    pub pcscf: Vec<Ipv6Addr>,
    pub cid: Option<String>,
}

impl Pdn {
    pub fn up() -> Result<Pdn, String> {
        let mut cmd = At::open("cmd4").map_err(|e| e.to_string())?;
        let mut urc = At::open("nwurc").map_err(|e| e.to_string())?;
        let mut nw = At::open("nwcmd").map_err(|e| e.to_string())?;
        let mut ims3 = At::open("cmd10").map_err(|e| e.to_string())?;
        let mut cfg = At::open("cmd8").map_err(|e| e.to_string())?;
        let r = Self::bring_up(&mut cmd, &mut urc, &mut nw, &mut ims3, &mut cfg);
        // the channels are opened per call to up(); close is implicit on drop
        r
    }

    fn bring_up(cmd: &mut At, urc: &mut At, nw: &mut At, ims3: &mut At, cfg: &mut At) -> Result<Pdn, String> {
        // the APNs are the SIM's carrier's (titan-carrier): data from the provider database,
        // IMS "ims" unless the carrier names another, the emergency one the standard's
        cmd.cmd("AT+CMEE=1", 8.0);
        let carrier = sim_carrier(cmd);
        let ims_apn = carrier.as_ref().map_or_else(|| "ims".to_string(), |c| c.ims_apn.clone());
        let data_apn = carrier.as_ref().and_then(|c| c.data_apn.clone());
        match (&carrier, &data_apn) {
            (Some(c), Some(_)) => log(&format!("carrier: {} ({}; {}-digit MNC)", c.name.as_deref().unwrap_or("unnamed"), if c.known() { "met before" } else { "the standards' defaults" }, c.mnc.len())),
            (Some(_), None) => log("carrier: no data APN known (data_apn in /etc/titan/carrier.conf): the table has IMS and emergency only"),
            (None, _) => log("carrier: no IMSI read: the default APNs"),
        }
        let mut setup = vec!["AT+EDALLOW=1".to_string(), "AT+EAPNLOCK=1".to_string(), "AT+EAPNSET".to_string()];
        if let Some(d) = &data_apn {
            setup.push(format!("AT+EAPNSET=\"{d}\",1,\"\",\"\""));
            setup.push(format!("AT+EAPNSET=\"{d}\",2,\"type=default,mms,supl,hipri,ia;{APN_CONF}\""));
        }
        setup.extend([
            format!("AT+EAPNSET=\"{ims_apn}\",1,\"\",\"\""),
            format!("AT+EAPNSET=\"{ims_apn}\",2,\"type=ims;{APN_CONF}\""),
            // the emergency APN, so an emergency call only has to activate it
            format!("AT+EAPNSET=\"{APN_SOS}\",1,\"\",\"\""),
            format!("AT+EAPNSET=\"{APN_SOS}\",2,\"{APN_SOS_CONF}\""),
            "AT+EAPNLOCK=0".to_string(),
        ]);
        for c in &setup {
            if !cmd.ok(c, 8.0) {
                return Err(format!("APN table: {}", c.split('=').next().unwrap()));
            }
        }
        ims3.ok("AT+EIMSPDN= \"onoff\", 1", 8.0);
        for c in ["AT+EWFCP=2", "AT+EIMSRCS=0,0", "AT+EIMSCFG=1,0,1,1,1,1"] {
            if !cfg.ok(c, 8.0) {
                return Err(format!("IMS configuration: {}", c.split('=').next().unwrap()));
            }
        }
        sleep(Duration::from_secs(3));
        let act = format!("AT+EAPNACT=1,\"{ims_apn}\",\"ims\",0");
        let mut r = cmd.cmd(&act, 20.0);
        let mut pdn = Pdn { dev: String::new(), addr: Ipv6Addr::UNSPECIFIED, pcscf: vec![], cid: None };
        let last = |r: &[String]| r.last().cloned().unwrap_or_default();
        if last(&r).contains("5847") && !pdn.reuse() {
            // up already, from before this run, and no interface for it: down and up again
            pdn.find_pcscf(cmd, &ims_apn.to_ascii_lowercase())?;
            pdn.pcscf.clear();
            if let Some(cid) = pdn.cid.clone() {
                cmd.cmd(&format!("AT+CGACT=0,{cid}"), 15.0);
            }
            sleep(Duration::from_secs(2));
            r = cmd.cmd(&act, 20.0);
        } else if last(&r).contains("5847") {
            r = vec!["OK".to_string()];
        }
        if last(&r) != "OK" {
            return Err(format!("IMS PDN: {}", last(&r)));
        }
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end && pdn.dev.is_empty() {
            for line in urc.lines(1.0) {
                if let Some((id, ty)) = parse_ifup(&line) {
                    pdn.dev = format!("ccmni{}", id % 100);
                    // its address from the RA, but no default route from it: mobile data's must stay the
                    // only one at its priority (ours, metric 4096, comes later)
                    for (k, v) in [("accept_ra", 2), ("accept_ra_defrtr", 0), ("autoconf", 1), ("disable_ipv6", 0)] {
                        run(&["sysctl", "-qw", &format!("net.ipv6.conf.{}.{}={}", pdn.dev, k, v)]);
                    }
                    run(&["ip", "link", "set", &pdn.dev, "up"]);
                    nw.cmd(&format!("AT+EIF={id}, \"ifst\", \"up\", {ty}"), 3.0);
                }
            }
        }
        if pdn.dev.is_empty() {
            return Err("no interface for the IMS PDN".into());
        }
        pdn.find_pcscf(cmd, &ims_apn.to_ascii_lowercase())?;
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end && pdn.addr == Ipv6Addr::UNSPECIFIED {
            sleep(Duration::from_millis(500));
            if let Some(a) = global_addr(&pdn.dev) {
                pdn.addr = a;
            }
        }
        if pdn.addr == Ipv6Addr::UNSPECIFIED {
            return Err("no address on the IMS PDN".into());
        }
        // sockets bound to this device take this route; other traffic keeps its own
        run(&["ip", "-6", "route", "replace", "default", "dev", &pdn.dev, "metric", "4096"]);
        // ...and nothing else falls back to it. With no data route (LTE data down and no Wi-Fi),
        // unbound sockets took this one and sent app traffic to the IMS APN (seen 2026-11-23:
        // an app's HTTPS on the IMS interface after a data drop). An unreachable default
        // just ahead of it fails those at once, so apps retry on data when it is back; our own
        // sockets are bound to the interface, whose strict lookup skips a route on another one.
        run(&["ip", "-6", "route", "replace", "unreachable", "default", "metric", "4095"]);
        log(&format!("IMS PDN up on {}: {} P-CSCF", pdn.dev, pdn.pcscf.len()));
        Ok(pdn)
    }

    /// The interface of an IMS PDN already up: ours has this route
    fn reuse(&mut self) -> bool {
        for i in 0..8 {
            let dev = format!("ccmni{i}");
            if Path::new(&format!("/sys/class/net/{dev}")).exists()
                && run(&["ip", "-6", "route", "show", "default", "dev", &dev]).1.contains("metric 4096")
            {
                self.dev = dev;
                return true;
            }
        }
        false
    }

    /// The emergency PDN (TS 23.167): the "sos" APN, type emergency, which the modem sets up
    /// with an emergency request; its interface, address and P-CSCFs. Its routes are left to
    /// the sockets bound to it (no default route: normal traffic stays where it is).
    pub fn emergency_up() -> Result<Pdn, String> {
        let mut cmd = At::open("cmd11").map_err(|e| e.to_string())?;
        let mut urc = At::open("nwurc").map_err(|e| e.to_string())?;
        let mut nw = At::open("nwcmd").map_err(|e| e.to_string())?;
        cmd.ok("AT+CMEE=1", 8.0);
        // the entry, again, without clearing the table (that would take the other PDNs down)
        for c in ["AT+EAPNLOCK=1".to_string(), format!("AT+EAPNSET=\"{APN_SOS}\",1,\"\",\"\""), format!("AT+EAPNSET=\"{APN_SOS}\",2,\"{APN_SOS_CONF}\""), "AT+EAPNLOCK=0".to_string()] {
            cmd.ok(&c, 8.0);
        }
        let r = cmd.cmd(&format!("AT+EAPNACT=1,\"{APN_SOS}\",\"emergency\",0"), 30.0);
        let last = r.last().cloned().unwrap_or_default();
        if last != "OK" && !last.contains("5847") {
            return Err(format!("emergency PDN: {last}"));
        }
        let mut pdn = Pdn { dev: String::new(), addr: Ipv6Addr::UNSPECIFIED, pcscf: vec![], cid: None };
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end && pdn.dev.is_empty() {
            for line in urc.lines(1.0) {
                if let Some((id, ty)) = parse_ifup(&line) {
                    pdn.dev = format!("ccmni{}", id % 100);
                    // its address from the RA, but no default route from it: mobile data's must stay the
                    // only one at its priority (ours, metric 4096, comes later)
                    for (k, v) in [("accept_ra", 2), ("accept_ra_defrtr", 0), ("autoconf", 1), ("disable_ipv6", 0)] {
                        run(&["sysctl", "-qw", &format!("net.ipv6.conf.{}.{}={}", pdn.dev, k, v)]);
                    }
                    run(&["ip", "link", "set", &pdn.dev, "up"]);
                    nw.cmd(&format!("AT+EIF={id}, \"ifst\", \"up\", {ty}"), 3.0);
                }
            }
        }
        if pdn.dev.is_empty() {
            return Err("no interface for the emergency PDN".into());
        }
        pdn.find_pcscf(&mut cmd, APN_SOS)?;
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end && pdn.addr == Ipv6Addr::UNSPECIFIED {
            sleep(Duration::from_millis(500));
            if let Some(a) = global_addr(&pdn.dev) {
                pdn.addr = a;
            }
        }
        if pdn.addr == Ipv6Addr::UNSPECIFIED {
            return Err("no address on the emergency PDN".into());
        }
        log(&format!("emergency PDN up on {}: {} P-CSCF", pdn.dev, pdn.pcscf.len()));
        Ok(pdn)
    }

    /// A copy for the user agent (the PDN is also needed afterwards, to take it down)
    pub fn clone_for_sos(&self) -> Pdn {
        Pdn { dev: self.dev.clone(), addr: self.addr, pcscf: self.pcscf.clone(), cid: self.cid.clone() }
    }

    /// Take the emergency PDN down (after the callback window)
    pub fn emergency_down(&self) {
        if let (Some(cid), Ok(mut cmd)) = (self.cid.as_ref(), At::open("cmd11")) {
            cmd.cmd(&format!("AT+CGACT=0,{cid}"), 15.0);
            log("emergency PDN down");
        }
    }

    fn find_pcscf(&mut self, cmd: &mut At, apn: &str) -> Result<(), String> {
        for line in cmd.cmd("AT+CGACT?", 8.0) {
            let Some(m) = line.strip_prefix("+CGACT: ").and_then(|r| r.strip_suffix(",1")) else { continue };
            if !m.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            for row in cmd.cmd(&format!("AT+CGCONTRDP={m}"), 8.0) {
                let Some(rest) = row.strip_prefix("+CGCONTRDP") else { continue };
                let f: Vec<String> = rest.splitn(2, ':').nth(1).unwrap_or("").split(',').map(|v| v.trim().trim_matches('"').to_string()).collect();
                if f.len() > 8 && f[2].to_ascii_lowercase().starts_with(apn) {
                    self.cid = Some(m.to_string());
                    for v in &f[7..9] {
                        if let Some(a) = dotted(v) {
                            if !self.pcscf.contains(&a) {
                                self.pcscf.push(a);
                            }
                        }
                    }
                }
            }
        }
        if self.pcscf.is_empty() {
            return Err("the network gave no P-CSCF".into());
        }
        Ok(())
    }
}

fn global_addr(dev: &str) -> Option<Ipv6Addr> {
    let out = run(&["ip", "-6", "-o", "addr", "show", "dev", dev, "scope", "global"]).1;
    for tok in out.split_whitespace() {
        if let Some(a) = tok.strip_suffix("/64").and_then(|a| a.parse::<Ipv6Addr>().ok()) {
            return Some(a);
        }
    }
    None
}

/// "+EIF: <id>, ifup, <type>, ..." → (id, type)
fn parse_ifup(line: &str) -> Option<(u32, u32)> {
    let r = line.strip_prefix("+EIF: ")?;
    let mut it = r.split(',').map(str::trim);
    let id: u32 = it.next()?.parse().ok()?;
    if it.next()? != "ifup" {
        return None;
    }
    let ty: u32 = it.next()?.parse().ok()?;
    Some((id, ty))
}

/// The SIP identities, from the SIM and the modem
pub struct Identity {
    pub impi: String,
    pub domain: String,
    pub impu: String,
    pub instance: String,
    pub user: String,
    pub mccmnc: String,
}

impl Identity {
    /// For an emergency call without a usable SIM (TS 23.167 annex H: unauthenticated): the
    /// IMEI as the instance, an anonymous public identity
    pub fn anonymous(at: &mut At) -> Identity {
        let imei = at.cmd("AT+CGSN", 8.0).into_iter().find(|x| x.len() == 15 && x.bytes().all(|b| b.is_ascii_digit())).unwrap_or_else(|| "000000000000000".into());
        Identity {
            impi: "anonymous@anonymous.invalid".into(),
            domain: "anonymous.invalid".into(),
            impu: "sip:anonymous@anonymous.invalid".into(),
            instance: format!("urn:gsma:imei:{}-{}-0", &imei[..8], &imei[8..14]),
            user: "anonymous".into(),
            mccmnc: String::new(),
        }
    }

    pub fn read(at: &mut At, sim: &Isim) -> Result<Identity, String> {
        let impi = sim.read_binary(at, "6F02");
        let domain = sim.read_binary(at, "6F03");
        let impu = sim.read_record(at, "6F04", 1);
        let imsi = at.cmd("AT+CIMI", 8.0).into_iter().find(|x| x.len() >= 14 && x.len() <= 15 && x.bytes().all(|b| b.is_ascii_digit()));
        let imei = at.cmd("AT+CGSN", 8.0).into_iter().find(|x| x.len() == 15 && x.bytes().all(|b| b.is_ascii_digit()));
        let (Some(imsi), Some(imei)) = (imsi, imei) else {
            return Err("no IMSI or IMEI".into());
        };
        // the MNC's length is on the SIM (EF_AD): 2 digits outside North America and a few others
        let ad = at.cmd(titan_carrier::AT_READ_AD, 8.0).join("\n");
        let carrier = titan_carrier::Carrier::from_imsi(&imsi, Some(&ad)).ok_or("an IMSI too short")?;
        let mccmnc = carrier.mccmnc();
        let home = carrier.home_domain();
        let from_sim = domain.is_some();
        let domain = domain.unwrap_or_else(|| home.clone());
        let impi = impi.unwrap_or_else(|| format!("{imsi}@{home}"));
        let impu = impu.unwrap_or_else(|| format!("sip:{imsi}@{home}"));
        let instance = format!("urn:gsma:imei:{}-{}-0", &imei[..8], &imei[8..14]);
        let mut user = impu.clone();
        for p in ["sips:", "sip:", "tel:"] {
            user = user.strip_prefix(p).unwrap_or(&user).to_string();
        }
        user = user.split('@').next().unwrap_or("").to_string();
        log(&format!("identity: ISIM read, domain {}", if from_sim { "from the SIM" } else { "from the IMSI" }));
        Ok(Identity { impi, domain, impu, instance, user, mccmnc })
    }

    /// The network's own view of where the phone is: goes to the network, never to a log
    ///
    /// The report mode is the modem's, shared by every AT channel, and titan-powerkey lowers it
    /// to 1 (no cell in the reports) while the screen is off; the cell needs mode 2 for the
    /// query, so it goes to 2 for that and back to what it was.
    pub fn cell_info(&self, at: &mut At) -> Option<String> {
        let mode = |r: &[String]| -> Option<u32> {
            r.iter().find_map(|l| l.strip_prefix("+CEREG: ")?.split(',').next()?.trim().parse().ok())
        };
        let was = mode(&at.cmd("AT+CEREG?", 3.0));
        if was != Some(2) {
            at.cmd("AT+CEREG=2", 3.0);
        }
        let mut pani = None;
        for line in at.cmd("AT+CEREG?", 3.0) {
            // +CEREG: <n>,<stat>,"<tac>","<ci>",...
            let Some(rest) = line.strip_prefix("+CEREG: ") else { continue };
            let f: Vec<&str> = rest.split(',').collect();
            if f.len() >= 4 {
                let tac = u32::from_str_radix(f[2].trim().trim_matches('"'), 16).ok();
                let ci = u32::from_str_radix(f[3].trim().trim_matches('"'), 16).ok();
                if let (Some(tac), Some(ci)) = (tac, ci) {
                    pani = Some(format!("3GPP-E-UTRAN-FDD;utran-cell-id-3gpp={}{:04X}{:07X}", self.mccmnc, tac, ci));
                }
            }
        }
        if let Some(n) = was.filter(|&n| n != 2) {
            at.cmd(&format!("AT+CEREG={n}"), 3.0);
        }
        pani
    }
}

/// The network's emergency numbers, kept for the dialer and for number_uri: "number category" a
/// line (the category a TS 24.008 bitmask: 1 police, 2 ambulance, 4 fire, 8 marine, 16
/// mountain; 0 none given), under a "# mcc .. mnc .." line. Only on the phone: never logged.
pub const EMERGENCY_LIST: &str = "/var/lib/titan-modem/emergency-numbers";

/// AT+CEN? (TS 27.007 8.68): "+CEN1: <reporting>,<mcc>[,<mnc>]", then "+CEN2: <cat>,<number>"
/// a number. The list's text, or None when the modem gave no numbers (keep the last one).
pub fn parse_cen(lines: &[String]) -> Option<String> {
    let mut head = String::from("#");
    let mut nums = String::new();
    for l in lines {
        if let Some(r) = l.strip_prefix("+CEN1:") {
            let f: Vec<&str> = r.split(',').map(|x| x.trim().trim_matches('"')).collect();
            head = format!("# mcc {} mnc {}", f.get(1).unwrap_or(&"?"), f.get(2).unwrap_or(&"?"));
        } else if let Some(r) = l.strip_prefix("+CEN2:") {
            let mut f = r.splitn(2, ',').map(|x| x.trim().trim_matches('"'));
            let cat = f.next().and_then(|c| c.parse::<u32>().ok()).unwrap_or(0);
            let num: String = f.next().unwrap_or("").chars().filter(|c| c.is_ascii_digit()).collect();
            if !num.is_empty() {
                nums += &format!("{num} {cat}\n");
            }
        }
    }
    (!nums.is_empty()).then(|| format!("{head}\n{nums}"))
}

/// Ask the modem for the network's emergency numbers and keep them (written whole, then renamed)
pub fn save_emergency_numbers(at: &mut At) {
    let Some(text) = parse_cen(&at.cmd("AT+CEN?", 3.0)) else { return };
    if std::fs::read_to_string(EMERGENCY_LIST).is_ok_and(|old| old == text) {
        return;
    }
    let tmp = format!("{EMERGENCY_LIST}.new");
    let _ = std::fs::create_dir_all(Path::new(EMERGENCY_LIST).parent().unwrap());
    match std::fs::write(&tmp, &text).and_then(|_| std::fs::rename(&tmp, EMERGENCY_LIST)) {
        Ok(()) => log(&format!("emergency numbers: {} from the network", text.lines().filter(|l| !l.starts_with('#')).count())),
        Err(e) => log(&format!("emergency numbers: {e}")),
    }
}

/// A dialled number's emergency category from the network's list: Some(bitmask) if listed
pub fn emergency_category(digits: &str, list: &str) -> Option<u32> {
    list.lines().filter(|l| !l.starts_with('#')).find_map(|l| {
        let mut f = l.split_whitespace();
        (f.next()? == digits).then(|| f.next().and_then(|c| c.parse().ok()).unwrap_or(0))
    })
}

/// until the modem is on the network
pub fn wait_modem() -> bool {
    for _ in 0..120 {
        if let Ok(mut a) = At::open("cmd7") {
            let r = a.cmd("AT+CGATT?", 3.0);
            if r.iter().any(|x| x.replace(' ', "") == "+CGATT:1") {
                return true;
            }
        }
        sleep(Duration::from_secs(5));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let a = dotted("32.1.13.184.0.0.0.0.0.0.0.0.0.0.0.1").unwrap();
        assert_eq!(a, "2001:db8::1".parse::<Ipv6Addr>().unwrap());
        assert!(dotted("10.0.0.1").is_none());
    }

    #[test]
    fn emergency_list() {
        let l: Vec<String> = ["+CEN1: 1,310,260", "+CEN2: 1,\"911\"", "+CEN2: 4,933", "OK"].iter().map(|s| s.to_string()).collect();
        let t = parse_cen(&l).unwrap();
        assert_eq!(t, "# mcc 310 mnc 260\n911 1\n933 4\n");
        assert_eq!(emergency_category("933", &t), Some(4));
        assert_eq!(emergency_category("310", &t), None);
        assert_eq!(parse_cen(&["OK".to_string()]), None);
    }

    #[test]
    fn ifup() {
        assert_eq!(parse_ifup("+EIF: 101, ifup, 2, \"addr\""), Some((101, 2)));
        assert_eq!(parse_ifup("+EIF: 101, mtu, 1428"), None);
    }

    #[test]
    fn tlv() {
        assert_eq!(Isim::tlv80(&[0x80, 3, b'a', b'b', b'c']).as_deref(), Some("abc"));
        assert_eq!(Isim::tlv80(&[0x81, 1, 0]), None);
    }
}
