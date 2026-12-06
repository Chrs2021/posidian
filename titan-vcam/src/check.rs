//! `titan-vcam --check /dev/videoN WIDTH HEIGHT FRAMES`: streams a titan_vcam node the way
//! Android's external camera HAL does (MJPEG format, mmap buffers, queue, stream on, dequeue)
//! and reports the frames' sizes, whether each is a whole JPEG, and the rate. The phone has no
//! v4l2-ctl or gst-launch.
use std::fs::OpenOptions;
use std::os::fd::AsRawFd;
use std::time::Instant;

const VIDIOC_S_FMT: libc::c_ulong = 0xc0d0_5605;
const VIDIOC_REQBUFS: libc::c_ulong = 0xc014_5608;
const VIDIOC_QUERYBUF: libc::c_ulong = 0xc058_5609;
const VIDIOC_QBUF: libc::c_ulong = 0xc058_560f;
const VIDIOC_DQBUF: libc::c_ulong = 0xc058_5611;
const VIDIOC_STREAMON: libc::c_ulong = 0x4004_5612;
const VIDIOC_STREAMOFF: libc::c_ulong = 0x4004_5613;
const BUF_TYPE_CAPTURE: u32 = 1;
const MEMORY_MMAP: u32 = 1;
const MJPG: u32 = u32::from_le_bytes(*b"MJPG");

/// struct v4l2_buffer (64-bit)
#[repr(C)]
#[derive(Default)]
struct Buffer {
    index: u32,
    type_: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: [i64; 2],
    timecode: [u32; 4],
    sequence: u32,
    memory: u32,
    offset: u64,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

fn ioctl<T>(fd: i32, req: libc::c_ulong, arg: &mut T) -> Result<(), String> {
    if unsafe { libc::ioctl(fd, req, arg as *mut T) } < 0 {
        return Err(format!("ioctl {req:#x}: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

/// a JPEG's whole frame: SOI at the start, EOI at the end
pub fn whole_jpeg(b: &[u8]) -> bool {
    b.len() > 4 && b[..2] == [0xff, 0xd8] && b[b.len() - 2..] == [0xff, 0xd9]
}

pub fn run(args: &[String]) -> Result<(), String> {
    let [dev, w, h, n] = args else { return Err("--check /dev/videoN WIDTH HEIGHT FRAMES".into()) };
    let (w, h, n): (u32, u32, u32) = (
        w.parse().map_err(|_| "width")?,
        h.parse().map_err(|_| "height")?,
        n.parse().map_err(|_| "frames")?,
    );
    let f = OpenOptions::new().read(true).write(true).open(dev).map_err(|e| format!("{dev}: {e}"))?;
    let fd = f.as_raw_fd();
    // struct v4l2_format: type, then the union (8-aligned) with struct v4l2_pix_format
    let mut fmt = [0u8; 208];
    fmt[..4].copy_from_slice(&BUF_TYPE_CAPTURE.to_ne_bytes());
    fmt[8..12].copy_from_slice(&w.to_ne_bytes());
    fmt[12..16].copy_from_slice(&h.to_ne_bytes());
    fmt[16..20].copy_from_slice(&MJPG.to_ne_bytes());
    ioctl(fd, VIDIOC_S_FMT, &mut fmt)?;
    let u = |o: usize| u32::from_ne_bytes([fmt[o], fmt[o + 1], fmt[o + 2], fmt[o + 3]]);
    println!("format {}x{} sizeimage {}", u(8), u(12), u(28));
    // struct v4l2_requestbuffers: count, type, memory, capabilities, flags
    let mut req = [4u32, BUF_TYPE_CAPTURE, MEMORY_MMAP, 0, 0];
    ioctl(fd, VIDIOC_REQBUFS, &mut req)?;
    let mut maps = Vec::new();
    for i in 0..req[0] {
        let mut b = Buffer { index: i, type_: BUF_TYPE_CAPTURE, memory: MEMORY_MMAP, ..Default::default() };
        ioctl(fd, VIDIOC_QUERYBUF, &mut b)?;
        let p = unsafe {
            libc::mmap(std::ptr::null_mut(), b.length as usize, libc::PROT_READ, libc::MAP_SHARED, fd, b.offset as libc::off_t)
        };
        if p == libc::MAP_FAILED {
            return Err(format!("mmap: {}", std::io::Error::last_os_error()));
        }
        maps.push((p as *const u8, b.length as usize));
        ioctl(fd, VIDIOC_QBUF, &mut b)?;
    }
    let mut t = BUF_TYPE_CAPTURE as i32;
    ioctl(fd, VIDIOC_STREAMON, &mut t)?;
    let start = Instant::now();
    let mut first_at = None;
    let (mut good, mut bad) = (0, 0);
    for k in 0..n {
        let mut b = Buffer { type_: BUF_TYPE_CAPTURE, memory: MEMORY_MMAP, ..Default::default() };
        ioctl(fd, VIDIOC_DQBUF, &mut b)?;
        let (p, len) = maps[b.index as usize];
        let data = unsafe { std::slice::from_raw_parts(p, (b.bytesused as usize).min(len)) };
        let ok = whole_jpeg(data);
        if ok { good += 1 } else { bad += 1 }
        if first_at.is_none() {
            first_at = Some(start.elapsed());
            println!("first frame after {:.2} s", start.elapsed().as_secs_f64());
        }
        if k < 3 || !ok {
            println!("frame {} seq {} {} bytes {}", k, b.sequence, b.bytesused, if ok { "jpeg" } else { "NOT A WHOLE JPEG" });
        }
        ioctl(fd, VIDIOC_QBUF, &mut b)?;
    }
    let el = start.elapsed() - first_at.unwrap_or_default();
    ioctl(fd, VIDIOC_STREAMOFF, &mut t)?;
    println!("{good} whole, {bad} broken; {:.1} fps after the first", (n.max(2) - 1) as f64 / el.as_secs_f64());
    for (p, len) in maps {
        unsafe { libc::munmap(p as *mut libc::c_void, len) };
    }
    if bad > 0 { Err("broken frames".into()) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        assert_eq!(std::mem::size_of::<Buffer>(), 88);
        assert!(whole_jpeg(&[0xff, 0xd8, 1, 2, 0xff, 0xd9]));
        assert!(!whole_jpeg(&[0xff, 0xd8, 1, 2, 0, 0]));
    }
}
