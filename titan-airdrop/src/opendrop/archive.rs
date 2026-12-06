//! What AirDrop's uploads carry: a cpio archive of the files. Sending, OpenDrop wrote it with
//! libarchive's "cpio" (POSIX odc, `070707`) through gzip, as `application/x-cpio`; iOS sends
//! `application/x-cpio` (gzipped or not) or, newer, `application/x-dvzip`: the same archive cut
//! into blocks, each a 4-byte big-endian length and a zlib stream (the length's top bit set: the
//! block stored as it is, for what zlib can't shrink, photos). Received archives may be odc or
//! "newc" (`070701`, `070702`); only regular files and directories are written, under the
//! folder given, and no name may climb out of it.

use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
};

use flate2::{Compression, write::GzEncoder};

// ---- writing ----

/// an odc header field: `width` octal digits
fn octal(out: &mut Vec<u8>, v: u64, width: usize) {
    let s = format!("{:0width$o}", v, width = width);
    out.extend_from_slice(&s.as_bytes()[s.len().saturating_sub(width)..]);
}

fn odc_header(name: &str, mode: u32, size: u64, mtime: u64, ino: u64) -> Vec<u8> {
    let mut h = b"070707".to_vec();
    octal(&mut h, 0, 6); // dev
    octal(&mut h, ino, 6);
    octal(&mut h, mode as u64, 6);
    octal(&mut h, 0, 6); // uid
    octal(&mut h, 0, 6); // gid
    octal(&mut h, 1, 6); // nlink
    octal(&mut h, 0, 6); // rdev
    octal(&mut h, mtime, 11);
    octal(&mut h, name.len() as u64 + 1, 6);
    octal(&mut h, size, 11);
    h.extend_from_slice(name.as_bytes());
    h.push(0);
    h
}

/// `files` (paths on disk) as a gzipped odc archive, each stored as `./NAME`, into `out`
pub fn write_cpio_gz<W: Write>(files: &[PathBuf], out: W) -> io::Result<W> {
    let mut gz = GzEncoder::new(out, Compression::fast());
    for (i, f) in files.iter().enumerate() {
        let meta = fs::metadata(f)?;
        let name = format!("./{}", f.file_name().and_then(|n| n.to_str()).unwrap_or("file"));
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
        gz.write_all(&odc_header(&name, 0o100644, meta.len(), mtime, i as u64 + 1))?;
        let mut src = fs::File::open(f)?;
        let n = io::copy(&mut src, &mut gz)?;
        if n != meta.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the file changed while it was sent"));
        }
    }
    gz.write_all(&odc_header("TRAILER!!!", 0, 0, 0, 0))?;
    gz.finish()
}

// ---- reading ----

/// iOS's dvzip blocks as the archive's bytes
pub struct DvZip<R: Read> {
    src: R,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl<R: Read> DvZip<R> {
    pub fn new(src: R) -> Self {
        DvZip { src, buf: Vec::new(), pos: 0, eof: false }
    }
}

fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

impl<R: Read> Read for DvZip<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.buf.len() && !self.eof {
            let mut hdr = [0u8; 4];
            if read_full(&mut self.src, &mut hdr)? < 4 {
                self.eof = true;
                break;
            }
            let n = u32::from_be_bytes(hdr);
            let mut block = vec![0u8; (n & 0x7fff_ffff) as usize];
            if read_full(&mut self.src, &mut block)? < block.len() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "a dvzip block cut short"));
            }
            self.buf = if n & 0x8000_0000 != 0 {
                block
            } else {
                let mut d = Vec::new();
                flate2::read::ZlibDecoder::new(&block[..]).read_to_end(&mut d)?;
                d
            };
            self.pos = 0;
        }
        let k = (self.buf.len() - self.pos).min(out.len());
        out[..k].copy_from_slice(&self.buf[self.pos..self.pos + k]);
        self.pos += k;
        Ok(k)
    }
}

/// a stream that may be gzipped (an x-cpio upload): gunzipped when it starts as gzip does
pub fn maybe_gunzip<'a, R: Read + 'a>(r: R) -> io::Result<Box<dyn Read + 'a>> {
    let mut b = BufReader::new(r);
    let head = b.fill_buf()?;
    if head.len() >= 2 && head[0] == 0x1f && head[1] == 0x8b {
        Ok(Box::new(flate2::bufread::MultiGzDecoder::new(b)))
    } else {
        Ok(Box::new(b))
    }
}

/// a name from the archive as a path under `dir`, or None when it would leave it
fn safe_path(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut p = dir.to_path_buf();
    let mut any = false;
    for c in Path::new(name).components() {
        match c {
            Component::Normal(s) => {
                p.push(s);
                any = true;
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    any.then_some(p)
}

fn parse_octal(b: &[u8]) -> io::Result<u64> {
    let s = std::str::from_utf8(b).map_err(|_| bad("a cpio header field"))?;
    u64::from_str_radix(s, 8).map_err(|_| bad("a cpio header field"))
}

fn parse_hex(b: &[u8]) -> io::Result<u64> {
    let s = std::str::from_utf8(b).map_err(|_| bad("a cpio header field"))?;
    u64::from_str_radix(s, 16).map_err(|_| bad("a cpio header field"))
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("not an archive: {what}"))
}

fn skip<R: Read>(r: &mut R, n: u64) -> io::Result<()> {
    let k = io::copy(&mut r.take(n), &mut io::sink())?;
    if k < n { Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the archive ends early")) } else { Ok(()) }
}

/// the archive's regular files and directories written under `dir`; the files written, in
/// order. A read error after some files leaves those in place
pub fn extract<R: Read>(mut r: R, dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut written = Vec::new();
    loop {
        let mut magic = [0u8; 6];
        if read_full(&mut r, &mut magic)? < 6 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the archive ends early"));
        }
        let (mode, namesize, filesize, newc) = match &magic {
            b"070707" => {
                let mut h = [0u8; 70];
                if read_full(&mut r, &mut h)? < 70 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the archive ends early"));
                }
                (parse_octal(&h[12..18])?, parse_octal(&h[53..59])?, parse_octal(&h[59..70])?, false)
            }
            b"070701" | b"070702" => {
                let mut h = [0u8; 104];
                if read_full(&mut r, &mut h)? < 104 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the archive ends early"));
                }
                (parse_hex(&h[8..16])?, parse_hex(&h[88..96])?, parse_hex(&h[48..56])?, true)
            }
            _ => return Err(bad("unknown cpio format")),
        };
        let mut name = vec![0u8; namesize as usize];
        if read_full(&mut r, &mut name)? < name.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the archive ends early"));
        }
        if newc {
            // header (110) + name, padded to 4
            skip(&mut r, ((4 - (110 + namesize) % 4) % 4) as u64)?;
        }
        let name = String::from_utf8_lossy(name.strip_suffix(&[0]).unwrap_or(&name)).to_string();
        if name == "TRAILER!!!" {
            return Ok(written);
        }
        let pad = if newc { (4 - filesize % 4) % 4 } else { 0 };
        let kind = mode & 0o170000;
        match safe_path(dir, &name) {
            Some(p) if kind == 0o040000 => {
                fs::create_dir_all(&p)?;
                skip(&mut r, filesize)?;
            }
            Some(p) if kind == 0o100000 => {
                if let Some(parent) = p.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut f = fs::File::create(&p)?;
                let n = io::copy(&mut (&mut r).take(filesize), &mut f)?;
                if n < filesize {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "a file in the archive is cut short"));
                }
                written.push(p);
            }
            // links, devices, names that would leave the folder: skipped
            _ => skip(&mut r, filesize)?,
        }
        skip(&mut r, pad)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("titan-airdrop-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn round_trip_odc_gz() {
        let d = tmp("rt");
        let a = d.join("hello.txt");
        let b = d.join("bytes.bin");
        fs::write(&a, b"hello airdrop\n").unwrap();
        let data: Vec<u8> = (0..70000u32).map(|i| (i * 7) as u8).collect();
        fs::write(&b, &data).unwrap();
        let gz = write_cpio_gz(&[a, b], Vec::new()).unwrap();
        let out = d.join("out");
        fs::create_dir_all(&out).unwrap();
        let got = extract(maybe_gunzip(&gz[..]).unwrap(), &out).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(fs::read(out.join("hello.txt")).unwrap(), b"hello airdrop\n");
        assert_eq!(fs::read(out.join("bytes.bin")).unwrap(), data);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn newc_dvzip_and_escapes() {
        // a newc archive (as iOS may send) in dvzip blocks: one zlib, one stored
        let mut ar = Vec::new();
        let mut entry = |name: &str, mode: u32, data: &[u8]| {
            let h = format!(
                "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
                1, mode, 0, 0, 1, 0, data.len(), 0, 0, 0, 0, name.len() + 1, 0
            );
            ar.extend_from_slice(h.as_bytes());
            ar.extend_from_slice(name.as_bytes());
            ar.push(0);
            while ar.len() % 4 != 0 {
                ar.push(0);
            }
            ar.extend_from_slice(data);
            while ar.len() % 4 != 0 {
                ar.push(0);
            }
        };
        entry("./Photo.JPG", 0o100644, b"jpeg bytes");
        entry("../escape.txt", 0o100644, b"no");
        entry("/abs.txt", 0o100644, b"no");
        entry("./link", 0o120777, b"target");
        entry("TRAILER!!!", 0, b"");
        let (a, b) = ar.split_at(ar.len() / 2);
        let mut dv = Vec::new();
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(a).unwrap();
        let z = z.finish().unwrap();
        dv.extend_from_slice(&(z.len() as u32).to_be_bytes());
        dv.extend_from_slice(&z);
        dv.extend_from_slice(&(b.len() as u32 | 0x8000_0000).to_be_bytes());
        dv.extend_from_slice(b);
        let d = tmp("dv");
        let got = extract(DvZip::new(&dv[..]), &d).unwrap();
        assert_eq!(got, vec![d.join("Photo.JPG")]);
        assert_eq!(fs::read(d.join("Photo.JPG")).unwrap(), b"jpeg bytes");
        assert!(!d.join("link").exists());
        let _ = fs::remove_dir_all(&d);
    }
}
