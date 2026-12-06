# titan-sensord

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Titan-sensord's protocol and client (docs/sensord.md), and the IIO reading it shares with
the programs that fall back to reading a sensor themselves when the server isn't running.

The socket is `/run/titan-sensors.sock` (TITAN_SENSORS_SOCK overrides it), SOCK_SEQPACKET.
A client sends text lines, one or more per packet:

    sub STREAM [HZ] [keep]    subscribe (HZ 0 or none: the sensor's rate; keep: on while
                              the screen is off)
    unsub STREAM

The server sends packets of one or more 32-byte records ([`Record`]). Each subscription is
answered first by a status record (FLAG_STATUS, x = 1 available, 0 not), then for an
on-change stream the state it's in (FLAG_INITIAL), then readings.

| | |
|---|---|
| Programs | `titan-sensord`, `titan-sensors-cat` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
tree. From the project root:  userspace/titan-sensord/build.sh  -> out/titan-sensord,
out/titan-sensors-cat
```

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
