//! The keyboard's touchpad as evdev reports it: finding its event device, its axes, and turning
//! its events into frames of contacts.
//!
//! The pad is a Synaptics RMI4 controller (F12 2D) on i2c, `Synaptics 63022-001`
//! (docs/drivers/touchpad.md). It reports type-B multitouch: 4 slots, ABS_MT_POSITION_X/Y over
//! 0..720 x 0..360 at 11 and 13 units/mm (a 65 x 28 mm surface), ABS_MT_PRESSURE 0..255 and
//! ABS_MT_TOUCH_MAJOR 0..15, plus BTN_TOUCH and the single-touch ABS_X/Y. The tracker also takes
//! a single-touch-only device (ABS_X/Y and BTN_TOUCH) and a relative one (REL_X/Y, integrated
//! into a cursor), so the app works with whatever TITAN_TOUCHPAD names.

use std::{
    fs::File,
    io::Read,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

pub const NAME: &str = "Synaptics 63022-001";

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;
pub const SYN_REPORT: u16 = 0;
pub const SYN_DROPPED: u16 = 3;
pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_PRESSURE: u16 = 0x18;
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_TOUCH_MAJOR: u16 = 0x30;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;
pub const ABS_MT_PRESSURE: u16 = 0x3a;
pub const BTN_TOUCH: u16 = 0x14a;
const INPUT_PROP_POINTER: usize = 0;

/// _IOR('E', 0x40 + abs, struct input_absinfo): 24 bytes
const fn eviocgabs(code: u16) -> libc::c_ulong {
    (2 << 30) | (24 << 16) | ((b'E' as libc::c_ulong) << 8) | (0x40 + code as libc::c_ulong)
}

/// struct input_event on a 64-bit kernel: a timeval (two longs), type, code, value
const EVENT_SIZE: usize = 24;
/// slots the tracker keeps (the pad has 4)
const MAX_SLOTS: usize = 16;

/// one axis: its range and resolution (units per mm; 0 if the driver doesn't say)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Axis {
    pub min: i32,
    pub max: i32,
    pub res: i32,
}

impl Axis {
    pub fn span(&self) -> i32 {
        (self.max - self.min).max(1)
    }

    /// its length in mm (10 units per mm when there's no resolution)
    pub fn mm(&self) -> f64 {
        self.span() as f64 / if self.res > 0 { self.res as f64 } else { 10.0 }
    }

    /// a value as a fraction of the range, 0..1
    pub fn norm(&self, v: i32) -> f64 {
        ((v - self.min) as f64 / self.span() as f64).clamp(0.0, 1.0)
    }
}

/// the surface: its two axes
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub x: Axis,
    pub y: Axis,
}

impl Geometry {
    /// the stock driver's 720 x 360 surface at the resolutions our driver reports
    pub const DEFAULT: Geometry = Geometry { x: Axis { min: 0, max: 720, res: 11 }, y: Axis { min: 0, max: 360, res: 13 } };

    pub fn width_mm(&self) -> f64 {
        self.x.mm()
    }

    pub fn height_mm(&self) -> f64 {
        self.y.mm()
    }

    /// a position as fractions of the surface, (0..1, 0..1)
    pub fn norm(&self, x: i32, y: i32) -> (f64, f64) {
        (self.x.norm(x), self.y.norm(y))
    }

    /// a position in mm from the surface's top left
    pub fn mm(&self, x: i32, y: i32) -> (f64, f64) {
        let (u, v) = self.norm(x, y);
        (u * self.width_mm(), v * self.height_mm())
    }
}

/// a finger on the pad
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    pub slot: usize,
    /// the tracking id: the same for as long as this finger stays down
    pub id: i32,
    pub x: i32,
    pub y: i32,
    /// 0..255 (0 when not reported)
    pub pressure: i32,
    /// the touch's major axis, 0..15 on this pad (0 when not reported)
    pub major: i32,
}

/// the fingers down at one SYN_REPORT; time in seconds (the event's timestamp)
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub time: f64,
    pub contacts: Vec<Contact>,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    id: Option<i32>,
    x: i32,
    y: i32,
    pressure: i32,
    major: i32,
}

/// Turns a device's events into frames: type-B multitouch slots, else single touch (ABS_X/Y
/// while BTN_TOUCH), else relative motion integrated into a cursor that counts as a contact in
/// the frames it moves in.
pub struct Tracker {
    geometry: Geometry,
    slots: [Slot; MAX_SLOTS],
    slot: usize,
    /// the device has sent multitouch events
    mt: bool,
    /// events were lost (SYN_DROPPED): ignore the rest until the next SYN_REPORT
    dropped: bool,
    single: Slot,
    touching: bool,
    /// the relative cursor, and whether it moved in this frame
    cursor: (i32, i32),
    moved: bool,
    next_id: i32,
}

impl Tracker {
    pub fn new(geometry: Geometry) -> Self {
        Tracker {
            geometry,
            slots: [Slot::default(); MAX_SLOTS],
            slot: 0,
            mt: false,
            dropped: false,
            single: Slot::default(),
            touching: false,
            cursor: ((geometry.x.min + geometry.x.max) / 2, (geometry.y.min + geometry.y.max) / 2),
            moved: false,
            next_id: 0,
        }
    }

    /// one event; a frame at each SYN_REPORT
    pub fn feed(&mut self, time: f64, kind: u16, code: u16, value: i32) -> Option<Frame> {
        match (kind, code) {
            (EV_SYN, SYN_REPORT) => {
                if self.dropped {
                    // the device's state is unknown until it reports again: start afresh
                    self.dropped = false;
                    self.moved = false;
                    return None;
                }
                let f = Frame { time, contacts: self.contacts() };
                self.moved = false;
                return Some(f);
            }
            (EV_SYN, SYN_DROPPED) => {
                self.dropped = true;
                self.slots = [Slot::default(); MAX_SLOTS];
                self.touching = false;
                return None;
            }
            _ if self.dropped => return None,
            _ => {}
        }
        match kind {
            EV_ABS => self.abs(code, value),
            EV_KEY if code == BTN_TOUCH => self.touching = value != 0,
            EV_REL => {
                let g = self.geometry;
                match code {
                    REL_X => self.cursor.0 = (self.cursor.0 + value).clamp(g.x.min, g.x.max),
                    REL_Y => self.cursor.1 = (self.cursor.1 + value).clamp(g.y.min, g.y.max),
                    _ => return None,
                }
                self.moved = true;
            }
            _ => {}
        }
        None
    }

    fn abs(&mut self, code: u16, value: i32) {
        if code == ABS_MT_SLOT {
            self.mt = true;
            self.slot = value.max(0) as usize;
            return;
        }
        if (ABS_MT_TOUCH_MAJOR..=ABS_MT_PRESSURE).contains(&code) {
            self.mt = true;
            let Some(s) = self.slots.get_mut(self.slot) else { return };
            match code {
                ABS_MT_TRACKING_ID => s.id = (value >= 0).then_some(value),
                ABS_MT_POSITION_X => s.x = value,
                ABS_MT_POSITION_Y => s.y = value,
                ABS_MT_PRESSURE => s.pressure = value,
                ABS_MT_TOUCH_MAJOR => s.major = value,
                _ => {}
            }
            return;
        }
        match code {
            ABS_X => self.single.x = value,
            ABS_Y => self.single.y = value,
            ABS_PRESSURE => self.single.pressure = value,
            _ => {}
        }
    }

    fn contacts(&mut self) -> Vec<Contact> {
        if self.mt {
            return self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(slot, s)| s.id.map(|id| Contact { slot, id, x: s.x, y: s.y, pressure: s.pressure, major: s.major }))
                .collect();
        }
        if self.touching {
            self.single.id = Some(self.next_id);
            let s = self.single;
            return vec![Contact { slot: 0, id: self.next_id, x: s.x, y: s.y, pressure: s.pressure, major: 0 }];
        }
        // a lifted single touch gets a new id next time, so its stroke doesn't join the last
        if self.single.id.take().is_some() {
            self.next_id += 1;
        }
        if self.moved {
            return vec![Contact { slot: 0, id: -1, x: self.cursor.0, y: self.cursor.1, pressure: 0, major: 0 }];
        }
        Vec::new()
    }
}

/// a sysfs bitmask (capabilities/abs, properties: hex longs, the most significant first) has
/// this bit
pub fn has_bit(mask: &str, bit: usize) -> bool {
    let words: Vec<u64> = mask.split_whitespace().rev().filter_map(|w| u64::from_str_radix(w, 16).ok()).collect();
    words.get(bit / 64).is_some_and(|w| w >> (bit % 64) & 1 == 1)
}

fn read_sys(p: &Path) -> String {
    std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// the touchpad's event device and its name: TITAN_TOUCHPAD if set, else the device named NAME,
/// else the first pointer-like device with multitouch positions (INPUT_PROP_POINTER, a touchpad)
pub fn find_device() -> Option<(PathBuf, String)> {
    if let Ok(p) = std::env::var("TITAN_TOUCHPAD") {
        let node = Path::new(&p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let name = read_sys(&Path::new("/sys/class/input").join(node).join("device/name"));
        return Some((PathBuf::from(p), if name.is_empty() { "touchpad".into() } else { name }));
    }
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/sys/class/input")
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("event")))
        .collect();
    nodes.sort_by_key(|p| p.file_name().and_then(|n| n.to_str()?.trim_start_matches("event").parse::<u32>().ok()).unwrap_or(u32::MAX));
    let dev = |p: &Path| PathBuf::from("/dev/input").join(p.file_name().unwrap());
    if let Some(p) = nodes.iter().find(|p| read_sys(&p.join("device/name")) == NAME) {
        return Some((dev(p), NAME.into()));
    }
    nodes
        .iter()
        .find(|p| has_bit(&read_sys(&p.join("device/properties")), INPUT_PROP_POINTER) && has_bit(&read_sys(&p.join("device/capabilities/abs")), ABS_MT_POSITION_X as usize))
        .map(|p| (dev(p), read_sys(&p.join("device/name"))))
}

/// an axis's range and resolution (EVIOCGABS), if the device has it
fn absinfo(fd: i32, code: u16) -> Option<Axis> {
    let mut a = [0i32; 6]; // value, minimum, maximum, fuzz, flat, resolution
    // SAFETY: EVIOCGABS fills a 24-byte struct input_absinfo, which `a` is
    let r = unsafe { libc::ioctl(fd, eviocgabs(code) as _, a.as_mut_ptr()) };
    (r == 0 && a[2] > a[1]).then_some(Axis { min: a[1], max: a[2], res: a[5] })
}

/// the device's surface: the multitouch axes, else the single-touch ones, else the default
pub fn geometry(fd: i32) -> Geometry {
    let x = absinfo(fd, ABS_MT_POSITION_X).or_else(|| absinfo(fd, ABS_X));
    let y = absinfo(fd, ABS_MT_POSITION_Y).or_else(|| absinfo(fd, ABS_Y));
    match (x, y) {
        (Some(x), Some(y)) => Geometry { x, y },
        _ => Geometry::DEFAULT,
    }
}

/// the device being read
#[derive(Clone, Debug)]
pub struct Device {
    pub path: PathBuf,
    pub name: String,
    pub geometry: Geometry,
}

/// what the reader has for the app
#[derive(Default)]
pub struct Inbox {
    pub frames: Vec<Frame>,
    pub events: u64,
    pub device: Option<Device>,
    pub error: Option<String>,
    /// bumped when device or error change
    pub generation: u64,
}

/// shared between the reader thread and the app
#[derive(Default)]
pub struct Shared {
    pub inbox: Mutex<Inbox>,
}

impl Shared {
    pub fn new() -> Arc<Shared> {
        Arc::new(Shared::default())
    }

    fn set_state(&self, device: Option<Device>, error: Option<String>) {
        let mut i = self.inbox.lock().unwrap();
        i.device = device;
        i.error = error;
        i.generation += 1;
    }
}

/// at most this many frames wait for the app (it drains them every frame)
const QUEUE: usize = 1024;

/// Read the touchpad on a thread of its own, for good: find it, read its events into frames
/// in `shared`, and when it goes away (or isn't there) try again every 2 s.
pub fn spawn_reader(shared: Arc<Shared>) {
    std::thread::Builder::new()
        .name("touchpad".into())
        .spawn(move || {
            loop {
                let err = read_device(&shared);
                shared.set_state(None, Some(err));
                std::thread::sleep(Duration::from_secs(2));
            }
        })
        .expect("touchpad thread");
}

/// read one device until it fails; why it stopped
fn read_device(shared: &Shared) -> String {
    let Some((path, name)) = find_device() else { return "No touchpad found".into() };
    let mut f = match File::open(&path) {
        Ok(f) => f,
        Err(e) => return format!("{}: {e}", path.display()),
    };
    let fd = f.as_raw_fd();
    let geometry = geometry(fd);
    shared.set_state(Some(Device { path: path.clone(), name, geometry }), None);
    let mut tracker = Tracker::new(geometry);
    let mut buf = [0u8; EVENT_SIZE * 64];
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) => return format!("{}: closed", path.display()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return format!("{}: {e}", path.display()),
        };
        let mut frames = Vec::new();
        for ev in buf[..n].chunks_exact(EVENT_SIZE) {
            let (time, kind, code, value) = parse_event(ev);
            if let Some(fr) = tracker.feed(time, kind, code, value) {
                frames.push(fr);
            }
        }
        let mut i = shared.inbox.lock().unwrap();
        i.events += (n / EVENT_SIZE) as u64;
        i.frames.extend(frames);
        let extra = i.frames.len().saturating_sub(QUEUE);
        i.frames.drain(..extra);
    }
}

/// a struct input_event: (seconds, type, code, value)
pub fn parse_event(ev: &[u8]) -> (f64, u16, u16, i32) {
    let i64_at = |o: usize| i64::from_ne_bytes(ev[o..o + 8].try_into().unwrap());
    let time = i64_at(0) as f64 + i64_at(8) as f64 * 1e-6;
    let kind = u16::from_ne_bytes([ev[16], ev[17]]);
    let code = u16::from_ne_bytes([ev[18], ev[19]]);
    let value = i32::from_ne_bytes(ev[20..24].try_into().unwrap());
    (time, kind, code, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(t: &mut Tracker, evs: &[(u16, u16, i32)]) -> Vec<Frame> {
        evs.iter().enumerate().filter_map(|(i, &(k, c, v))| t.feed(i as f64, k, c, v)).collect()
    }

    const SYN: (u16, u16, i32) = (EV_SYN, SYN_REPORT, 0);

    #[test]
    fn ioctl_numbers() {
        assert_eq!(eviocgabs(ABS_MT_POSITION_X), 0x8018_4575);
    }

    #[test]
    fn two_fingers_then_lift() {
        let mut t = Tracker::new(Geometry::DEFAULT);
        let f = run(
            &mut t,
            &[
                (EV_ABS, ABS_MT_SLOT, 0),
                (EV_ABS, ABS_MT_TRACKING_ID, 7),
                (EV_ABS, ABS_MT_POSITION_X, 100),
                (EV_ABS, ABS_MT_POSITION_Y, 200),
                (EV_ABS, ABS_MT_PRESSURE, 190),
                (EV_ABS, ABS_MT_SLOT, 1),
                (EV_ABS, ABS_MT_TRACKING_ID, 8),
                (EV_ABS, ABS_MT_POSITION_X, 600),
                (EV_ABS, ABS_MT_POSITION_Y, 300),
                (EV_KEY, BTN_TOUCH, 1),
                SYN,
                // the second finger moves; slot 1 is still current
                (EV_ABS, ABS_MT_POSITION_X, 610),
                SYN,
                (EV_ABS, ABS_MT_SLOT, 0),
                (EV_ABS, ABS_MT_TRACKING_ID, -1),
                SYN,
                (EV_ABS, ABS_MT_SLOT, 1),
                (EV_ABS, ABS_MT_TRACKING_ID, -1),
                (EV_KEY, BTN_TOUCH, 0),
                SYN,
            ],
        );
        assert_eq!(f.len(), 4);
        assert_eq!(f[0].contacts, vec![
            Contact { slot: 0, id: 7, x: 100, y: 200, pressure: 190, major: 0 },
            Contact { slot: 1, id: 8, x: 600, y: 300, pressure: 0, major: 0 },
        ]);
        assert_eq!(f[1].contacts[1].x, 610);
        assert_eq!(f[1].contacts[0].x, 100);
        assert_eq!(f[2].contacts.len(), 1);
        assert_eq!(f[2].contacts[0].id, 8);
        assert!(f[3].contacts.is_empty());
    }

    #[test]
    fn dropped_events_are_skipped() {
        let mut t = Tracker::new(Geometry::DEFAULT);
        let f = run(
            &mut t,
            &[
                (EV_ABS, ABS_MT_TRACKING_ID, 1),
                (EV_ABS, ABS_MT_POSITION_X, 50),
                SYN,
                (EV_SYN, SYN_DROPPED, 0),
                (EV_ABS, ABS_MT_POSITION_X, 60),
                SYN, // ends the dropped stretch: no frame
                (EV_ABS, ABS_MT_TRACKING_ID, 2),
                (EV_ABS, ABS_MT_POSITION_X, 70),
                SYN,
            ],
        );
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].contacts[0].x, 50);
        assert_eq!(f[1].contacts, vec![Contact { slot: 0, id: 2, x: 70, y: 0, pressure: 0, major: 0 }]);
    }

    #[test]
    fn single_touch_device() {
        let mut t = Tracker::new(Geometry::DEFAULT);
        let f = run(&mut t, &[(EV_ABS, ABS_X, 10), (EV_ABS, ABS_Y, 20), (EV_KEY, BTN_TOUCH, 1), SYN, (EV_KEY, BTN_TOUCH, 0), SYN]);
        assert_eq!(f[0].contacts, vec![Contact { slot: 0, id: 0, x: 10, y: 20, pressure: 0, major: 0 }]);
        assert!(f[1].contacts.is_empty());
    }

    #[test]
    fn relative_device_moves_a_cursor() {
        let mut t = Tracker::new(Geometry::DEFAULT);
        let f = run(&mut t, &[(EV_REL, REL_X, 30), (EV_REL, REL_Y, -500), SYN, SYN]);
        assert_eq!((f[0].contacts[0].x, f[0].contacts[0].y), (390, 0));
        assert!(f[1].contacts.is_empty(), "no motion, no contact");
    }

    #[test]
    fn bitmasks() {
        // the pad's capabilities/abs and properties, as read on the phone
        let abs = "6f3800001000003";
        for b in [0, 1, 0x18, 0x2f, 0x30, 0x31, 0x35, 0x36, 0x39, 0x3a] {
            assert!(has_bit(abs, b), "bit {b:#x}");
        }
        assert!(!has_bit(abs, 2));
        assert!(has_bit("1", INPUT_PROP_POINTER));
        assert!(has_bit("1 0", 64));
        assert!(!has_bit("1 0", 0));
        assert!(!has_bit("", 0));
    }

    #[test]
    fn surface() {
        let g = Geometry::DEFAULT;
        assert!((g.width_mm() - 65.45).abs() < 0.01);
        assert!((g.height_mm() - 27.69).abs() < 0.01);
        assert_eq!(g.norm(360, 360), (0.5, 1.0));
        assert_eq!(g.norm(-5, 999), (0.0, 1.0));
    }

    #[test]
    fn event_layout() {
        let mut ev = [0u8; EVENT_SIZE];
        ev[0..8].copy_from_slice(&5i64.to_ne_bytes());
        ev[8..16].copy_from_slice(&250_000i64.to_ne_bytes());
        ev[16..18].copy_from_slice(&EV_ABS.to_ne_bytes());
        ev[18..20].copy_from_slice(&ABS_MT_POSITION_Y.to_ne_bytes());
        ev[20..24].copy_from_slice(&(-3i32).to_ne_bytes());
        assert_eq!(parse_event(&ev), (5.25, EV_ABS, ABS_MT_POSITION_Y, -3));
    }
}
