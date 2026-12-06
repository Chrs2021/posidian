# titan-lock-settings

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Screen lock, on the Settings page. Sets, changes or removes the lock
screen's PIN or password, through titan-authd (userspace/titan-auth: the hash stays with
root), and shows the fingerprint's state.

Changing or removing one asks for the current one (titan-authd checks it, with the same
wrong-try waits as the lock screen). The new one is typed twice. Forgotten: over ssh, as root,
`titan-auth clear --force`.

| | |
|---|---|
| Programs | `titan-lock-settings` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-lock-settings/build.sh  -> out/titan-lock-settings
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
