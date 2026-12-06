# titan-gnss

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

GNSS for the Titan Pocket, through MediaTek's engine.

The MT6631's GNSS receiver needs MediaTek's closed navigation library,
libmnl.so, hosted by titan-mnld (ours; 32-bit bionic in a small chroot,
see titan-mnld.service) in place of the stock mnld daemon. On Android, the
GNSS HAL (gps.default.so) drives mnld over two abstract Unix datagram
sockets; titan-mnld speaks the same protocol, and this program takes the
HAL's place and forwards the NMEA it gets to gpsd over UDP.

  titan-gnss [daemon]   start the receiver, forward NMEA (titan-gnss.service)
  titan-gnss nmea       start the receiver, print NMEA (gpsd not needed)

Protocol (recovered from gps.default.so; all ints little-endian):
  to mnld    "\0mtk_hal2mnl"  [i32 1][i32 cmd]...
             101 gps_init, 102 gps_start, 103 gps_stop,
             108 set_position_mode [mode][recurrence][interval ms]
                 [accuracy][time] [u8 low power]
  from mnld  "\0mtk_mnl2hal"  [i32 1][i32 type]...
             104 NMEA: [i64 timestamp][string][i32 length]
  string:    [u8 present][i32 length incl. NUL][bytes]
Abstract names are padded with NULs to the full 108-byte sun_path: the
HAL sends with addrlen = sizeof(sockaddr_un).

| | |
|---|---|
| Programs | `titan-gnss` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
the project root:  userspace/titan-gnss/build.sh   -> out/titan-gnss
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
