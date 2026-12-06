# titan-accounts

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-accounts](../screenshots/accounts.png)

Accounts, on Home's Settings page (GTK 4, titan-ui). One place for the
accounts Mail, Calendar, Notes and the phone's Contacts use: Google (one sign-in for the
services turned on), iCloud and Fastmail (an app password for mail, CalDAV and CardDAV), any
IMAP or POP3 server, any CalDAV / CardDAV server.

The navigation slider switches between Accounts (the list, Add account) and a page for each
service, where each account that can carry it has a switch. An account opens in a form: the
address and password, which services it's used for, the servers (for one of your own), the
CalDAV server, where notes are kept; Save signs in to each server first. The files are
titan-account's (accounts.json, secrets.json, token-ID.json in ~/.config/titan-accounts);
Mail and Calendar read them again when they're next brought to the front.

`--edit ID` opens an account's form, `--add` the choice of kinds (Back then closes the app):
Mail and Calendar open them so.

Accounts by QR code (titan-account's qr module), as WireGuard takes a tunnel: Add account's
"Scan QR code" opens the camera to scan (`titan-camera --scan titan-account:`), and the Camera
app's "Add account" on such a code starts this with `--import FILE` (a 0600 file in the runtime
directory, read and deleted at once: the code may hold a password). Either way the account
opens in its form, its password filled in, to be looked over; Save signs in first, as always.

TITAN_ACCOUNTS_DIR moves the files; TITAN_MAIL_CA adds a PEM file of trusted roots; TITAN_MAIL_BROWSER
names the browser Google's sign-in opens in.

| | |
|---|---|
| Programs | `titan-accounts` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-accounts/build.sh  -> out/titan-accounts
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
