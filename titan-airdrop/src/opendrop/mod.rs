//! AirDrop itself, ported from OpenDrop 0.13 (Python, GPL-3.0-or-later; Milan Stute, Alexander
//! Heinrich; with our patches for current iOS), over AWDL's awdl0 (titan-awdl):
//!
//! - Sending: browse mDNS for `_airdrop._tcp` receivers, POST /Discover to each (a name back:
//!   it will take files from us, "Everyone" mode), then to the one chosen /Ask (it waits for the
//!   person to accept) and /Upload (a gzipped cpio of the file, chunked), on one connection.
//! - Receiving: announce ourselves on mDNS and serve HTTPS: /Discover and /Ask answered with our
//!   name and model (every ask accepted), /Upload unpacked into the spool folder.
//!
//! TLS as OpenDrop had it: our own self-signed certificate (`KEY_DIR`; OpenDrop's from
//! /root/.opendrop/keys is taken over, else `openssl` makes one), and any certificate accepted
//! from the other side, as Apple's devices do in "Everyone" mode. No Apple ID records.

pub mod archive;
pub mod http;
pub mod mdns;

use std::{
    fs,
    io::{self, BufReader, Read, Write},
    net::{IpAddr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV6, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use plist::{Dictionary, Value};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, ServerConfig, ServerConnection, SignatureScheme, StreamOwned,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
};

pub const KEY_DIR: &str = "/var/lib/titan-airdrop/keys";
const OLD_KEY_DIR: &str = "/root/.opendrop/keys";
pub const PORT: u16 = 8771;
/// what we take as a receiver: mixed types (0x08) and /Discover (0x80), OpenDrop's
const FLAGS: u32 = 0x08 | 0x80;
const SUPPORTS_DISCOVER: u32 = 0x80;

/// who we are, to the other side
#[derive(Clone)]
pub struct Config {
    pub iface: String,
    pub name: String,
    pub model: String,
    /// 12 hex digits, new each session (OpenDrop's service_id)
    pub id: String,
}

/// what happens, for the session (main.rs)
#[derive(Debug, Clone)]
pub enum Event {
    /// a receiver that answered /Discover
    Found { id: String, name: String, addr: Ipv6Addr, port: u16 },
    Accepted,
    Declined,
    Uploading,
    Sent,
    Failed(String),
    /// receiving: an upload started, ended (its files in the spool) or was cut short
    Receiving,
    Received,
    Incomplete,
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut v);
    }
    v
}

/// TITAN_AIRDROP_DEBUG=1: what the protocol does, on stderr (counts and errors, no names or
/// addresses)
pub fn debug(s: &str) {
    if std::env::var("TITAN_AIRDROP_DEBUG").is_ok_and(|v| v == "1") {
        static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let t = T0.get_or_init(std::time::Instant::now).elapsed().as_secs_f32();
        eprintln!("airdrop: {t:6.1}s {s}");
    }
}

pub fn random_id() -> String {
    random_bytes(6).iter().map(|b| format!("{b:02x}")).collect()
}

fn uuid() -> String {
    let mut b = random_bytes(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

// ---- the interface ----

pub fn ifindex(iface: &str) -> Option<u32> {
    let c = std::ffi::CString::new(iface).ok()?;
    let i = unsafe { libc::if_nametoindex(c.as_ptr()) };
    (i != 0).then_some(i)
}

/// the interface's link-local address (from /proc/net/if_inet6), once it's past duplicate
/// address detection (not tentative)
pub fn link_local(iface: &str) -> Option<Ipv6Addr> {
    let t = fs::read_to_string("/proc/net/if_inet6").ok()?;
    t.lines().find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 6 || f[5] != iface || f[3] != "20" {
            return None;
        }
        // IFA_F_TENTATIVE 0x40, IFA_F_DADFAILED 0x08
        let flags = u32::from_str_radix(f[4], 16).ok()?;
        if flags & 0x48 != 0 {
            return None;
        }
        let b: Vec<u8> = (0..16).filter_map(|i| u8::from_str_radix(f[0].get(i * 2..i * 2 + 2)?, 16).ok()).collect();
        let b: [u8; 16] = b.try_into().ok()?;
        Some(Ipv6Addr::from(b))
    })
}

fn host_name() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname").map(|h| h.trim().to_string()).ok().filter(|h| !h.is_empty()).unwrap_or_else(|| "titan".into())
}

// ---- keys and TLS ----

/// our certificate and key, made once (OpenDrop's taken over when there is one)
fn keys(name: &str) -> io::Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
    let dir = Path::new(KEY_DIR);
    let (cert, key) = (dir.join("certificate.pem"), dir.join("key.pem"));
    if !cert.exists() || !key.exists() {
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        let old = Path::new(OLD_KEY_DIR);
        if old.join("certificate.pem").exists() && old.join("key.pem").exists() {
            fs::copy(old.join("certificate.pem"), &cert)?;
            fs::copy(old.join("key.pem"), &key)?;
        } else {
            let st = std::process::Command::new("openssl")
                .args(["req", "-newkey", "rsa:2048", "-nodes", "-keyout", "key.pem", "-x509", "-days", "3650", "-out", "certificate.pem"])
                .args(["-subj", &format!("/CN={name}")])
                .current_dir(dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()?;
            if !st.success() {
                return Err(io::Error::other("openssl could not make a certificate"));
            }
        }
        fs::set_permissions(&key, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    }
    let certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_file_iter(&cert).map_err(|e| io::Error::other(format!("{}: {e}", cert.display())))?.filter_map(Result::ok).collect();
    let key = PrivateKeyDer::from_pem_file(&key).map_err(|e| io::Error::other(format!("{}: {e}", key.display())))?;
    Ok((certs, key))
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// any server certificate, as Apple's own AirDrop takes any in "Everyone" mode; the handshake's
/// signatures are still checked against it
#[derive(Debug)]
struct AnyCert(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn client_config(cfg: &Config) -> io::Result<Arc<ClientConfig>> {
    let (certs, key) = keys(&cfg.name)?;
    let p = provider();
    let c = ClientConfig::builder_with_provider(p.clone())
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert(p)))
        .with_client_auth_cert(certs, key)
        .map_err(io::Error::other)?;
    Ok(Arc::new(c))
}

fn server_config(cfg: &Config) -> io::Result<Arc<ServerConfig>> {
    let (certs, key) = keys(&cfg.name)?;
    let c = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(io::Error::other)?;
    Ok(Arc::new(c))
}

type ClientConn = BufReader<StreamOwned<ClientConnection, TcpStream>>;
type ServerConn = BufReader<StreamOwned<ServerConnection, TcpStream>>;

/// a TLS connection to a receiver at its link-local address on our interface
fn connect(cfg: &Config, tls: &Arc<ClientConfig>, addr: Ipv6Addr, port: u16, read_timeout: Duration) -> io::Result<(ClientConn, TcpStream)> {
    let scope = ifindex(&cfg.iface).ok_or_else(|| io::Error::other(format!("no {}", cfg.iface)))?;
    let sa = SocketAddr::V6(SocketAddrV6::new(addr, port, 0, scope));
    let tcp = TcpStream::connect_timeout(&sa, Duration::from_secs(10))?;
    tcp.set_read_timeout(Some(read_timeout))?;
    tcp.set_write_timeout(Some(Duration::from_secs(60)))?;
    tcp.set_nodelay(true)?;
    let handle = tcp.try_clone()?;
    let conn = ClientConnection::new(tls.clone(), ServerName::IpAddress(IpAddr::V6(addr).into())).map_err(io::Error::other)?;
    Ok((BufReader::new(StreamOwned::new(conn, tcp)), handle))
}

fn post_headers(len: Option<usize>) -> Vec<(&'static str, String)> {
    let mut h = vec![
        ("Content-Type", "application/octet-stream".to_string()),
        ("Connection", "keep-alive".into()),
        ("Accept", "*/*".into()),
        ("User-Agent", "AirDrop/1.0".into()),
        ("Accept-Language", "en-us".into()),
        ("Accept-Encoding", "br, gzip, deflate".into()),
    ];
    if let Some(n) = len {
        h.push(("Content-Length", n.to_string()));
    }
    h
}

fn binary(d: Dictionary) -> Vec<u8> {
    let mut v = Vec::new();
    let _ = plist::to_writer_binary(&mut v, &Value::Dictionary(d));
    v
}

/// a POST with a plist body; the status and the response's body
fn post(c: &mut ClientConn, host: &str, path: &str, body: &[u8]) -> io::Result<(u16, Vec<u8>)> {
    let mut h = post_headers(Some(body.len()));
    h.push(("Host", host.to_string()));
    let w = c.get_mut();
    http::write_head(w, &format!("POST {path} HTTP/1.1"), &h)?;
    w.write_all(body)?;
    w.flush()?;
    let head = http::read_head(c)?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "no answer"))?;
    let body = http::read_body(c, &head, 1 << 20)?;
    Ok((head.status(), body))
}

fn host_header(addr: Ipv6Addr, port: u16) -> String {
    format!("[{addr}]:{port}")
}

// ---- sending ----

/// browse for receivers until `stop`, /Discover each, and report those that answer
pub fn find(cfg: Config, stop: Arc<AtomicBool>, events: impl Fn(Event) + Send + Sync + 'static) -> io::Result<()> {
    let idx = ifindex(&cfg.iface).ok_or_else(|| io::Error::other(format!("no {}", cfg.iface)))?;
    let tls = client_config(&cfg)?;
    let events = Arc::new(events);
    debug(&format!("browsing on {} (index {idx})", cfg.iface));
    mdns::browse(idx, stop, |f| {
        debug(&format!("mDNS: a receiver, port {}, flags {:?}", f.port, f.flags));
        if f.flags.is_some_and(|fl| fl & SUPPORTS_DISCOVER == 0) {
            return;
        }
        let (cfg, tls, events) = (cfg.clone(), tls.clone(), events.clone());
        thread::spawn(move || {
            debug("/Discover: connecting");
            match discover(&cfg, &tls, f.addr, f.port) {
                Ok(Some(name)) => events(Event::Found { id: f.id, name, addr: f.addr, port: f.port }),
                Ok(None) => debug("/Discover: no name (not discoverable for us)"),
                Err(e) => debug(&format!("/Discover: {e}")),
            }
        });
    })
}

/// /Discover: the receiver's name when it will take files from us
fn discover(cfg: &Config, tls: &Arc<ClientConfig>, addr: Ipv6Addr, port: u16) -> io::Result<Option<String>> {
    let (mut c, _) = connect(cfg, tls, addr, port, Duration::from_secs(10))?;
    let (status, body) = post(&mut c, &host_header(addr, port), "/Discover", &binary(Dictionary::new()))?;
    if status != 200 {
        return Ok(None);
    }
    let v = Value::from_reader(io::Cursor::new(body)).map_err(io::Error::other)?;
    Ok(v.as_dictionary().and_then(|d| d.get("ReceiverComputerName")).and_then(Value::as_string).map(str::to_string))
}

/// the UTI a file goes as (OpenDrop read the file's magic with fleep; the name says as much)
fn uti(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "public.jpeg",
        "png" => "public.png",
        "gif" => "com.compuserve.gif",
        "heic" | "heif" => "public.heic",
        "jp2" => "public.jpeg-2000",
        "tif" | "tiff" => "public.tiff",
        "webp" | "bmp" => "public.image",
        "dng" | "cr2" | "nef" | "arw" => "public.camera-raw-image",
        "mp4" | "mov" | "m4v" | "mkv" | "webm" | "avi" => "public.video",
        "mp3" | "m4a" | "aac" | "wav" | "flac" | "ogg" | "opus" => "public.audio",
        "zip" => "public.zip-archive",
        "gz" | "tgz" => "org.gnu.gnu-zip-archive",
        "pdf" => "com.adobe.pdf",
        "txt" => "public.plain-text",
        _ => "public.content",
    }
}

/// a send in progress: shut its socket down to stop it (a stalled upload)
#[derive(Clone, Default)]
pub struct Abort(Arc<Mutex<Option<TcpStream>>>);

impl Abort {
    pub fn abort(&self) {
        if let Some(s) = self.0.lock().ok().and_then(|g| g.as_ref().and_then(|s| s.try_clone().ok())) {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

/// /Ask, then (accepted) /Upload of `files` to the receiver, on one connection; each step
/// reported
pub fn send(cfg: &Config, addr: Ipv6Addr, port: u16, files: &[PathBuf], abort: &Abort, events: &dyn Fn(Event)) {
    let r = (|| -> io::Result<()> {
        let tls = client_config(cfg)?;
        // the person has as long as they want to accept: the session's own timeout stops it
        let (mut c, handle) = connect(cfg, &tls, addr, port, Duration::from_secs(600))?;
        *abort.0.lock().unwrap() = Some(handle);
        let host = host_header(addr, port);
        let transfer = uuid();
        let mut d = Dictionary::new();
        d.insert("TransferID".into(), Value::Dictionary(Dictionary::from_iter([("id".to_string(), Value::String(transfer.clone()))])));
        d.insert("TransferType".into(), Value::Dictionary(Dictionary::from_iter([("files".to_string(), Value::Dictionary(Dictionary::new()))])));
        d.insert("SenderComputerName".into(), Value::String(cfg.name.clone()));
        d.insert("BundleID".into(), Value::String("com.apple.finder".into()));
        d.insert("SenderModelName".into(), Value::String(cfg.model.clone()));
        d.insert("SenderID".into(), Value::String(cfg.id.clone()));
        d.insert("ConvertMediaFormats".into(), Value::Boolean(false));
        let mut list = Vec::new();
        for f in files {
            let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
            let mut e = Dictionary::new();
            e.insert("FileName".into(), Value::String(name.clone()));
            e.insert("FileType".into(), Value::String(uti(f).into()));
            e.insert("FileBomPath".into(), Value::String(format!("./{name}")));
            e.insert("FileIsDirectory".into(), Value::Boolean(false));
            e.insert("FileSize".into(), Value::Integer(fs::metadata(f)?.len().into()));
            e.insert("ConvertMediaFormats".into(), Value::Integer(0.into()));
            list.push(Value::Dictionary(e));
        }
        d.insert("Files".into(), Value::Array(list));
        let (status, _) = post(&mut c, &host, "/Ask", &binary(d))?;
        if status != 200 {
            events(Event::Declined);
            return Ok(());
        }
        events(Event::Accepted);
        events(Event::Uploading);
        let mut h = post_headers(None);
        h[0].1 = "application/x-cpio".into();
        h.push(("Transfer-Encoding", "chunked".into()));
        h.push(("TransferID", transfer));
        h.push(("TotalBytes", "0".into()));
        h.push(("Host", host));
        {
            let w = c.get_mut();
            http::write_head(w, "POST /Upload HTTP/1.1", &h)?;
            // the archive goes out as it is made, a chunk per 64 KB
            let chunks = io::BufWriter::with_capacity(64 * 1024, http::ChunkWriter::new(&mut *w));
            let chunks = archive::write_cpio_gz(files, chunks)?;
            chunks.into_inner().map_err(|e| e.into_error())?.finish()?;
        }
        let head = http::read_head(&mut c)?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "no answer to the upload"))?;
        let _ = http::read_body(&mut c, &head, 1 << 20);
        if head.status() == 200 {
            events(Event::Sent);
        } else {
            events(Event::Failed(format!("the receiver answered {}", head.status())));
        }
        Ok(())
    })();
    *abort.0.lock().unwrap() = None;
    if let Err(e) = r {
        events(Event::Failed(e.to_string()));
    }
}

// ---- receiving ----

/// receive until `stop`: announce ourselves, serve HTTPS, put uploads into `spool`
pub fn receive(cfg: Config, spool: PathBuf, stop: Arc<AtomicBool>, events: impl Fn(Event) + Send + Sync + 'static) -> io::Result<()> {
    let idx = ifindex(&cfg.iface).ok_or_else(|| io::Error::other(format!("no {}", cfg.iface)))?;
    let addr = link_local(&cfg.iface).ok_or_else(|| io::Error::other(format!("{} has no IPv6 address", cfg.iface)))?;
    let tls = server_config(&cfg)?;
    let (listener, port) = match TcpListener::bind((Ipv6Addr::UNSPECIFIED, PORT)) {
        Ok(l) => (l, PORT),
        Err(_) => (TcpListener::bind((Ipv6Addr::UNSPECIFIED, PORT + 1))?, PORT + 1),
    };
    listener.set_nonblocking(true)?;
    let me = mdns::Instance { id: cfg.id.clone(), host: host_name(), port, addr, txt: vec![format!("flags={FLAGS}")] };
    let mstop = stop.clone();
    let responder = thread::spawn(move || mdns::respond(idx, me, mstop));
    let events: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(events);
    let cfg = Arc::new(cfg);
    let spool = Arc::new(spool);
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((tcp, _)) => {
                let (cfg, tls, spool, events) = (cfg.clone(), tls.clone(), spool.clone(), events.clone());
                thread::spawn(move || {
                    let _ = serve(tcp, &cfg, tls, &spool, &*events);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e),
        }
    }
    let _ = responder.join();
    Ok(())
}

/// one connection's requests (iOS keeps one open between /Discover, /Ask and /Upload)
fn serve(tcp: TcpStream, cfg: &Config, tls: Arc<ServerConfig>, spool: &Path, events: &(dyn Fn(Event) + Send + Sync)) -> io::Result<()> {
    tcp.set_nonblocking(false)?;
    tcp.set_read_timeout(Some(Duration::from_secs(120)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(60)))?;
    let conn = ServerConnection::new(tls).map_err(io::Error::other)?;
    let mut c = BufReader::with_capacity(64 * 1024, StreamOwned::new(conn, tcp));
    while let Some(head) = http::read_head(&mut c)? {
        let (method, path) = head.request();
        let (method, path) = (method.to_string(), path.to_string());
        match (method.as_str(), path.as_str()) {
            ("POST", "/Discover") => {
                http::read_body(&mut c, &head, 1 << 20)?;
                let mut d = Dictionary::new();
                // no codecs or containers offered: senders convert to the plain formats (JPEG)
                d.insert("ReceiverMediaCapabilities".into(), Value::Data(br#"{"Version": 1}"#.to_vec()));
                d.insert("ReceiverComputerName".into(), Value::String(cfg.name.clone()));
                d.insert("ReceiverModelName".into(), Value::String(cfg.model.clone()));
                http::respond(c.get_mut(), "200 OK", &binary(d), false)?;
            }
            ("POST", "/Ask") => {
                http::read_body(&mut c, &head, 4 << 20)?;
                let mut d = Dictionary::new();
                d.insert("ReceiverModelName".into(), Value::String(cfg.model.clone()));
                d.insert("ReceiverComputerName".into(), Value::String(cfg.name.clone()));
                http::respond(c.get_mut(), "200 OK", &binary(d), false)?;
            }
            ("POST", "/Upload") => {
                upload(&mut c, &head, spool, events)?;
                return Ok(());
            }
            ("GET" | "HEAD", _) => {
                let body: &[u8] = if method == "GET" { b"\n" } else { b"" };
                http::respond(c.get_mut(), "200 OK", body, false)?;
            }
            _ => {
                http::read_body(&mut c, &head, 1 << 20)?;
                http::respond(c.get_mut(), "400 Bad Request", b"", false)?;
            }
        }
    }
    Ok(())
}

fn upload(c: &mut ServerConn, head: &http::Head, spool: &Path, events: &(dyn Fn(Event) + Send + Sync)) -> io::Result<()> {
    let ct = head.get("content-type").unwrap_or("").to_ascii_lowercase();
    if ct != "application/x-cpio" && ct != "application/x-dvzip" {
        return http::respond(c.get_mut(), "406 Not Acceptable", b"", true);
    }
    if head.get("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
        http::write_head(c.get_mut(), "HTTP/1.1 100 Continue", &[("Content-Length", "0".into())])?;
        c.get_mut().flush()?;
    }
    if !head.chunked() {
        return http::respond(c.get_mut(), "400 Bad Request", b"", true);
    }
    events(Event::Receiving);
    let body = http::Chunked::new(c);
    let r = if ct == "application/x-dvzip" {
        archive::extract(archive::DvZip::new(body), spool)
    } else {
        archive::maybe_gunzip(body).and_then(|b| archive::extract(b, spool))
    };
    match r {
        Ok(_) => {
            events(Event::Received);
            http::respond(c.get_mut(), "200 OK", b"", true)
        }
        Err(_) => {
            events(Event::Incomplete);
            http::respond(c.get_mut(), "500 Internal Server Error", b"", true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_types() {
        let u = uuid();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert_eq!(random_id().len(), 12);
        assert_eq!(uti(Path::new("a/IMG_1.JPG")), "public.jpeg");
        assert_eq!(uti(Path::new("x.unknown")), "public.content");
    }

    #[test]
    fn plist_bodies() {
        let mut d = Dictionary::new();
        d.insert("ReceiverComputerName".into(), Value::String("Titan Pocket".into()));
        let b = binary(d);
        assert!(b.starts_with(b"bplist00"));
        let v = Value::from_reader(io::Cursor::new(b)).unwrap();
        assert_eq!(v.as_dictionary().unwrap().get("ReceiverComputerName").and_then(Value::as_string), Some("Titan Pocket"));
    }
}
