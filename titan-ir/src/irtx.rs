//! MediaTek IRTX (/dev/irtx, drivers/misc/mediatek/irtx/mtk_irtx_pwm.c).
//!
//! The PWM plays a DMA buffer in "memory mode": every bit lasts
//! 1 / (3 * carrier) s (duty setting 1 of a cycle of 3), so a mark is the
//! pattern 1,0,0 per carrier period (33 % duty) and a space is zeros. Bits
//! are packed LSB first into 32-bit words; one more word holds the total
//! duration in microseconds (the driver sleeps that long). Same layout as
//! the stock Android HAL (consumerir.mt6771.so).
//!
//! The PWM buffer size register is 16 bits wide (in words), so one write
//! holds at most 65536 words = 2,097,152 bits (~18 s at 38 kHz). Longer
//! signals are sent as several writes; timings are never altered:
//! - a chunk ends after a mark, and the following space is timed by
//!   sleeping (exact, and costs no buffer);
//! - only a single mark longer than a whole buffer is split, which leaves
//!   the driver's per-write overhead (~1 ms) inside it.
//!
//! On Linux 6.12 the same PWM path is an rc device (/dev/lirc0, our
//! mtk-pwm-ir-tx driver, which does the bit packing itself): a write is
//! mark/space durations in us, an odd count of at most LIRCBUF_SIZE (1024)
//! values, at most IR_MAX_DURATION (500 ms) in all and none zero; the
//! carrier and duty cycle are ioctls. Plans for it are split the same way
//! (a write ends after a mark, the space is a timed pause).

use std::fs::{File, OpenOptions};

use std::io::{self, Write};
use std::os::fd::AsRawFd;

pub const DEVICE: &str = "/dev/irtx";
pub const LIRC_DEVICE: &str = "/dev/lirc0";
const LIRC_SET_SEND_CARRIER: u64 = 0x4004_6913; // _IOW('i', 0x13, __u32)
const LIRC_SET_SEND_DUTY_CYCLE: u64 = 0x4004_6915; // _IOW('i', 0x15, __u32)
const LIRC_MAX_VALUES: usize = 1023; // LIRCBUF_SIZE, odd
const LIRC_MAX_US: u64 = 500_000; // IR_MAX_DURATION
const LIRC_DUTY: u32 = 33; // percent, the 1-of-3 bits of the IRTX layout
const IRTX_IOC_SET_CARRIER_FREQ: u64 = 0x4004_5200; // _IOW('R', 0, unsigned int)
const IRTX_IOC_SET_DUTY_CYCLE: u64 = 0x4004_5202; // _IOW('R', 2, unsigned int)
const BITS_PER_CYCLE: u32 = 3;
/// data words per write (the driver programs words - 1 into a u16 register)
const MAX_WORDS: usize = 65_536;
const MAX_BITS: u64 = (MAX_WORDS * 32) as u64;

extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
}

fn bits_for(us: u64, carrier: u32) -> u64 {
    // round(us * carrier * 3 / 1e6), at least one bit
    ((us * carrier as u64 * BITS_PER_CYCLE as u64 + 500_000) / 1_000_000).max(1)
}

/// One write: (mark_bits, space_bits) pairs, packed into the driver's layout.
/// `us` is the real-time length it covers (written into the last word).
fn pack(pairs: &[(u64, u64)], us: u64) -> Vec<u8> {
    let nbits: u64 = pairs.iter().map(|(m, s)| m + s).sum();
    let mut words = vec![0u32; (nbits as usize).div_ceil(32) + 1];
    let mut pos = 0usize;
    for &(mark, space) in pairs {
        for k in (0..mark as usize).step_by(BITS_PER_CYCLE as usize) {
            let b = pos + k;
            words[b >> 5] |= 1 << (b & 31);
        }
        pos += (mark + space) as usize;
    }
    *words.last_mut().unwrap() = us.min(u32::MAX as u64) as u32;
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// One driver write: the packed buffer, a pause after it, and the signal
/// time (us from the start of the plan) at which it starts.
pub struct Write1 {
    pub buf: Vec<u8>,
    pub pause_us: u64,
    pub start_us: u64,
}

/// A transmission plan: buffers to write in order.
pub struct Plan {
    pub writes: Vec<Write1>,
}

impl Plan {
    pub fn largest(&self) -> usize {
        self.writes.iter().map(|w| w.buf.len()).max().unwrap_or(0)
    }
}

/// /dev/irtx (4.14) or lirc (6.12)
fn lirc() -> bool {
    !std::path::Path::new(DEVICE).exists()
}

/// Split `timings` (mark, space, mark, ... in us) into driver writes of at
/// most a full hardware buffer.
pub fn plan(carrier: u32, timings: &[u32]) -> Result<Plan, String> {
    plan_chunked(carrier, timings, MAX_BITS)
}

/// As `plan`, with writes of at most `chunk_bits` (streaming uses short
/// writes so progress can be reported and a stop takes effect quickly).
pub fn plan_chunked(carrier: u32, timings: &[u32], chunk_bits: u64) -> Result<Plan, String> {
    let chunk_bits = chunk_bits.clamp(32 * 64, MAX_BITS);
    if !(10_000..=100_000).contains(&carrier) {
        return Err(format!("carrier {carrier} Hz out of range"));
    }
    if lirc() {
        let max_us = chunk_bits * 1_000_000 / (carrier as u64 * BITS_PER_CYCLE as u64);
        return Ok(plan_lirc(timings, max_us.min(LIRC_MAX_US)));
    }
    let mut writes: Vec<Write1> = Vec::new();
    let mut pairs: Vec<(u64, u64)> = Vec::new(); // current chunk
    let (mut bits, mut us) = (0u64, 0u64);
    let mut clock = 0u64; // signal time at the start of the current chunk
    let mut flush = |pairs: &mut Vec<(u64, u64)>, bits: &mut u64, us: &mut u64, pause: u64| {
        if !pairs.is_empty() {
            writes.push(Write1 { buf: pack(pairs, *us), pause_us: pause, start_us: clock });
            clock += *us + pause;
        } else if pause > 0 {
            if let Some(last) = writes.last_mut() {
                last.pause_us += pause;
            }
            clock += pause;
        }
        pairs.clear();
        *bits = 0;
        *us = 0;
    };

    for pair in timings.chunks(2) {
        let mut mark_us = pair[0] as u64;
        let space_us = pair.get(1).copied().unwrap_or(0) as u64;
        let mut mark_bits = bits_for(mark_us, carrier);

        // a mark longer than a whole buffer: send it in buffer-sized pieces
        while mark_bits > MAX_BITS {
            flush(&mut pairs, &mut bits, &mut us, 0);
            let piece_us = MAX_BITS * 1_000_000 / (carrier as u64 * BITS_PER_CYCLE as u64);
            pairs.push((MAX_BITS, 0));
            us = piece_us;
            flush(&mut pairs, &mut bits, &mut us, 0);
            mark_bits -= MAX_BITS;
            mark_us = mark_us.saturating_sub(piece_us);
        }
        if bits > 0 && bits + mark_bits > chunk_bits {
            flush(&mut pairs, &mut bits, &mut us, 0);
        }
        let space_bits = bits_for(space_us, carrier);
        if bits + mark_bits + space_bits <= chunk_bits {
            pairs.push((mark_bits, space_bits));
            bits += mark_bits + space_bits;
            us += mark_us + space_us;
        } else {
            // end the chunk after this mark; the space becomes a timed pause
            pairs.push((mark_bits, 0));
            us += mark_us;
            flush(&mut pairs, &mut bits, &mut us, space_us);
        }
    }
    flush(&mut pairs, &mut bits, &mut us, 0);
    Ok(Plan { writes })
}

/// lirc writes: whole (mark, space) pairs up to the limits; a write's last
/// space is dropped into the pause after it, so it ends after a mark.
fn plan_lirc(timings: &[u32], max_us: u64) -> Plan {
    let max_us = max_us.max(10_000);
    let mut writes: Vec<Write1> = Vec::new();
    let mut cur: Vec<u32> = Vec::new(); // complete pairs
    let mut cur_us = 0u64;
    let mut clock = 0u64;
    let mut flush = |cur: &mut Vec<u32>, cur_us: &mut u64| {
        if let Some(space) = cur.pop() {
            let us = *cur_us - space as u64;
            let buf = cur.iter().flat_map(|v| v.to_le_bytes()).collect();
            writes.push(Write1 { buf, pause_us: space as u64, start_us: clock });
            clock += us + space as u64;
        }
        cur.clear();
        *cur_us = 0;
    };

    for pair in timings.chunks(2) {
        // lirc takes no zero durations
        let mut mark = (pair[0] as u64).max(1);
        let space = (pair.get(1).copied().unwrap_or(0) as u64).max(1);
        // a mark longer than one write: whole writes of it
        while mark > max_us {
            flush(&mut cur, &mut cur_us);
            cur.extend([max_us as u32, 1]);
            cur_us = max_us + 1;
            flush(&mut cur, &mut cur_us);
            mark -= max_us;
        }
        if !cur.is_empty() && (cur_us + mark > max_us || cur.len() + 1 > LIRC_MAX_VALUES) {
            flush(&mut cur, &mut cur_us);
        }
        cur.extend([mark as u32, space as u32]);
        cur_us += mark + space;
        if cur_us > max_us {
            flush(&mut cur, &mut cur_us); // the space becomes the pause
        }
    }
    flush(&mut cur, &mut cur_us);
    Plan { writes }
}

fn open_configured(carrier: u32) -> Result<File, String> {
    if lirc() {
        let dev = OpenOptions::new()
            .write(true)
            .open(LIRC_DEVICE)
            .map_err(|e| format!("{LIRC_DEVICE}: {e}"))?;
        let fd = dev.as_raw_fd();
        for (req, val, what) in [(LIRC_SET_SEND_CARRIER, carrier, "carrier"),
                                 (LIRC_SET_SEND_DUTY_CYCLE, LIRC_DUTY, "duty")] {
            let v = val;
            // SAFETY: the driver copies one __u32 from the pointer
            if unsafe { ioctl(fd, req, &v as *const u32) } < 0 {
                return Err(format!("set {what}: {}", io::Error::last_os_error()));
            }
        }
        return Ok(dev);
    }
    let dev = OpenOptions::new()
        .read(true)
        .write(true)
        .open(DEVICE)
        .map_err(|e| format!("{DEVICE}: {e}"))?;
    let fd = dev.as_raw_fd();
    let set = |req: u64, val: u32| -> io::Result<()> {
        let v = val;
        // SAFETY: the driver copies one unsigned int from the pointer
        if unsafe { ioctl(fd, req, &v as *const u32) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    set(IRTX_IOC_SET_CARRIER_FREQ, carrier).map_err(|e| format!("set carrier: {e}"))?;
    set(IRTX_IOC_SET_DUTY_CYCLE, (1 << 16) | BITS_PER_CYCLE).map_err(|e| format!("set duty: {e}"))?;
    Ok(dev)
}

/// An open, configured /dev/irtx for a series of writes.
pub struct Device {
    file: File,
    carrier: u32,
}

impl Device {
    pub fn open(carrier: u32) -> Result<Device, String> {
        Ok(Device { file: open_configured(carrier)?, carrier })
    }

    fn set_carrier(&mut self, carrier: u32) -> Result<(), String> {
        if carrier != self.carrier {
            let v = carrier;
            let req = if lirc() { LIRC_SET_SEND_CARRIER } else { IRTX_IOC_SET_CARRIER_FREQ };
            // SAFETY: the driver copies one unsigned int from the pointer
            if unsafe { ioctl(self.file.as_raw_fd(), req, &v as *const u32) } < 0 {
                return Err(format!("set carrier: {}", io::Error::last_os_error()));
            }
            self.carrier = carrier;
        }
        Ok(())
    }

    /// Write one packed buffer (or lirc durations); the driver blocks for
    /// its duration, then turns the PWM off.
    pub fn write(&mut self, carrier: u32, buf: &[u8]) -> Result<(), String> {
        self.set_carrier(carrier)?;
        self.file.write_all(buf).map_err(|e| format!("write: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(w: &Write1) -> Vec<u32> {
        w.buf.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    /// every lirc write: odd count, no zeros, within the limits; and the
    /// writes plus pauses add up to the signal
    fn check(timings: &[u32], plan: &Plan) {
        let mut total = 0u64;
        for w in &plan.writes {
            let v = values(w);
            assert!(v.len() % 2 == 1 && v.len() <= LIRC_MAX_VALUES);
            assert!(v.iter().all(|&x| x > 0));
            let us: u64 = v.iter().map(|&x| x as u64).sum();
            assert!(us <= LIRC_MAX_US);
            assert_eq!(w.start_us, total);
            total += us + w.pause_us;
        }
        let want: u64 = timings.iter().map(|&x| (x as u64).max(1)).sum();
        assert!(total >= want && total <= want + plan.writes.len() as u64 * 2);
    }

    #[test]
    fn nec_frame_is_one_write() {
        let mut t = vec![9000, 4500];
        for _ in 0..32 {
            t.extend([562, 1687]);
        }
        t.extend([562, 40000]);
        let p = plan_lirc(&t, LIRC_MAX_US);
        assert_eq!(p.writes.len(), 1);
        assert_eq!(p.writes[0].pause_us, 40000);
        check(&t, &p);
    }

    #[test]
    fn long_signals_split() {
        let t: Vec<u32> = (0..3000).flat_map(|_| [600u32, 600]).collect(); // 3.6 s, 6000 values
        let p = plan_lirc(&t, LIRC_MAX_US);
        assert!(p.writes.len() >= 8);
        check(&t, &p);
        let t = vec![1_200_000, 1000, 500, 0, 0, 700];
        check(&t, &plan_lirc(&t, LIRC_MAX_US));
    }
}
