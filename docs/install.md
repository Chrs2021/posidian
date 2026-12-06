# Installing pOSidian

This puts pOSidian on a Unihertz Titan Pocket next to Android: Android's boot partition gets
our kernel, Android's `userdata` shrinks by 64 GiB, and a new partition, `linux`, holds the
system. Android's own system and vendor partitions stay as they are; pOSidian reads the phone's
firmware and calibration from them.

> **⚠️ Emergency calls are not supported.** Don't rely on a phone running pOSidian to reach
> 911, 112 or any other emergency number.

> **Your data.** Unlocking the bootloader erases Android's data, and so does splitting
> `userdata`. Back up anything you want from Android first.

## What you need

- A Titan Pocket (MT6771, 6 GB RAM, 128 GB). Only one phone has run pOSidian so far.
- A computer with `fastboot` and `adb` (Android platform tools), Python 3 and pyserial
  (`python3 -m pip install pyserial`), and [mtkclient](https://github.com/bkerler/mtkclient)
  for the backup taken before anything is written (`MTKCLIENT` names its `mtk.py`). macOS and Linux both work. On Linux, the phone's USB
  network needs to be brought up with DHCP, and the serial port needs read and write access.
- A USB cable that carries data.
- About 7 GB free on the computer for that backup.
- A release folder: `boot.img`, `rescue.img`, `system.erofs`, `mkfs.ext4`, `NAME` and `SHA256SUMS`
  (`tools/install/make-bundle.sh` makes one from a build).

## 1. Unlock the bootloader

These are the usual Android steps. They haven't been checked again on a second Titan Pocket.

1. In Android: Settings → About phone, tap *Build number* seven times.
2. Settings → System → Developer options: turn on *OEM unlocking* and *USB debugging*.
3. Connect the phone and run `adb reboot bootloader`.
4. Run `fastboot flashing unlock`, then confirm on the phone with the volume key it names.
   This erases Android's data.
5. Back in fastboot (`adb reboot bootloader` once Android has started again, or hold
   Volume Up while powering on and choose Fastboot), `fastboot getvar unlocked` says `yes`.

## 2. Run the installer

Start it with the phone powered off and the cable unplugged: its first step backs up the whole
phone, as it is, before anything is written.

```sh
tools/install/posidian-install.py path/to/release
```

It runs these steps in order. Each one checks where the phone is first and skips what's done,
so running it again after a stop is safe. It stops to ask before anything that writes to the
phone. One step can be run alone by naming it after the folder.

| Step | What it does |
|---|---|
| `stock` | reads every partition as it is into `backups/stock/` (Android's `boot` and `super`, the bootloaders, the modem and calibration partitions, both preloader areas; all but Android's encrypted `userdata`), in MediaTek's boot ROM mode: hold Volume Up and Volume Down and plug the cable in when it asks. About 6 GB; each file gets a checksum. Nothing is written to the phone until this is complete (`boot` refuses) |
| `check` | the tools, the release's checksums, the phone in fastboot (Volume Up + Power from off, then Fastboot) and unlocked |
| `boot` | flashes `boot.img` (asks you to type FLASH) and restarts the phone. With no `linux` partition yet, our boot ramdisk stays in *rescue mode*: a shell on the USB serial port, and the address 172.16.42.1 on a USB network |
| `backup` | copies this phone's own partitions (`nvram`, `nvdata`, `nvcfg`, `protect1`, `protect2`, `persist`, `proinfo`, `seccfg`) and its partition table to `backups/phone-DATE/` on the computer |
| `partition` | shrinks `userdata` by 64 GiB and adds `linux` in the space freed (asks you to type PARTITION), checks what it wrote by reading it back, and formats it: ext4, label `titanroot` |
| `image` | copies `system.erofs` onto it (about 1.8 GB) and makes it the image to boot |
| `reboot` | restarts the phone into pOSidian |

**Keep `backups/stock/` and `backups/phone-DATE/` private.** It holds the phone's IMEI, its radio calibration and its
keys. If those partitions are ever damaged, these copies are the only way to restore them.

The partition table is edited by `tools/gpt/titan_gpt.py`. It checks both copies of the table
(the CRCs, and that the primary and backup agree), and it checks its own result.

## 3. First boot

The first boot takes about a minute. Then the setup starts on the screen:

- **This phone's files:** the Wi-Fi, Bluetooth, FM, GPS, speaker, camera and video-encoder files
  are copied from the phone's own vendor partition. pOSidian doesn't ship them.
- Wi-Fi, accounts and a lock code follow.

Google and Apple services need keys of your own: [your-own-keys.md](your-own-keys.md).

## If it doesn't come up

- **The phone keeps restarting at the logo:** the bootloader didn't accept the boot image. Hold
  Volume Up while powering on and choose Fastboot. Then flash Android's own `boot.img`, which is
  in Unihertz's firmware package for the phone. Or flash a newer release.
- **It stops in rescue mode** (the screen shows a report): the image didn't mount. Rerun the
  installer, which finds the phone on the serial port and redoes `image`.
- **A new image fails to start three times:** the ramdisk goes back to the previous image by
  itself (docs/mainline.md, "Image mode").
- **Nothing at all on USB:** MediaTek's boot ROM is always reachable. Power off, hold Volume Up
  and Volume Down, and plug the cable in. [mtkclient](https://github.com/bkerler/mtkclient) can
  then write any partition, including the ones in your backup.

## Undo: back to Android

```sh
tools/install/posidian-install.py path/to/release uninstall
```

With the phone in fastboot (Volume Up + Power from off, then Fastboot), it:
1. boots the release's rescue image;
2. reads the phone's partition table and checks it is the one saved before the install
   (`backups/phone-DATE/`) plus pOSidian's partition, and nothing else; it won't write otherwise;
3. writes that table back and reads it back to compare (pOSidian's partition and everything on it
   are gone);
4. flashes Android's own `boot` from `backups/stock/` (checksum compared first), erases Android's
   data (`userdata`, `metadata`), and restarts: Android sets itself up as new.

It asks you to type ANDROID first. Everything else the phone had is still in `backups/stock/`:
mtkclient's `wl` can write any of it back in boot ROM mode.

## What has been tested

**Not yet run on a phone (2026-12-01):** the `stock` step (mtkclient in boot ROM mode, read only)
and the end of `uninstall` (Android's boot and the first Android boot after it). Its partition
table check was run against this phone's real tables: it accepts the installed one and refuses
one that differs elsewhere; writing the table back from the rescue shell is what restored this
phone the same day.

**From start to finish on a Titan Pocket, 2026-12-01.** The phone's `linux` partition was taken out
by writing its original partition table back (the phone's own partitions and the old Linux
partition backed up first), and the installer then ran from fastboot: check, boot (the release
boot image; the phone came up in rescue mode on its own), backup, partition (`linux` recreated at
the same blocks, formatted), image (1,637 MiB, checksum compared), reboot. Found and fixed on the
way: the installer now waits for the rescue shell to answer (the USB serial port appears a few
seconds before it), the reboot is sent without waiting for an answer, and a release image once
carried an app built before its source changed (the build now refuses that:
`tools/slim/check-stale.py`). Volume Up + Power from off opens the boot menu with Fastboot on this
phone.

Before that:

As of 2026-11-30, the installer had not been run from start to finish on a new phone. These parts
were checked on the one phone running pOSidian:

- Its helpers found the UFS unit (`/dev/sdc`, 31,240,192 blocks of 4 KiB), `userdata`
  (`sdc41`) and `linux` (`sdc43`). They also told the running system apart from rescue mode.
- Its copies in both directions came out checksum-identical.
- `titan_gpt.py split` on that phone's original partition table gave exactly the layout it has
  run on since 2026-10-11 (partitioning.md in the kernel repository).
- Rescue mode, image mode and the first boot of an image are the same code that phone boots.
