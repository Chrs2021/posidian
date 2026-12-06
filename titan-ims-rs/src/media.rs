//! RTP on the IMS interface, and the phone's own earpiece and microphone. The modem's voice
//! rides RTP on the AP (not the circuit-switched path). Received frames wait in a jitter
//! buffer and a playout thread feeds them to PipeWire paced by the speaker; the microphone is
//! encoded and sent in another thread. Routed to a Bluetooth headset, both run through the
//! BTCVSD PCM and the air codec instead (bt.rs).
use crate::codec::{Codec, NO_DATA};
use crate::net;
use crate::util::{log, run};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Ipv6Addr, SocketAddrV6, UdpSocket};
use std::os::fd::AsRawFd;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep, JoinHandle};
use std::time::Duration;

const CARD: &str = "titanpocket";
const UCM: &str = "/usr/share/alsa/ucm2/Unihertz/titan-pocket/HiFi.conf";
const REC_PCM: &str = "plughw:CARD=titanpocket,DEV=2";
const EARPIECE_DB: i32 = -6; // until the volume keys set one
pub const EARPIECE_LO: i32 = -10;
pub const EARPIECE_HI: i32 = 8;
const EARPIECE_STEP: i32 = 2;
const EARPIECE_STATE: &str = "/var/lib/titan-ims/earpiece-db";
const SPEAKER_GAIN: f32 = 0.5; // 6 dB of margin on the loudspeaker (also behind PipeWire's limiter)
// the jitter buffer: frames wait (at most JB_MAX, 200 ms; a burst drops the oldest) and play
// out once JB_START have come; the playout keeps JB_PIPE_MS of sound in the player's pipe
const JB_START: usize = 3;
const JB_MAX: usize = 10;
const JB_PIPE_MS: u32 = 60;
const PLAY_CMD: [&str; 11] =
    ["pw-cat", "-p", "--channels", "1", "--format", "s16", "--latency", "40ms", "--media-role", "Phone", "-P"];
const PLAY_PROPS: &str = "{ media.name = \"Phone call\" }";

/// whether this pw-cat takes --raw (PipeWire 1.x, Debian 13): it then reads standard input as a
/// sound file (libsndfile) unless told it's raw, and gave up on our PCM at once ("failed to open
/// audio file \"-\": Format not recognised"): the earpiece was silent (2026-11-28). PipeWire
/// 0.3 (Debian 12) has no --raw and reads it raw anyway.
fn pw_cat_raw() -> bool {
    static RAW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *RAW.get_or_init(|| {
        Command::new(PLAY_CMD[0])
            .arg("--help")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("--raw") || String::from_utf8_lossy(&o.stderr).contains("--raw"))
            .unwrap_or(false)
    })
}
/// a Bluetooth headset (bt.rs): the PCM's periods and buffer, in its 2-byte frames: 30 ms
/// periods of the 8000 bytes a second both air codecs use, a 90 ms playback buffer (whole
/// 60-byte packets) and a 120 ms capture one (whole 32-byte units), and 30 ms in the pipe
const BT_PLAY_ARGS: [&str; 2] = ["--period-size=120", "--buffer-size=360"];
const BT_REC_ARGS: [&str; 2] = ["--period-size=128", "--buffer-size=480"];
const BT_PIPE_BYTES: i32 = 240;
const BT_READ: usize = 8 * crate::bt::RX_UNIT;

fn device_dev(name: &str) -> Option<&'static str> {
    match name {
        "earpiece" => Some("Earpiece"),
        "speaker" => Some("Speaker"),
        "headphones" => Some("Headphones"),
        _ => None,
    }
}

/// The csets of a HiFi device in the UCM profile, so routes live in one place
pub fn csets(device: &str, enable: bool) {
    let Ok(conf) = std::fs::read_to_string(UCM) else { return };
    let head = format!("SectionDevice.\"{device}\"");
    let Some(start) = conf.find(&head) else { return };
    let body = &conf[start..];
    let end = body[head.len()..].find("SectionDevice.").map_or(body.len(), |e| head.len() + e);
    let body = &body[..end];
    let kind = if enable { "EnableSequence" } else { "DisableSequence" };
    let Some(ki) = body.find(kind) else { return };
    let seq = &body[ki..];
    let (Some(a), Some(b)) = (seq.find('['), seq.find(']')) else { return };
    for line in seq[a + 1..b].lines() {
        let Some(rest) = line.trim().strip_prefix("cset \"name='") else { continue };
        let Some((name, value)) = rest.split_once("' ") else { continue };
        let value = value.trim_end_matches('"');
        run(&["amixer", "-q", "-c", CARD, "cset", &format!("name={name}"), value]);
    }
}

/// PipeWire opens the speaker PCM (DL1) again, so the route switched by csets takes
pub fn reopen_output() {
    let suspend = |on: &str| {
        let _ = titan_session::command("pactl").args(["suspend-sink", "titan-speaker", on]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    };
    suspend("1");
    sleep(Duration::from_millis(50));
    suspend("0");
}

pub fn earpiece_db() -> i32 {
    std::fs::read_to_string(EARPIECE_STATE)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .map(|d| d.clamp(EARPIECE_LO, EARPIECE_HI))
        .unwrap_or(EARPIECE_DB)
}

pub fn set_earpiece_db(db: i32) {
    if let Some(dir) = std::path::Path::new(EARPIECE_STATE).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = format!("{EARPIECE_STATE}.new");
    if std::fs::write(&tmp, format!("{db}\n")).is_ok() {
        let _ = std::fs::rename(&tmp, EARPIECE_STATE);
    }
}

#[derive(Default)]
pub struct Stats {
    pub tx: u64,
    pub rx: u64,
    pub bad: u64,
    pub played: u64,
    pub replay: u64,
    pub peak: i64,
    pub no_data: u64,
    pub fill: u64,
    pub dropped: u64,
    /// RFC 3550 A.1 and A.8: the first and highest (extended) sequence numbers seen, and the
    /// interarrival jitter in RTP clock units, from the previous packet's arrival and timestamp
    pub seq_base: Option<u32>,
    pub seq_max: u32,
    pub jitter: f64,
    pub last: Option<(f64, u32)>,
}

/// A call's sound as it goes, for the call screen
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub codec: String,
    pub sent: u64,
    pub received: u64,
    /// packets the sequence numbers say were sent to us
    pub expected: u64,
    pub jitter_ms: f64,
    /// frames waiting in the jitter buffer
    pub buffered: usize,
    pub concealed: u64,
    pub silent: u64,
    pub dropped: u64,
    pub bad: u64,
    pub echo_canceller: bool,
}

struct TxState {
    seq: u16,
    ts: u32,
    ssrc: u32,
}

/// Everything the audio threads share
struct Shared {
    rtp: UdpSocket,
    remote: SocketAddrV6,
    codec: Codec,
    octet: bool,
    pt: u8,
    running: AtomicBool,
    muted: AtomicBool,
    /// the call-waiting tone mixed into what's played
    beep: AtomicBool,
    /// the echo canceller (None: the plugin isn't there, or a headset, which has its own)
    aec: Option<crate::aec::Aec>,
    /// a Bluetooth headset: its PCM and the encoder of what's played (None: PipeWire)
    bt: Option<(String, Mutex<crate::bt::Encoder>)>,
    /// the voice effect on what we send (voicefx.rs): None, no shift
    voice: Mutex<Option<crate::voicefx::PitchShifter>>,
    gain_milli: AtomicU32, // gain * 1000
    jb: Mutex<VecDeque<(u8, Vec<u8>)>>,
    play: Mutex<Option<Child>>,
    play_retry: AtomicI64, // epoch ms before which a dead player is not restarted
    stats: Mutex<Stats>,
    tx: Mutex<TxState>,
}

// the codec handles are each used by a single thread (enc by tx, dec by play)
unsafe impl Sync for Shared {}

impl Shared {
    fn gain(&self) -> f32 {
        self.gain_milli.load(Ordering::Relaxed) as f32 / 1000.0
    }

    fn send_rtp(&self, pt: u8, marker: bool, ts: u32, payload: &[u8]) {
        let mut t = self.tx.lock().unwrap();
        t.seq = t.seq.wrapping_add(1);
        let mut pkt = vec![0x80u8, pt | if marker { 0x80 } else { 0 }];
        pkt.extend_from_slice(&t.seq.to_be_bytes());
        pkt.extend_from_slice(&ts.to_be_bytes());
        pkt.extend_from_slice(&t.ssrc.to_be_bytes());
        pkt.extend_from_slice(payload);
        drop(t);
        if self.rtp.send_to(&pkt, self.remote).is_ok() {
            self.stats.lock().unwrap().tx += 1;
        }
    }

    /// Bytes waiting in the player's pipe, or None without a player
    fn backlog(&self) -> Option<i32> {
        let g = self.play.lock().unwrap();
        let child = g.as_ref()?;
        let fd = child.stdin.as_ref()?.as_raw_fd();
        let mut n: i32 = 0;
        const FIONREAD: u64 = 0x541B;
        if unsafe { ioctl(fd, FIONREAD, &mut n) } != 0 {
            return None;
        }
        Some(n)
    }

    fn open_play(&self) {
        self.play_retry.store((crate::util::now() * 1000.0) as i64 + 250, Ordering::Relaxed);
        if let Some((dev, _)) = &self.bt {
            // the headset's PCM directly (PipeWire doesn't use it); the rate is nominal, the
            // link paces it
            let child = Command::new("aplay")
                .args(["-q", "-D", dev, "-t", "raw", "-f", "S16_LE", "-c", "1", "-r", "8000"])
                .args(BT_PLAY_ARGS)
                .arg("-")
                .stdin(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .ok();
            *self.play.lock().unwrap() = child;
            return;
        }
        // PipeWire is the session user's (titan_session)
        let child = titan_session::command(PLAY_CMD[0])
            .args(&PLAY_CMD[1..])
            .arg(PLAY_PROPS)
            .arg("--rate")
            .arg(self.codec.rate.to_string())
            .args(pw_cat_raw().then_some("--raw"))
            .arg("-")
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .ok();
        *self.play.lock().unwrap() = child;
    }

    /// To the earpiece, through PipeWire. A player that stops is started again; the sound
    /// meanwhile is lost rather than the call.
    fn write_play(&self, pcm: &[u8]) {
        let dead = {
            let mut g = self.play.lock().unwrap();
            match g.as_mut() {
                None => true,
                Some(c) => matches!(c.try_wait(), Ok(Some(_))),
            }
        };
        if dead {
            {
                let mut g = self.play.lock().unwrap();
                if let Some(mut c) = g.take() {
                    let mut why = [0u8; 200];
                    let n = c.stderr.as_mut().map_or(0, |e| e.read(&mut why).unwrap_or(0));
                    let mut st = self.stats.lock().unwrap();
                    st.replay += 1;
                    if st.replay <= 3 {
                        let msg = String::from_utf8_lossy(&why[..n]);
                        log(&format!("playback stopped: {}", msg.lines().next().unwrap_or("").chars().take(70).collect::<String>()));
                    }
                }
            }
            if (crate::util::now() * 1000.0) as i64 >= self.play_retry.load(Ordering::Relaxed) {
                self.open_play();
            } else {
                return;
            }
        }
        let buf = if let Some((_, enc)) = &self.bt {
            let samples: Vec<i16> = pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
            enc.lock().unwrap().push(&samples)
        } else if (self.gain() - 1.0).abs() > f32::EPSILON {
            mul(pcm, self.gain())
        } else {
            pcm.to_vec()
        };
        let mut g = self.play.lock().unwrap();
        if let Some(c) = g.as_mut() {
            if let Some(stdin) = c.stdin.as_mut() {
                if stdin.write_all(&buf).and_then(|_| stdin.flush()).is_ok() {
                    self.stats.lock().unwrap().played += 1;
                }
            }
        }
    }

    fn peak(&self, pcm: &[u8]) {
        let min = pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).min().unwrap_or(0);
        let mut st = self.stats.lock().unwrap();
        st.peak = st.peak.max((min as i64).abs());
    }
}

/// audioop.mul with clipping: each S16 sample times gain
fn mul(pcm: &[u8], gain: f32) -> Vec<u8> {
    pcm.chunks_exact(2)
        .flat_map(|c| {
            let v = (i16::from_le_bytes([c[0], c[1]]) as f32 * gain).round().clamp(-32768.0, 32767.0) as i16;
            v.to_le_bytes()
        })
        .collect()
}

extern "C" {
    fn ioctl(fd: i32, req: u64, arg: *mut i32) -> i32;
}

pub struct Media {
    pub port: u16,
    rtp: Option<UdpSocket>, // taken into Shared at start()
    remote: Option<SocketAddrV6>,
    codec_name: Option<String>,
    mode: Option<i32>,
    /// EVS: how we send, and the fmtp our answer gives
    evs: Option<(crate::evs::Params, String)>,
    pub pt: u8,
    pub octet: bool,
    pub dtmf_pt: Option<u8>,
    pub muted: bool,
    device: String,
    /// the headset's air codec while its voice link is up (titan-hfp says)
    bt: Option<crate::bt::Air>,
    /// our voice's shift in semitones (0: none), kept across a hold or a new route
    voice: f32,
    running: bool,
    shared: Option<Arc<Shared>>,
    rec: Option<Child>,
    threads: Vec<JoinHandle<()>>,
    /// the RTP sequence, timestamp and SSRC kept across a hold
    tx_saved: Option<(u16, u32, u32)>,
}

impl Media {
    pub fn new(dev: &str, addr: Ipv6Addr) -> Media {
        let (rtp, port) = net::rtp(dev, addr).expect("RTP socket");
        rtp.set_read_timeout(Some(Duration::from_millis(500))).ok();
        Media {
            port,
            rtp: Some(rtp),
            remote: None,
            codec_name: None,
            mode: None,
            evs: None,
            pt: 0,
            octet: false,
            dtmf_pt: None,
            muted: false,
            device: "earpiece".into(),
            bt: None,
            voice: 0.0,
            running: false,
            shared: None,
            rec: None,
            threads: vec![],
            tx_saved: None,
        }
    }

    /// How the sound is doing (None: not started)
    pub fn snapshot(&self) -> Option<Snapshot> {
        let s = self.shared.as_ref()?;
        let st = s.stats.lock().unwrap();
        let buffered = s.jb.lock().unwrap().len();
        Some(Snapshot {
            codec: s.codec.describe(),
            sent: st.tx,
            received: st.rx,
            expected: st.seq_base.map(|b| (st.seq_max - b + 1) as u64).unwrap_or(0),
            jitter_ms: st.jitter * 1000.0 / s.codec.rtp_rate as f64,
            buffered,
            concealed: st.fill,
            silent: st.no_data,
            dropped: st.dropped,
            bad: st.bad,
            echo_canceller: s.aec.is_some(),
        })
    }

    pub fn running(&self) -> bool {
        self.running
    }

    /// On hold: the sound stops (the mic and the speaker are free for another call) but the
    /// RTP socket stays, so start() picks the call up again where it was
    pub fn pause(&mut self) {
        if self.suspend() {
            log("audio paused (hold)");
        }
    }

    /// The sound stopped with the socket and the RTP counters kept (hold, a new route)
    fn suspend(&mut self) -> bool {
        if !self.running {
            return false;
        }
        self.teardown();
        if let Some(sh) = self.shared.take() {
            match Arc::try_unwrap(sh) {
                Ok(sh) => {
                    let t = sh.tx.into_inner().unwrap();
                    self.tx_saved = Some((t.seq, t.ts, t.ssrc));
                    self.rtp = Some(sh.rtp);
                }
                Err(_) => log("hold: the audio threads still hold the socket"),
            }
        }
        true
    }

    /// Our voice raised or lowered by this many semitones as the other side hears it (0: as
    /// it is), now and after a hold or a new route
    pub fn set_voice(&mut self, semitones: f32) {
        self.voice = semitones;
        if let Some(s) = &self.shared {
            let mut v = s.voice.lock().unwrap();
            match (semitones == 0.0, v.as_mut()) {
                (true, _) => *v = None,
                (false, Some(p)) => p.set(semitones),
                (false, None) => *v = Some(crate::voicefx::PitchShifter::new(s.codec.rate, semitones)),
            }
        }
    }

    /// where the sound goes: earpiece, speaker, headphones or bluetooth
    pub fn device(&self) -> &str {
        &self.device
    }

    /// The headset's voice link came up with this codec, or went (None): a call that was on
    /// the headset goes back to `fallback`. One that was elsewhere stays there until routed.
    pub fn set_bt(&mut self, air: Option<crate::bt::Air>, fallback: &str) {
        let was = self.bt;
        self.bt = air;
        match air {
            None if self.device == "bluetooth" => {
                log("the headset's voice link went");
                self.reroute(fallback);
            }
            Some(_) if self.device == "bluetooth" && was != air => self.reroute("bluetooth"),
            _ => {}
        }
    }

    /// to another device across the PipeWire/headset boundary: the sound starts again there
    fn reroute(&mut self, device: &str) {
        let device = if device_dev(device).is_some() || (device == "bluetooth" && self.bt.is_some()) { device } else { "earpiece" };
        log(&format!("sound to the {device}"));
        if self.suspend() {
            self.device = device.to_string();
            self.start();
        } else {
            self.device = device.to_string();
        }
    }

    pub fn codec_wb(&self) -> bool {
        self.codec_name.as_deref() == Some("AMR-WB")
    }

    /// EVS's answer fmtp, when the call runs EVS
    pub fn evs_fmtp(&self) -> Option<&str> {
        self.evs.as_ref().filter(|_| self.codec_name.as_deref() == Some("EVS")).map(|e| e.1.as_str())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn configure(&mut self, remote: SocketAddrV6, name: &str, pt: u8, octet: bool, dtmf_pt: Option<u8>, mode: Option<i32>, evs: Option<(crate::evs::Params, String)>) {
        self.remote = Some(remote);
        if self.codec_name.as_deref() != Some(name) || self.pt != pt {
            self.codec_name = Some(name.to_string());
            self.pt = pt;
            self.octet = octet;
            self.mode = mode;
            self.evs = evs;
        }
        self.dtmf_pt = dtmf_pt;
    }

    fn earpiece_gain(device: &str) {
        if device == "earpiece" {
            // the raw value, 0..18 for -10..+8 dB (amixer reads "-6dB" as an option)
            run(&["amixer", "-q", "-c", CARD, "cset", "name=Handset Volume", &(earpiece_db() - EARPIECE_LO).to_string()]);
        }
    }

    pub fn route(&mut self, device: &str) {
        if device == "bluetooth" || self.device == "bluetooth" {
            if device == "bluetooth" && self.bt.is_none() {
                log("no headset voice link to route to");
            } else if device != self.device {
                self.reroute(device);
            }
            return;
        }
        let Some(name) = device_dev(device) else { return };
        if self.running {
            if let Some(old) = device_dev(&self.device) {
                csets(old, false);
            }
            csets(name, true);
            reopen_output();
            Self::earpiece_gain(device);
        }
        if device != self.device {
            log(&format!("sound to the {device}"));
        }
        self.device = device.to_string();
        let gain = if device == "speaker" { SPEAKER_GAIN } else { 1.0 };
        if let Some(s) = &self.shared {
            s.gain_milli.store((gain * 1000.0) as u32, Ordering::Relaxed);
        }
    }

    pub fn start(&mut self) {
        if self.running || self.remote.is_none() || self.codec_name.is_none() {
            return;
        }
        self.running = true;
        if cfg!(test) {
            return; // the SIP tests run where there are no codecs or sound devices
        }
        // what queued on the socket while held is stale
        if let Some(r) = &self.rtp {
            if r.set_nonblocking(true).is_ok() {
                let mut b = [0u8; 2048];
                while r.recv(&mut b).is_ok() {}
                let _ = r.set_nonblocking(false);
            }
        }
        let codec = Codec::new(self.codec_name.as_ref().unwrap(), self.mode, self.evs.as_ref().map(|e| e.0.clone()));
        let rate = codec.rate;
        // a headset: its PCM, both directions through the air codec
        let bt = match (self.device.as_str(), self.bt) {
            ("bluetooth", Some(air)) => match (crate::bt::Encoder::new(air, rate), crate::bt::Decoder::new(air, rate)) {
                (Some(e), Some(d)) => Some((air, e, d)),
                _ => {
                    log("bluetooth: no mSBC codec (libsbc): the earpiece instead");
                    None
                }
            },
            _ => None,
        };
        if bt.is_none() && device_dev(&self.device).is_none() {
            self.device = "earpiece".into();
        }
        if let Some((air, _, _)) = &bt {
            run(&["amixer", "-q", "-c", CARD, "cset", "name=BTCVSD Band", air.band()]);
        } else {
            // DL1 feeds the loudspeaker as well, and normal sound leaves that on
            csets("Speaker", false);
            csets(device_dev(&self.device).unwrap(), true);
            csets("Mic", true);
            run(&["amixer", "-q", "-c", CARD, "cset", "name=PGA Volume", "4,4"]); // 24 dB, the preamplifier's top
            reopen_output();
            Self::earpiece_gain(&self.device);
        }
        let bt_dev = crate::bt::pcm_device();
        let rtp_rate = codec.rtp_rate;
        let described = codec.describe();
        let gain = if self.device == "speaker" { SPEAKER_GAIN } else { 1.0 };
        let (bt_play, bt_rec) = match bt {
            Some((_, e, d)) => (Some((bt_dev.clone(), Mutex::new(e))), Some(d)),
            None => (None, None),
        };
        let shared = Arc::new(Shared {
            rtp: self.rtp.take().unwrap(),
            remote: self.remote.unwrap(),
            codec,
            octet: self.octet,
            pt: self.pt,
            running: AtomicBool::new(true),
            muted: AtomicBool::new(self.muted),
            beep: AtomicBool::new(false),
            aec: if bt_play.is_some() { None } else { crate::aec::Aec::new(rate) },
            bt: bt_play,
            voice: Mutex::new((self.voice != 0.0).then(|| crate::voicefx::PitchShifter::new(rate, self.voice))),
            gain_milli: AtomicU32::new((gain * 1000.0) as u32),
            jb: Mutex::new(VecDeque::new()),
            play: Mutex::new(None),
            play_retry: AtomicI64::new(0),
            stats: Mutex::new(Stats::default()),
            tx: Mutex::new(match self.tx_saved.take() {
                Some((seq, ts, ssrc)) => TxState { seq, ts: ts.wrapping_add(rtp_rate * 2), ssrc },
                None => TxState {
                    seq: crate::util::rand_below(65536) as u16,
                    ts: crate::util::rand_below(1 << 31) as u32,
                    ssrc: crate::util::random_bytes(4).iter().fold(0u32, |a, &b| a << 8 | b as u32),
                },
            }),
        });
        shared.open_play();
        let fmt = ["-q", "-t", "raw", "-f", "S16_LE", "-c", "1", "-r"];
        let mut rec = Command::new("arecord");
        if bt_rec.is_some() {
            rec.args(["-D", &bt_dev]).args(BT_REC_ARGS).args(fmt).arg("8000");
        } else {
            rec.args(["-D", REC_PCM, "--buffer-time=120000"]).args(fmt).arg(rate.to_string());
        }
        let mut rec = rec
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok();
        let rec_out = rec.as_mut().and_then(|c| c.stdout.take());
        self.rec = rec;
        self.shared = Some(shared.clone());
        // rx: queue received frames; tx: encode the mic; play: the jitter-buffer playout
        {
            let s = shared.clone();
            self.threads.push(thread::spawn(move || rx_loop(&s)));
        }
        if let Some(out) = rec_out {
            let s = shared.clone();
            self.threads.push(thread::spawn(move || match bt_rec {
                Some(dec) => tx_loop_bt(&s, out, dec),
                None => tx_loop(&s, out),
            }));
        }
        {
            let s = shared.clone();
            self.threads.push(thread::spawn(move || play_loop(&s)));
        }
        log(&format!(
            "audio started: {}, {}, {}",
            described,
            if self.evs_fmtp().is_some() { "" } else if self.octet { "octet-aligned" } else { "bandwidth-efficient" },
            match (&self.device[..], self.bt) {
                ("bluetooth", Some(air)) => format!("bluetooth ({})", air.name()),
                (d, _) => d.to_string(),
            }
        ));
    }

    /// The call-waiting tone in this call's sound (a call waits to be answered)
    pub fn set_beep(&mut self, on: bool) {
        if let Some(s) = &self.shared {
            s.beep.store(on, Ordering::Relaxed);
        }
    }

    pub fn set_muted(&mut self, on: bool) {
        self.muted = on;
        if let Some(s) = &self.shared {
            s.muted.store(on, Ordering::Relaxed);
        }
    }

    /// A volume key in a call: the earpiece's level, kept for later calls. None when the sound
    /// is elsewhere (loudspeaker and headphones follow PipeWire's volume).
    pub fn volume(&self, up: bool) -> Option<i32> {
        if !self.running || self.device != "earpiece" {
            return None;
        }
        let db = (earpiece_db() + if up { EARPIECE_STEP } else { -EARPIECE_STEP }).clamp(EARPIECE_LO, EARPIECE_HI);
        set_earpiece_db(db);
        Self::earpiece_gain("earpiece");
        Some(db)
    }

    /// The Sound app's slider: a level for the earpiece, taken at once when it is playing.
    /// The caller keeps it; true when it reached the codec.
    pub fn set_volume(&self) -> bool {
        if !self.running || self.device != "earpiece" {
            return false;
        }
        Self::earpiece_gain("earpiece");
        true
    }

    pub fn dtmf(&self, digit: &str) {
        let Some(code) = "0123456789*#".find(digit) else { return };
        let (Some(pt), Some(s)) = (self.dtmf_pt, &self.shared) else { return };
        if !self.running {
            return;
        }
        let s = s.clone();
        let code = code as u8;
        thread::spawn(move || {
            let rate = s.codec.rtp_rate;
            let ts = s.tx.lock().unwrap().ts;
            let step = (rate / 50) as u16;
            for i in 1..9u16 {
                s.send_rtp(pt, i == 1, ts, &dtmf_payload(code, 10, step * i));
                sleep(Duration::from_millis(20));
            }
            for _ in 0..3 {
                s.send_rtp(pt, false, ts, &dtmf_payload(code, 0x80 | 10, step * 8));
            }
        });
    }

    pub fn stop(&mut self) -> Option<String> {
        let summary = self.teardown();
        self.shared = None;
        summary
    }

    /// The sound's processes and threads stopped, the routes back to normal (stop and pause)
    fn teardown(&mut self) -> Option<String> {
        let was = self.running;
        self.running = false;
        if let Some(s) = &self.shared {
            s.running.store(false, Ordering::Relaxed);
        }
        // closing the pipes lets pw-cat and arecord exit; then make sure
        if let Some(mut rec) = self.rec.take() {
            let _ = rec.kill();
            let _ = rec.wait();
        }
        if let Some(s) = &self.shared {
            if let Some(mut p) = s.play.lock().unwrap().take() {
                if let Some(stdin) = p.stdin.take() {
                    drop(stdin);
                }
                if p.try_wait().ok().flatten().is_none() {
                    sleep(Duration::from_millis(100));
                    let _ = p.kill();
                }
                let _ = p.wait();
            }
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        let mut summary = None;
        if was {
            if let Some(old) = device_dev(&self.device) {
                csets(old, false);
                csets("Mic", false);
                csets("Speaker", true); // back to how normal sound expects it
                reopen_output();
            }
            if let Some(s) = &self.shared {
                let st = s.stats.lock().unwrap();
                let line = format!(
                    "audio stopped: {} sent, {} received, {} played, {} bad, {} player restarts, peak {}, {} empty frames, {} filled, {} dropped",
                    st.tx, st.rx, st.played, st.bad, st.replay, st.peak, st.no_data, st.fill, st.dropped
                );
                log(&line);
                summary = Some(line);
            }
        }
        summary
    }
}

fn dtmf_payload(code: u8, vol: u8, duration: u16) -> Vec<u8> {
    let mut v = vec![code, vol];
    v.extend_from_slice(&duration.to_be_bytes());
    v
}

fn rx_loop(s: &Shared) {
    while s.running.load(Ordering::Relaxed) {
        let mut buf = [0u8; 2048];
        let d = match s.rtp.recv(&mut buf) {
            Ok(n) => &buf[..n],
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => continue,
            Err(_) => break,
        };
        if d.len() < 12 || d[0] >> 6 != 2 {
            s.stats.lock().unwrap().bad += 1;
            continue;
        }
        let cc = (d[0] & 15) as usize;
        let mut off = 12 + cc * 4;
        if d[0] & 0x10 != 0 && d.len() >= off + 4 {
            off += 4 + 4 * u16::from_be_bytes([d[off + 2], d[off + 3]]) as usize;
        }
        if off > d.len() || d[1] & 0x7f != s.pt {
            continue;
        }
        let frames = s.codec.unpack(&d[off..], s.octet);
        let mut jb = s.jb.lock().unwrap();
        let mut st = s.stats.lock().unwrap();
        st.rx += 1;
        // loss and jitter (RFC 3550): the extended sequence number, and the transit time's spread
        let seq = u16::from_be_bytes([d[2], d[3]]) as u32;
        let ts = u32::from_be_bytes([d[4], d[5], d[6], d[7]]);
        match st.seq_base {
            None => {
                st.seq_base = Some(seq);
                st.seq_max = seq;
            }
            Some(_) => {
                let ahead = (seq as u16).wrapping_sub(st.seq_max as u16) as i16;
                if ahead > 0 {
                    st.seq_max += ahead as u32;
                }
            }
        }
        let arrival = crate::util::now() * s.codec.rtp_rate as f64;
        if let Some((pa, pts)) = st.last {
            let d_ = (arrival - pa) - ts.wrapping_sub(pts) as i32 as f64;
            st.jitter += (d_.abs() - st.jitter) / 16.0;
        }
        st.last = Some((arrival, ts));
        for frame in frames {
            if !s.codec.is_speech(frame.0) {
                st.no_data += 1;
            }
            jb.push_back(frame);
        }
        while jb.len() > JB_MAX {
            jb.pop_front();
            st.dropped += 1;
        }
    }
}

fn tx_loop(s: &Shared, mut rec: ChildStdout) {
    let n = s.codec.samples * 2;
    let mut first = true;
    let mut pcm = vec![0u8; n];
    while s.running.load(Ordering::Relaxed) {
        if rec.read_exact(&mut pcm).is_err() {
            break;
        }
        if let Some(a) = &s.aec {
            a.process(&mut pcm);
        }
        send_frame(s, &pcm, &mut first);
    }
}

/// The headset's microphone: capture units through the air codec, sent a frame at a time
fn tx_loop_bt(s: &Shared, mut rec: ChildStdout, mut dec: crate::bt::Decoder) {
    let n = s.codec.samples * 2;
    let mut first = true;
    let mut units = vec![0u8; BT_READ];
    let mut pcm: Vec<u8> = Vec::with_capacity(4 * n);
    while s.running.load(Ordering::Relaxed) {
        if rec.read_exact(&mut units).is_err() {
            break;
        }
        pcm.extend(dec.push(&units).iter().flat_map(|v| v.to_le_bytes()));
        while pcm.len() >= n {
            let frame: Vec<u8> = pcm.drain(..n).collect();
            send_frame(s, &frame, &mut first);
        }
    }
    if dec.bad > 0 {
        log(&format!("bluetooth: {} bad packets from the headset", dec.bad));
    }
}

fn send_frame(s: &Shared, pcm: &[u8], first: &mut bool) {
    let mut frame = if s.muted.load(Ordering::Relaxed) { vec![0u8; pcm.len()] } else { pcm.to_vec() };
    // the voice effect, after the echo canceller (it needs the microphone as it was)
    if let Some(p) = s.voice.lock().unwrap().as_mut() {
        p.process_bytes(&mut frame);
    }
    let (ft, speech) = s.codec.encode(&frame);
    let ts = {
        let mut t = s.tx.lock().unwrap();
        let ts = t.ts;
        t.ts = t.ts.wrapping_add(s.codec.rtp_samples as u32);
        ts
    };
    s.send_rtp(s.pt, *first, ts, &s.codec.pack(ft, &speech, s.octet));
    *first = false;
}

fn play_loop(s: &Shared) {
    // wait until the first frames are in
    while s.running.load(Ordering::Relaxed) {
        if s.jb.lock().unwrap().len() >= JB_START {
            break;
        }
        sleep(Duration::from_millis(5));
    }
    let target = if s.bt.is_some() { BT_PIPE_BYTES } else { (s.codec.rate * 2 * JB_PIPE_MS / 1000) as i32 };
    let mut frame_no: u64 = 0;
    while s.running.load(Ordering::Relaxed) {
        let b = s.backlog();
        if b.is_some_and(|b| b >= target) {
            sleep(Duration::from_millis(5));
            continue;
        }
        let frame = s.jb.lock().unwrap().pop_front();
        let frame = match frame {
            Some(f) => f,
            None => {
                s.stats.lock().unwrap().fill += 1;
                (NO_DATA, vec![])
            }
        };
        let mut pcm = s.codec.decode(frame.0, &frame.1);
        if s.beep.load(Ordering::Relaxed) {
            waiting_tone(&mut pcm, s.codec.rate, frame_no);
        }
        frame_no += 1;
        if let Some(a) = &s.aec {
            a.far(&mul(&pcm, s.gain()));
        }
        s.peak(&pcm);
        s.write_play(&pcm);
        if b.is_none() {
            sleep(Duration::from_millis(20)); // no player (starting again): a frame's time each
        }
    }
}

/// The call-waiting tone (TS 22.083 leaves it to the phone): 440 Hz, two 200 ms beeps 400 ms
/// apart every 4 s, at about -20 dBFS, added to a 20 ms frame of s16 PCM
fn waiting_tone(pcm: &mut [u8], rate: u32, frame_no: u64) {
    const PERIOD: u64 = 200; // frames: 4 s
    let f = frame_no % PERIOD;
    if !(f < 10 || (30..40).contains(&f)) {
        return;
    }
    let n = pcm.len() / 2;
    for i in 0..n {
        let t = (frame_no * n as u64 + i as u64) as f64 / rate as f64;
        let tone = (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 3277.0;
        let v = i16::from_le_bytes([pcm[2 * i], pcm[2 * i + 1]]) as f64 + tone;
        pcm[2 * i..2 * i + 2].copy_from_slice(&(v.clamp(-32768.0, 32767.0) as i16).to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_tone_beeps() {
        let mut on = vec![0u8; 640];
        waiting_tone(&mut on, 16000, 0);
        assert!(on.chunks(2).any(|c| i16::from_le_bytes([c[0], c[1]]).abs() > 3000));
        let mut off = vec![0u8; 640];
        waiting_tone(&mut off, 16000, 20);
        assert!(off.iter().all(|&b| b == 0));
    }

    #[test]
    fn gain_mul() {
        // -6 dB ~ 0.5; a full-scale negative sample clamps, not wraps
        let pcm = (-30000i16).to_le_bytes();
        let out = mul(&pcm, 0.5);
        assert_eq!(i16::from_le_bytes([out[0], out[1]]), -15000);
        let loud = (-32768i16).to_le_bytes();
        assert_eq!(i16::from_le_bytes(mul(&loud, 2.0)[..2].try_into().unwrap()), -32768);
    }

    #[test]
    fn dtmf_bytes() {
        assert_eq!(dtmf_payload(5, 10, 160), vec![5, 10, 0, 160]);
        assert_eq!(dtmf_payload(1, 0x8a, 1280), vec![1, 0x8a, 5, 0]);
    }
}
