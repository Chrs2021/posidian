//! A POP3 client (RFC 1939): USER/PASS or AUTH XOAUTH2 (Gmail's POP), STLS (RFC 2595), UIDL,
//! LIST, TOP (headers only) and RETR, DELE. Multi-line answers end with a lone "." and have
//! their leading dots doubled; both are undone here.

use crate::net::{self, Auth, Conn, Error, Result, Security};

pub struct Session {
    conn: Conn,
}

fn ok(line: &[u8]) -> bool {
    line.starts_with(b"+OK")
}

fn reason(line: &[u8]) -> String {
    let t = String::from_utf8_lossy(line);
    t.trim_start_matches("-ERR").trim().to_string()
}

impl Session {
    pub fn connect(host: &str, port: u16, sec: Security, auth: &Auth) -> Result<Session> {
        let conn = Conn::connect(host, port, sec == Security::Tls, net::CONNECT)?;
        Self::start(conn, host, sec, auth)
    }

    pub fn start(conn: Conn, host: &str, sec: Security, auth: &Auth) -> Result<Session> {
        let mut s = Session { conn };
        let greet = s.conn.read_line()?;
        if !ok(&greet) {
            return Err(Error::Protocol(format!("greeting: {}", String::from_utf8_lossy(&greet))));
        }
        if sec == Security::StartTls {
            s.simple("STLS").map_err(|_| Error::Server("this server offers no STLS".into()))?;
            s.conn.start_tls(host)?;
        }
        let as_auth = |e: Error| match e {
            Error::Server(m) => Error::Auth(m),
            e => e,
        };
        match auth {
            Auth::Password { user, pass } => {
                s.simple(&format!("USER {user}")).map_err(as_auth)?;
                s.simple(&format!("PASS {pass}")).map_err(as_auth)?;
            }
            Auth::OAuth { user, token } => {
                s.conn.send_line(&format!("AUTH XOAUTH2 {}", net::xoauth2(user, token)))?;
                let mut l = s.conn.read_line()?;
                if l.starts_with(b"+ ") || l == b"+" {
                    // the reason, as a challenge: answer it empty
                    s.conn.send_line("")?;
                    l = s.conn.read_line()?;
                }
                if !ok(&l) {
                    return Err(Error::Auth(reason(&l)));
                }
            }
        }
        Ok(s)
    }

    /// a one-line command: its "+OK" line's text
    fn simple(&mut self, cmd: &str) -> Result<String> {
        self.conn.send_line(cmd)?;
        let l = self.conn.read_line()?;
        if ok(&l) { Ok(String::from_utf8_lossy(&l[3..]).trim().to_string()) } else { Err(Error::Server(reason(&l))) }
    }

    /// a multi-line command: its lines, unstuffed
    fn multi(&mut self, cmd: &str) -> Result<Vec<Vec<u8>>> {
        self.simple(cmd)?;
        let mut out = Vec::new();
        loop {
            let l = self.conn.read_line()?;
            if l == b"." {
                return Ok(out);
            }
            out.push(if l.starts_with(b"..") { l[1..].to_vec() } else { l });
        }
    }

    /// (number, unique id) of every message, oldest first
    pub fn uidl(&mut self) -> Result<Vec<(u32, String)>> {
        Ok(self
            .multi("UIDL")?
            .iter()
            .filter_map(|l| {
                let t = String::from_utf8_lossy(l);
                let mut w = t.split_whitespace();
                Some((w.next()?.parse().ok()?, w.next()?.to_string()))
            })
            .collect())
    }

    /// (number, size) of every message
    pub fn list(&mut self) -> Result<Vec<(u32, u64)>> {
        Ok(self
            .multi("LIST")?
            .iter()
            .filter_map(|l| {
                let t = String::from_utf8_lossy(l);
                let mut w = t.split_whitespace();
                Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
            })
            .collect())
    }

    fn joined(lines: Vec<Vec<u8>>) -> Vec<u8> {
        let mut v = Vec::new();
        for l in lines {
            v.extend(l);
            v.extend_from_slice(b"\r\n");
        }
        v
    }

    /// a message's header (TOP n 0)
    pub fn top(&mut self, n: u32) -> Result<Vec<u8>> {
        Ok(Self::joined(self.multi(&format!("TOP {n} 0"))?))
    }

    pub fn retr(&mut self, n: u32) -> Result<Vec<u8>> {
        Ok(Self::joined(self.multi(&format!("RETR {n}"))?))
    }

    /// marked for deletion; deleted when the session ends with QUIT
    pub fn dele(&mut self, n: u32) -> Result<()> {
        self.simple(&format!("DELE {n}")).map(|_| ())
    }

    /// end the session (and delete what was marked)
    pub fn quit(mut self) -> Result<()> {
        self.simple("QUIT").map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::testing::{conn, serve};

    fn s(x: &str) -> String {
        x.to_string()
    }

    #[test]
    fn session() {
        let (port, h) = serve(vec![
            ("S", s("+OK POP3 ready\r\n")),
            ("C", s("USER me")),
            ("S", s("+OK\r\n")),
            ("C", s("PASS secret")),
            ("S", s("+OK 2 messages\r\n")),
            ("C", s("UIDL")),
            ("S", s("+OK\r\n1 aaa\r\n2 bbb\r\n.\r\n")),
            ("C", s("LIST")),
            ("S", s("+OK\r\n1 120\r\n2 300\r\n.\r\n")),
            ("C", s("TOP 2 0")),
            ("S", s("+OK\r\nSubject: Hi\r\nFrom: b@example.com\r\n\r\n.\r\n")),
            ("C", s("RETR 2")),
            // a line starting with a dot comes doubled
            ("S", s("+OK\r\nSubject: Hi\r\n\r\n..dot\r\nend\r\n.\r\n")),
            ("C", s("DELE 1")),
            ("S", s("+OK\r\n")),
            ("C", s("QUIT")),
            ("S", s("+OK bye\r\n")),
        ]);
        let auth = Auth::Password { user: "me".into(), pass: "secret".into() };
        let mut p = Session::start(conn(port), "127.0.0.1", Security::None, &auth).unwrap();
        assert_eq!(p.uidl().unwrap(), vec![(1, s("aaa")), (2, s("bbb"))]);
        assert_eq!(p.list().unwrap(), vec![(1, 120), (2, 300)]);
        assert_eq!(p.top(2).unwrap(), b"Subject: Hi\r\nFrom: b@example.com\r\n\r\n");
        assert_eq!(p.retr(2).unwrap(), b"Subject: Hi\r\n\r\n.dot\r\nend\r\n");
        p.dele(1).unwrap();
        p.quit().unwrap();
        h.join().unwrap().unwrap();
    }

    #[test]
    fn refused() {
        let (port, h) = serve(vec![("S", s("+OK\r\n")), ("C", s("USER me")), ("S", s("+OK\r\n")), ("C", s("PASS bad")), ("S", s("-ERR [AUTH] Authentication failed.\r\n"))]);
        let auth = Auth::Password { user: "me".into(), pass: "bad".into() };
        let e = Session::start(conn(port), "127.0.0.1", Security::None, &auth).err().unwrap();
        assert_eq!(e, Error::Auth("[AUTH] Authentication failed.".into()));
        h.join().unwrap().unwrap();
    }

    #[test]
    fn xoauth2() {
        let (port, h) = serve(vec![("S", s("+OK Gpop ready\r\n")), ("C", s(&format!("AUTH XOAUTH2 {}", net::xoauth2("me@gmail.com", "t")))), ("S", s("+OK Welcome.\r\n"))]);
        let auth = Auth::OAuth { user: "me@gmail.com".into(), token: "t".into() };
        assert!(Session::start(conn(port), "127.0.0.1", Security::None, &auth).is_ok());
        h.join().unwrap().unwrap();
    }
}
