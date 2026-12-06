# titan-glance

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Glance pills: how an app puts a line of status on Home ("2 new messages", "FM 99.5 ·
playing"), the shell's pills made an interface (docs/desktop.md, "Glance pills").

The shell (titan-shell) listens on /run/titan/glance.sock (TITAN_GLANCE_SOCK overrides it),
a stream of JSON objects, one per line:

    {"op":"post","id":"radio","text":"FM 99.5 · playing","app":"titan-radio-gui",
     "label":"Radio","priority":20,"ttl":0}
    {"op":"clear","id":"radio"}

- `id` names the pill within its connection: posting the same id again replaces it.
- `text` is what it says (one line; no message contents, no names: Home is seen by anyone
  holding the phone). `app` is the app a tap opens, its command's file name (as Home's tiles
  know it); `label` is shown on the right (by default that app's tile name). `priority`:
  higher shows first (the built-in ones: unread texts 30, Muse 10; the radio posts at 20);
  `ttl`: seconds until it goes by itself (0: until cleared).
- A pill lives as long as the connection that posted it: an app that quits, or crashes, takes
  its pills with it. Home shows the first two.

[`Client`] keeps the connection, and when the shell isn't there (yet), or went away and came
back, it connects again and posts its pills again on its next call or [`Client::tick`].

| | |
|---|---|
| Programs | `titan-glance` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
tree. From the project root:  userspace/titan-glance/build.sh  -> out/titan-glance
```

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
