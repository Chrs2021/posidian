# titan-phone

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

What the phone's services share: ModemManager through `mmcli`'s key-value output, and
carrier names. Never log what comes back from mmcli unread: it can hold identities and
numbers.

| | |
|---|---|
| Programs | none (a library) |
| Library | yes |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
the project root:  userspace/titan-phone/build.sh   -> out/titan-phone/
```

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
