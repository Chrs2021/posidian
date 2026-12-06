//! titan-mdd: the modem daemon on /dev/titan-modem (the titan_modem driver), as
//! tools/modem/mdd.py (docs/modem.md). It answers the modem's RPC requests as the vendor
//! kernel's port_rpc.c does, serves its file requests from a directory (FS_ROOT: the RAM copy
//! of the phone's NVRAM that nvcopy.sh makes; the partitions are never written), hands the AT
//! channel to the driver's WWAN port once the modem's AT layer is up (AT_PORT=1), and turns
//! the modem's speech on and off for calls (SIGUSR1, SIGUSR2).
//!
//!     titan-mdd [seconds, 0: until stopped]
//!
//! Environment, as mdd.py's: FS_ROOT, NV_QUIET=1 (no file contents in the log), AT_PORT=1,
//! AT_INIT="CMD;CMD" (sent before the hand-over), SPH_PARAM (the speech parameters file),
//! SPH_RATE, SPH_AFTER_ON="2f03:0,2f00:0", FS_COUNTS="0x100e=2", FS_LOG_EACH, PKT_LOG,
//! MAX_PKTS; MDD_FD (an open descriptor instead of the device: replay tests); IMC_SOCK (a
//! Unix socket path: the modem's IMS controller channel, ccci_imsc, for titan-ims, see
//! below). mdd.py's bring-up extras (SPH_TEST loopback, AT_CMDS) stay in the Python one.
//!
//! IMC_SOCK: the modem's IMS controller (IMC) talks to the AP's IMS stack on CCCI channels
//! 54 (up) and 55 (down), as Android's volte_imcb does on /dev/ccci_imsc. One client at a
//! time (a new one replaces it); each packet's payload goes both ways as a 32-bit
//! little-endian length and the bytes, the CCCI header added and removed here. Packets
//! from the modem with no client are dropped.
//!
//! The file service's operation numbers, structures and reply shapes follow FirmWire's
//! MediaTek FSD emulation (Team FirmWire, BSD-3-Clause), checked against what this modem asks
//! and asserts.
use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

const CCCI_CONTROL_RX: u16 = 0;
const CCCI_PCM_RX: u16 = 4; // speech control (Android: ccci_aud)
const CCCI_PCM_TX: u16 = 5;
const CCCI_UART2_RX: u16 = 10; // the AT (MUX) channel
const CCCI_UART2_TX: u16 = 12;
const CCCI_FS_RX: u16 = 14;
const CCCI_FS_TX: u16 = 15;
const CCCI_RPC_RX: u16 = 32;
const CCCI_RPC_TX: u16 = 33;
const CCCI_IMSC_UL: u16 = 54; // the IMS controller (Android: ccci_imsc)
const CCCI_IMSC_DL: u16 = 55;
const CCCI_MTU: usize = 3584 - 128; // ccci_config.h
const RPC_API_RESP_ID: u32 = 0xFFFF_0000;
const IPC_RPC_GET_EINT_ATTR_OP: u32 = 0x4005;
const ERR_SIM_HOT_PLUG_QUERY_STRING: i32 = -15; // no hot-plug node in the board's DT
// The SIM hot-plug interrupts, by query type (port_rpc.h: number, debounce in ms, polarity,
// sensitivity, socket type, dedicated, source pin), as Android's kernel answers them on
// this phone (measured: ccci_dump's md_eint lines)
const SIM_EINT: [(&str, [i32; 7]); 2] =
    [("MD1_SIM1_HOT_PLUG_EINT", [0, 100, 0, 0, 0, 0, 1]), ("MD1_SIM2_HOT_PLUG_EINT", [1, 100, 0, 0, 0, 0, 2])];
const IPC_RPC_DTSI_QUERY_OP: u32 = 0x400e;
const IPC_RPC_CCCI_LHIF_MAPPING: u32 = 0x400d; // a net interface's uplink queue
// LK's /md_attr_node gives 0x0f0f0f0f for both properties the modem asks: the vendor's
// "unset" fill (ccci_rpc_md_dtsi_output)
const MD_ATTR_VALUE: [u8; 68] = [0x0f; 68];
const FS_NO_OP: i32 = -1;

// A request or reply larger than one packet goes in fragments: header word 0 bit 31 set on
// all but the last; each fragment's payload starts with the operation word
const FRAG_MORE: u32 = 0x8000_0000;
const FRAG_MAX: usize = 3476; // the largest packet the modem sent

const FS_NO_ERROR: i32 = 0;
const FS_PARAM_ERROR: i32 = -2;
const FS_NO_MORE_FILES: i32 = -6;
const FS_FILE_NOT_FOUND: i32 = -9;
const FS_INVALID_FILE_HANDLE: i32 = -10;
const FS_GENERAL_FAILURE: i32 = -18;
const FS_PATH_NOT_FOUND: i32 = -19;
const FS_FILE_EXISTS: i32 = -36;
const FS_READ_ONLY: u32 = 0x100;
const FS_OPEN_DIR: u32 = 0x800;
const FS_CREATE: u32 = 0x10000;
const FS_CREATE_ALWAYS: u32 = 0x20000;
const FS_ATTR_DIR: i32 = 0x10;
// FS_CMPT_READ's steps (FSCompact)
const CMPT_OPEN: u32 = 1;
const CMPT_GETFILESIZE: u32 = 2;
const CMPT_SEEK: u32 = 4;
const CMPT_READ: u32 = 8;
const CMPT_CLOSE: u32 = 16;

const TITAN_MD_AT_PORT: u64 = 0x7401; // _IO('t', 1): the AT channel to wwan0at0
const TITAN_MD_LHIF_MAP: u64 = 0x4008_7402; // _IOW('t', 2, {net_if, lhif_q}): an uplink queue

// Speech control, as the stock audio HAL's SpeechDriverNormal sends it. Mailbox: a bare
// header, d0 0xffffffff, d1 = id << 16 | 16-bit parameter, reserved = 32-bit parameter.
// Payload: d0 0, d1 the packet length, reserved = id << 16 | (size + 6), then sync (AP
// 0xa2a2), data type, size and the data. The modem acks a command with its id | 0x8000, and
// the AP acks these modem requests with id & 0x7fff:
const SPH_MD_NEEDS_ACK: [u32; 4] = [0xaf78, 0xaf90, 0xafa0, 0xafb5]; // 0xafa0: modem alive
const SPH_ON: u32 = 0x2f20;
const SPH_OFF: u32 = 0x2f21;
const SPH_INFO_TYPE: u16 = 0x19; // SPH_ON's payload: sph_info_t, 128 bytes
const SPH_RATE_32K: u8 = 2; // sample rate enum: 8, 16, 32, 48 kHz
const SHM_SIZE: usize = 52 * 1024; // the speech shared memory (mmap of the device)
const SHM_AP_FLAG: usize = 0x20; // bit 0 formatted (the driver), bit 1 writing
const SHM_PARAM_RING: usize = 0x28; // offset, size, read and write index

// ---- C library ----

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

#[repr(C)]
struct TimeSpec {
    sec: i64,
    nsec: i64,
}

#[repr(C)]
struct StatVfs {
    bsize: u64, frsize: u64, blocks: u64, bfree: u64, bavail: u64,
    files: u64, ffree: u64, favail: u64, fsid: u64, flag: u64, namemax: u64,
    reserved: [i32; 6],
}

extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
    fn ioctl(fd: i32, req: u64, ...) -> i32;
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    fn clock_gettime(clock: i32, ts: *mut TimeSpec) -> i32;
    fn statvfs(path: *const std::ffi::c_char, buf: *mut StatVfs) -> i32;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}
const SIGUSR1: i32 = 10;
const SIGUSR2: i32 = 12;

/// CLOCK_MONOTONIC in seconds, as Python's time.monotonic()
fn monotonic() -> f64 {
    let mut ts = TimeSpec { sec: 0, nsec: 0 };
    unsafe { clock_gettime(1, &mut ts) };
    ts.sec as f64 + ts.nsec as f64 / 1e9
}

// speech requests from the signal handlers, in order: 1 on, 2 off
static SPH_Q: [AtomicU8; 16] = [const { AtomicU8::new(0) }; 16];
static SPH_W: AtomicUsize = AtomicUsize::new(0);

extern "C" fn on_usr(sig: i32) {
    let i = SPH_W.fetch_add(1, Ordering::SeqCst);
    SPH_Q[i % 16].store(if sig == SIGUSR1 { 1 } else { 2 }, Ordering::SeqCst);
}

// ---- packets ----

fn le32(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

fn i32b(v: i32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

/// A field as u32 (0 when shorter than 4 bytes)
fn u32p(p: &[u8]) -> u32 {
    le32(p, 0).unwrap_or(0)
}

struct Header {
    d0: u32,
    d1: u32,
    ch: u16,
    seq: u16,
    res: u32,
}

fn header(p: &[u8]) -> Option<Header> {
    Some(Header {
        d0: le32(p, 0)?,
        d1: le32(p, 4)?,
        ch: u16::from_le_bytes(p.get(8..10)?.try_into().ok()?),
        seq: u16::from_le_bytes(p.get(10..12)?.try_into().ok()?),
        res: le32(p, 12)?,
    })
}

fn pack_header(d0: u32, d1: u32, ch: u16, seq: u16, res: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(16);
    v.extend_from_slice(&d0.to_le_bytes());
    v.extend_from_slice(&d1.to_le_bytes());
    v.extend_from_slice(&ch.to_le_bytes());
    v.extend_from_slice(&seq.to_le_bytes());
    v.extend_from_slice(&res.to_le_bytes());
    v
}

/// The request's parameters: each a 32-bit length, data padded to 4. None when a length
/// does not fit (the data itself may come short, as Python's slices do)
fn rpc_params(body: &[u8], n: u32) -> Option<Vec<Vec<u8>>> {
    let mut out = vec![];
    let mut off = 0usize;
    for _ in 0..n {
        let ln = le32(body, off)? as usize;
        let start = (off + 4).min(body.len());
        let end = (off + 4).saturating_add(ln).min(body.len());
        out.push(body[start..end].to_vec());
        off = off + 4 + ln.div_ceil(4) * 4;
    }
    Some(out)
}

/// The reply packets for a request's header
fn rpc_reply(hdr: &Header, op: u32, params: &[Vec<u8>], ch: u16) -> Vec<Vec<u8>> {
    let d0 = hdr.d0 & !FRAG_MORE;
    let opw = (op | RPC_API_RESP_ID).to_le_bytes();
    let mut body = (params.len() as u32).to_le_bytes().to_vec();
    for p in params {
        body.extend_from_slice(&(p.len() as u32).to_le_bytes());
        body.extend_from_slice(p);
        body.extend(std::iter::repeat_n(0u8, (4 - p.len() % 4) % 4));
    }
    let room = FRAG_MAX - 16 - 4;
    let mut pkts = vec![];
    let mut rest = &body[..];
    loop {
        let (chunk, tail) = rest.split_at(rest.len().min(room));
        rest = tail;
        let more = if rest.is_empty() { 0 } else { FRAG_MORE };
        // the driver sets the sequence number; the buffer index stays
        let mut p = pack_header(d0 | more, (16 + 4 + chunk.len()) as u32, ch, 0, hdr.res);
        p.extend_from_slice(&opw);
        p.extend_from_slice(chunk);
        pkts.push(p);
        if rest.is_empty() {
            return pkts;
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---- logging, as mdd.py's ----

struct Log {
    quiet: bool, // NV_QUIET=1 (the phone's real NVRAM): no file contents in the log
}

impl Log {
    /// A parameter: UTF-16 text if it looks like it, else hex
    fn show(&self, p: &[u8]) -> String {
        if p.len() >= 4 && p.len() % 2 == 0 && p.iter().skip(1).step_by(2).all(|&b| b == 0) {
            let s = String::from_utf16_lossy(&p.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>());
            return py_repr(s.trim_end_matches('\0'));
        }
        if self.quiet && p.len() > 4 {
            return format!("<{} bytes>", p.len());
        }
        hex(&p[..p.len().min(24)])
    }

    /// Raw bytes for the log, or only their length when quiet
    fn hexq(&self, p: &[u8], n: usize) -> String {
        if self.quiet && p.len() > 4 {
            return format!("<{}>", p.len());
        }
        hex(&p[..p.len().min(n)])
    }
}

/// Python's repr of a str, for the log: single quotes unless the text has one
fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut o = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => o += "\\\\",
            '\n' => o += "\\n",
            '\r' => o += "\\r",
            '\t' => o += "\\t",
            c if c == q => {
                o.push('\\');
                o.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => o += &format!("\\x{:02x}", c as u32),
            c => o.push(c),
        }
    }
    o.push(q);
    o
}

/// AT text for the log: quoted strings and long digit/hex runs masked (the SIM's URCs carry
/// the IMSI, ICCID and IMS identities)
fn at_mask(text: &str) -> String {
    let mut a = String::new();
    let mut parts = text.split('"');
    a += parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.collect();
    // pairs of quotes become "*"; an unmatched last quote stays as it was
    let mut i = 0;
    while i < rest.len() {
        if i + 1 < rest.len() {
            a += "\"*\"";
            a += rest[i + 1];
            i += 2;
        } else {
            a.push('"');
            a += rest[i];
            i += 1;
        }
    }
    let mut out = String::new();
    let mut run = String::new();
    for c in a.chars().chain(std::iter::once('\0')) {
        if c != '\0' && c.is_ascii_hexdigit() {
            run.push(c);
            continue;
        }
        out += if run.len() >= 6 { "*" } else { &run };
        run.clear();
        if c != '\0' {
            out.push(c);
        }
    }
    out
}

/// fnmatch's pattern match: * ? [set] [!set]
fn fnmatch(name: &[char], pat: &[char]) -> bool {
    match pat.first() {
        None => name.is_empty(),
        Some('*') => (0..=name.len()).any(|i| fnmatch(&name[i..], &pat[1..])),
        Some('?') => !name.is_empty() && fnmatch(&name[1..], &pat[1..]),
        Some('[') => {
            let Some(close) = pat.iter().skip(2).position(|&c| c == ']').map(|p| p + 2) else {
                return name.first() == Some(&'[') && fnmatch(&name[1..], &pat[1..]);
            };
            let Some(&c) = name.first() else { return false };
            let (neg, set) = match pat[1] {
                '!' => (true, &pat[2..close]),
                _ => (false, &pat[1..close]),
            };
            let mut hit = false;
            let mut i = 0;
            while i < set.len() {
                if i + 2 < set.len() && set[i + 1] == '-' {
                    hit |= set[i] <= c && c <= set[i + 2];
                    i += 3;
                } else {
                    hit |= set[i] == c;
                    i += 1;
                }
            }
            hit != neg && fnmatch(&name[1..], &pat[close + 1..])
        }
        Some(&p) => name.first() == Some(&p) && fnmatch(&name[1..], &pat[1..]),
    }
}

// ---- the file service ----

/// An open file and its path (for the log); None for a directory handle
type Handle = Option<(File, PathBuf)>;

struct Fs {
    root: PathBuf,
    handles: HashMap<u32, Handle>,
    finds: HashMap<u32, Vec<(String, PathBuf)>>, // find handle -> remaining entries
    stats: HashMap<u32, u32>,                   // op -> count
}

/// An OS error or a missing parameter: FS_PARAM_ERROR, as mdd.py
struct FsErr(String);

impl From<std::io::Error> for FsErr {
    fn from(e: std::io::Error) -> FsErr {
        FsErr(e.to_string())
    }
}

fn modem_name(p: &[u8]) -> String {
    let u: Vec<u16> = p.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&u).trim_end_matches('\0').to_string()
}

fn param(params: &[Vec<u8>], i: usize) -> Result<&[u8], FsErr> {
    params.get(i).map(|v| v.as_slice()).ok_or(FsErr(format!("no parameter {i}")))
}

impl Fs {
    /// A modem path (Z:\A\B) under the root, matching existing names without regard to case
    /// (the modem's FAT names)
    fn local(&self, p: &[u8]) -> PathBuf {
        let name = modem_name(p);
        let mut chars = name.chars();
        let drive: String = chars.next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
        let mut path = self.root.join(drive);
        let rest: String = name.chars().skip(2).collect();
        for part in rest.split('\\').filter(|c| !c.is_empty()) {
            let lower = part.to_lowercase();
            let hit = fs::read_dir(&path).ok().and_then(|d| {
                d.filter_map(|e| e.ok()?.file_name().into_string().ok()).find(|e| e.to_lowercase() == lower)
            });
            path = path.join(hit.unwrap_or_else(|| part.to_string()));
        }
        path
    }

    fn new_handle(&self) -> u32 {
        let mut h = 1;
        while self.handles.contains_key(&h) || self.finds.contains_key(&h) {
            h += 1;
        }
        h
    }

    fn open(&mut self, path: &Path, flags: u32) -> Result<i32, FsErr> {
        if path.is_dir() {
            if flags & FS_OPEN_DIR == 0 {
                return Ok(FS_FILE_NOT_FOUND);
            }
            let h = self.new_handle();
            self.handles.insert(h, None);
            return Ok(h as i32);
        }
        if !path.parent().is_some_and(|d| d.is_dir()) {
            return Ok(FS_PATH_NOT_FOUND);
        }
        let mut o = OpenOptions::new();
        if flags & FS_CREATE_ALWAYS != 0 {
            o.read(true).write(true).create(true).truncate(true);
        } else if path.is_file() {
            o.read(true).write(flags & FS_READ_ONLY == 0);
        } else if flags & FS_CREATE != 0 {
            o.read(true).write(true).create(true).truncate(true);
        } else {
            return Ok(FS_FILE_NOT_FOUND);
        }
        let f = o.open(path)?;
        let h = self.new_handle();
        self.handles.insert(h, Some((f, path.to_path_buf())));
        Ok(h as i32)
    }

    fn file(&mut self, p: &[u8]) -> Option<&mut File> {
        self.handles.get_mut(&u32p(p)).and_then(|h| h.as_mut()).map(|(f, _)| f)
    }

    /// FS_DOSDirEntry (52 bytes): 8.3 name, attributes, times, clusters, size, ...
    fn dir_entry(name: &str, path: &Path) -> Vec<u8> {
        let up = name.to_uppercase();
        let (base, ext) = up.split_once('.').unwrap_or((&up, ""));
        let field = |s: &str, n: usize| {
            let mut b: Vec<u8> = s.chars().take(n).collect::<String>().into_bytes();
            b.resize(n.max(b.len()), b' ');
            b.truncate(n);
            b
        };
        let dir = path.is_dir();
        let size = if dir { 0 } else { fs::metadata(path).map_or(0, |m| m.len() as u32) };
        let mut e = field(base, 8);
        e.extend(field(ext, 3));
        e.push(if dir { FS_ATTR_DIR as u8 } else { 0 });
        e.resize(28, 0);
        e.extend_from_slice(&size.to_le_bytes());
        e.resize(52, 0);
        e
    }

    fn find_reply(&mut self, h: u32, maxlen: u32) -> Vec<Vec<u8>> {
        let Some((name, path)) = self.finds.get_mut(&h).filter(|v| !v.is_empty()).map(|v| v.remove(0)) else {
            return vec![i32b(FS_NO_MORE_FILES), vec![0; 52], vec![]];
        };
        let mut fname: Vec<u8> = name.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        fname.truncate((maxlen as usize).saturating_sub(2));
        fname.extend_from_slice(&[0, 0]);
        vec![i32b(h as i32), Self::dir_entry(&name, &path), fname]
    }

    /// FS_DiskInfo: label, drive letter, write protect, serial, then the geometry and
    /// free-space counts the modem asked for
    fn disk_info(&self) -> Vec<u8> {
        let mut st: StatVfs = unsafe { std::mem::zeroed() };
        let c = CString::new(self.root.as_os_str().as_encoded_bytes()).unwrap();
        unsafe { statvfs(c.as_ptr(), &mut st) };
        let clusters = (st.blocks * st.frsize / 4096) as u32;
        let free = (st.bavail * st.frsize / 4096) as u32;
        let mut b = b"MOCK".to_vec();
        b.resize(24, 0);
        b.extend_from_slice(&[b'Z', 0, 0, 0]);
        for v in [0x4d4f_434b, 0, 32, 2, 512, 512, 8, clusters, 0, free, 0, 0, 0, free] {
            b.extend_from_slice(&u32::to_le_bytes(v));
        }
        b
    }

    /// FS_CMPT_READ, a compact read: the steps in CMPTRead.Operation (open, size, seek,
    /// read, close) on one file. -> (steps done, error), file size, bytes read, data
    fn cmpt_read(&mut self, path: &Path, block: &[u8]) -> Result<Vec<Vec<u8>>, FsErr> {
        if block.len() < 40 {
            return Err(FsErr(format!("CMPTRead of {} bytes", block.len())));
        }
        let w = |i: usize| le32(block, i * 4).unwrap();
        let (ops, flags, offset, whence, length) = (w(0), w(3), w(5), w(6), w(8));
        let (mut done, mut size, mut data) = (0u32, 0u32, vec![]);
        let reply = |done: u32, err: i32, size: u32, data: Vec<u8>| {
            let mut a = done.to_le_bytes().to_vec();
            a.extend_from_slice(&err.to_le_bytes());
            vec![a, size.to_le_bytes().to_vec(), (data.len() as u32).to_le_bytes().to_vec(), data]
        };
        if ops & CMPT_OPEN == 0 {
            return Ok(reply(done, FS_GENERAL_FAILURE, size, data));
        }
        let h = self.open(path, flags)?;
        if h < 0 {
            // the name only: a failed read here is invisible in the quiet log
            println!("fs cmpt read failed: {}: {h}", self.rel(path));
            return Ok(reply(done, h, size, data));
        }
        let Some(Some((mut f, _))) = self.handles.remove(&(h as u32)) else {
            return Ok(reply(done, FS_GENERAL_FAILURE, size, data)); // a directory
        };
        done |= CMPT_OPEN;
        if ops & CMPT_GETFILESIZE != 0 {
            size = f.metadata()?.len() as u32;
            done |= CMPT_GETFILESIZE;
        }
        if ops & CMPT_SEEK != 0 {
            seek(&mut f, offset as i64, whence)?;
            done |= CMPT_SEEK;
        }
        if ops & CMPT_READ != 0 {
            data = read_up_to(&mut f, length as usize)?;
            done |= CMPT_READ;
        }
        if ops & CMPT_CLOSE != 0 {
            done |= CMPT_CLOSE;
        }
        Ok(reply(done, FS_NO_ERROR, size, data))
    }

    fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.root).map_or_else(|_| p.display().to_string(), |r| r.display().to_string())
    }

    /// -> the reply parameters (None: an operation not understood yet)
    fn op(&mut self, op: u32, params: &[Vec<u8>]) -> Result<Option<Vec<Vec<u8>>>, FsErr> {
        let path = params.first().filter(|p| p.len() >= 4 && p[1] == 0).map(|p| self.local(p));
        let path = || path.clone().ok_or(FsErr("no path".to_string()));
        Ok(Some(match op {
            0x1001 => vec![i32b(self.open(&path()?, u32p(param(params, 1)?))?)], // FS_Open(name, flags)
            // restore: Android restores the file from the raw nvram partition's backup;
            // here the copy is the backup: present, success
            0x1021 => vec![i32b(if path()?.is_file() { FS_NO_ERROR } else { FS_FILE_NOT_FOUND })],
            0x1002 => {
                // FS_Seek(h, offset, whence)
                let off = u32p(param(params, 1)?) as i32 as i64;
                let whence = u32p(param(params, 2)?);
                match self.file(param(params, 0)?) {
                    None => vec![i32b(FS_INVALID_FILE_HANDLE)],
                    Some(f) => vec![i32b(seek(f, off, whence)? as i32)],
                }
            }
            0x1003 => {
                // FS_Read(h, size) -> result, bytes read, data
                let n = u32p(param(params, 1)?) as usize;
                match self.file(param(params, 0)?) {
                    None => vec![i32b(FS_INVALID_FILE_HANDLE), i32b(0), vec![]],
                    Some(f) => {
                        let data = read_up_to(f, n)?;
                        vec![i32b(FS_NO_ERROR), i32b(data.len() as i32), data]
                    }
                }
            }
            0x1004 => {
                // FS_Write(h, data, size) -> result, bytes written
                let data = param(params, 1)?.to_vec();
                match self.file(param(params, 0)?) {
                    None => vec![i32b(FS_INVALID_FILE_HANDLE), i32b(0)],
                    Some(f) => {
                        f.write_all(&data)?;
                        vec![i32b(FS_NO_ERROR), i32b(data.len() as i32)]
                    }
                }
            }
            0x1005 => {
                // FS_Close(h)
                self.handles.remove(&u32p(param(params, 0)?));
                vec![i32b(FS_NO_ERROR)]
            }
            0x1007 => {
                // FS_CreateDir(name)
                let p = path()?;
                if p.exists() {
                    vec![i32b(FS_FILE_EXISTS)]
                } else if !p.parent().is_some_and(|d| d.is_dir()) {
                    vec![i32b(FS_PATH_NOT_FOUND)]
                } else {
                    fs::create_dir(&p)?;
                    vec![i32b(FS_NO_ERROR)]
                }
            }
            0x1009 => match self.file(param(params, 0)?) {
                // FS_GetFileSize(h)
                None => vec![i32b(FS_INVALID_FILE_HANDLE), i32b(0)],
                Some(f) => vec![i32b(FS_NO_ERROR), i32b(f.metadata()?.len() as i32)],
            },
            0x100e => vec![i32b(FS_NO_ERROR), self.disk_info()], // FS_GetDiskInfo(drive, flags)
            0x100f => {
                // FS_Delete(name)
                let p = path()?;
                if !p.is_file() {
                    vec![i32b(FS_FILE_NOT_FOUND)]
                } else {
                    fs::remove_file(&p)?;
                    vec![i32b(FS_NO_ERROR)]
                }
            }
            0x1010 => {
                // FS_GetAttributes(name)
                let p = path()?;
                vec![i32b(if p.is_dir() { FS_ATTR_DIR } else if p.is_file() { 0 } else { FS_FILE_NOT_FOUND })]
            }
            0x1012 => {
                // FS_FindFirst(pattern, ...)
                let p = path()?;
                let (d, pat) = (p.parent().unwrap_or(Path::new("")), p.file_name().map(|s| s.to_string_lossy().to_lowercase()));
                if !d.is_dir() {
                    return Ok(Some(vec![i32b(FS_PATH_NOT_FOUND), vec![0; 52], vec![]]));
                }
                let pat: Vec<char> = pat.unwrap_or_default().chars().collect();
                let mut names: Vec<String> =
                    fs::read_dir(d)?.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
                names.sort();
                let hits: Vec<(String, PathBuf)> = names
                    .into_iter()
                    .filter(|e| fnmatch(&e.to_lowercase().chars().collect::<Vec<_>>(), &pat))
                    .map(|e| (e.clone(), d.join(e)))
                    .collect();
                if hits.is_empty() {
                    return Ok(Some(vec![i32b(FS_NO_MORE_FILES), vec![0; 52], vec![]]));
                }
                let h = self.new_handle();
                self.finds.insert(h, hits);
                let maxlen = if params.len() > 3 { u32p(params.last().unwrap()) } else { 512 };
                self.find_reply(h, maxlen)
            }
            0x1013 => {
                // FS_FindNext(h, ..., maxlen)
                let h = u32p(param(params, 0)?);
                let mut r = self.find_reply(h, u32p(params.last().unwrap()));
                if r[0] == i32b(h as i32) {
                    r[0] = i32b(FS_NO_ERROR);
                }
                r
            }
            0x1014 => {
                // FS_FindClose(h)
                self.finds.remove(&u32p(param(params, 0)?));
                vec![i32b(FS_NO_ERROR)]
            }
            0x1022 => self.cmpt_read(&path()?, param(params, 1)?)?, // FS_CMPT_READ(name, CMPTRead)
            _ => return Ok(None),
        }))
    }
}

fn seek(f: &mut File, off: i64, whence: u32) -> std::io::Result<u64> {
    f.seek(match whence {
        0 => SeekFrom::Start(u64::try_from(off).map_err(|_| std::io::ErrorKind::InvalidInput)?),
        1 => SeekFrom::Current(off),
        2 => SeekFrom::End(off),
        _ => return Err(std::io::ErrorKind::InvalidInput.into()),
    })
}

fn read_up_to(f: &mut File, n: usize) -> std::io::Result<Vec<u8>> {
    let mut v = Vec::with_capacity(n.min(1 << 20));
    f.take(n as u64).read_to_end(&mut v)?;
    Ok(v)
}

// ---- the daemon ----

struct Mdd {
    dev: File,
    log: Log,
    fs: Fs,
    fs_counts: HashMap<u32, usize>, // reply parameter counts for unknown ops: "0x100e=2"
    fs_log_each: u32,
}

impl Mdd {
    fn send(&mut self, pkts: Vec<Vec<u8>>) {
        for p in pkts {
            if let Err(e) = self.dev.write_all(&p) {
                println!("write: {e}");
            }
        }
    }

    fn handle_rpc(&mut self, pkt: &[u8]) {
        let (Some(h), Some(op), Some(n)) = (header(pkt), le32(pkt, 16), le32(pkt, 20)) else { return };
        let Some(params) = rpc_params(&pkt[24..], n) else {
            println!("rpc {op:#x}: {n} params do not fit in {} bytes", pkt.len());
            return;
        };
        let reply = match op {
            IPC_RPC_GET_EINT_ATTR_OP => {
                let name = String::from_utf8_lossy(params.first().map_or(&[][..], |p| p)).trim_end_matches('\0').to_string();
                let qtype = params.get(2).map_or(99, |p| u32p(p));
                match SIM_EINT.iter().find(|(n, _)| *n == name).map(|(_, a)| a) {
                    Some(attrs) if (qtype as usize) < attrs.len() => {
                        println!("rpc {op:#x} eint {name} type {qtype}: {}", attrs[qtype as usize]);
                        vec![i32b(0), i32b(attrs[qtype as usize])]
                    }
                    _ => {
                        println!("rpc {op:#x} eint {name} type {qtype}: none");
                        vec![i32b(ERR_SIM_HOT_PLUG_QUERY_STRING); 2]
                    }
                }
            }
            IPC_RPC_CCCI_LHIF_MAPPING => {
                // (net interface, queue): the driver puts the interface on that CLDMA uplink
                // queue (the modem's queue 3, IMS, is CLDMA queue 3; 2 is queue 0), as the
                // vendor's ccci_rpc_remap_queue(); answered 0 either way, as the vendor does
                let p = params.first().map_or(&[][..], |p| p);
                if p.len() >= 8 {
                    let map = [u32::from_le_bytes(p[0..4].try_into().unwrap()), u32::from_le_bytes(p[4..8].try_into().unwrap())];
                    let rc = unsafe { ioctl(self.dev.as_raw_fd(), TITAN_MD_LHIF_MAP, map.as_ptr()) };
                    let how = if rc == 0 { "done".to_string() } else { std::io::Error::last_os_error().to_string() };
                    println!("rpc {op:#x} interface {} to the modem's uplink queue {}: {how}", map[0], map[1]);
                } else {
                    println!("rpc {op:#x} uplink queue: short ({} bytes)", p.len());
                }
                vec![i32b(0), i32b(0)]
            }
            IPC_RPC_DTSI_QUERY_OP => {
                // (req, index, name[64]) -> output
                let p = params.first().map_or(&[][..], |p| p);
                let name = &p[2.min(p.len())..66.min(p.len())];
                let end = name.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
                println!("rpc {op:#x} dtsi {}", String::from_utf8_lossy(&name[..end]));
                vec![i32b(0), MD_ATTR_VALUE.to_vec()]
            }
            _ => {
                println!(
                    "rpc {op:#x} ({n} params) unhandled: {}",
                    params.iter().map(|p| self.log.hexq(p, 32)).collect::<Vec<_>>().join(" ")
                );
                vec![i32b(FS_NO_OP); 2]
            }
        };
        self.send(rpc_reply(&h, op, &reply, CCCI_RPC_TX));
    }

    fn handle_fs(&mut self, pkt: &[u8]) {
        let (Some(h), Some(op), Some(n)) = (header(pkt), le32(pkt, 16), le32(pkt, 20)) else { return };
        let Some(params) = rpc_params(&pkt[24..], n) else {
            println!(
                "fs {op:#x}: {n} params do not fit in {} bytes: d {:08x} {:08x} ch {} seq {:#x} res {:08x}: {}",
                pkt.len(), h.d0, h.d1, h.ch, h.seq, h.res, self.log.hexq(&pkt[16..pkt.len().min(96)], 80)
            );
            return;
        };
        let count = {
            let c = self.fs.stats.entry(op).or_insert(0);
            *c += 1;
            *c
        };
        let reply = match self.fs.op(op, &params) {
            Ok(Some(r)) => r,
            Ok(None) => {
                // not understood yet
                println!(
                    "fs {op:#x} UNKNOWN: {}",
                    params.iter().map(|p| if self.log.quiet { self.log.show(p) } else { hex(p) }).collect::<Vec<_>>().join(" | ")
                );
                vec![i32b(FS_NO_ERROR); *self.fs_counts.get(&op).unwrap_or(&1)]
            }
            Err(FsErr(e)) => {
                println!("   ! {e}");
                vec![i32b(FS_PARAM_ERROR)]
            }
        };
        if count <= self.fs_log_each {
            let name = match params.first() {
                Some(p) if p.len() == 4 && matches!(op, 0x1002 | 0x1003 | 0x1004 | 0x1005 | 0x1009) => self
                    .fs
                    .handles
                    .get(&u32p(p))
                    .and_then(|h| h.as_ref())
                    .map_or(String::new(), |(_, path)| format!(" <{}>", self.fs.rel(path))),
                _ => String::new(),
            };
            println!(
                "{:.3} fs {op:#x}{name}: {}  [{}]",
                monotonic(),
                params.iter().map(|p| self.log.show(p)).collect::<Vec<_>>().join(" "),
                params.iter().map(|p| format!("{}:{}", p.len(), self.log.hexq(p, 16))).collect::<Vec<_>>().join(" ")
            );
            println!(
                "   -> {}",
                reply
                    .iter()
                    .map(|r| {
                        let more = if r.len() > 16 && !self.log.quiet { format!("..{}", r.len()) } else { String::new() };
                        self.log.hexq(r, 16) + &more
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
        self.send(rpc_reply(&h, op, &reply, CCCI_FS_TX));
    }

    /// One AT command on the AT channel, CR terminated
    fn at_send(&mut self, cmd: &str) {
        let mut p = pack_header(0, (16 + cmd.len() + 1) as u32, CCCI_UART2_TX, 0, 0);
        p.extend_from_slice(cmd.as_bytes());
        p.push(b'\r');
        self.send(vec![p]);
        println!("at > {cmd}");
    }

    /// One IMS controller message to the modem; its first word is the message id
    fn imc_send(&mut self, data: &[u8]) {
        let mut p = pack_header(0, (16 + data.len()) as u32, CCCI_IMSC_UL, 0, 0);
        p.extend_from_slice(data);
        self.send(vec![p]);
        println!("imc > id {} len {}", le32(data, 0).unwrap_or(0), data.len());
    }

    fn sph_mailbox(&mut self, msg: u32, p16: u32, p32: u32) {
        self.send(vec![pack_header(0xffff_ffff, msg << 16 | p16, CCCI_PCM_TX, 0, p32)]);
        println!("sph > {msg:04x} {p16:04x} {p32:08x}");
    }

    fn sph_payload(&mut self, msg: u32, dtype: u16, data: &[u8]) {
        let n = data.len();
        let mut p = pack_header(0, (22 + n) as u32, CCCI_PCM_TX, 0, msg << 16 | (n as u32 + 6));
        p.extend_from_slice(&0xa2a2u16.to_le_bytes());
        p.extend_from_slice(&dtype.to_le_bytes());
        p.extend_from_slice(&(n as u16).to_le_bytes());
        p.extend_from_slice(data);
        self.send(vec![p]);
        println!("sph > {msg:04x} type {dtype:#x} {n} bytes");
    }

    /// The speech parameters into the shared memory's parameter ring, as
    /// SpeechExtMemCCCI::writeSphParamToShareMemory: the index they start at
    fn sph_param_write(&mut self, blob: &[u8]) -> Result<u32, String> {
        const PROT_RW: i32 = 3;
        const MAP_SHARED: i32 = 1;
        let base = unsafe { mmap(std::ptr::null_mut(), SHM_SIZE, PROT_RW, MAP_SHARED, self.dev.as_raw_fd(), 0) };
        if base as isize == -1 {
            return Err(format!("mmap: {}", std::io::Error::last_os_error()));
        }
        let shm = unsafe { std::slice::from_raw_parts_mut(base, SHM_SIZE) };
        let r = (|| {
            let w = |i: usize| le32(shm, SHM_PARAM_RING + 4 * i).unwrap() as usize;
            let (off, size, rd, wr) = (w(0), w(1), w(2), w(3));
            if size == 0 || off + size > SHM_SIZE || blob.len() + 16 + (wr + size - rd) % size > size {
                return Err(format!("speech parameters: {} bytes, ring full", blob.len()));
            }
            let flag = le32(shm, SHM_AP_FLAG).unwrap();
            shm[SHM_AP_FLAG..SHM_AP_FLAG + 4].copy_from_slice(&(flag | 2).to_le_bytes());
            let n = blob.len().min(size - wr);
            shm[off + wr..off + wr + n].copy_from_slice(&blob[..n]);
            shm[off..off + blob.len() - n].copy_from_slice(&blob[n..]);
            let next = ((wr + blob.len()) % size) as u32;
            shm[SHM_PARAM_RING + 12..SHM_PARAM_RING + 16].copy_from_slice(&next.to_le_bytes());
            shm[SHM_AP_FLAG..SHM_AP_FLAG + 4].copy_from_slice(&(flag & !2).to_le_bytes());
            Ok(wr as u32)
        })();
        unsafe { munmap(base, SHM_SIZE) };
        r
    }

    /// Speech on (0x2f20) for an application, with SPH_PARAM's parameters written first.
    /// sph_info_t: app, bt, rate enum, opendsp, parameter path (1: the shared memory),
    /// valid, size and index, ext dev, loopback flag (+0xc) and delay, ...
    fn speech_on(&mut self, app: u8) {
        let mut info = [0u8; 128];
        info[0] = app;
        info[2] = std::env::var("SPH_RATE").ok().and_then(|s| s.parse().ok()).unwrap_or(SPH_RATE_32K);
        if let Some(blob) = std::env::var("SPH_PARAM").ok().filter(|p| Path::new(p).is_file()).and_then(|p| fs::read(p).ok()) {
            match self.sph_param_write(&blob) {
                Ok(idx) => {
                    println!("sph param: {} bytes at {idx}", blob.len());
                    info[4] = 1;
                    info[5] = 1;
                    info[6..8].copy_from_slice(&(blob.len() as u16).to_le_bytes());
                    info[8..10].copy_from_slice(&(idx as u16).to_le_bytes());
                }
                Err(e) => println!("{e}"),
            }
        }
        self.sph_payload(SPH_ON, SPH_INFO_TYPE, &info);
    }

    fn handle_sph(&mut self, pkt: &[u8], after_on: &[(u32, u32)]) {
        let Some(h) = header(pkt) else { return };
        if h.d0 == 0xffff_ffff {
            let (msg, p16) = (h.d1 >> 16, h.d1 & 0xffff);
            println!("sph < {msg:04x} {p16:04x} {:08x}", h.res);
            if SPH_MD_NEEDS_ACK.contains(&msg) {
                self.sph_mailbox(msg & 0x7fff, p16, h.res);
            }
            if msg == SPH_ON | 0x8000 {
                for &(m, v) in after_on {
                    self.sph_mailbox(m, v, 0);
                }
            }
        } else if pkt.len() >= 22 {
            let w = |i: usize| u16::from_le_bytes([pkt[i], pkt[i + 1]]);
            println!("sph < {:04x} payload sync {:04x} type {:#x} {} bytes", h.res >> 16, w(16), w(18), w(20));
        }
    }
}

fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_default()
}

fn main() {
    let dev = match env("MDD_FD").parse::<i32>() {
        Ok(fd) => unsafe { File::from_raw_fd(fd) },
        Err(_) => OpenOptions::new().read(true).write(true).open("/dev/titan-modem").unwrap_or_else(|e| {
            eprintln!("/dev/titan-modem: {e}");
            std::process::exit(1)
        }),
    };
    let secs: f64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(30.0);
    let start = monotonic();
    let limit: u64 = env("MAX_PKTS").parse().unwrap_or(0);
    let fs_counts = env("FS_COUNTS")
        .split(',')
        .filter_map(|i| {
            let (k, v) = i.split_once('=')?;
            Some((u32::from_str_radix(k.trim_start_matches("0x"), 16).ok()?, v.parse().ok()?))
        })
        .collect();
    let after_on: Vec<(u32, u32)> = env("SPH_AFTER_ON")
        .split(',')
        .filter_map(|x| {
            let (m, v) = x.split_once(':')?;
            let v = v.trim();
            let v = if let Some(h) = v.strip_prefix("0x") { u32::from_str_radix(h, 16).ok()? } else { v.parse().ok()? };
            Some((u32::from_str_radix(m, 16).ok()?, v))
        })
        .collect();
    let root = std::env::var("FS_ROOT").unwrap_or_else(|_| "/run/titan-modem-mock".to_string());
    let mut m = Mdd {
        dev,
        log: Log { quiet: !env("NV_QUIET").is_empty() },
        fs: Fs { root: PathBuf::from(root), handles: HashMap::new(), finds: HashMap::new(), stats: HashMap::new() },
        fs_counts,
        fs_log_each: env("FS_LOG_EACH").parse().unwrap_or(40),
    };
    let pkt_log = !env("PKT_LOG").is_empty();
    // AT_PORT=1: once the modem's AT layer is up (+EIND: 128), send the AT_INIT commands,
    // each answered, then hand the AT channel to the driver's WWAN port for ModemManager
    // (after 10 s at the latest)
    let at_port = env("AT_PORT") == "1";
    let mut at_init: Vec<String> = env("AT_INIT").split(';').filter(|c| !c.is_empty()).map(String::from).collect();
    at_init.reverse(); // popped from the end
    let (mut at_ready, mut at_wait, mut attached) = (false, false, false);
    let mut at_buf = String::new();
    let mut hs2: Option<f64> = None;
    unsafe {
        signal(SIGUSR1, on_usr);
        signal(SIGUSR2, on_usr);
    }
    let mut sph_r = 0usize;
    let mut count = 0u64;
    let mut partial: Option<Vec<u8>> = None; // the file request so far

    // the next AT_INIT command, or the hand-over
    let at_next_init = |m: &mut Mdd, at_init: &mut Vec<String>, at_wait: &mut bool, attached: &mut bool| {
        if let Some(c) = at_init.pop() {
            m.at_send(&c);
            *at_wait = true;
            return;
        }
        if unsafe { ioctl(m.dev.as_raw_fd(), TITAN_MD_AT_PORT) } != 0 {
            println!("AT hand-over: {}", std::io::Error::last_os_error());
        }
        *attached = true;
        println!("AT channel handed to the WWAN port");
    };

    // IMC_SOCK: the IMS controller's channel for titan-ims
    let imc_path = env("IMC_SOCK");
    let imc_listener = if imc_path.is_empty() {
        None
    } else {
        let _ = fs::remove_file(&imc_path);
        match UnixListener::bind(&imc_path) {
            Ok(l) => {
                let _ = fs::set_permissions(&imc_path, fs::Permissions::from_mode(0o600));
                Some(l)
            }
            Err(e) => {
                println!("imc: {imc_path}: {e}");
                None
            }
        }
    };
    let mut imc: Option<UnixStream> = None;
    let mut imc_buf: Vec<u8> = vec![];

    let mut buf = vec![0u8; 65536];
    while (secs <= 0.0 || monotonic() < start + secs) && !(limit > 0 && count >= limit) {
        if at_port && !attached && hs2.is_some_and(|t| monotonic() > t + 10.0) {
            println!("AT layer silent: handing the port over anyway");
            at_init.clear();
            at_next_init(&mut m, &mut at_init, &mut at_wait, &mut attached);
        }
        // a call: SIGUSR1 speech on (application 0, normal), SIGUSR2 speech off
        while sph_r < SPH_W.load(Ordering::SeqCst) {
            let req = SPH_Q[sph_r % 16].load(Ordering::SeqCst);
            sph_r += 1;
            if req == 1 {
                m.speech_on(0);
            } else {
                m.sph_mailbox(SPH_OFF, 0, 0);
            }
        }
        let mut fds = vec![PollFd { fd: m.dev.as_raw_fd(), events: 1, revents: 0 }];
        if let Some(l) = &imc_listener {
            fds.push(PollFd { fd: l.as_raw_fd(), events: 1, revents: 0 });
        }
        if let Some(c) = &imc {
            fds.push(PollFd { fd: c.as_raw_fd(), events: 1, revents: 0 });
        }
        if unsafe { poll(fds.as_mut_ptr(), fds.len() as u64, 500) } <= 0 {
            continue; // nothing, or a signal
        }
        let ready = |fd: i32| fds.iter().any(|p| p.fd == fd && p.revents != 0);
        if let Some(c) = imc.as_mut().filter(|c| ready(c.as_raw_fd())) {
            let mut b = [0u8; 8192];
            match c.read(&mut b) {
                Ok(n) if n > 0 => imc_buf.extend_from_slice(&b[..n]),
                _ => {
                    println!("imc: client gone");
                    imc = None;
                    imc_buf.clear();
                }
            }
            while let Some(n) = le32(&imc_buf, 0).map(|n| n as usize) {
                if n == 0 || n > CCCI_MTU {
                    println!("imc: bad length {n}, client dropped");
                    imc = None;
                    imc_buf.clear();
                    break;
                }
                if imc_buf.len() < 4 + n {
                    break;
                }
                let data: Vec<u8> = imc_buf.drain(..4 + n).skip(4).collect();
                m.imc_send(&data);
            }
        }
        if let Some(l) = imc_listener.as_ref().filter(|l| ready(l.as_raw_fd())) {
            if let Ok((c, _)) = l.accept() {
                // never hold up the modem's file service on a stuck client
                let _ = c.set_write_timeout(Some(std::time::Duration::from_secs(1)));
                println!("imc: client connected{}", if imc.is_some() { ", replacing the last" } else { "" });
                imc = Some(c);
                imc_buf.clear();
            }
        }
        if !ready(m.dev.as_raw_fd()) {
            continue;
        }
        let n = match m.dev.read(&mut buf) {
            Ok(n) if n >= 16 => n,
            Ok(0) => break, // a replay's end
            // EIO: the modem crashed; the driver has logged it and saved a core dump. Closing
            // the device powers it off; the service starts it again
            Err(e) if e.raw_os_error() == Some(5) => {
                eprintln!("the modem stopped after a crash (see the kernel log): exiting");
                std::process::exit(3);
            }
            _ => continue,
        };
        let pkt = buf[..n].to_vec();
        count += 1;
        let h = header(&pkt).unwrap();
        if h.ch != CCCI_FS_RX || pkt_log {
            // no payload with NV_QUIET (the service): AT and IMS packets carry the SIM's
            // identities; AT text is logged masked below
            let payload = if m.log.quiet || h.ch == CCCI_UART2_RX { String::new() } else { hex(&pkt[16..pkt.len().min(64)]) };
            println!(
                "{:8.3} ch {:3} seq {:5} d {:08x} {:08x} res {:08x} len {:5} {payload}",
                monotonic(), h.ch, h.seq & 0x7fff, h.d0, h.d1, h.res, pkt.len()
            );
        }
        if h.ch == CCCI_CONTROL_RX && h.d0 == 0xffff_ffff && hs2.is_none() {
            hs2 = Some(monotonic()); // handshake 2: the modem is up
        }
        if h.ch == CCCI_UART2_RX {
            let text = String::from_utf8_lossy(&pkt[16..]).into_owned();
            println!("at < {}", py_repr(&at_mask(&text)));
            if at_port && !attached {
                at_buf += &text;
                if !at_ready && at_buf.contains("+EIND: 128") {
                    at_ready = true;
                    at_buf.clear();
                    at_next_init(&mut m, &mut at_init, &mut at_wait, &mut attached);
                } else if at_wait && (at_buf.contains("\r\nOK\r\n") || at_buf.contains("ERROR")) {
                    at_wait = false;
                    at_buf.clear();
                    at_next_init(&mut m, &mut at_init, &mut at_wait, &mut attached);
                }
            }
        }
        let pkt = if h.ch == CCCI_FS_RX {
            // reassemble: later fragments repeat the operation word
            match partial.as_mut() {
                Some(p) => p.extend_from_slice(&pkt[20.min(pkt.len())..]),
                None => partial = Some(pkt),
            }
            if h.d0 & FRAG_MORE != 0 {
                continue;
            }
            partial.take().unwrap()
        } else {
            pkt
        };
        match h.ch {
            CCCI_PCM_RX => m.handle_sph(&pkt, &after_on),
            CCCI_RPC_RX => m.handle_rpc(&pkt),
            CCCI_FS_RX => m.handle_fs(&pkt),
            CCCI_IMSC_DL => {
                let data = &pkt[16..];
                // ids only: the messages can carry identities
                println!("imc < id {} dest {} len {}", le32(data, 0).unwrap_or(0), data.get(6).copied().unwrap_or(0), data.len());
                if let Some(c) = imc.as_mut() {
                    let mut f = (data.len() as u32).to_le_bytes().to_vec();
                    f.extend_from_slice(data);
                    if let Err(e) = c.write_all(&f) {
                        println!("imc: {e}, client dropped");
                        imc = None;
                        imc_buf.clear();
                    }
                }
            }
            _ => {}
        }
    }
    let mut ops: Vec<_> = m.fs.stats.iter().collect();
    ops.sort();
    println!("fs ops: {}", ops.iter().map(|(k, v)| format!("{k:#x}:{v}")).collect::<Vec<_>>().join(" "));
    walk(&m.fs.root, &m.fs.root);
}

/// The files under the root and their sizes, at the end of a timed run
fn walk(root: &Path, dir: &Path) {
    let Ok(d) = fs::read_dir(dir) else { return };
    for e in d.filter_map(|e| e.ok()) {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p);
        } else {
            let rel = p.strip_prefix(root).unwrap_or(&p).display().to_string();
            println!("file {rel} {}", fs::metadata(&p).map_or(0, |m| m.len()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_and_replies() {
        let mut body = vec![];
        for p in [&b"abcde"[..], &b"xy"[..]] {
            body.extend_from_slice(&(p.len() as u32).to_le_bytes());
            body.extend_from_slice(p);
            body.extend(std::iter::repeat_n(0, (4 - p.len() % 4) % 4));
        }
        assert_eq!(rpc_params(&body, 2).unwrap(), vec![b"abcde".to_vec(), b"xy".to_vec()]);
        assert!(rpc_params(&body, 3).is_none());
        let h = Header { d0: FRAG_MORE | 7, d1: 0, ch: 14, seq: 3, res: 0x55 };
        let pkts = rpc_reply(&h, 0x1001, &[vec![0; 5000]], CCCI_FS_TX);
        assert_eq!(pkts.len(), 2);
        assert_eq!(le32(&pkts[0], 0), Some(FRAG_MORE | 7));
        assert_eq!(le32(&pkts[1], 0), Some(7));
        assert_eq!(pkts[0].len(), FRAG_MAX);
        assert_eq!(le32(&pkts[0], 16), Some(0xffff_1001));
        let total: usize = pkts.iter().map(|p| p.len() - 20).sum();
        assert_eq!(total, 4 + 4 + 5000);
    }

    #[test]
    fn masks_and_patterns() {
        assert_eq!(at_mask("+CIMI: \"310260123456789\"\r\nOK"), "+CIMI: \"*\"\r\nOK");
        assert_eq!(at_mask("+EIND: 128"), "+EIND: 128");
        assert_eq!(at_mask("+X: 0123456789abcdef"), "+X: *");
        let f = |n: &str, p: &str| fnmatch(&n.chars().collect::<Vec<_>>(), &p.chars().collect::<Vec<_>>());
        assert!(f("nvd_data", "*"));
        assert!(f("ld0b_001", "ld0b_00?"));
        assert!(!f("nvd_data", "*.*"));
        assert!(f("a.bin", "*.*"));
        assert!(f("mt1", "mt[0-9]"));
        assert!(!f("mtx", "mt[0-9]"));
        assert_eq!(py_repr("Z:\\NVD_DATA"), "'Z:\\\\NVD_DATA'");
    }

    #[test]
    fn dir_entries() {
        let e = Fs::dir_entry("ld0b_001.bin", Path::new("/nonexistent"));
        assert_eq!(&e[..11], b"LD0B_001BIN");
        assert_eq!(e.len(), 52);
        let e = Fs::dir_entry("x", Path::new("/nonexistent"));
        assert_eq!(&e[..11], b"X          ");
    }
}
