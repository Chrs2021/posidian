//! The bridge between the app and its player (MusicKit JS in Chromium): a small HTTP server on
//! 127.0.0.1 that serves the player's page and carries messages both ways.
//!
//! - GET  /KEY/player.html  the page (and its ?signin mode)
//! - GET  /KEY/cmd          a long poll: the commands queued for the page, a JSON array, as
//!                          soon as there are any (an empty one after POLL_S)
//! - POST /KEY/up           a message from the page, JSON
//! - GET  /callback         where Spotify's sign-in comes back (spotify.rs): passed on as
//!                          {"type": "callback", "query": …}; the state in it is checked there
//!
//! KEY is a random path segment made at each start, so other local programs can't drive the
//! player (the port alone would do). Each connection gets a thread; there are few.

use serde_json::Value;
use std::{
    collections::VecDeque,
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

const POLL_S: u64 = 20;
/// a message from the page is at most this long (a page of search results)
const MAX_BODY: usize = 8 << 20;

type Page = dyn Fn(&str) -> Option<(&'static str, Vec<u8>)> + Send + Sync;
type Up = dyn Fn(Value) + Send + Sync;

struct Shared {
    out: Mutex<VecDeque<Value>>,
    cv: Condvar,
    key: String,
    page: Box<Page>,
    up: Box<Up>,
}

#[derive(Clone)]
pub struct Bridge {
    shared: Arc<Shared>,
    pub port: u16,
}

fn random_key() -> String {
    let mut b = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Bridge {
    /// serve: page(name) gives a file (its type, its bytes), up(message) takes what the page
    /// sends; both run on the server's threads
    pub fn start<P, U>(page: P, up: U) -> io::Result<Bridge>
    where
        P: Fn(&str) -> Option<(&'static str, Vec<u8>)> + Send + Sync + 'static,
        U: Fn(Value) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared { out: Mutex::new(VecDeque::new()), cv: Condvar::new(), key: random_key(), page: Box::new(page), up: Box::new(up) });
        let s = shared.clone();
        std::thread::Builder::new().name("bridge".into()).spawn(move || {
            for conn in listener.incoming().flatten() {
                let s = s.clone();
                let _ = std::thread::Builder::new().name("bridge-conn".into()).spawn(move || {
                    let _ = serve(&s, conn);
                });
            }
        })?;
        Ok(Bridge { shared, port })
    }

    pub fn url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{}/{name}", self.port, self.shared.key)
    }

    /// queue a command for the page
    pub fn send(&self, cmd: Value) {
        self.shared.out.lock().unwrap().push_back(cmd);
        self.shared.cv.notify_all();
    }

    /// drop what the page hasn't taken (a new player starts clean)
    pub fn clear(&self) {
        self.shared.out.lock().unwrap().clear();
    }
}

fn respond(mut conn: &TcpStream, status: &str, ctype: &str, body: &[u8]) -> io::Result<()> {
    write!(conn, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len())?;
    conn.write_all(body)
}

/// whether the other end has closed the connection
fn gone(conn: &TcpStream) -> bool {
    if conn.set_nonblocking(true).is_err() {
        return true;
    }
    let r = conn.peek(&mut [0u8; 1]);
    let _ = conn.set_nonblocking(false);
    match r {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => e.kind() != io::ErrorKind::WouldBlock,
    }
}

fn serve(s: &Shared, conn: TcpStream) -> io::Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut r = BufReader::new(&conn);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let mut len = 0usize;
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    let path = target.split('?').next().unwrap_or("");
    if method == "GET" && path == "/callback" {
        let query = target.split_once('?').map(|(_, q)| q).unwrap_or("").to_string();
        respond(
            &conn,
            "200 OK",
            "text/html; charset=utf-8",
            b"<!doctype html><meta name=viewport content='width=device-width'><title>Music</title>\
              <body style='font:22px sans-serif;padding:24px;background:#10204A;color:#fff'>\
              <p>Signed in. You can go back to Music.</p>",
        )?;
        (s.up)(serde_json::json!({ "type": "callback", "query": query }));
        return Ok(());
    }
    let Some(name) = path.strip_prefix('/').and_then(|p| p.strip_prefix(s.key.as_str())).and_then(|p| p.strip_prefix('/')) else {
        return respond(&conn, "404 Not Found", "text/plain", b"not found");
    };
    match (method, name) {
        ("GET", "cmd") => {
            // wait a second at a time, and give up when the page has gone (a stopped player's
            // poll mustn't take the next player's commands)
            let mut q = s.out.lock().unwrap();
            for _ in 0..POLL_S {
                if !q.is_empty() || gone(&conn) {
                    break;
                }
                q = s.cv.wait_timeout(q, Duration::from_secs(1)).unwrap().0;
            }
            if gone(&conn) {
                return Ok(());
            }
            let cmds: Vec<Value> = q.drain(..).collect();
            drop(q);
            respond(&conn, "200 OK", "application/json", Value::Array(cmds).to_string().as_bytes())
        }
        ("POST", "up") => {
            if len > MAX_BODY {
                return respond(&conn, "413 Payload Too Large", "text/plain", b"too large");
            }
            let mut body = vec![0u8; len];
            r.read_exact(&mut body)?;
            respond(&conn, "204 No Content", "text/plain", b"")?;
            if let Ok(v) = serde_json::from_slice::<Value>(&body) {
                (s.up)(v);
            }
            Ok(())
        }
        ("GET", name) => match (s.page)(name) {
            Some((ctype, body)) => respond(&conn, "200 OK", ctype, &body),
            None => respond(&conn, "404 Not Found", "text/plain", b"not found"),
        },
        _ => respond(&conn, "405 Method Not Allowed", "text/plain", b"no"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn request(port: u16, req: &str) -> String {
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.write_all(req.as_bytes()).unwrap();
        let mut s = String::new();
        c.read_to_string(&mut s).unwrap();
        s
    }

    #[test]
    fn round_trip() {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let b = Bridge::start(|n| (n == "player.html").then(|| ("text/html", b"<p>hi".to_vec())), move |v| tx.lock().unwrap().send(v).unwrap()).unwrap();
        let path = b.url("player.html").split_once(&format!("{}", b.port)).unwrap().1.to_string();
        let r = request(b.port, &format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n"));
        assert!(r.starts_with("HTTP/1.1 200") && r.ends_with("<p>hi"), "{r}");
        // a wrong key finds nothing
        let r = request(b.port, "GET /nokey/player.html HTTP/1.1\r\n\r\n");
        assert!(r.starts_with("HTTP/1.1 404"));
        // a command reaches a waiting poll
        let cmd_path = path.replace("player.html", "cmd");
        let port = b.port;
        let poll = std::thread::spawn(move || request(port, &format!("GET {cmd_path} HTTP/1.1\r\n\r\n")));
        std::thread::sleep(Duration::from_millis(200));
        b.send(serde_json::json!({"op": "pause"}));
        let r = poll.join().unwrap();
        assert!(r.ends_with(r#"[{"op":"pause"}]"#), "{r}");
        // a message from the page arrives
        let body = r#"{"type":"ready"}"#;
        let up = path.replace("player.html", "up");
        let r = request(b.port, &format!("POST {up} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        assert!(r.starts_with("HTTP/1.1 204"));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap()["type"], "ready");
    }
}
