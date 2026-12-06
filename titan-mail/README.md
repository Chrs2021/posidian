# titan-mail

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-mail](../screenshots/mail.png)

Mail for the Titan Pocket (GTK 4, titan-ui).

The navigation slider switches between four sections:
- Mail: the chosen folder's messages, newest first (the sender, bold and dotted while unread,
  the time, the subject); a tap opens one: who it's from and to, the mail (HTML mail in a
  locked-down WebKitGTK view, html.rs: no scripts, no remote images unless asked; plain text
  as text), the attachments named, and Reply, Reply all, Forward, Delete, Mark unread.
- Folders: each account's folders with their unread counts; a tap shows one.
- Write: From (a tap changes the account), To, Cc, Subject and the text; Send.
- Accounts: the accounts used for mail. They're kept by the Accounts app (Settings), with
  Calendar's and Notes': Add account and a tap on one open it there, and Mail reads them again
  when it's next in front.

The protocols, the copy kept on the phone and the workers are the library's (lib.rs); each
account has a worker thread, whose answers are read here on the main thread. What's on the
phone shows at once; the server's answer replaces it. Folders refresh when the app opens,
every 5 minutes while it's open, and on request.

Keys (when not typing): N write, R refresh (in a message: reply), A reply all, F forward,
D or Delete delete, U mark unread, 1-9 open the list's first nine, Esc back. Ctrl+Return sends.

TITAN_ACCOUNTS_DIR (the accounts, passwords, tokens) and TITAN_MAIL_CACHE (the copy) move the
files; TITAN_MAIL_CA adds a PEM file of trusted roots (a test server's); TITAN_ACCOUNTS_APP
names the Accounts app.

| | |
|---|---|
| Programs | `titan-mail` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-mail/build.sh  -> out/titan-mail
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
