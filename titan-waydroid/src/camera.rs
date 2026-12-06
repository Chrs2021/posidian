//! The cameras Android sees: titan_vcam's MJPEG nodes (modules/vcam, fed by titan-vcam), which
//! Android 13's external camera HAL takes. It takes MJPEG (or depth) devices only, so the phone's
//! own camera node (raw Bayer and the ISP's YUYV behind a media graph) and the video codecs'
//! memory-to-memory nodes stay out of the container: only single-plane capture nodes without a
//! media graph go in.

use std::{fs::OpenOptions, os::fd::AsRawFd};

/// the HAL's config (ExternalCameraConfig::loadFromCfg), over the vendor image's in its overlay.
/// Both titan_vcam cameras need the image turned 90 degrees clockwise (titan-vcam turns the
/// front's by 180 to match). The fps limits are upper bounds by size that must grow in size and
/// fall in rate: the scaled sizes (rear 960x720, front 816x612) run at 30, the binned modes
/// (2336x1752, 1632x1224) at 15, which the HAL's software MJPEG decode can keep up with.
pub const CONFIG: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<!-- titan-waydroid: the phone's cameras through titan_vcam (camera.rs) -->
<ExternalCamera>
    <Provider>
        <ignore>
        </ignore>
    </Provider>
    <Device>
        <MaxJpegBufferSize bytes="4194304"/>
        <NumVideoBuffers count="4"/>
        <NumStillBuffers count="2"/>
        <FpsList>
            <Limit width="960" height="720" fpsBound="30.0"/>
            <Limit width="2336" height="1752" fpsBound="15.0"/>
        </FpsList>
        <Orientation degree="90"/>
    </Device>
</ExternalCamera>
"#;

pub const CONFIG_PATH: &str = "etc/external_camera_config.xml";

const VIDIOC_QUERYCAP: libc::c_ulong = 0x8068_5600;
const CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
const CAP_IO_MC: u32 = 0x2000_0000;

/// struct v4l2_capability
#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

/// whether the HAL could use a node with these device caps
pub fn usable(device_caps: u32) -> bool {
    device_caps & CAP_VIDEO_CAPTURE != 0 && device_caps & CAP_IO_MC == 0
}

/// a /dev/videoN for Android: a capture node without a media graph
pub fn for_android(path: &str) -> bool {
    let Ok(f) = OpenOptions::new().read(true).write(true).open(path) else { return false };
    let mut c: Capability = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::ioctl(f.as_raw_fd(), VIDIOC_QUERYCAP, &mut c) };
    r == 0 && usable(c.device_caps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_filter() {
        assert_eq!(std::mem::size_of::<Capability>(), 104);
        assert!(usable(0x0500_0001)); // titan_vcam: capture, read/write, streaming
        assert!(!usable(0x2400_0001)); // titan_camera: capture behind a media graph
        assert!(!usable(0x0420_4000)); // a codec: memory to memory, multi-plane
    }

    #[test]
    fn config_shape() {
        assert!(CONFIG.contains("<Orientation degree=\"90\"/>"));
        assert_eq!(CONFIG.matches("<Limit ").count(), 2);
    }
}
