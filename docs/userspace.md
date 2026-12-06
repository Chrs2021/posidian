# Userspace (initramfs and tools)

The boot image carries a small BusyBox initramfs. It sets up the console and
USB gadget and then hands over to **Debian** on the `linux` partition (see
[debian.md](debian.md)); if that fails, or Enter is pressed at the 3-second
prompt, it stays as a **rescue** environment with the bring-up tools.
Everything lives in `userspace/`:

```
userspace/
  build.sh            build all static tools in the container -> build/
  rootfs/             copied verbatim into the ramdisk
    init              PID 1 (busybox sh script)
    bin/status        prints battery / input / sound summary
    bin/speaker-test  plays a test tone through the FS1860 speaker
    etc/udhcpd.conf   DHCP for the Mac on the USB network link
  src/                our C tools (static, glibc)
    reboot-bootloader.c   reboot(RESTART2, "bootloader") -> LK fastboot
    titan-keymap.c        loads the Alt symbol layer into the console keymap
    spk-hold.c            holds the hostless speaker link open (amp on)
    pcm-probe.c           diagnostic PCM writer (timing, avail, xruns)
    android/fsdump.c      runs on stock Android: read-only FS1860 register dump
  third_party/
    tinyalsa/           tinyalsa 2.0.0 (patched)
    dl/                 original tarball (sha256 573ae0b2...)
    patches/            our patches to third-party code
  build/                generated (bin/, android/, share/sounds/)
```

`build.sh` produces `tinymix`, `tinyplay`, `tinypcminfo`, `tinycap` (with our
tinyalsa patch), our tools, a copy of the container's static busybox, and a
3 s 440 Hz −20 dBFS test tone.

## What `init` does

1. Mounts proc, sysfs, devtmpfs, devpts, configfs, debugfs, tmpfs.
2. `dmesg -n 1` (keep kernel messages off the screen), loads the Alt keymap.
3. Configures a USB gadget via configfs (on Debian, `titan-usb-storage` later
   adds a mass-storage LUN for the microSD card): **ACM serial** (`ttyGS0`) + **NCM
   network** (`usb0`).
4. Prints `status`, then tries to boot Debian: find `titanroot`, 3 s Enter
   prompt, `fsck.ext4 -p`, mount, move `/dev` `/proc` `/sys`, `switch_root`.
5. **Rescue** (on failure/Enter): 172.16.42.1 with `telnetd` and `udhcpd`
   (the Mac gets 172.16.42.2), a shell getty on `ttyGS0`, and a shell on
   **tty1** via `getty` (hardware keyboard, controlling terminal).

On the Mac the phone appears as `/dev/cu.usbmodemtitanpocket1` and a network
interface (`en11` here).

## Talking to the device

| Tool | Use |
|---|---|
| `tools/device/sh_cmd.py 'cmd' [timeout]` | run a command over the serial shell, print its output |
| `tools/device/push_net.sh <file> <dest>` | copy a file to the phone (Mac serves HTTP, phone `wget`s) — fast |
| `tools/device/pull_net.sh <remote> <local>` | copy a file from the phone (phone `httpd` -> Mac `curl`, size-checked) |
| `tools/device/push_file.py <file> <dest>` | same over serial with base64 — very slow, last resort |
| `tools/device/capture_log.py [secs]` | waits for the phone, dumps previous-boot pstore log + current dmesg to `logs/` |
| `telnet 172.16.42.1` | second shell over USB network (useful when the serial shell is busy) |
| `tools/device/fs_dump.py <out>` | dump all FS1860 registers |
| `tools/device/install_rootfs.sh [tar] [--wipe]` | install a rootfs tarball to `/dev/sdc43` (from the rescue shell) |

## Fixed third-party issues

- **tinyalsa `pcm_sync_ptr()`**: in read/write mode, `SYNC_PTR` with flags 0
  pushed a stale `appl_ptr` into the kernel, rewinding playback. Patched to
  keep the kernel's pointer. See [audio.md](audio.md).
- **tinyplay raw mode** sizes raw input by file size, so `tinyplay /dev/zero`
  or stdin plays nothing. Use WAV files, or `spk-hold` for the hostless link.

`sh_cmd.py`, `push_net.sh` and `pull_net.sh` work both in the rescue shell
and in Debian (Debian provides the serial console, `wget` and `busybox`).
