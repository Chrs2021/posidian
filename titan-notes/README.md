# titan-notes

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-notes](../screenshots/notes.png)

Notes for the Titan Pocket (GTK 4, titan-ui).

- The list: the chosen source's notes, newest change first (the title, a line of what
  follows, when), a search over their text, and the source: the notes kept only on the phone,
  or an account's. A tap on the source button goes to the next one.
- A tap on a note (or New) opens it to write; the first line is its title. It's saved on the
  phone as it's typed; Done (or Back) closes it, and an empty note goes away.
- Delete, after asking.

The accounts are the Accounts app's (Settings): those with Notes turned on, each with where
it keeps them, an IMAP folder ("Notes", as Apple's Notes and other mail apps keep them) or
CalDAV journal entries. An account's notes sync when the app opens, after a note is closed,
every 5 minutes while the app is in front, and on Refresh; each account on its own thread.
What's on the phone shows at once and works offline; a note changed both here and elsewhere
is kept twice (the phone's copy marked "(conflict)").

Keys (when not typing): N new, R refresh, S next source, / search, 1-9 open the list's first
nine, Esc back (in a note: close it).

TITAN_NOTES_DIR moves the notes (default ~/.local/share/titan-notes), TITAN_ACCOUNTS_DIR the
accounts, TITAN_ACCOUNTS_APP names the Accounts app.

| | |
|---|---|
| Programs | `titan-notes` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-notes/build.sh  -> out/titan-notes
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
