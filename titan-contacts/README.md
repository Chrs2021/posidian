# titan-contacts

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The phone's contacts and call log, shared by the phone app (titan-dialer),
Messages, Calendar's birthdays and titan-call-watch.

- vcard: vCard 3.0/4.0, read and written line for line (what isn't edited goes back as it came)
- phone: numbers matched however they're written
- store: contacts.json, safe for readers at any time and for several writers (flock)
- merge: a contact changed on both sides merged against what they last agreed on
- calllog: calls.json, written by titan-call-watch as calls end; the calls-in-calendar opt-in
- carddav, sync (feature "sync"): two-way CardDAV sync with the Accounts app's accounts
  (Google by its OAuth sign-in, iCloud by an app-specific password, any CardDAV server), and
  calls copied to a calendar when the user opted in

| | |
|---|---|
| Programs | `titan-contacts-sync` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
that tree. LIVE=1 also runs the sync tests against the local Radicale (out/.mail-server.sh,
test users only). From the project root:  userspace/titan-contacts/build.sh  -> out/titan-contacts-sync
```

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
