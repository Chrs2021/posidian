# titan-calendar

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-calendar](../screenshots/calendar.png)

A calendar for the Titan Pocket (GTK 4, titan-ui) that syncs with Google
Calendar and CalDAV servers (iCloud, Fastmail, Nextcloud, ...) (docs/desktop.md, "Calendar").

The month as a grid (a dot an event, in its calendar's colour) over the chosen day's events;
an event opens in a form to change it or delete it, + adds one (once, or repeating daily,
weekly, monthly or yearly). Everything works offline: changes apply to the phone's copy at
once and are sent at the next sync (store.rs, sync.rs). The accounts are the Accounts app's
(titan-accounts, in Settings: those with Calendar turned on); the account page lists each
one's calendars to pick those shown, and opens the Accounts app.

A change to an occurrence of a repeating event changes that occurrence only (an exception:
Google's, or a RECURRENCE-ID in the CalDAV object); a new repeating event takes the rule. Times are shown and
entered in the phone's time zone.

Keys on the month: arrows move a day or a week, Page Up/Down a month, T today, N a new
event, Return the day's first event, A the account page, R sync now.

TITAN_CALENDAR_FAKE=1 shows demo calendars and sends nothing (TITAN_CALENDAR_TODAY=YYYY-MM-DD
fixes today); TITAN_CALENDAR_DIR keeps the copy there; TITAN_ACCOUNTS_DIR the accounts.

| | |
|---|---|
| Programs | `titan-calendar` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-calendar/build.sh  -> out/titan-calendar
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
