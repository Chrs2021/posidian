//! An SMTP submission client (RFC 5321, RFC 6409): EHLO, STARTTLS (RFC 3207), AUTH (PLAIN, LOGIN,
//! XOAUTH2), then MAIL FROM, RCPT TO for each recipient (Bcc included) and DATA with the dots
//! doubled.

use crate::net::{self, Auth, Conn, Error, Result, Security};

pub struct Session {
    conn: Conn,
    pub ext: Vec<String>,
}

/// a reply: its code and the text of its lines
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub code: u16,
    pub lines: Vec<String>,
}

impl Reply {
    pub fn text(&self) -> String {
        format!("{} {}", self.code, self.lines.join(" "))
    }
}

/// what the client says it is in EHLO: an address literal, which tells the server nothing
const HELO: &str = "[127.0.0.1]";

impl Session {
    pub fn connect(host: &str, port: u16, sec: Security, auth: &Auth) -> Result<Session> {
        let conn = Conn::connect(host, port, sec == Security::Tls, net::CONNECT)?;
        Self::start(conn, host, sec, auth)
    }

    pub fn start(conn: Conn, host: &str, sec: Security, auth: &Auth) -> Result<Session> {
        let mut s = Session { conn, ext: Vec::new() };
        let g = s.reply()?;
        if g.code != 220 {
            return Err(Error::Server(g.text()));
        }
        s.ehlo()?;
        if sec == Security::StartTls {
            if !s.has("STARTTLS") {
                return Err(Error::Server("this server offers no STARTTLS".into()));
            }
            s.expect("STARTTLS", 220)?;
            s.conn.start_tls(host)?;
            s.ehlo()?;
        }
        s.auth(auth)?;
        Ok(s)
    }

    fn reply(&mut self) -> Result<Reply> {
        let mut lines = Vec::new();
        loop {
            let l = String::from_utf8_lossy(&self.conn.read_line()?).into_owned();
            let code: u16 = l.get(..3).and_then(|c| c.parse().ok()).ok_or_else(|| Error::Protocol(l.clone()))?;
            let more = l.as_bytes().get(3) == Some(&b'-');
            lines.push(l.get(4..).unwrap_or("").to_string());
            if !more {
                return Ok(Reply { code, lines });
            }
        }
    }

    fn cmd(&mut self, line: &str) -> Result<Reply> {
        self.conn.send_line(line)?;
        self.reply()
    }

    fn expect(&mut self, line: &str, code: u16) -> Result<Reply> {
        let r = self.cmd(line)?;
        if r.code != code {
            return Err(Error::Server(r.text()));
        }
        Ok(r)
    }

    fn ehlo(&mut self) -> Result<()> {
        let r = self.expect(&format!("EHLO {HELO}"), 250)?;
        self.ext = r.lines.into_iter().skip(1).collect();
        Ok(())
    }

    pub fn has(&self, ext: &str) -> bool {
        self.ext.iter().any(|e| e.split_whitespace().next().is_some_and(|w| w.eq_ignore_ascii_case(ext)))
    }

    /// the AUTH mechanisms offered
    fn mechs(&self) -> Vec<String> {
        self.ext
            .iter()
            .filter(|e| e.to_ascii_uppercase().starts_with("AUTH"))
            .flat_map(|e| e.split([' ', '=']).skip(1).map(|m| m.to_ascii_uppercase()).collect::<Vec<_>>())
            .collect()
    }

    fn auth(&mut self, auth: &Auth) -> Result<()> {
        let mechs = self.mechs();
        let refused = |r: Reply| Error::Auth(r.text());
        match auth {
            Auth::OAuth { user, token } => {
                let mut r = self.cmd(&format!("AUTH XOAUTH2 {}", net::xoauth2(user, token)))?;
                if r.code == 334 {
                    // the reason, as a challenge: answer it empty
                    r = self.cmd("")?;
                }
                if r.code != 235 {
                    return Err(refused(r));
                }
            }
            Auth::Password { user, pass } => {
                if mechs.is_empty() {
                    // a server that takes mail without signing in (a test server, a relay)
                    return Ok(());
                }
                if mechs.iter().any(|m| m == "PLAIN") || !mechs.iter().any(|m| m == "LOGIN") {
                    let r = self.cmd(&format!("AUTH PLAIN {}", net::sasl_plain(user, pass)))?;
                    if r.code != 235 {
                        return Err(refused(r));
                    }
                } else {
                    let r = self.cmd("AUTH LOGIN")?;
                    if r.code != 334 {
                        return Err(refused(r));
                    }
                    let r = self.cmd(&net::b64(user.as_bytes()))?;
                    if r.code != 334 {
                        return Err(refused(r));
                    }
                    let r = self.cmd(&net::b64(pass.as_bytes()))?;
                    if r.code != 235 {
                        return Err(refused(r));
                    }
                }
            }
        }
        Ok(())
    }

    /// send a message (its RFC 5322 bytes) from one address to some
    pub fn send(&mut self, from: &str, to: &[String], msg: &[u8]) -> Result<()> {
        if to.is_empty() {
            return Err(Error::Other("no recipients".into()));
        }
        let eight = if self.has("8BITMIME") && msg.iter().any(|&b| b >= 0x80) { " BODY=8BITMIME" } else { "" };
        self.expect(&format!("MAIL FROM:<{from}>{eight}"), 250)?;
        for t in to {
            let r = self.cmd(&format!("RCPT TO:<{t}>"))?;
            if r.code != 250 && r.code != 251 {
                let _ = self.cmd("RSET");
                return Err(Error::Server(format!("{t}: {}", r.text())));
            }
        }
        self.expect("DATA", 354)?;
        self.conn.write_all(&dot_stuff(msg))?;
        let r = self.reply()?;
        if r.code != 250 {
            return Err(Error::Server(r.text()));
        }
        Ok(())
    }

    pub fn quit(mut self) {
        let _ = self.cmd("QUIT");
    }
}

/// the DATA: line ends made CRLF, a dot doubled at a line's start, the ending "."
pub fn dot_stuff(msg: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(msg.len() + 64);
    let mut start = true;
    let mut prev = 0u8;
    for &b in msg {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        if start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        start = b == b'\n';
        prev = b;
    }
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::testing::{conn, serve};

    fn s(x: &str) -> String {
        x.to_string()
    }

    #[test]
    fn stuffing() {
        assert_eq!(dot_stuff(b"a\n.b\r\n..c\nd"), b"a\r\n..b\r\n...c\r\nd\r\n.\r\n");
        assert_eq!(dot_stuff(b".\r\n"), b"..\r\n.\r\n");
    }

    #[test]
    fn send_with_plain() {
        let (port, h) = serve(vec![
            ("S", s("220 mx ready\r\n")),
            ("C", s("EHLO [127.0.0.1]")),
            ("S", s("250-mx\r\n250-8BITMIME\r\n250 AUTH LOGIN PLAIN\r\n")),
            ("C", s(&format!("AUTH PLAIN {}", net::sasl_plain("me", "pw")))),
            ("S", s("235 ok\r\n")),
            ("C", s("MAIL FROM:<me@example.com>")),
            ("S", s("250 ok\r\n")),
            ("C", s("RCPT TO:<a@example.com>")),
            ("S", s("250 ok\r\n")),
            ("C", s("RCPT TO:<b@example.com>")),
            ("S", s("250 ok\r\n")),
            ("C", s("DATA")),
            ("S", s("354 go\r\n")),
            ("C", s("Subject: x")),
            ("C", s("")),
            ("C", s("..leading dot")),
            ("C", s(".")),
            ("S", s("250 queued\r\n")),
            ("C", s("QUIT")),
            ("S", s("221 bye\r\n")),
        ]);
        let auth = Auth::Password { user: "me".into(), pass: "pw".into() };
        let mut ses = Session::start(conn(port), "127.0.0.1", Security::None, &auth).unwrap();
        ses.send("me@example.com", &[s("a@example.com"), s("b@example.com")], b"Subject: x\r\n\r\n.leading dot\r\n").unwrap();
        ses.quit();
        h.join().unwrap().unwrap();
    }

    #[test]
    fn auth_login_and_refused_recipient() {
        let (port, h) = serve(vec![
            ("S", s("220 ready\r\n")),
            ("C", s("EHLO")),
            ("S", s("250-hi\r\n250 AUTH=LOGIN\r\n")),
            ("C", s("AUTH LOGIN")),
            ("S", s("334 VXNlcm5hbWU6\r\n")),
            ("C", s(&net::b64(b"me"))),
            ("S", s("334 UGFzc3dvcmQ6\r\n")),
            ("C", s(&net::b64(b"pw"))),
            ("S", s("235 ok\r\n")),
            ("C", s("MAIL FROM:<me@x>")),
            ("S", s("250 ok\r\n")),
            ("C", s("RCPT TO:<nobody@x>")),
            ("S", s("550 5.1.1 no such user\r\n")),
            ("C", s("RSET")),
            ("S", s("250 ok\r\n")),
        ]);
        let auth = Auth::Password { user: "me".into(), pass: "pw".into() };
        let mut ses = Session::start(conn(port), "127.0.0.1", Security::None, &auth).unwrap();
        let e = ses.send("me@x", &[s("nobody@x")], b"x").err().unwrap();
        assert_eq!(e, Error::Server("nobody@x: 550 5.1.1 no such user".into()));
        h.join().unwrap().unwrap();
    }

    #[test]
    fn xoauth2_refused() {
        let (port, h) = serve(vec![
            ("S", s("220 smtp.gmail.com\r\n")),
            ("C", s("EHLO")),
            ("S", s("250-smtp.gmail.com\r\n250 AUTH LOGIN PLAIN XOAUTH2\r\n")),
            ("C", s("AUTH XOAUTH2 ")),
            ("S", s("334 eyJzdGF0dXMiOiI0MDAifQ==\r\n")),
            ("C", s("")),
            ("S", s("535-5.7.8 Username and Password not accepted.\r\n535 5.7.8 Learn more\r\n")),
        ]);
        let auth = Auth::OAuth { user: "me@gmail.com".into(), token: "t".into() };
        let e = Session::start(conn(port), "127.0.0.1", Security::None, &auth).err().unwrap();
        assert_eq!(e, Error::Auth("535 5.7.8 Username and Password not accepted. 5.7.8 Learn more".into()));
        h.join().unwrap().unwrap();
    }
}
