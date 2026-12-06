//! A mail server connection: TCP, TLS from the start (IMAPS 993, POP3S 995, SMTPS 465) or after
//! STARTTLS, or plain. TLS is rustls (ring) with the Mozilla roots built in; TITAN_MAIL_CA names
//! a PEM file of more roots (a test server's own CA). Reads are buffered by line, for the three
//! line protocols, with exact reads for IMAP's literals.

use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned, pki_types::ServerName};
use std::{
    io::{self, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::{Arc, OnceLock},
    time::Duration,
};

pub use titan_account::account::Security;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// no connection (DNS, refused, TLS, timeout, dropped): try again later
    Offline(String),
    /// the server refused the user name and password, or the token
    Auth(String),
    /// the server said no to a command
    Server(String),
    /// the server said something we don't follow
    Protocol(String),
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Offline(s) => write!(f, "No connection: {s}"),
            Error::Auth(s) => write!(f, "Sign-in refused: {s}"),
            Error::Server(s) => write!(f, "The server said: {s}"),
            Error::Protocol(s) => write!(f, "Unexpected answer: {s}"),
            Error::Other(s) => f.write_str(s),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Offline(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn tls_config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let mut roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        if let Ok(path) = std::env::var("TITAN_MAIL_CA") {
            use rustls::pki_types::{CertificateDer, pem::PemObject};
            match CertificateDer::pem_file_iter(&path) {
                Ok(certs) => {
                    for c in certs.flatten() {
                        let _ = roots.add(c);
                    }
                }
                Err(e) => eprintln!("titan-mail: TITAN_MAIL_CA {path}: {e}"),
            }
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Arc::new(cfg)
    })
    .clone()
}

enum Inner {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
    Gone,
}

pub struct Conn {
    inner: Inner,
    buf: Vec<u8>,
    pos: usize,
    /// what was sent and read, for tests (TITAN_MAIL_TRACE=1 prints it, secrets and all: never
    /// on a real account)
    trace: bool,
}

/// lines longer than this are an error (a broken or hostile server)
const MAX_LINE: usize = 1 << 20;

impl Conn {
    pub fn connect(host: &str, port: u16, tls: bool, timeout: Duration) -> Result<Conn> {
        let addrs: Vec<_> = (host, port).to_socket_addrs().map_err(|e| Error::Offline(format!("{host}: {e}")))?.collect();
        let mut last = Error::Offline(format!("{host}: no address"));
        let mut tcp = None;
        for a in addrs {
            match TcpStream::connect_timeout(&a, timeout) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) => last = Error::Offline(format!("{host}:{port}: {e}")),
            }
        }
        let tcp = tcp.ok_or(last)?;
        tcp.set_read_timeout(Some(Duration::from_secs(60)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(60)))?;
        let _ = tcp.set_nodelay(true);
        let trace = std::env::var("TITAN_MAIL_TRACE").is_ok_and(|v| v == "1");
        let mut c = Conn { inner: Inner::Plain(tcp), buf: Vec::new(), pos: 0, trace };
        if tls {
            c.start_tls(host)?;
        }
        Ok(c)
    }

    /// a connection over any stream already made (tests)
    pub fn from_tcp(tcp: TcpStream) -> Conn {
        Conn { inner: Inner::Plain(tcp), buf: Vec::new(), pos: 0, trace: false }
    }

    pub fn is_tls(&self) -> bool {
        matches!(self.inner, Inner::Tls(_))
    }

    /// TLS over what is now plain (STARTTLS, or the start of an implicit-TLS port)
    pub fn start_tls(&mut self, host: &str) -> Result<()> {
        if self.pos < self.buf.len() {
            // anything the server sent before the handshake could be an injection
            return Err(Error::Protocol("data before the TLS handshake".into()));
        }
        let Inner::Plain(tcp) = std::mem::replace(&mut self.inner, Inner::Gone) else {
            return Err(Error::Other("already TLS".into()));
        };
        let name = ServerName::try_from(host.to_string()).map_err(|e| Error::Other(format!("{host}: {e}")))?;
        let conn = ClientConnection::new(tls_config(), name).map_err(|e| Error::Offline(e.to_string()))?;
        let mut s = StreamOwned::new(conn, tcp);
        // finish the handshake now, so a bad certificate is named here
        while s.conn.is_handshaking() {
            s.conn.complete_io(&mut s.sock).map_err(|e| Error::Offline(format!("TLS: {e}")))?;
        }
        self.inner = Inner::Tls(Box::new(s));
        Ok(())
    }

    fn fill(&mut self) -> Result<()> {
        if self.pos > 0 && self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        let mut tmp = [0u8; 16384];
        let n = match &mut self.inner {
            Inner::Plain(s) => s.read(&mut tmp),
            Inner::Tls(s) => s.read(&mut tmp),
            Inner::Gone => return Err(Error::Offline("closed".into())),
        };
        let n = match n {
            Ok(n) => n,
            // rustls: the peer closed without close_notify
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => 0,
            Err(e) => return Err(e.into()),
        };
        if n == 0 {
            return Err(Error::Offline("the server closed the connection".into()));
        }
        self.buf.extend_from_slice(&tmp[..n]);
        Ok(())
    }

    /// one line, without its CRLF (a bare LF ends it too)
    pub fn read_line(&mut self) -> Result<Vec<u8>> {
        loop {
            if let Some(i) = self.buf[self.pos..].iter().position(|&b| b == b'\n') {
                let mut line = self.buf[self.pos..self.pos + i].to_vec();
                self.pos += i + 1;
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if self.trace {
                    eprintln!("S: {}", String::from_utf8_lossy(&line));
                }
                return Ok(line);
            }
            if self.buf.len() - self.pos > MAX_LINE {
                return Err(Error::Protocol("line too long".into()));
            }
            self.fill()?;
        }
    }

    pub fn read_exact(&mut self, n: usize) -> Result<Vec<u8>> {
        while self.buf.len() - self.pos < n {
            self.fill()?;
        }
        let v = self.buf[self.pos..self.pos + n].to_vec();
        self.pos += n;
        if self.trace {
            eprintln!("S: [{n} bytes]");
        }
        Ok(v)
    }

    pub fn write_all(&mut self, data: &[u8]) -> Result<()> {
        if self.trace {
            eprintln!("C: {}", String::from_utf8_lossy(data).trim_end());
        }
        let r = match &mut self.inner {
            Inner::Plain(s) => s.write_all(data).and_then(|_| s.flush()),
            Inner::Tls(s) => s.write_all(data).and_then(|_| s.flush()),
            Inner::Gone => return Err(Error::Offline("closed".into())),
        };
        r.map_err(Error::from)
    }

    /// a line and its CRLF
    pub fn send_line(&mut self, line: &str) -> Result<()> {
        let mut v = Vec::with_capacity(line.len() + 2);
        v.extend_from_slice(line.as_bytes());
        v.extend_from_slice(b"\r\n");
        self.write_all(&v)
    }
}

/// a timeout for connecting
pub const CONNECT: Duration = Duration::from_secs(20);

/// SASL's XOAUTH2 initial response (Google's): base64 of "user=U^Aauth=Bearer T^A^A"
pub fn xoauth2(user: &str, token: &str) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};
    STANDARD.encode(format!("user={user}\x01auth=Bearer {token}\x01\x01"))
}

/// SASL PLAIN: base64 of "\0user\0password"
pub fn sasl_plain(user: &str, pass: &str) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};
    STANDARD.encode(format!("\0{user}\0{pass}"))
}

pub fn b64(s: &[u8]) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};
    STANDARD.encode(s)
}

pub fn unb64(s: &str) -> Vec<u8> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    STANDARD.decode(s.trim()).unwrap_or_default()
}

/// how a client signs in: a password, or an OAuth 2.0 access token (XOAUTH2)
#[derive(Clone)]
pub enum Auth {
    Password { user: String, pass: String },
    OAuth { user: String, token: String },
}

impl std::fmt::Debug for Auth {
    // never the secret
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Auth::Password { user, .. } => write!(f, "Password({user})"),
            Auth::OAuth { user, .. } => write!(f, "OAuth({user})"),
        }
    }
}

#[cfg(test)]
pub mod testing {
    //! a scripted server: each step is ("C", what the client must send, a prefix) or ("S",
    //! what the server sends); the test fails if the client sends something else
    use super::*;
    use std::net::TcpListener;

    pub fn serve(script: Vec<(&'static str, String)>) -> (u16, std::thread::JoinHandle<std::result::Result<(), String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (s, _) = l.accept().map_err(|e| e.to_string())?;
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut c = Conn::from_tcp(s);
            for (who, text) in script {
                if who == "S" {
                    c.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
                } else {
                    let got = c.read_line().map_err(|e| format!("waiting for {text:?}: {e}"))?;
                    let got = String::from_utf8_lossy(&got).to_string();
                    if !got.starts_with(&text) {
                        return Err(format!("expected {text:?}, got {got:?}"));
                    }
                }
            }
            Ok(())
        });
        (port, h)
    }

    pub fn conn(port: u16) -> Conn {
        Conn::connect("127.0.0.1", port, false, CONNECT).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sasl_strings() {
        assert_eq!(xoauth2("someone@example.com", "ya29.tok"), "dXNlcj1zb21lb25lQGV4YW1wbGUuY29tAWF1dGg9QmVhcmVyIHlhMjkudG9rAQE=");
        assert_eq!(sasl_plain("u", "p"), "AHUAcA==");
        assert_eq!(format!("{:?}", Auth::Password { user: "u".into(), pass: "secret".into() }), "Password(u)");
    }

    #[test]
    fn lines_and_exact_reads() {
        let (port, h) = testing::serve(vec![("S", "one\r\ntwo\nthree{5}\r\nabcdefour\r\n".into())]);
        let mut c = testing::conn(port);
        assert_eq!(c.read_line().unwrap(), b"one");
        assert_eq!(c.read_line().unwrap(), b"two");
        assert_eq!(c.read_line().unwrap(), b"three{5}");
        assert_eq!(c.read_exact(5).unwrap(), b"abcde");
        assert_eq!(c.read_line().unwrap(), b"four");
        h.join().unwrap().unwrap();
        assert!(matches!(c.read_line(), Err(Error::Offline(_))));
    }
}
