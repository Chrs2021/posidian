//! The HTTP/1.1 AirDrop speaks, over TLS: POSTs with a Content-Length or a chunked body, keep-
//! alive, `Expect: 100-continue`. Just enough of it for /Discover, /Ask and /Upload both ways.

use std::io::{self, BufRead, Read, Write};

/// a request or response head: the first line and the headers (names lower-cased)
#[derive(Debug, Default)]
pub struct Head {
    pub line: String,
    pub headers: Vec<(String, String)>,
}

impl Head {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn chunked(&self) -> bool {
        self.get("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
    }

    pub fn length(&self) -> Option<u64> {
        self.get("content-length").and_then(|v| v.trim().parse().ok())
    }

    /// a response's status code
    pub fn status(&self) -> u16 {
        self.line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0)
    }

    /// a request's method and path
    pub fn request(&self) -> (&str, &str) {
        let mut w = self.line.split_whitespace();
        (w.next().unwrap_or(""), w.next().unwrap_or(""))
    }
}

fn read_line<R: BufRead>(r: &mut R) -> io::Result<String> {
    let mut v = Vec::new();
    r.take(8192).read_until(b'\n', &mut v)?;
    if v.is_empty() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the connection closed"));
    }
    Ok(String::from_utf8_lossy(&v).trim_end_matches(['\r', '\n']).to_string())
}

/// a head (an empty line ends it); None at a clean end of the connection
pub fn read_head<R: BufRead>(r: &mut R) -> io::Result<Option<Head>> {
    let line = match read_line(r) {
        Ok(l) => l,
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut h = Head { line, headers: Vec::new() };
    for _ in 0..100 {
        let l = read_line(r)?;
        if l.is_empty() {
            return Ok(Some(h));
        }
        if let Some((k, v)) = l.split_once(':') {
            h.headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "too many headers"))
}

/// a chunked body, as the bytes it carries
pub struct Chunked<'a, R: BufRead> {
    r: &'a mut R,
    left: u64,
    done: bool,
}

impl<'a, R: BufRead> Chunked<'a, R> {
    pub fn new(r: &'a mut R) -> Self {
        Chunked { r, left: 0, done: false }
    }
}

impl<R: BufRead> Read for Chunked<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        if self.left == 0 {
            let line = read_line(self.r)?;
            let size = line.split(';').next().unwrap_or("").trim();
            self.left = u64::from_str_radix(size, 16).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a bad chunk size"))?;
            if self.left == 0 {
                // trailers, up to the empty line
                while !read_line(self.r)?.is_empty() {}
                self.done = true;
                return Ok(0);
            }
        }
        let n = (out.len() as u64).min(self.left) as usize;
        let k = self.r.read(&mut out[..n])?;
        if k == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "a chunk cut short"));
        }
        self.left -= k as u64;
        if self.left == 0 {
            read_line(self.r)?; // the CRLF after the chunk
        }
        Ok(k)
    }
}

/// a body as the head says it comes (whole, up to `max` bytes)
pub fn read_body<R: BufRead>(r: &mut R, h: &Head, max: u64) -> io::Result<Vec<u8>> {
    let mut v = Vec::new();
    if h.chunked() {
        Chunked::new(r).take(max).read_to_end(&mut v)?;
    } else if let Some(n) = h.length() {
        if n > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "a body too large"));
        }
        r.take(n).read_to_end(&mut v)?;
        if (v.len() as u64) < n {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "a body cut short"));
        }
    }
    Ok(v)
}

/// writes a chunked body: a chunk per write (callers write in large pieces), and the last
/// (empty) chunk on `finish`
pub struct ChunkWriter<W: Write> {
    w: W,
}

impl<W: Write> ChunkWriter<W> {
    pub fn new(w: W) -> Self {
        ChunkWriter { w }
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.w.write_all(b"0\r\n\r\n")?;
        self.w.flush()?;
        Ok(self.w)
    }
}

impl<W: Write> Write for ChunkWriter<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        write!(self.w, "{:x}\r\n", b.len())?;
        self.w.write_all(b)?;
        self.w.write_all(b"\r\n")?;
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

/// a head written: the first line, the headers, the empty line
pub fn write_head<W: Write>(w: &mut W, line: &str, headers: &[(&str, String)]) -> io::Result<()> {
    let mut s = format!("{line}\r\n");
    for (k, v) in headers {
        s.push_str(&format!("{k}: {v}\r\n"));
    }
    s.push_str("\r\n");
    w.write_all(s.as_bytes())
}

/// a response with a body (or none)
pub fn respond<W: Write>(w: &mut W, status: &str, body: &[u8], close: bool) -> io::Result<()> {
    let mut headers = vec![("Content-Length", body.len().to_string())];
    if close {
        headers.push(("Connection", "close".into()));
    }
    write_head(w, &format!("HTTP/1.1 {status}"), &headers)?;
    w.write_all(body)?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunked_both_ways() {
        let mut out = Vec::new();
        {
            let mut c = ChunkWriter::new(&mut out);
            c.write_all(b"hello ").unwrap();
            c.write_all(b"airdrop").unwrap();
            c.finish().unwrap();
        }
        assert_eq!(out, b"6\r\nhello \r\n7\r\nairdrop\r\n0\r\n\r\n");
        let mut msg = b"POST /Ask HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        msg.extend_from_slice(&out);
        msg.extend_from_slice(b"GET / HTTP/1.1\r\n\r\n");
        let mut r = io::BufReader::new(&msg[..]);
        let h = read_head(&mut r).unwrap().unwrap();
        assert_eq!(h.request(), ("POST", "/Ask"));
        assert!(h.chunked());
        assert_eq!(read_body(&mut r, &h, 1000).unwrap(), b"hello airdrop");
        // the next request on the same connection starts right after
        let h = read_head(&mut r).unwrap().unwrap();
        assert_eq!(h.request(), ("GET", "/"));
        assert!(read_head(&mut r).unwrap().is_none());
    }

    #[test]
    fn content_length() {
        let msg = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcd";
        let mut r = io::BufReader::new(&msg[..]);
        let h = read_head(&mut r).unwrap().unwrap();
        assert_eq!(h.status(), 200);
        assert_eq!(read_body(&mut r, &h, 10).unwrap(), b"abc");
    }
}
