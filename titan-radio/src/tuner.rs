//! /dev/fm (fmradio_drv, the MT6631): tuning, the signal, scan and seek, RDS.
//!
//! Every ioctl goes through the lock: the status timer runs on the GTK thread, scan and seek on
//! a worker thread, which holds the tuner for the whole search; the status and RDS reads only try
//! the lock, so the window never waits for a search.
//!
//! Station scan and seek use the soft-mute tune ioctl, which measures a channel without unmuting
//! it; the driver calls a channel a station at a raw RSSI of -296 or above (FM_RX_RSSI_TH_LONG,
//! docs/drivers/fm.md). GETRSSI reports raw * 6 / 16 (the driver's conversion, shown as dBm by
//! MediaTek's app), so the threshold is about -111 there; scan results are converted the same way.
//!
//! TITAN_RADIO_FAKE=1: no device, a made-up band (five stations, one with RDS), for testing the
//! window headless; nothing is played.

use std::{
    io,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
};

pub const FM_DEV: &str = "/dev/fm";

// frequencies in 10 kHz units, as in the ioctls (9950 = 99.5 MHz)
pub const FREQ_MIN: i32 = 8750;
pub const FREQ_MAX: i32 = 10800;
pub const STEP: i32 = 10;

/// fm_ioctl.h: magic 0xf5; the ioctls are declared with pointer types, so the encoded size is
/// sizeof(void *) = 8, except PRE/RESTORE_SEARCH (int)
const fn iowr(nr: u64, size: u64) -> u64 {
    (3 << 30) | (size << 16) | (0xf5 << 8) | nr
}

const FM_IOCTL_POWERUP: u64 = iowr(0, 8);
const FM_IOCTL_TUNE: u64 = iowr(2, 8);
const FM_IOCTL_GETRSSI: u64 = iowr(7, 8);
const FM_IOCTL_GETCHIPID: u64 = iowr(10, 8);
const FM_IOCTL_GETMONOSTERO: u64 = iowr(13, 8);
const FM_IOCTL_RDS_ONOFF: u64 = iowr(18, 8);
const FM_IOCTL_PRE_SEARCH: u64 = iowr(45, 4);
const FM_IOCTL_RESTORE_SEARCH: u64 = iowr(46, 4);
const FM_IOCTL_SOFT_MUTE_TUNE: u64 = iowr(63, 8);

const FM_BAND_UE: u8 = 1;
const FM_SPACE_100K: u8 = 1;

/// struct fm_tune_parm
#[repr(C)]
#[derive(Default)]
struct TuneParm {
    err: u8,
    band: u8,
    space: u8,
    hilo: u8,
    deemphasis: u8,
    _pad: u8,
    freq: u16,
}

/// struct fm_softmute_tune_t
#[repr(C)]
#[derive(Default)]
struct SoftMute {
    rssi: i32,
    freq: u16,
    _pad: u16,
    valid: i32,
}

// struct rds_t (fm_rds.h) on arm64
pub const RDS_SIZE: usize = 688;
const RDS_PI: usize = 24;
const RDS_PTY: usize = 27;
const RDS_PS: usize = 248 + 3 * 8; // PS_Data.PS[3]: the twice-confirmed copy
const RDS_RT: usize = 290 + 3 * 64; // RT_Data.TextData[3]
const RDS_RT_LEN: usize = 548; // RT_Data.TextLength
const RDS_EVENT: usize = 554; // event_status
pub const RDS_EV_PI: u16 = 0x2;
pub const RDS_EV_PTY: u16 = 0x4;
pub const RDS_EV_PS: u16 = 0x8;
pub const RDS_EV_RT: u16 = 0x40;

/// what one read of the driver's struct rds_t says
pub struct RdsRead {
    pub event: u16,
    pub pi: u16,
    pub pty: u8,
    pub ps: String,
    /// the radio text, if the event says it changed
    pub rt: String,
}

/// RDS characters (the basic set is about ASCII) as a clean string
pub fn rds_text(raw: &[u8]) -> String {
    let t: String = raw.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { ' ' }).collect();
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn rds_parse(data: &[u8]) -> RdsRead {
    let u16_at = |o: usize| u16::from_ne_bytes([data[o], data[o + 1]]);
    let n = (data[RDS_RT_LEN] as usize).min(64);
    RdsRead {
        event: u16_at(RDS_EVENT),
        pi: u16_at(RDS_PI),
        pty: data[RDS_PTY],
        ps: rds_text(&data[RDS_PS..RDS_PS + 8]),
        rt: rds_text(&data[RDS_RT..RDS_RT + n]),
    }
}

/// soft-mute (raw) RSSI in GETRSSI units, as the driver converts it
pub fn dbm(raw: i32) -> i32 {
    (raw * 6) >> 4
}

pub fn wrap_freq(f: i32) -> i32 {
    if f > FREQ_MAX {
        FREQ_MIN
    } else if f < FREQ_MIN {
        FREQ_MAX
    } else {
        f
    }
}

/// the made-up band: (frequency, GETRSSI units)
const FAKE_BAND: [(i32, i32); 5] = [(8910, -80), (9330, -95), (9950, -78), (10270, -104), (10590, -88)];

pub struct Tuner {
    fd: AtomicI32,
    lock: Mutex<()>,
    fake: bool,
    /// the fake tuner's channel, and whether its RDS has been read since it was tuned
    fake_freq: AtomicI32,
    fake_rds_read: AtomicBool,
}

fn check(r: libc::c_int) -> io::Result<()> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

impl Tuner {
    pub fn new() -> Self {
        Tuner {
            fd: AtomicI32::new(-1),
            lock: Mutex::new(()),
            fake: std::env::var("TITAN_RADIO_FAKE").is_ok_and(|v| v == "1"),
            fake_freq: AtomicI32::new(0),
            fake_rds_read: AtomicBool::new(false),
        }
    }

    pub fn is_fake(&self) -> bool {
        self.fake
    }

    pub fn is_open(&self) -> bool {
        self.fd.load(Ordering::SeqCst) >= 0
    }

    pub fn open(&self) -> io::Result<()> {
        if self.is_open() {
            return Ok(());
        }
        let fd = if self.fake {
            i32::MAX // never used as a descriptor
        } else {
            let path = std::ffi::CString::new(FM_DEV).unwrap();
            let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            check(fd)?;
            fd
        };
        self.fd.store(fd, Ordering::SeqCst);
        Ok(())
    }

    /// the last close powers FM down
    pub fn close(&self) {
        let _g = self.lock.lock().unwrap();
        let fd = self.fd.swap(-1, Ordering::SeqCst);
        if fd >= 0 && !self.fake {
            unsafe { libc::close(fd) };
        }
    }

    fn ioctl<T>(&self, req: u64, arg: &mut T) -> io::Result<()> {
        check(unsafe { libc::ioctl(self.fd.load(Ordering::SeqCst), req as _, arg as *mut T) })
    }

    fn ioctl_int(&self, req: u64) -> io::Result<()> {
        check(unsafe { libc::ioctl(self.fd.load(Ordering::SeqCst), req as _, 0 as libc::c_ulong) })
    }

    fn tune_locked(&self, req: u64, freq: i32) -> io::Result<()> {
        if self.fake {
            self.fake_freq.store(freq, Ordering::SeqCst);
            self.fake_rds_read.store(false, Ordering::SeqCst);
            return Ok(());
        }
        let mut p = TuneParm { band: FM_BAND_UE, space: FM_SPACE_100K, freq: freq as u16, ..Default::default() };
        self.ioctl(req, &mut p)
    }

    pub fn power_up(&self, freq: i32) -> io::Result<()> {
        let _g = self.lock.lock().unwrap();
        self.tune_locked(FM_IOCTL_POWERUP, freq)
    }

    pub fn tune(&self, freq: i32) -> io::Result<()> {
        let _g = self.lock.lock().unwrap();
        self.tune_locked(FM_IOCTL_TUNE, freq)
    }

    pub fn rds_on(&self, on: bool) -> io::Result<()> {
        if self.fake {
            return Ok(());
        }
        let _g = self.lock.lock().unwrap();
        let mut buf = [0u8; 8];
        buf[..2].copy_from_slice(&(on as u16).to_ne_bytes());
        self.ioctl(FM_IOCTL_RDS_ONOFF, &mut buf)
    }

    pub fn chip_id(&self) -> io::Result<u16> {
        if self.fake {
            return Ok(0x6631);
        }
        let _g = self.lock.lock().unwrap();
        let mut buf = [0u8; 8];
        self.ioctl(FM_IOCTL_GETCHIPID, &mut buf)?;
        Ok(u16::from_ne_bytes([buf[0], buf[1]]))
    }

    /// the driver's struct rds_t if something changed, else None (also while a search holds the
    /// tuner)
    pub fn read_rds(&self) -> Option<RdsRead> {
        let _g = self.lock.try_lock().ok()?;
        if self.fake {
            return self.fake_rds();
        }
        let mut data = [0u8; RDS_SIZE];
        let n = unsafe { libc::read(self.fd.load(Ordering::SeqCst), data.as_mut_ptr().cast(), RDS_SIZE) };
        (n == RDS_SIZE as isize).then(|| rds_parse(&data))
    }

    /// (rssi, stereo), or None while a scan or seek holds the tuner
    pub fn status(&self) -> io::Result<Option<(i32, bool)>> {
        let Ok(_g) = self.lock.try_lock() else { return Ok(None) };
        if self.fake {
            let f = self.fake_freq.load(Ordering::SeqCst);
            let rssi = FAKE_BAND.iter().find(|s| s.0 == f).map_or(-121, |s| s.1);
            return Ok(Some((rssi, rssi > -90)));
        }
        let (mut rssi, mut stereo) = ([0u8; 8], [0u8; 8]);
        self.ioctl(FM_IOCTL_GETRSSI, &mut rssi)?;
        self.ioctl(FM_IOCTL_GETMONOSTERO, &mut stereo)?;
        Ok(Some((i32::from_ne_bytes([rssi[0], rssi[1], rssi[2], rssi[3]]), u16::from_ne_bytes([stereo[0], stereo[1]]) != 0)))
    }

    /// (raw rssi, a station)
    fn probe(&self, freq: i32) -> io::Result<(i32, bool)> {
        if self.fake {
            std::thread::sleep(std::time::Duration::from_millis(4));
            return Ok(FAKE_BAND.iter().find(|s| s.0 == freq).map_or((-2000, false), |s| (s.1 * 16 / 6, true)));
        }
        let mut p = SoftMute { freq: freq as u16, ..Default::default() };
        self.ioctl(FM_IOCTL_SOFT_MUTE_TUNE, &mut p)?;
        Ok((p.rssi, p.valid != 0))
    }

    /// a search: the channels measured muted (PRE_SEARCH), then tuned to end_on(the result), or
    /// to fallback if it failed
    fn search<R>(&self, fallback: i32, end_on: impl Fn(&R) -> i32, body: impl FnOnce() -> io::Result<R>) -> io::Result<R> {
        if !self.fake {
            self.ioctl_int(FM_IOCTL_PRE_SEARCH)?;
        }
        let res = body();
        if !self.fake {
            let _ = self.ioctl_int(FM_IOCTL_RESTORE_SEARCH);
        }
        self.tune_locked(FM_IOCTL_TUNE, res.as_ref().map_or(fallback, end_on))?;
        res
    }

    /// the next station from start in direction (+1/-1), or None; ends tuned to it (or back on
    /// start)
    pub fn seek(&self, start: i32, direction: i32, cancel: &AtomicBool) -> io::Result<Option<i32>> {
        let _g = self.lock.lock().unwrap();
        self.search(
            start,
            |found: &Option<i32>| found.unwrap_or(start),
            || {
                let mut f = start;
                for _ in 0..(FREQ_MAX - FREQ_MIN) / STEP {
                    if cancel.load(Ordering::SeqCst) {
                        break;
                    }
                    f = wrap_freq(f + direction * STEP);
                    if self.probe(f)?.1 {
                        return Ok(Some(f));
                    }
                }
                Ok(None)
            },
        )
    }

    /// (freq, rssi) of every station in the band; ends back on current. progress(fraction,
    /// freq, found) after each channel.
    pub fn scan(&self, current: i32, cancel: &AtomicBool, progress: impl Fn(f64, i32, usize)) -> io::Result<Vec<(i32, i32)>> {
        let _g = self.lock.lock().unwrap();
        self.search(
            current,
            |_| current,
            || {
                let mut stations = Vec::new();
                let mut f = FREQ_MIN;
                while f <= FREQ_MAX {
                    if cancel.load(Ordering::SeqCst) {
                        break;
                    }
                    let (rssi, valid) = self.probe(f)?;
                    if valid {
                        stations.push((f, dbm(rssi)));
                    }
                    progress((f - FREQ_MIN) as f64 / (FREQ_MAX - FREQ_MIN) as f64, f, stations.len());
                    f += STEP;
                }
                Ok(stations)
            },
        )
    }

    /// the fake station on 99.5 sends RDS: everything at once, after its first status second
    fn fake_rds(&self) -> Option<RdsRead> {
        let f = self.fake_freq.load(Ordering::SeqCst);
        if f != 9950 || self.fake_rds_read.swap(true, Ordering::SeqCst) {
            return None;
        }
        Some(RdsRead {
            event: RDS_EV_PI | RDS_EV_PTY | RDS_EV_PS | RDS_EV_RT,
            pi: 0x54a8 + 2 * 676 + 4 * 26 + 18, // WCES
            pty: 10,
            ps: "TEST FM".into(),
            rt: "Made-up radio text for the window's tests".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers() {
        // as the Python computes them (titan-radio-gui's _iowr)
        assert_eq!(FM_IOCTL_TUNE, 0xc008f502);
        assert_eq!(FM_IOCTL_PRE_SEARCH, 0xc004f52d);
        assert_eq!(FM_IOCTL_SOFT_MUTE_TUNE, 0xc008f53f);
        assert_eq!(std::mem::size_of::<TuneParm>(), 8);
        assert_eq!(std::mem::size_of::<SoftMute>(), 12);
    }

    #[test]
    fn rds_struct() {
        let mut d = [0u8; RDS_SIZE];
        d[RDS_PI..RDS_PI + 2].copy_from_slice(&0x54a8u16.to_ne_bytes());
        d[RDS_PTY] = 5;
        d[RDS_PS..RDS_PS + 8].copy_from_slice(b"RIVER\x00 1");
        d[RDS_RT..RDS_RT + 6].copy_from_slice(b"Hi  \x01x");
        d[RDS_RT_LEN] = 6;
        d[RDS_EVENT..RDS_EVENT + 2].copy_from_slice(&(RDS_EV_PS | RDS_EV_RT).to_ne_bytes());
        let r = rds_parse(&d);
        assert_eq!((r.pi, r.pty, r.ps.as_str(), r.rt.as_str(), r.event), (0x54a8, 5, "RIVER 1", "Hi x", RDS_EV_PS | RDS_EV_RT));
        assert_eq!(dbm(-296), -111);
    }
}
