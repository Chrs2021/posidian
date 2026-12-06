//! titan-vcam: feeds the titan_vcam kernel module's MJPEG camera nodes (modules/vcam), which
//! Android in Waydroid takes as external cameras: Android 13's external camera HAL accepts MJPEG
//! devices only, and the phone's own camera node gives raw Bayer and the hardware ISP's YUYV.
//!
//! One thread per camera waits on its control node (/dev/titan-vcamN). When Android starts
//! streaming, it runs that camera through libcamera at the asked size (the ISP's resizer scales,
//! the driver's own auto exposure runs), encodes JPEG (the hardware encoder when its driver is
//! there) and writes each frame into the control node; when Android stops, the camera stops.
//! Idle, nothing runs but two blocked reads.
//!
//! Orientation: the HAL gives every external camera one orientation (its config; Waydroid's
//! default 0). The rear sensor needs 90 degrees clockwise and the front 270, so the front's
//! frames are turned by 180 here and both then need 90.
mod check;

use gst::prelude::*;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const JPEG_QUALITY: i32 = 85;
const GST_LOCAL: &str = "/usr/local/lib/aarch64-linux-gnu/gstreamer-1.0";

/// what the control node reports (titan_vcam.c's struct titan_vcam_state)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    streaming: bool,
    width: u32,
    height: u32,
    fps: u32,
}

impl State {
    fn parse(b: &[u8; 16]) -> State {
        let u = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        State { streaming: u(0) != 0, width: u(4), height: u(8), fps: u(12).clamp(1, 30) }
    }
}

struct Cam {
    index: usize,
    label: &'static str,
    /// the sensor's device under CAMSV (titan_camera moves each sensor's node under one)
    child: &'static str,
    model: &'static str,
    /// turned by 180 so both cameras need the HAL's one orientation
    turn: bool,
}

const CAMS: [Cam; 2] = [
    Cam { index: 0, label: "rear", child: "rear", model: "ov16880", turn: false },
    Cam { index: 1, label: "front", child: "front", model: "ov8865", turn: true },
];

fn camsv_dir() -> PathBuf {
    let mut found: Vec<PathBuf> = Vec::new();
    for pat in ["/sys/devices/platform", "/sys/devices/platform/soc"] {
        if let Ok(rd) = std::fs::read_dir(pat) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with("1a050000.camsv") {
                    found.push(e.path());
                }
            }
        }
    }
    found.sort();
    found.into_iter().next().unwrap_or_else(|| PathBuf::from("/sys/devices/platform/1a050000.camsv1"))
}

/// libcamera's camera name: the device-tree path of the sensor's device, else its sysfs path
/// and model (as titan-camera's camera.rs)
fn camera_id(sysdir: &Path, model: &str) -> String {
    if let Ok(node) = std::fs::canonicalize(sysdir.join("of_node")) {
        if let Some(rest) = node.to_string_lossy().strip_prefix("/sys/firmware/devicetree") {
            return rest.to_string();
        }
    }
    let rel = sysdir.strip_prefix("/sys/devices").unwrap_or(sysdir);
    format!("{} {model}", rel.display())
}

fn pipeline_desc(cam_id: &str, st: &State, turn: bool, hw_jpeg: bool) -> String {
    let enc = if hw_jpeg && st.width % 32 == 0 && st.height % 8 == 0 {
        // mtk-jpeg takes the YUYV as it is, 32 pixels across and 8 down
        format!("v4l2jpegenc extra-controls=\"encode,compression_quality={JPEG_QUALITY}\"")
    } else {
        format!("jpegenc quality={JPEG_QUALITY}")
    };
    let flip = if turn { "videoflip method=rotate-180 ! " } else { "" };
    format!(
        "libcamerasrc camera-name=\"{cam_id}\" ! video/x-raw,format=YUY2,width={w},height={h} ! \
         videorate drop-only=true max-rate={fps} ! {flip}{enc} ! \
         appsink name=out sync=false max-buffers=2 drop=true",
        w = st.width,
        h = st.height,
        fps = st.fps
    )
}

fn start(cam: &Cam, id: &str, st: &State, ctl: &Arc<File>, failed: &Arc<AtomicBool>) -> Result<gst::Pipeline, String> {
    let hw = gst::ElementFactory::find("v4l2jpegenc").is_some();
    let desc = pipeline_desc(id, st, cam.turn, hw);
    let p = gst::parse::launch(&desc)
        .map_err(|e| e.to_string())?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "not a pipeline".to_string())?;
    let sink = p
        .by_name("out")
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        .ok_or("no appsink")?;
    let out = ctl.clone();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                if let Some(buf) = sample.buffer() {
                    if let Ok(map) = buf.map_readable() {
                        // EAGAIN: Android just stopped; the control thread stops us next
                        let _ = (&*out).write(map.as_slice());
                    }
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    let f = failed.clone();
    let label = cam.label;
    p.bus().ok_or("no bus")?.set_sync_handler(move |_, msg| {
        if let gst::MessageView::Error(e) = msg.view() {
            if !f.swap(true, Ordering::SeqCst) {
                eprintln!("titan-vcam: {label}: {}", e.error());
            }
        }
        gst::BusSyncReply::Drop
    });
    failed.store(false, Ordering::SeqCst);
    if p.set_state(gst::State::Playing).is_err() {
        let _ = p.set_state(gst::State::Null);
        return Err("would not start".into());
    }
    eprintln!("titan-vcam: {} {}x{} at {} fps ({})", cam.label, st.width, st.height, st.fps, if hw { "hardware JPEG" } else { "software JPEG" });
    Ok(p)
}

fn stop(running: &mut Option<(gst::Pipeline, State)>) {
    if let Some((p, _)) = running.take() {
        let _ = p.set_state(gst::State::Null);
    }
}

/// waits for the control node to say something; false on timeout
fn wait(fd: &File, timeout_ms: i32) -> bool {
    let mut pfd = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let r = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    r > 0 && pfd.revents & libc::POLLIN != 0
}

fn serve(cam: &Cam) -> Result<(), String> {
    let path = format!("/dev/titan-vcam{}", cam.index);
    let ctl = Arc::new(OpenOptions::new().read(true).write(true).open(&path).map_err(|e| format!("{path}: {e}"))?);
    let id = camera_id(&camsv_dir().join(cam.child), cam.model);
    let failed = Arc::new(AtomicBool::new(false));
    let mut running: Option<(gst::Pipeline, State)> = None;
    let mut want: Option<State> = None;
    loop {
        // while Android streams, wake each second to retry a camera that failed (the camera
        // app may have held it)
        if wait(&ctl, if want.is_some() { 1000 } else { -1 }) {
            let mut b = [0u8; 16];
            (&*ctl).read_exact(&mut b).map_err(|e| format!("{path}: {e}"))?;
            let st = State::parse(&b);
            want = st.streaming.then_some(st);
            if running.as_ref().is_some_and(|(_, s)| Some(*s) != want) {
                stop(&mut running);
                if want.is_none() {
                    eprintln!("titan-vcam: {} stopped", cam.label);
                }
            }
        }
        if failed.load(Ordering::SeqCst) {
            stop(&mut running);
            failed.store(false, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(500));
        }
        match (&want, &running) {
            (Some(st), None) => match start(cam, &id, st, &ctl, &failed) {
                Ok(p) => running = Some((p, *st)),
                Err(e) => eprintln!("titan-vcam: {}: {e}", cam.label),
            },
            _ => {}
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--check") {
        if let Err(e) = check::run(&args[2..]) {
            eprintln!("titan-vcam --check: {e}");
            std::process::exit(1);
        }
        return;
    }
    let cur = std::env::var("GST_PLUGIN_PATH").unwrap_or_default();
    if !cur.split(':').any(|p| p == GST_LOCAL) && Path::new(GST_LOCAL).is_dir() {
        std::env::set_var("GST_PLUGIN_PATH", if cur.is_empty() { GST_LOCAL.to_string() } else { format!("{GST_LOCAL}:{cur}") });
    }
    if std::env::var_os("LIBCAMERA_LOG_LEVELS").is_none() {
        std::env::set_var("LIBCAMERA_LOG_LEVELS", "*:ERROR");
    }
    if let Err(e) = gst::init() {
        eprintln!("titan-vcam: GStreamer: {e}");
        std::process::exit(1);
    }
    let threads: Vec<_> = CAMS
        .iter()
        .filter(|c| Path::new(&format!("/dev/titan-vcam{}", c.index)).exists())
        .map(|c| {
            std::thread::spawn(move || {
                if let Err(e) = serve(c) {
                    eprintln!("titan-vcam: {}: {e}", c.label);
                }
            })
        })
        .collect();
    if threads.is_empty() {
        eprintln!("titan-vcam: no /dev/titan-vcam* (modprobe titan_vcam)");
        std::process::exit(1);
    }
    for t in threads {
        let _ = t.join();
    }
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_layout() {
        let mut b = [0u8; 16];
        b[0] = 1;
        b[4..8].copy_from_slice(&1280u32.to_le_bytes());
        b[8..12].copy_from_slice(&960u32.to_le_bytes());
        b[12..16].copy_from_slice(&15u32.to_le_bytes());
        assert_eq!(State::parse(&b), State { streaming: true, width: 1280, height: 960, fps: 15 });
        b[12..16].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(State::parse(&b).fps, 1);
    }

    #[test]
    fn pipelines() {
        let st = State { streaming: true, width: 640, height: 480, fps: 30 };
        let rear = pipeline_desc("/cam/rear", &st, false, true);
        assert!(rear.contains("camera-name=\"/cam/rear\""));
        assert!(rear.contains("width=640,height=480"));
        assert!(rear.contains("v4l2jpegenc") && !rear.contains("videoflip"));
        let front = pipeline_desc("/cam/front", &State { width: 816, height: 612, ..st }, true, true);
        assert!(front.contains("videoflip method=rotate-180 ! jpegenc")); // 816: not for mtk-jpeg
    }

    #[test]
    fn sysfs_fallback_id() {
        assert_eq!(camera_id(Path::new("/sys/devices/platform/x/rear"), "ov16880"), "platform/x/rear ov16880");
    }
}
