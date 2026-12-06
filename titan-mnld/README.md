# titan-mnld

An open replacement for MediaTek's `mnld`, the GNSS daemon around MediaTek's closed navigation
engine `libmnl.so`. Where the stock daemon needs some 20 Android libraries, this provides only
what `libmnl` asks of its host: `/dev/stpgps` opened and probed, the engine's two config
structs, and its porting-layer callbacks.

Not in pOSidian's images: positions come from our own receiver code, `titan-gnss-open`, with no
MediaTek library (docs/gnss-open.md). `titan-mnld` stays for comparing the two.

| | |
|---|---|
| Language | C, a 32-bit bionic executable |
| Needs | the phone's own `libmnl.so` and bionic libraries, staged in `out/android-gps/root` by `tools/gnss/stage-mnld.sh`; never redistributed |
| License | GPL-2.0-or-later |

## Building

```
userspace/titan-mnld/build.sh   -> out/titan-mnld
```
