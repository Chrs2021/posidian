# Other systems as plug-ins: the world design

Design, 2026-12-01. How another phone system (an emulator, or a container like Android's) plugs
into pOSidian as a *world* the compositor fades into, with its calls and texts going through
the phone's own service. Android (Waydroid) is built in; emulators (Symbian on the Nokia E72)
are coming; this makes each of them a package that drops in (a plug-in,
[plugins.md](plugins.md)), with nothing in titan-comp, titan-systems or the image build naming it.

## What a world is

- A **session program** with one Wayland toplevel (its screen). titan-comp starts it from Home's
  tile, fades into it, hides it, and stops it.
- An optional **emulated modem** speaking the radio line protocol (below) on a Unix socket, which
  the shared bridge connects to titan-ims.
- A **settings program** and a status line, which Other systems (titan-systems) shows.
- Its own state in the session user's home; nothing that runs at boot.

The emulator itself stays a separate process (QEMU, an E72 machine), so its license
and crashes stay its own; titan-comp only ever sees a Wayland client.

## The descriptor

One file per world, `/usr/local/share/titan/systems/NAME.conf` (a hand deploy on an image-mode
phone: `/var/local/share/titan/systems`), installed by the world's package. Today's keys stay;
the world keys are new:

| Key | Meaning | Today |
|---|---|---|
| `name` | shown in Other systems and on the tile | yes |
| `icon` | the tile's icon | yes |
| `settings` | the settings program | yes |
| `status` | a command printing one status line | yes |
| `world` | the world's short name: `android|NAME show|stop|hide|immersive` on titan-comp's control socket | new |
| `session` | the command titan-comp runs to start it (`titan-NAME session`) | new (hard-coded) |
| `app_id` | the Wayland app id(s) of its screen, comma separated, a trailing `*` matching a prefix | new (hard-coded) |
| `immersive` | the file whose `immersive=1` hides titan-comp's bars in the world (`~` the session home) | new (hard-coded) |
| `radio` | the emulated modem's control socket (`$XDG_RUNTIME_DIR` allowed); when set, the bridge runs while the session does | new |
| `identity` | where the bridge keeps the made-up IMEI and IMSI (`~/.local/share/NAME/identity`) | new |
| `community` | `yes` when the world may be in the community image | new |
| `keys` | the phone keys the guest takes while its world is shown: `power`, `volume` (below) | new |
| `control` | the world's control socket, where those keys arrive (`$XDG_RUNTIME_DIR` allowed) | new |

titan-comp reads the descriptors at start (and on a change in the directory), in place of
`world.rs`'s `Kind` enum and `KINDS`; `Kind` becomes an index into them. Android gets a
descriptor too (`android.conf`, with `session=titan-waydroid session`), so nothing is special
about it.

## The phone's keys in a world

A guest has its own power and volume keys (an emulated phone's power button turns its screen off
and on),
so while its world is shown it may take the Titan's:

- titan-comp writes `/run/titan/world` while a world is shown (`name=`, `keys=`, `control=` from
  its descriptor) and removes it when the world fades out.
- titan-powerkey, which reads the keys, checks that file on each press. For a key the world
  takes, it sends `KEY power down` / `KEY power up` (`volume-up`, `volume-down`) on the world's
  `control` socket instead of acting itself; the guest's emulator presses its own key.
- **A long press of power stays the phone's** (held 1.5 s: the screen off, or the power menu,
  as everywhere), so a hung guest can always be left.
- **In a call, the volume keys stay the phone's**: titan-ims carries the guest's calls, so the
  earpiece's level is the phone's.
- With the screen off, or the phone locked, the keys are the phone's: they wake it as always.
- The guest turning its own screen off doesn't put the phone to sleep; the phone's idle timeout
  still does.

Built 2026-12-01; on the phone the same day with an emulator world's deploy, not yet pressed there:

- titan-comp (`world.rs`) writes the file when a world starts fading in and removes it when it
  starts fading out or its session ends: `name=`, `keys=` (empty when the descriptor names no
  `control`) and `control=` with `$XDG_RUNTIME_DIR` filled in. TITAN_WORLD_FILE moves it for
  tests.
- titan-powerkey reads it at each press. A power press that began for the world reaches it, on
  release within 1.5 s, as `KEY power down`, then `KEY power up` 150 ms later (the guest's
  keyboard scan needs to see it held); released later it's the phone's short press (screen off),
  and held 3 s the power menu, as ever. A volume key's press and release reach the world (its
  autorepeat stays the guest's own) unless titan-call-watch shows a call (`call=` other than
  `none` in /run/titan-lockinfo: ringing too). A world with `red` in its keys gets the red key's
  press and release (`KEY red down|up`, for a guest key that acts while held);
  the red key and volume up together still take a screenshot, and let the red key go in the
  world. Unit tests: the press-and-hold timing, the call exception, the screen-off and
  locked cases, a world without keys.
- An emulator world's session serves the socket its descriptor names (`control=`, with its `keys=`)
  and takes only those lines there. A world without such a socket doesn't opt in; Android's keys
  are as they were.
- Tested: titan-powerkey's unit tests (11, 3 new) and titan-comp's (13) in the build container;
  an emulator world's headless test: the file held its name, its keys and the socket while it
  was shown and was gone after the fade out; `KEY power` taps sent to the socket as
  titan-powerkey would turned the guest's display off and back on, and a volume press went
  through; Android's fade test as before. titan-powerkey itself wasn't run (it needs the phone's
  input devices).

## The radio line protocol

What the emulators' modems serve, one line
each way (the world's emulator is the server):

| To the modem | |
|---|---|
| `SET reg= rssi= ber= operator= number= imei= imsi= voice=` | what the guest sees |
| `CALL number=N` · `ANSWER` · `HANGUP` | the far end rings, picks up, hangs up |
| `SMS pdu=HEX` · `SMS sender=N&text=T` | a text arrives |
| `USSD text=T` | the network's answer |
| `GET` · `WATCH` | the state; then the events |

| From the modem (after `WATCH`) | |
|---|---|
| `EV call id= status= cause= dir= number=` | the guest dials, answers, holds, hangs up |
| `EV sms-submit ref= pdu=` · `EV sms-submit-text ref= to= text=` | the guest sends a text |
| `EV dtmf digit=` · `EV mute on=` · `EV ussd code=` | in a call; a USSD code |
| `EV unknown cmd=` | what the modem didn't understand (for bring-up) |

A world whose guest speaks something else (Symbian's ISI to its modem) translates in its own
emulator, so the bridge never learns a guest protocol.

## The shared pieces

- **`titan-radio-bridge`** (crate and program), from an emulator world's bridge and
  `titan-waydroid`'s `smspdu.rs`: titan-ims on one side (its control socket), a world's modem on
  the other. Calls, texts (PDUs read and written, long texts joined), USSD, DTMF, mute; the
  network's registration, operator and signal from titan-ims, `/run/titan-carrier` and
  `/run/titan-signal`; the battery's. It never sends a real identity: the IMEI and the IMSI's
  MSIN are made up per world and kept (`identity`). **It refuses emergency numbers** (the
  phone's own list for its country and the SIM's), answering the guest's dial with a failure:
  pOSidian doesn't support emergency calls, and a guest must not try one through it.
- **`titan-world`** (crate), for the session programs: the guest's frame scaled onto 720×720
  (integer scale, centred), touch mapped back, keys by character through a per-world keymap file
  with the Alt layer and a Sym strip for what the guest's keyboard has and the Titan's lacks, the
  immersive setting, a PipeWire sink for the guest's sound, and the ROM install flow
  (`NAME install-rom FILE`: checks a known-good checksum list, never bundles a ROM).

## Packaging

- Each world is a plug-in of its own ([plugins.md](plugins.md)): its session and settings
  programs, descriptor, icon and keymap, put in by its own `plugin/install.sh`. Personal worlds
  live in their own repositories.
- `build-slim.sh` has no block for a plug-in's world: its plug-in loop sources each one's
  install, which leaves itself out when its builds aren't there, and `COMMUNITY=1` takes no
  plug-ins.
- Nothing starts at boot: a world runs from its tile, and its bridge only while it does.

## Steps

1. **`titan-radio-bridge`**: done 2026-12-01 (`userspace/titan-radio-bridge`, GPL-2.0-or-later:
   an emulator world's bridge, titan-waydroid's `smspdu.rs`, the line protocol's helpers
   (`line.rs`), made-up identities (`identity.rs`) and `emergency.rs`; a library, and a program
   `titan-radio-bridge SOCKET [--world NAME] [--identity FILE] [--mwi]`). New in the bridge: it
   refuses emergency numbers (911, 112, 999, 000, 08, 110, 118, 119, with a leading `+`, caller
   ID prefixes or a pause allowed, and the network's list titan-ims keeps in
   `/var/lib/titan-modem/emergency-numbers`): the guest's call is hung up at once and titan-ims
   never hears of it. It also reads a CDMA guest's `sms-submit-text`, turns `conference on=1`
   into titan-ims's `merge`, and passes voicemail counts on as `MWI new=N` to a modem that takes
   them (`--mwi`). The emulator worlds' sessions run it on a thread; titan-waydroid's fake RIL uses its `smspdu` and refuses
   `emergencyDial` and any dial of a listed number with GENERIC_FAILURE before titan-ims is
   asked. Tested offline only, never by dialling: the bridge's 22 unit tests (on the Mac and in
   the Debian 13 tree), titan-waydroid's and an emulator world's (27, the refusal included) in
   the Debian 13 tree, and that world's headless test with its real guest and a stand-in
   titan-ims: an incoming call answered in the guest and ended by the far
   end, a text received, a call the guest dialled, answered and hung up, as before. A text sent
   from the guest is covered by the unit tests only. Not on the phone.
2. **Descriptors in titan-comp**: done 2026-12-01. `world.rs` reads the worlds from the
   descriptors' `world`, `session`, `app_id` (comma separated, a trailing `*` a prefix; exact ids
   match in any case, as before), `immersive` (`~/` the session home) and `tile` (Home's launch
   ID, by default `titan-NAME`) keys; `Kind` is an index into them. They're read at start, and
   again when a shell line names a world or a `titan-*` tile not known yet (a new world is added;
   the known ones keep their places). A stand-in session for tests is still named by the
   program's environment variable (TITAN_WAYDROID for titan-waydroid: the session
   program's name in capitals); TITAN_SYSTEMS_DIRS points titan-comp at other descriptors.
   `android.conf` is new (in `userspace/titan-waydroid/systems`, installed by build-slim.sh's
   Android block; no `settings` key, so Other systems keeps its built-in Android page and doesn't
   list it twice); each emulator's descriptor has the world keys. `radio` and `identity` are descriptive: each
   world's session runs the bridge itself. Tested: titan-comp's 12 unit tests (2 new),
   `android-shots.sh` (the stand-in Android fades in, goes Home on the swipe, comes back) and
   the emulator world's test (above), both with the descriptors. **Before the new titan-comp goes
   on the phone, the descriptors must be there too** (`android.conf`, and each other world's
   with its world keys, which its own deploy copies): without them titan-comp knows no
   worlds.
3. **An emulator world**: built 2026-12-01 in a repository of its own, the first world after
   Android on steps 1 and 2: its session program, settings and descriptor, its modem through
   titan-radio-bridge, put in the image by its plug-in. Its notes are in its repository.
4. **The E72**: its emulator translates its ISI modem to the line protocol; then the same as
   step 3.
