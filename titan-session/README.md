# titan-session

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The session's user, for the services that run as root (docs/desktop.md, "The session user").

The desktop (titan-comp, the shell, the apps) runs as an ordinary user whose name is set per
device (`userspace/debian/devices/<device>.conf`, `pocket` on the Titan Pocket) and written
to `/etc/default/titan-session` (`TITAN_USER=...`). The services stay root; they use this
to find that user's runtime directory (PipeWire, the Wayland socket) and home (Pictures),
to start programs in the session as that user, and to open a socket or file to the `titan`
group, which the user is in.

With no such file, or `TITAN_USER=root`, everything is as it was: root's session, `/root`,
`/run/user/0`.

| | |
|---|---|
| Programs | none (a library) |
| Library | yes |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
tree. From the project root:  userspace/titan-session/build.sh  (a library: runs its tests)
```

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
