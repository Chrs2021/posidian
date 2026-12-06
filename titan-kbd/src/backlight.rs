//! The keyboard backlight: an LED driver on GPIO 159 with single-wire pulse
//! dimming (recovered from the stock kernel's button_led_gpio_eint_work).
//!
//!   off   hold the line low for more than ~2.5 ms (the driver shuts down)
//!   on    the first rising edge enables the LEDs at full current; every
//!         further low-high pulse steps the current down one level
//!
//! So `n` pulses from off give level 17 - n of 16: 1 pulse is brightest,
//! 16 pulses dimmest (stock used 15). The pulses are a few microseconds of
//! ioctls each; the daemon runs SCHED_FIFO so a low pulse is never stretched
//! past the shutdown time.

use std::fs::OpenOptions;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::thread::sleep;
use std::time::{Duration, Instant};

const GPIOCHIP: &str = "/dev/gpiochip0";
const GPIO_LINE: u32 = 159;
pub const LEVELS: u8 = 16;

// <linux/gpio.h> v1 ABI
const GPIO_GET_LINEHANDLE_IOCTL: u64 = 0xC16C_B403; // _IOWR(0xB4, 0x03, gpiohandle_request)
const GPIOHANDLE_SET_LINE_VALUES_IOCTL: u64 = 0xC040_B409; // _IOWR(0xB4, 0x09, gpiohandle_data)
const GPIOHANDLE_REQUEST_OUTPUT: u32 = 1 << 1;
const REQUEST_SIZE: usize = 364;
/// low time that certainly shuts the driver down (it needs > ~2.5 ms)
const SHUTDOWN: Duration = Duration::from_millis(6);

extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
}

pub struct Backlight {
    line: OwnedFd,
    /// current level, 0 = off
    level: u8,
    /// when the line last went low for good
    off_since: Instant,
}

impl Backlight {
    pub fn open() -> io::Result<Self> {
        let chip = OpenOptions::new().read(true).write(true).open(GPIOCHIP)?;
        let mut req = [0u8; REQUEST_SIZE];
        req[0..4].copy_from_slice(&GPIO_LINE.to_ne_bytes()); // lineoffsets[0]
        req[256..260].copy_from_slice(&GPIOHANDLE_REQUEST_OUTPUT.to_ne_bytes()); // flags
        req[260] = 0; // default_values[0]: low = off
        let label = b"titan-kbd";
        req[324..324 + label.len()].copy_from_slice(label); // consumer_label
        req[356..360].copy_from_slice(&1u32.to_ne_bytes()); // lines
        if unsafe { ioctl(chip.as_raw_fd(), GPIO_GET_LINEHANDLE_IOCTL, req.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = i32::from_ne_bytes(req[360..364].try_into().unwrap());
        Ok(Backlight {
            line: unsafe { OwnedFd::from_raw_fd(fd) },
            level: 0,
            off_since: Instant::now() - SHUTDOWN,
        })
    }

    fn set_line(&self, high: bool) -> io::Result<()> {
        let mut data = [0u8; 64];
        data[0] = high as u8;
        if unsafe { ioctl(self.line.as_raw_fd(), GPIOHANDLE_SET_LINE_VALUES_IOCTL, data.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn level(&self) -> u8 {
        self.level
    }

    pub fn off(&mut self) -> io::Result<()> {
        if self.level != 0 {
            self.set_line(false)?;
            self.level = 0;
            self.off_since = Instant::now();
        }
        Ok(())
    }

    /// light at `level` (1 dimmest .. LEVELS brightest)
    pub fn set(&mut self, level: u8) -> io::Result<()> {
        let level = level.clamp(1, LEVELS);
        if level == self.level {
            return Ok(());
        }
        // pulses count from a full shutdown, so the level is exact
        self.off()?;
        let since = self.off_since.elapsed();
        if since < SHUTDOWN {
            sleep(SHUTDOWN - since);
        }
        for _ in 0..(LEVELS + 1 - level) {
            self.set_line(false)?;
            self.set_line(true)?;
        }
        self.level = level;
        Ok(())
    }
}
