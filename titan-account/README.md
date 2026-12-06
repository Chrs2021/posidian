# titan-account

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The accounts the Accounts app (titan-accounts) keeps for Mail, Calendar and
Notes, in one place (account), Google's OAuth sign-in with the scopes each service needs
(google), CalDAV (dav: discovery, calendars, events and journals over WebDAV) and the
iCalendar they carry (ical). TLS is rustls with the Mozilla roots (tls).

| | |
|---|---|
| Programs | none (a library) |
| Library | yes |
| License | GPL-2.0-or-later |

## Building

`cargo build --release` in `titan-account/`, or as part of the crates that use it.

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
