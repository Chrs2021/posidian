# titan-auth

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The screen lock's secret (a PIN or a password) and, later, the fingerprint.

One root daemon, titan-authd, holds the secret's hash and answers on SOCKET (root:titan,
0660), so the session (user pocket: titan-shell's lock screen, the Screen lock settings) can
ask without being able to read the hash. The hash is PBKDF2-HMAC-SHA256 (ITERATIONS rounds,
a 16-byte random salt) in SECRET (root, 0600). Whether a secret is set, and which kind, is in
KIND (0644): the lock screen reads it itself, so a stopped daemon can't turn the lock off
(it stays locked and says how to recover).

Typos are cheap and lockouts never permanent: the first FREE_TRIES wrong answers in a row
cost nothing, then each one makes the next try wait, exponentially: 30 s, doubling with
every further wrong answer (1, 2, 4, 8, 16, 32 min, 1 h 04, ... 4 d 13 h, ...) up to
MAX_WAIT_S, 6 years (the user's choice, 2026-11-27), reached at the 28th wrong answer in a
row. Guessing a 4-digit PIN on the phone is then out of reach, where a 5-minute ceiling
allowed it in a month. Emergency calls stay reachable from the lock screen whatever the wait;
`titan-auth reset-tries` over ssh (as root) ends one.
The count lives in FAILURES so restarting the daemon doesn't reset it. Recovery over ssh, as
root: `titan-auth clear --force` removes the secret (the lock screen then unlocks with a
pull again), `titan-auth reset-tries` forgets the wrong answers.

The protocol: one request line, one reply line. Secrets travel hex-encoded.
  status                     kind none|pin|password wait <s> fails <n> fp <state>
  verify <hex>               ok | wrong <wait s> | wait <s> | none
  set pin|password <old|-> <new>   ok | wrong <wait> | wait <s> | bad <why>
  clear <old>                ok | wrong <wait> | wait <s> | none
  identify                   (blocks) ok | nomatch | unavailable
fp state: unavailable (no sensor driver), none (nothing enrolled), enrolled.

| | |
|---|---|
| Programs | `titan-authd`, `titan-auth` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
tree. From the project root:  userspace/titan-auth/build.sh  -> out/titan-authd,
out/titan-auth
```

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
