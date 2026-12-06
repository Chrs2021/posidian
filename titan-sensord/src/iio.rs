//! The SCP sensor hub's IIO devices (our mt6771-scp driver on Linux 6.12; docs/mainline.md):
//! scp-accel, scp-gyro, scp-magn (x, y, z as s32, then an s64 timestamp: 24-byte records) and
//! scp-light, scp-proximity (one s32, then the timestamp: 16 bytes, sent on change only). Each
//! device has 4 buffers, one per reader: a reader claims a free one (IIO_BUFFER_GET_FD_IOCTL).
//! The accelerometer and gyroscope are one chip whose firmware powers up only through the
//! gyroscope; the driver runs the gyroscope on the hub whenever either is wanted, so readers
//! needn't know.

use std::{
    fs,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
};

const IIO: &str = "/sys/bus/iio/devices";
const IIO_BUFFER_GET_FD_IOCTL: libc::c_ulong = 0xc004_6991; // _IOWR('i', 0x91, int)

/// a sensor: stream name, IIO device name, channel type (vector sensors: its sampling frequency
/// and scale attributes), its direct-read attribute (on-change sensors), the factor from the
/// scaled value to the stream's unit
pub struct Kind {
    pub stream: &'static str,
    pub device: &'static str,
    pub vector: Option<&'static str>,
    pub direct: Option<&'static str>,
    pub factor: f64,
}

pub const KINDS: &[Kind] = &[
    Kind { stream: "acc", device: "scp-accel", vector: Some("accel"), direct: None, factor: 1.0 },
    Kind { stream: "gyro", device: "scp-gyro", vector: Some("anglvel"), direct: None, factor: 1.0 },
    // the scale is in gauss: 100 uT
    Kind { stream: "mag", device: "scp-magn", vector: Some("magn"), direct: None, factor: 100.0 },
    Kind { stream: "light", device: "scp-light", vector: None, direct: Some("in_illuminance_input"), factor: 1.0 },
    Kind { stream: "prox", device: "scp-proximity", vector: None, direct: Some("in_proximity_raw"), factor: 1.0 },
];

pub fn kind(stream: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.stream == stream)
}

fn read(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

/// the device's sysfs directory
pub fn device(kind: &Kind) -> Option<PathBuf> {
    fs::read_dir(IIO).ok()?.flatten().map(|e| e.path()).find(|p| read(&p.join("name")).as_deref() == Some(kind.device))
}

/// an on-change sensor's state, read directly (possible only while none of its buffers runs)
pub fn direct(kind: &Kind) -> Option<f64> {
    let dev = device(kind)?;
    read(&dev.join(kind.direct?))?.parse::<f64>().ok().map(|v| v * kind.factor)
}

/// a started buffer of one sensor, this reader's own; stopped when dropped
pub struct Buffer {
    pub kind: &'static Kind,
    fd: OwnedFd,
    dev: PathBuf,
    buf: PathBuf,
    scale: f64,
}

impl Buffer {
    /// claim a free buffer of the stream's device and start it at hz (vector sensors); None if
    /// there's no such sensor or no free buffer
    pub fn open(stream: &str, hz: u32) -> Option<Buffer> {
        let kind = kind(stream)?;
        let dev = device(kind)?;
        let node = std::ffi::CString::new(format!("/dev/{}", dev.file_name()?.to_str()?)).ok()?;
        let dfd = unsafe { libc::open(node.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if dfd < 0 {
            return None;
        }
        let mut found = None;
        for i in 0..8 {
            let mut arg: libc::c_int = i;
            if unsafe { libc::ioctl(dfd, IIO_BUFFER_GET_FD_IOCTL as _, &mut arg) } == 0 && arg >= 0 {
                found = Some((i, arg));
                break;
            }
        }
        // the node is exclusive while open: close it so others can claim their buffers
        unsafe { libc::close(dfd) };
        let (i, bfd) = found?;
        let fd = unsafe { OwnedFd::from_raw_fd(bfd) };
        crate::set_nonblocking(fd.as_raw_fd());
        let buf = dev.join(format!("buffer{i}"));
        for e in fs::read_dir(&buf).ok()?.flatten() {
            if e.file_name().to_string_lossy().ends_with("_en") {
                let _ = fs::write(e.path(), "1");
            }
        }
        let _ = fs::write(dev.join("current_timestamp_clock"), "monotonic");
        let mut scale = 1.0;
        if let Some(t) = kind.vector {
            let _ = fs::write(dev.join(format!("in_{t}_sampling_frequency")), hz.clamp(1, 200).to_string());
            scale = read(&dev.join(format!("in_{t}_scale"))).and_then(|s| s.parse().ok()).filter(|s: &f64| *s > 0.0).unwrap_or(match kind.stream {
                "acc" => 1.0 / 1000.0,
                "gyro" => 1.0 / 7505747.0,
                _ => 1.0 / 10000.0,
            });
        }
        // the default 2 drops samples
        let _ = fs::write(buf.join("length"), if kind.vector.is_some() { "256" } else { "64" });
        if fs::write(buf.join("enable"), "1").is_err() {
            return None;
        }
        Some(Buffer { kind, fd, dev, buf, scale: scale * kind.factor })
    }

    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// a new rate (vector sensors; the device's: every reader's)
    pub fn set_rate(&self, hz: u32) {
        if let Some(t) = self.kind.vector {
            let _ = fs::write(self.dev.join(format!("in_{t}_sampling_frequency")), hz.clamp(1, 200).to_string());
        }
    }

    /// the readings waiting: (time ns, monotonic; [x, y, z] in the stream's unit; a scalar in x)
    pub fn read(&self) -> Vec<(u64, [f64; 3])> {
        let rec = if self.kind.vector.is_some() { 24 } else { 16 };
        let mut out = Vec::new();
        let mut b = [0u8; 24 * 32];
        let want = rec * 32;
        loop {
            let n = unsafe { libc::read(self.fd.as_raw_fd(), b.as_mut_ptr().cast(), want) };
            if n <= 0 {
                break;
            }
            for r in b[..n as usize].chunks_exact(rec) {
                let v = |o: usize| i32::from_le_bytes(r[o..o + 4].try_into().unwrap()) as f64 * self.scale;
                let t = i64::from_le_bytes(r[rec - 8..rec].try_into().unwrap()).max(0) as u64;
                out.push((t, if rec == 24 { [v(0), v(4), v(8)] } else { [v(0), 0.0, 0.0] }));
            }
            if (n as usize) < want {
                break;
            }
        }
        out
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        let _ = fs::write(self.buf.join("enable"), "0");
    }
}
