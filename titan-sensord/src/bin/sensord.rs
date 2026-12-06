//! titan-sensord: the one owner of the SCP hub's sensors (docs/sensord.md). It holds one IIO
//! buffer per sensor in use and serves any number of clients over a SOCK_SEQPACKET socket
//! (/run/titan-sensors.sock; protocol in the library, titan_sensors). Each sensor runs only
//! while someone listens, at the highest rate any subscriber asked for (at most 100 Hz; 50 when
//! none says), and each client gets its own decimation. The derived streams (gravity, motion,
//! spin) are computed here once for everyone. While the screen is off (titan-powerkey's
//! /run/titan/screen.off) only subscriptions marked keep are served, so a forgotten reader
//! doesn't keep the hub working.
//!
//!     titan-sensord [-v] [--fake [tilt=X,Y] [shake=AMP,HZ] [spin=RAD_S] [light=LUX] [prox=0|1]]
//!
//! --fake serves made-up readings instead of the hardware (tests and screenshots without a
//! phone, through the real client path): the phone held still with the screen's up at (X, Y)
//! (x right, y down; 0,0 flat), optionally shaken along x (AMP m/s² at HZ), turning at RAD_S
//! about the screen's normal, with the light and proximity given. -v logs subscriptions.

use std::{
    collections::BTreeMap,
    f64::consts::PI,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use titan_sensors::{
    FLAG_INITIAL, FLAG_STATUS, RECORD, Record,
    filters::{self, G},
    iio, now_ns, stream_id, stream_name,
};

const MAX_HZ: u32 = 100;
const DEFAULT_HZ: u32 = 50;
const SCREEN_OFF: &str = "/run/titan/screen.off";
const ACC: u8 = 1;
const GYRO: u8 = 2;
const GRAVITY: u8 = 6;
const MOTION: u8 = 7;
const SPIN: u8 = 8;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// the hardware stream a stream reads (derived ones: their sensor's)
fn sensor_of(id: u8) -> u8 {
    match id {
        GRAVITY | MOTION => ACC,
        SPIN => GYRO,
        x => x,
    }
}

fn on_change(id: u8) -> bool {
    id == 4 || id == 5
}

/// made-up readings (--fake)
#[derive(Clone, Copy)]
struct Fake {
    tilt: (f64, f64),
    shake: (f64, f64),
    spin: f64,
    light: f64,
    prox: f64,
}

impl Fake {
    fn parse(args: &[String]) -> Fake {
        let mut f = Fake { tilt: (0.0, -1.0), shake: (0.0, 1.0), spin: 0.0, light: 120.0, prox: 1.0 };
        for a in args {
            let Some((k, v)) = a.split_once('=') else { continue };
            let nums: Vec<f64> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
            match (k, nums.as_slice()) {
                ("tilt", [x, y]) => f.tilt = (*x, *y),
                ("shake", [a, hz]) => f.shake = (*a, *hz),
                ("spin", [w]) => f.spin = *w,
                ("light", [l]) => f.light = *l,
                ("prox", [p]) => f.prox = *p,
                _ => eprintln!("titan-sensord: ignoring --fake {a}"),
            }
        }
        f
    }

    /// the reading of sensor id at t (ns)
    fn value(&self, id: u8, t: u64) -> [f64; 3] {
        let (ux, uy) = self.tilt;
        let s = t as f64 / 1e9;
        match id {
            // at rest the accelerometer reads gravity's reaction: up is (x, -y) on the screen
            ACC => [ux * G + self.shake.0 * (2.0 * PI * self.shake.1 * s).sin(), -uy * G, (1.0 - ux * ux - uy * uy).max(0.0).sqrt() * G],
            GYRO => [0.0, 0.0, self.spin],
            3 => [20.0, 0.0, -40.0],
            4 => [self.light, 0.0, 0.0],
            _ => [self.prox, 0.0, 0.0],
        }
    }
}

enum Src {
    Real(iio::Buffer),
    /// the next sample's time
    Fake(u64),
    /// an on-change sensor being started on a helper thread (its direct read can take the
    /// driver's whole 1 s timeout when nothing changes: proximity, held still)
    Opening,
}

/// a started on-change sensor: id, its state read directly (if it could be), its buffer
type Opened = (u8, Option<f64>, Option<iio::Buffer>);

struct Sensor {
    id: u8,
    src: Option<Src>,
    rate: u32,
    /// an on-change sensor's state
    last: Option<Record>,
}

struct Sub {
    hz: u32,
    keep: bool,
    /// when the next reading is due (decimated streams)
    due: Option<u64>,
}

struct Client {
    fd: OwnedFd,
    subs: BTreeMap<u8, Sub>,
    out: Vec<u8>,
    dead: bool,
}

impl Client {
    fn push(&mut self, r: Record) {
        r.encode(&mut self.out);
    }

    fn flush(&mut self) {
        // one packet, whole records; a client that doesn't keep up loses readings, not its link
        let max = RECORD * 256;
        let mut off = 0;
        while off < self.out.len() {
            let n = (self.out.len() - off).min(max);
            let r = unsafe { libc::send(self.fd.as_raw_fd(), self.out[off..].as_ptr().cast(), n, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
            if r < 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::WouldBlock {
                    self.dead = true;
                }
                break;
            }
            off += n;
        }
        self.out.clear();
    }
}

struct Server {
    fake: Option<Fake>,
    verbose: bool,
    sensors: Vec<Sensor>,
    clients: Vec<Client>,
    screen_off: bool,
    acc: filters::Accel,
    spin: filters::Spin,
    /// on-change sensors started on helper threads come back here; a byte on the pipe wakes
    /// the loop
    opened_tx: mpsc::Sender<Opened>,
    opened_rx: mpsc::Receiver<Opened>,
    wake: (OwnedFd, OwnedFd),
}

impl Server {
    fn sensor(&mut self, id: u8) -> &mut Sensor {
        self.sensors.iter_mut().find(|s| s.id == id).unwrap()
    }

    fn available(&self, id: u8) -> bool {
        let sid = sensor_of(id);
        self.fake.is_some() || stream_name(sid).and_then(iio::kind).and_then(iio::device).is_some()
    }

    fn active(&self, sub: &Sub) -> bool {
        !self.screen_off || sub.keep
    }

    /// open what's wanted at the rate wanted, close what isn't
    fn reconcile(&mut self) {
        for i in 0..self.sensors.len() {
            let id = self.sensors[i].id;
            let mut want: Option<u32> = None;
            for c in &self.clients {
                for (sid, sub) in &c.subs {
                    if sensor_of(*sid) == id && self.active(sub) {
                        let hz = if sub.hz == 0 { DEFAULT_HZ } else { sub.hz.min(MAX_HZ) };
                        want = Some(want.map_or(hz, |w| w.max(hz)));
                    }
                }
            }
            let fake = self.fake;
            let s = &mut self.sensors[i];
            match (want, s.src.is_some()) {
                (None, true) => {
                    s.src = None;
                    if self.verbose {
                        eprintln!("titan-sensord: {} off", stream_name(id).unwrap());
                    }
                }
                (Some(hz), false) => {
                    let name = stream_name(id).unwrap();
                    if let Some(f) = fake {
                        s.src = Some(Src::Fake(now_ns()));
                        if on_change(id) {
                            s.last = Some(record(id, FLAG_INITIAL, f.value(id, 0), [0.0; 2], now_ns()));
                        }
                    } else if on_change(id) {
                        // its state, read while none of its buffers runs, then its buffer: on a
                        // helper thread, the loop goes on meanwhile
                        s.src = Some(Src::Opening);
                        let tx = self.opened_tx.clone();
                        let wake = self.wake.1.as_raw_fd();
                        std::thread::spawn(move || {
                            let v = iio::kind(name).and_then(iio::direct);
                            let _ = tx.send((id, v, iio::Buffer::open(name, hz)));
                            unsafe { libc::write(wake, [1u8].as_ptr().cast(), 1) };
                        });
                    } else {
                        s.src = iio::Buffer::open(name, hz).map(Src::Real);
                        if s.src.is_none() {
                            eprintln!("titan-sensord: can't start {name} (no free buffer?)");
                        }
                    }
                    s.rate = hz;
                    if id == ACC {
                        self.acc.reset();
                    }
                    if id == GYRO {
                        self.spin.reset();
                    }
                    if self.verbose {
                        eprintln!("titan-sensord: {name} on at {hz} Hz");
                    }
                }
                (Some(hz), true) if hz != s.rate => {
                    if let Some(Src::Real(b)) = &s.src {
                        b.set_rate(hz);
                    }
                    s.rate = hz;
                    if self.verbose {
                        eprintln!("titan-sensord: {} at {hz} Hz", stream_name(id).unwrap());
                    }
                }
                _ => {}
            }
        }
    }

    /// on-change sensors their helper threads started: their state to every active subscriber
    fn opened(&mut self) {
        let mut b = [0u8; 64];
        while unsafe { libc::read(self.wake.0.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) } > 0 {}
        while let Ok((id, v, buf)) = self.opened_rx.try_recv() {
            let s = self.sensor(id);
            if !matches!(s.src, Some(Src::Opening)) {
                continue; // unwanted meanwhile: the buffer closes as it's dropped
            }
            let name = stream_name(id).unwrap();
            if buf.is_none() {
                eprintln!("titan-sensord: can't start {name} (no free buffer?)");
            }
            s.src = buf.map(Src::Real);
            if let Some(v) = v {
                s.last = Some(record(id, FLAG_INITIAL, [v, 0.0, 0.0], [0.0; 2], now_ns()));
            }
            if let Some(r) = self.sensor(id).last {
                let screen_off = self.screen_off;
                for c in &mut self.clients {
                    if c.subs.get(&id).is_some_and(|sub| !screen_off || sub.keep) {
                        c.push(Record { flags: FLAG_INITIAL, ..r });
                    }
                }
            }
            if self.verbose {
                eprintln!("titan-sensord: {name} started{}", if v.is_some() { "" } else { " (its state unknown until it changes)" });
            }
        }
    }

    fn command(&mut self, ci: usize, line: &str) {
        let w: Vec<&str> = line.split_whitespace().collect();
        let (verb, name) = match w.as_slice() {
            [v, n, ..] => (*v, *n),
            _ => return,
        };
        let Some(id) = stream_id(name) else {
            eprintln!("titan-sensord: unknown stream {name:?}");
            let c = &mut self.clients[ci];
            c.push(record(0, FLAG_STATUS, [0.0; 3], [0.0; 2], now_ns()));
            return;
        };
        match verb {
            "sub" | "rate" => {
                let hz = w.get(2).and_then(|v| v.parse().ok()).unwrap_or(0);
                let keep = w.contains(&"keep");
                let ok = self.available(id);
                if self.verbose {
                    eprintln!("titan-sensord: client {} {verb} {name} {hz}{} -> {}", self.clients[ci].fd.as_raw_fd(), if keep { " keep" } else { "" }, if ok { "ok" } else { "unavailable" });
                }
                if verb == "sub" {
                    // answered at once: the client waits for it
                    self.clients[ci].push(record(id, FLAG_STATUS, [if ok { 1.0 } else { 0.0 }, 0.0, 0.0], [0.0; 2], now_ns()));
                    self.clients[ci].flush();
                }
                if !ok {
                    return;
                }
                let c = &mut self.clients[ci];
                let sub = c.subs.entry(id).or_insert(Sub { hz, keep, due: None });
                sub.hz = hz;
                if verb == "sub" {
                    sub.keep = keep;
                }
                self.reconcile();
                if verb == "sub"
                    && on_change(id)
                    && !matches!(self.sensor(id).src, Some(Src::Opening))
                    && let Some(r) = self.sensor(id).last
                {
                    self.clients[ci].push(Record { flags: FLAG_INITIAL, ..r });
                }
            }
            "unsub" => {
                self.clients[ci].subs.remove(&id);
                self.reconcile();
            }
            _ => eprintln!("titan-sensord: unknown command {line:?}"),
        }
    }

    fn read_client(&mut self, ci: usize) {
        let mut b = [0u8; 1024];
        loop {
            let n = unsafe { libc::recv(self.clients[ci].fd.as_raw_fd(), b.as_mut_ptr().cast(), b.len(), libc::MSG_DONTWAIT) };
            if n == 0 {
                self.clients[ci].dead = true;
                return;
            }
            if n < 0 {
                if io::Error::last_os_error().kind() != io::ErrorKind::WouldBlock {
                    self.clients[ci].dead = true;
                }
                return;
            }
            let text = String::from_utf8_lossy(&b[..n as usize]).to_string();
            for line in text.lines() {
                self.command(ci, line);
            }
        }
    }

    /// a sample of sensor id: its record and the derived ones, to every subscriber
    fn dispatch(&mut self, id: u8, t: u64, v: [f64; 3]) {
        let mut out = vec![record(id, 0, v, [0.0; 2], t)];
        if on_change(id) {
            self.sensor(id).last = Some(out[0]);
        }
        if id == ACC {
            let a = self.acc.feed(t, v);
            out.push(record(GRAVITY, 0, a.gravity, a.up, t));
            out.push(record(MOTION, 0, a.motion, a.motion_screen, t));
        }
        if id == GYRO {
            let w = self.spin.feed(t, v);
            out.push(record(SPIN, 0, [0.0, 0.0, w], [w, 0.0], t));
        }
        let rate = self.sensor(id).rate.max(1) as u64;
        let half = 500_000_000 / rate;
        let screen_off = self.screen_off;
        for c in &mut self.clients {
            for r in &out {
                let Some(sub) = c.subs.get_mut(&r.id) else { continue };
                if screen_off && !sub.keep {
                    continue;
                }
                // each client's own rate: the sample nearest each due time (on average exactly
                // the rate asked for, also when it doesn't divide the sensor's)
                if sub.hz > 0 && !on_change(r.id) && (sub.hz as u64) < rate {
                    let period = 1_000_000_000 / sub.hz as u64;
                    let due = sub.due.unwrap_or(t);
                    if t + half < due {
                        continue;
                    }
                    sub.due = Some(if t > due + period { t + period } else { due + period });
                }
                r.encode(&mut c.out);
            }
        }
    }

    fn sample(&mut self) {
        for i in 0..self.sensors.len() {
            let id = self.sensors[i].id;
            let rate = self.sensors[i].rate.max(1) as u64;
            let fake = self.fake;
            let samples: Vec<(u64, [f64; 3])> = match &mut self.sensors[i].src {
                Some(Src::Real(b)) => b.read(),
                Some(Src::Fake(next)) => {
                    let f = fake.unwrap();
                    let now = now_ns();
                    let mut v = Vec::new();
                    if on_change(id) {
                        // nothing changes by itself
                        *next = now;
                    } else {
                        let step = 1_000_000_000 / rate;
                        while *next <= now {
                            v.push((*next, f.value(id, *next)));
                            *next += step;
                        }
                    }
                    v
                }
                Some(Src::Opening) | None => Vec::new(),
            };
            for (t, v) in samples {
                self.dispatch(id, t, v);
            }
        }
    }

    /// the time to the next fake sample, if one runs
    fn fake_wait(&self) -> Option<Duration> {
        let now = now_ns();
        self.sensors
            .iter()
            .filter_map(|s| match s.src {
                Some(Src::Fake(next)) if !on_change(s.id) => Some(Duration::from_nanos(next.saturating_sub(now))),
                _ => None,
            })
            .min()
    }

    fn set_screen(&mut self, off: bool) {
        if off == self.screen_off {
            return;
        }
        self.screen_off = off;
        if self.verbose {
            eprintln!("titan-sensord: screen {}", if off { "off" } else { "on" });
        }
        self.reconcile();
        if !off {
            // the paused get the state of the on-change streams again
            let lasts: Vec<Record> = self.sensors.iter().filter_map(|s| s.last).collect();
            for c in &mut self.clients {
                for r in &lasts {
                    if c.subs.get(&r.id).is_some_and(|s| !s.keep) {
                        c.push(Record { flags: FLAG_INITIAL, ..*r });
                    }
                }
            }
        }
    }
}

fn record(id: u8, flags: u8, v: [f64; 3], screen: [f64; 2], t: u64) -> Record {
    Record { id, flags, accuracy: 0, v: v.map(|x| x as f32), screen: screen.map(|x| x as f32), t }
}

fn listen(path: &str) -> io::Result<OwnedFd> {
    let fd = titan_sensors::seqpacket()?;
    // a stale socket from a run that didn't end cleanly; a live server answers a connect
    if Path::new(path).exists() {
        if titan_sensors::Client::connect().is_some() {
            return Err(io::Error::new(io::ErrorKind::AddrInUse, "another titan-sensord is running"));
        }
        let _ = std::fs::remove_file(path);
    }
    titan_sensors::bind(fd.as_raw_fd(), path)?;
    // root and the session's apps (the titan group; root alone without it)
    titan_session::share(path, 0o660, 0o660)?;
    if unsafe { libc::listen(fd.as_raw_fd(), 16) } < 0 {
        return Err(io::Error::last_os_error());
    }
    titan_sensors::set_nonblocking(fd.as_raw_fd());
    Ok(fd)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let verbose = args.iter().any(|a| a == "-v");
    let fake = args.iter().position(|a| a == "--fake").map(|i| Fake::parse(&args[i + 1..]));
    let path = titan_sensors::sock_path();
    let lfd = match listen(&path) {
        Ok(fd) => fd,
        Err(e) => {
            eprintln!("titan-sensord: {path}: {e}");
            std::process::exit(1);
        }
    };
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    eprintln!("titan-sensord: serving {path}{}", if fake.is_some() { " (fake readings)" } else { "" });
    let (opened_tx, opened_rx) = mpsc::channel();
    let wake = {
        let mut p = [0; 2];
        if unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } < 0 {
            eprintln!("titan-sensord: pipe: {}", io::Error::last_os_error());
            std::process::exit(1);
        }
        unsafe { (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1])) }
    };
    let mut srv = Server {
        fake,
        verbose,
        sensors: (1..=5).map(|id| Sensor { id, src: None, rate: 0, last: None }).collect(),
        clients: Vec::new(),
        screen_off: Path::new(SCREEN_OFF).exists(),
        acc: filters::Accel::default(),
        spin: filters::Spin::default(),
        opened_tx,
        opened_rx,
        wake,
    };
    let mut screen_checked = Instant::now();
    while !STOP.load(Ordering::SeqCst) {
        let mut fds = vec![
            libc::pollfd { fd: lfd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: srv.wake.0.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        for c in &srv.clients {
            fds.push(libc::pollfd { fd: c.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        }
        let nclients = srv.clients.len();
        for s in &srv.sensors {
            if let Some(Src::Real(b)) = &s.src {
                fds.push(libc::pollfd { fd: b.fd(), events: libc::POLLIN, revents: 0 });
            }
        }
        // the screen is checked twice a second; fake samples come on time
        let wait = srv.fake_wait().map_or(Duration::from_millis(500), |d| d.min(Duration::from_millis(500)));
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, wait.as_millis() as i32) };
        if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            eprintln!("titan-sensord: poll: {}", io::Error::last_os_error());
            break;
        }
        if fds[0].revents & libc::POLLIN != 0 {
            loop {
                let c = unsafe { libc::accept4(lfd.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK) };
                if c < 0 {
                    break;
                }
                srv.clients.push(Client { fd: unsafe { OwnedFd::from_raw_fd(c) }, subs: BTreeMap::new(), out: Vec::new(), dead: false });
            }
        }
        if fds[1].revents & libc::POLLIN != 0 {
            srv.opened();
        }
        for i in 0..nclients {
            let ev = fds[2 + i].revents;
            if ev & (libc::POLLHUP | libc::POLLERR) != 0 {
                srv.clients[i].dead = true;
            } else if ev & libc::POLLIN != 0 {
                srv.read_client(i);
            }
        }
        if screen_checked.elapsed() >= Duration::from_millis(500) {
            screen_checked = Instant::now();
            srv.set_screen(Path::new(SCREEN_OFF).exists());
        }
        srv.sample();
        for c in &mut srv.clients {
            if !c.out.is_empty() && !c.dead {
                c.flush();
            }
        }
        let before = srv.clients.len();
        srv.clients.retain(|c| !c.dead);
        if srv.clients.len() != before {
            srv.reconcile();
        }
    }
    drop(srv);
    let _ = std::fs::remove_file(&path);
    eprintln!("titan-sensord: stopped");
}
