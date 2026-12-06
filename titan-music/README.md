# titan-music

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Apple Music, YouTube Music and Spotify for the Titan Pocket (GTK 4, titan-ui).
One service at a time (the header's button picks it; the choice is kept in `service`); each
plays in the same windowless Chromium, so one profile holds the sign-ins:
- Apple Music: below.
- YouTube Music: YouTube's embedded player in this app's page, YouTube's Data API from here
  (youtube.rs), signed in with the accounts' Google OAuth client (as Calendar is).
- Spotify: its Web Playback SDK in this app's page, its Web API from here (spotify.rs); shown
  only once the user's own Spotify developer app (its Client ID) is set up.

The music plays in a player the app starts: MusicKit JS v3 in Chromium (titan-music-player,
as the browser user, on Chromium's headless Ozone platform: no window, but audio to the
default PipeWire sink), whose Widevine CDM decrypts Apple's streams. The app drives it over
a bridge on 127.0.0.1 (bridge.rs, player.html): browsing (the Apple Music API through
MusicKit, so the player holds the only sign-in), the queue, play, pause, skip and seek, and
the player reports what plays.

Signing in needs two things. The developer token is signed here with the user's own MusicKit
key (token.rs; their Apple Developer account). The user token comes from signing in with an
Apple ID once, in a Chromium window on the player's profile (titan-music-player --visible);
MusicKit keeps it there.

What plays is on the lock screen (with its buttons; nowplaying.rs) and on a Home pill.
The music stops when the window closes. Keys: Space play/pause, S search, N next,
P previous, Esc back.

| | |
|---|---|
| Programs | `titan-music` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-music/build.sh  -> out/titan-music
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
