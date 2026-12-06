# titan-radio-bridge

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Titan-radio-bridge SOCKET [--world NAME] [--identity FILE] [--mwi]

The bridge as a program: a world's modem on SOCKET (its radio control socket) to titan-ims,
until the emulator goes away. NAME names it in the log and in text tags (default `world`);
FILE keeps its made-up identities (default ~/.local/share/titan-NAME/identity); --mwi passes
voicemail counts on (`MWI new=N`) to a modem that takes them.

| | |
|---|---|
| Programs | `titan-radio-bridge` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

`cargo build --release` in `titan-radio-bridge/`, or as part of the crates that use it.

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
