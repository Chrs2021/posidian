# titan-ime

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Titan Pocket's input method (GTK 4, titan-ui, a layer surface).

While a text field has input, a glass bar at the bottom of the screen offers three words: the
word being typed completed (or corrected), or the next word after a space. A tap types it, with
a space. A tap of Sym (alone: Sym held with a key is Control) opens the Sym bar: the characters
the keys don't have, accented letters and emoji, in pages, the recently used first; a tap types
one, Sym again or ✕ closes it. Words are learned from what's typed; none in secret fields
(passwords, PINs) or terminals, and foot gets no word bar at all (the Sym bar works there).

Three channels: GTK's Wayland connection draws the bar (titan-ime, a top layer surface that
takes no keyboard); an input method on a second connection (im.rs) reads the field and types
into it; titan-comp's ime socket says which app has the field and when Sym was tapped. The
words: /usr/local/share/titan/ime (TITAN_IME_DICT), learned ones in
~/.local/share/titan-ime/learned.json.

| | |
|---|---|
| Programs | `titan-ime` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
(out/gtk4-layer-shell/stage). Also makes its word lists (dict/make-dict.py, from Debian's
out/dict-src) -> out/titan-ime-dict. Tests run inside the tree.
From the project root:  userspace/titan-ime/build.sh  -> out/titan-ime, out/titan-ime-dict/
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
