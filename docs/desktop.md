# Desktop

Since 2026-11-11 the desktop runs on our own compositor, titan-comp, with
titan-shell ([below](#the-new-desktop-titan-comp-and-titan-shell-2026-11-11)); our
Weston build is installed as the fallback. The sections on Weston describe
that fallback and the history.

Status (2026-10-20): Weston 10 runs on the panel with GPU rendering (see
[gpu.md](gpu.md) for the display stack). The desktop has:
- a top bar with a centered clock, and volume, battery and Wi-Fi indicators;
- the **Home screen** ([below](#home-screen-shell-hometrue)): app tiles of
  live GPU water, a flip clock, glance pills, a Settings page; and a lock
  screen with a tilt-driven bubble;
- touch-friendly apps in the TitanWater style: Camera, Photos, Radio,
  Remote, NFC, Location, Compass, Maps, Maze, Recorder, Sound, Display, Wi-Fi,
  Bluetooth, Time zone, Input, USB drive, Battery (the classic dock and drawer remain for
  `home=false`);
- no drawing while the screen is off ([power.md](power.md#log-volume)).

## Our Weston build

Weston's shell protocol allows one panel per output, and normal windows
can't place themselves, so a dock needs compositor support. We therefore
run our own build of **Weston 10.0.1** (Debian 12's source) with
`userspace/weston/titan-weston.patch`, installed in `/usr/local` (`weston`,
`libweston-10`, plugins, `weston-desktop-shell`). Debian's `weston` package
stays installed for its demo clients. Because our `libweston-10.so.0` in
`/usr/local` shadows Debian's for every program, Debian's `weston` binary
must not run with it (mixed builds fail, e.g. "no heads left").
`/usr/bin/weston` is therefore diverted (`dpkg-divert`) to
`/usr/bin/weston.debian` and replaced by a symlink to ours.

| File | Change |
|---|---|
| `protocol/weston-desktop-shell.xml` | interface version 4: `set_dock(output, surface)` (v2), `set_drawer(output, surface)` (v3), `reload_config` (v4, re-read the Input settings) |
| `libweston/bindings.c`, `include/libweston/libweston.h` | `weston_compositor_add_key_combo_binding()`: key bindings on a chord of raw keys (see Input) |
| `desktop-shell/shell.c`, `shell.h` | dock role: surface centered at the output's bottom edge in its own `dock_layer` (just below the panel layer; `configure_static_view()` hides all other views of a layer, so sharing the panel's would hide one of them); its height subtracted from the work area, so maximized windows stop above it; the shell object is created at the version the client binds (it was hard-coded to 1) |
| `desktop-shell/shell.c` (Titan additions) | app drawer layer and role (`set_drawer`, between panel and dock); Input settings: live key repeat and `[shortcut]` combo bindings from `/var/lib/titan-input/input.ini` |
| `libweston/renderer-gl/gl-renderer.c`, `include/libweston/libweston.h` | live blur behind glass surfaces (`weston_surface.blur_behind`), see Glass below |
| `clients/desktop-shell.c` | dock (`[dock-item]`), pull-down app drawer (`[drawer-item]`, drag and drop, `~/.config/titan-dock`, `SIGUSR2` toggles it), centered clock, headphone/battery/Wi-Fi/volume indicators, panel font size, timezone pickup; on `SIGUSR1` reloads the background and sends `reload_config` |

Build and install:

```sh
container exec titan_build_ubuntu bash /workspace/userspace/weston/build.sh
#   -> out/weston-stage/usr/local (build-rootfs.sh copies it into the image)
# on a running phone (root:root ownership, no macOS metadata):
container exec titan_build_ubuntu tar -C /workspace/out/weston-stage \
    --owner=0 --group=0 -cf - usr/local | ssh root@172.16.42.1 'tar -C / -xf - && ldconfig'
```

The build runs in the Debian rootfs chroot, which needs `deb-src`, `apt-get
source weston` (in `/src`) and `apt-get build-dep weston`. Backends other
than DRM, RDP, PipeWire, Xwayland and LCMS are disabled. JPEG/WebP images
are enabled, for wallpapers.

## Home screen (`[shell] home=true`)

The Home screen replaces the dock and the app drawer; the status bar stays.
It is drawn after the "Home" board of the Titan Pocket UI design canvas,
at the design's sizes for the 720 × 720 screen.

- **Layout, top to bottom:**
  - the status bar (the panel, 32 px), restyled in Home mode;
  - 12 px gap; the glance row: a flip clock (12 h or 24 h following
    `clock-format`) and the date, with up to two glance pills on the right.
    The clock is the lock screen's cards, smaller: two dark glass cards,
    104 x 80 (hours, minutes), digits 64 px, 14 px corners, a hinge and two
    pins, on soft shadows. When a card's number changes its old top half
    folds down and the new bottom half lands with a little bounce (700 ms),
    the same drawing as the lock screen's (`flip_card_face`,
    `flip_card_flipping`, sized by a `struct flip_geom`). The time is checked
    every second (the glance pills still every 5 s); while Home is hidden
    the cards just change. The cards are cached at rest and drawn over the
    back, so a flip redraws only Home's own surface (16 ms frames, on the
    `flip` timer), not the water;
  - the apps in a glass panel, four by three per page (frosted in Weston's
    shell; clear in titan-shell, below);
  - a hint bar (48 px), 14 px from the bottom.
- **Wallpaper:** `[shell] home-wallpaper=aurora` (the default), `lagoon` or
  `dusk`: the design's CSS gradients (three radial washes over a linear
  base), drawn with Cairo. `image` uses `background-image` instead.
- **Water.** The tiles, the glance pills, the grid's panel and the hint bar
  are made of water: the material of the droplet buttons (design board
  "Droplet buttons"), stretched from circles to rounded boxes so every
  element keeps the Home design's size. Each is drawn as the droplet is:
  - a clear lens: what's behind as CSS `blur(4px) saturate(210%)
    brightness(1.14) contrast(1.06)` sees it, magnified 4 %. **Live, on
    the GPU** (below); without the GL renderer, the wallpaper computed once
    at half size on the CPU;
  - a body of white 3 % that brightens to about 34 % at the edge, done as
    the box's outside blurred inward;
  - a 1.3 px rim at 62 %;
  - a shine up left (95 %) and a caustic down right (45 %). On long boxes
    these sit on the box seen as a stretched circle and stretch with it. On
    boxes bigger than the droplet (radius 75) they keep the droplet's size
    and stay near the edge.
  - the shadow `drop-shadow(0 12px 14px rgba(0,0,0,.3))` of the water itself:
    see-through in the middle, darker under the rim.
- **Live GPU water** (`weston_desktop_shell.set_water`, protocol v8). Home
  is two surfaces: the wallpaper and the clock on Home's own, and all the
  water (the panel, the hint bar, the pills, the tiles, with their shadows
  and content) on a desynchronized subsurface over it.
  - Each frame the water surface tells the compositor its rounded boxes
    (x, y, w, h, corner radius), top first: the visible tiles, the pills,
    the hint bar, the panel.
  - The GL renderer (`water_backdrop`) copies the scene under the water
    (the boxes plus 32 px), blurs it (dual Kawase, two halvings and one
    back up, on its own textures) and draws it per pixel wherever the
    water surface isn't transparent or pure black (black is a shadow):
    through the first box the pixel is in (or the nearest, in a bulge),
    magnified 4 % about its middle, graded like the CSS above. Within
    18 px of a rim it's seen from further out (1.1 times the band at the
    rim, red, green and blue a little apart), so what's behind bends into
    the edge. Then the water surface (tint, glow, rim, lights, content)
    blends over it.
  - Inside the skin, the client draws only the water's own tint (Cairo
    `SOURCE`, which replaces the shadow and the water under it), so a dent
    shows what's behind unrefracted, as it should.
  - The show animation fades the refraction with the rest (`alpha`).
  - A swipe redraws only the water surface; the back is redrawn when the
    clock changes or during the animation.
  - The compositor offers the shell v9 (the power menu), v8 (water) and
    the lock screen's v7 lens only
    with the GL renderer (`weston_compositor.titan_gpu_lens`); otherwise v6
    and the CPU look.
  - Gotchas: the subsurface is made on the first configure (adding one
    makes toytoolkit resize the window, which exits at 0 x 0), it's drawn
    only once it has a size, its input region is emptied every frame and
    it has Home's touch and pointer handlers (toytoolkit picks a touch's
    widget by position over all the window's surfaces).
- **The membrane** (`struct water`). A point about every 6 px around the
  box's outline moves along the outline's normal. The points use the
  droplet's spring, tension and damping, with the tension scaled to the
  spacing.
  - A finger near an edge dents it there: deeper and narrower nearer the
    edge, while the rest bulges to keep the volume.
  - A finger in the middle (a box's half-height in from the edges) pushes
    the box down: it spreads, a dimple forms and the shine flattens.
  - The dent follows the finger. The icon and the name float in the water:
    they drift away from a dent and squeeze or sink a little.
  - On release the skin springs back and ripples settle. It never breaks.
  - A key press splashes the tile.
  - Sliding more than 12 px off the element lets go, and the press opens
    nothing.
- **Tiles** (water, same geometry as before). Each tile has:
  - a 46 px tinted squircle with a white stroke icon. The icons are SVG path
    data drawn by a small SVG path parser (`svg_path()`: every command,
    arcs included).
  - the name;
  - a key cap with the tile's letter.
  Apps are matched to the design by name prefix or command file name:
  | App | Key |
  |---|---|
  | Camera | C |
  | Photos | P |
  | Radio | R |
  | Music | Q |
  | Clock | 0 |
  | Muse | M |
  | Web (Chromium) | W |
  | Terminal | T |
  | Remote | I |
  | NFC | N |
  | Location | L |
  | Compass | O |
  | Maps | G |
  | Calendar | Y |
  | Maze | A |
  | Recorder | V |
  | Sound | S |
  | Display | D |
  Apps the design doesn't know keep their PNG icon, on a grey tint, and take
  the first free letter of their name.
- **Settings page.** Wi-Fi (F), Bluetooth (J), Time zone (Z), USB drive (U),
  Battery (B), Input (K), Sound (S) and Display (D) are on their own page, after the
  apps' pages (the third: the apps fill one page and a bit). The last tile
  of the apps is **Settings** (`,`), which slides there.
  - Pages also change with a horizontal swipe on the grid. The swipe carries
    its speed into a spring, and rubber-bands past either end.
  - **A cube** (2026-10-30). Each page is a face of a cube: its whole
    frosted panel, the page dots (its own page lit) and its tiles. The cube
    turns about a vertical axis half a panel behind the screen, a quarter
    turn a page, following the swipe and the spring (`home_draw_cube`).
    - It's seen in perspective from two panel widths in front.
    - Cairo has no perspective, so the panel, cached on its own
      (`h->panel`, no longer in the layer), is drawn as 32 upright strips.
      Each strip is scaled for the depth at its middle and clipped, without
      antialiasing so neighbours meet without a seam, to its true
      trapezoid. The face's outline therefore tapers as it should.
    - Each tile is drawn as the upright box between its projected left and
      right edges, as tall as the depth at its middle. That's close enough
      for tiles a quarter of a face wide.
    - The GPU water gets the tiles' boxes and one box per panel face. That
      box spans the face's projected edges at its middle height, so the near
      and far ends of a turned panel refract a little off. In all that's at
      most 29 of the 32 boxes the compositor takes.
    - The far face is drawn first. The cube shrinks mid-turn (to about 88 %
      at half a page) so the outer edges and the near edge stay where the
      panel was.
    - A face darkens as it turns away: its opacity is 0.3 + 0.7 cos of its
      angle.
    - The hint bar, the clock and the pills stay put. At rest the panel and
      the tiles are plain copies at whole pixels, as before.
    - **In titan-shell** the panel is clear water (user design, 2026-11-14):
      the body, rim, shine and caustic with no lens of its own, so the
      wallpaper itself shows through it unblurred, its shadow drawn only
      outside its outline (`Water::shadow_outside`), so the inside isn't
      darkened. The tiles are clear water too (2026-11-15), on the clear
      panel: two layers of glass over the wallpaper itself, nothing baked in.
      The pills and the hint bar keep their lens of the wallpaper.
    - **Hold to rearrange** (titan-shell, 2026-11-15). A press held still
      0.5 s on an app's tile (the finger may wander 24 px: a shaky hand) lifts
      it with a vibration tick (`titan-vibrate tick`): 8 % bigger, over
      everything, following the finger. The slot under its middle on the page
      shown takes it and the others shift along, each easing from where it was.
      Held within 44 px of the panel's side for 0.65 s, the page turns (again
      after as long). Released, it settles into its slot and the order is
      written to `~/.config/titan-home-order` (app IDs, one a line;
      `TITAN_SHELL_ORDER` names another file), which Home's order follows from
      then on (apps not in it after, in the design's order). Apps move among
      the apps' pages, settings among the settings pages; the Settings tile
      stays last. Tested headless (`out/.home-move-test.sh`: a hold with a
      3 px tremor, a drag into another slot, a hold at the edge turning the
      page; frames in `out/home-move/`; titan-comp's scripted `drag=` now
      takes an eighth value, a hold before it moves).
    - **In titan-shell's cube** (user design, 2026-11-12; `draw_cube` in
      `userspace/titan-shell/src/home.rs`): the panel clears to see-through
      glass over the first 8 % of a turn (22 % of its frost stays) and its
      frame, the rounded outline, is drawn on each face; it comes back as the
      turn settles. The tiles are square drops sitting on the panel, held
      by surface tension, standing 22 px out of it toward the eye (2026-11-15;
      they used to hang 22 px behind it; the depth grows in with the turn's
      first 8 %, so nothing jumps): a thin film spread 9 px on the panel
      (growing in as the panel clears), a neck, the body swelling back to the
      tile's outline under its face, drawn as 14 slices from the panel out,
      each projected point by point, clear water brightening toward the face,
      with a rim. Head on, only the face shows, so a tile at rest looks as
      before; turned, its side shows. The faces are drawn in perspective too:
      8 strips a tile (32 for the panel), each an affine map scaled for its
      middle's depth and sheared so the picture's middle row follows the
      face's slant, so the strips meet within a pixel (plain scaled strips
      tore the labels apart at the seams, and whole-tile boxes looked
      twisted against the slanting frame). The farthest tiles are drawn
      first. Tested headless with a finger held mid-turn: Home at rest is
      pixel-identical to before.
      Since the tiles are clear glass (2026-11-15), the side is cut away under
      the face, so it shows only where it stands out past the face as the page
      turns: before, the face let the side's last slice (about 60 % white)
      through and the tiles went milky mid-turn (`out/home-turn/` before,
      `out/home-turn4/` after).
    - **Page dots in titan-shell** (user design, 2026-11-23): one flat row
      under the grid, not one on each face, and only while the pages move:
      it fades in over 80 ms when a swipe (or a tile held at the edge) turns
      the pages and out over 250 ms, 600 ms after they stop. At rest Home
      shows no dots.
  - Small dots under the grid show the page.
- **Keyboard.** While Home is mapped, the compositor gives it the keyboard
  focus (`drawer_committed`). When it unmaps, the shell's saved focus goes
  back to the app.
  - A letter opens that tile's app.
  - Sym (`KEY_COMPOSE`) switches between the apps and the Settings page.
  - Back, Escape and Backspace go to the first page.
  - Left and Right page.
  - The hint bar says so: "Type a letter to open"; on the right "Sym
    Settings", or "Sym Apps" on the Settings page.
- **Glance pills** (tapping one opens its app), refreshed every 5 s while
  Home is up:
  - **Messages:** `2 new messages`: the unread texts, a count only (never the
    sender or the words). `titan-call-watch` counts incoming texts still in
    state `new` in titan-ims's database (read-only, again whenever the
    database changes) and writes `unread=` into `/run/titan-lockinfo`. Shown
    first; at most two pills, so Muse's waits while Messages and the radio
    show. Messages's tile key is E.
  - **FM radio:** `FM 99.5 · playing`, posted by the radio itself on the
    glance socket (`titan_glance`, id `radio`, priority 20) while its tuner
    is on, the frequency updated as it tunes, cleared when it's switched off;
    the app quitting closes the connection and takes the pill with it
    (2026-11-15). Home used to look for `spk-hold` holding the FM link
    (device 21) open, which Linux 6.12's FM path (`arecord` into `pw-cat`)
    doesn't use, so on 6.12 the pill never showed. Tested headless
    (`out/.radio-pill-test.sh`: the Radio on its fake tuner, Home over it
    with the pill, the Radio closed and the pill gone; `out/radio-pill/`).
  - **Muse:** `N new replies`: lines in
    `~/.local/share/pocket-muse/inbox.jsonl` past the byte offset in
    `inbox.offset`.
  - No pills when none has anything to say.
  - **Any app can post one** (2026-11-11, in the new shell, titan-shell, on
    titan-comp; Weston's Home still has only the three above). The shell
    listens on `/run/titan/glance.sock` (`TITAN_GLANCE_SOCK` overrides it),
    JSON objects one per line: `{"op":"post","id":"radio","text":"FM 99.5 ·
    playing","app":"titan-radio-gui","label":"Radio","priority":20,"ttl":0}`
    and `{"op":"clear","id":"radio"}`. Posting an id again replaces that
    pill; `app` is what a tap opens (the command's file name, as the tiles
    know it), `label` defaults to that app's tile name, higher `priority`
    shows first (the three built-in ones: 30, 20, 10, first among equals),
    `ttl` ends it after that many seconds. A pill lives as long as the
    connection that posted it, so an app that quits or crashes takes its
    pills with it. Home still shows the first two. Text is one line, at most
    80 characters, control characters dropped; like the built-in pills it
    must not carry message contents or names.
  - Clients: `titan_glance.Glance` (Python: `post`, `clear`, `watch` in a
    GLib app) and the `titan_glance` Rust crate (`userspace/titan-glance`:
    `Client::post`, `clear`, `tick`) connect again and post again when the
    shell starts or restarts; `titan-glance ID TEXT [--app] [--label]
    [--priority] [--ttl]` posts one from a shell and keeps it while it runs.
  - Tested headless (titan-comp nested, the Rust tool and the Python client
    posting): priority order against the built-in unread-texts pill, a
    clear, the label taken from the app's tile, a pill gone with its
    connection. Not tried on the phone, nor tapping a posted pill.
- **Cheap frames.** A swipe used to cost ~50 ms a frame on the phone
  (~20 fps), with 160-340 ms stalls. Now it's ~8 ms a frame. What's drawn
  once:
  - the wallpaper and its water view;
  - the static layer (panel, hint bar);
  - the clock's card shadows and the date (redrawn every minute; once a
    minute was a 180 ms stall while they were part of the layer), and the
    two cards at rest;
  - "Sym Settings" and "Sym Apps" (changing page used to redraw the whole
    layer);
  - per tile: the water at rest, and what floats in it (icon, name, key);
  - per pill: the pill at rest.

  The wallpaper, layer and clock are composed into one opaque surface.
  A frame is then:
  - a plain copy of that surface;
  - the pills;
  - the tiles at whole-pixel positions (fractional ones made pixman filter
    every tile) under a rectangular clip;
  - the page dots.

  **Live water**, what the finger is deforming, is the only part drawn
  fresh:
  - its shadow (from the shape at rest, kept at full size) and its lens
    (the magnified wallpaper, with room for bulges) are cached;
  - everything inside the skin is drawn under one clip;
  - the edge glow is blurred at a quarter size;
  - what floats in it is the cached content, moved and scaled.

  A live tile costs ~7 ms, or about twice that on the first frame of a
  press, while the CPU clock ramps up. When a swipe starts, the pressed
  tile goes back to rest (and to its cache). Measured with
  `tools/home-bench`.
- **Status bar in Home mode:**
  - the background is the design's `rgba(12, 16, 28, 0.28)` over the
    compositor's blur, with a hairline along the bottom;
  - on the left, the date while Home is up (Home has the big clock), and
    the time over apps;
  - on the right, Wi-Fi arcs (one lit per signal bar), a battery capsule
    and "96 %";
  - headphones show when they are plugged in, and the volume indicator
    appears in the middle.
- **Fonts:**
  - Atkinson Hyperlegible, for all text. It has no Debian package, so it
    ships in the overlay (`/usr/local/share/fonts/atkinson-hyperlegible`,
    OFL, from google/fonts).
  - IBM Plex Mono SemiBold, for the key caps (`fonts-ibm-plex`, in the
    rootfs package list).
- **Opening an app.** On release over a tile the shell sends
  `activate_app` with the app's ID: the file name of its command, e.g.
  `titan-camera-gui`, which is what GTK reports for our apps.
  - The compositor raises and focuses the newest window with that ID
    (ignoring case) and answers with `app_activated`.
  - If none is open, the shell starts the app.
  - Either way Home fades out while sinking 60 px (260 ms) and is
    unmapped.
- **Coming back.** The swipe strip is a 16 px invisible strip at the
  bottom, in the dock layer over apps, with a 120 × 5 px indicator bar.
  It uses the dock role, but in Home mode the compositor doesn't reserve
  its height, so apps run full height under it.
  - A touch that starts on the strip and moves up brings Home in,
    following the finger (fully shown after 260 px).
  - On release Home settles in if it is over 35 % shown or was flicked up
    faster than 600 px/s; otherwise it drops away.
  - The strip takes taps on the bottom 16 px of apps.
- Home shows at start and toggles on `SIGUSR2` (as the drawer did).
- **Apps opened elsewhere.** A new app window started some other way (a
  keyboard shortcut, the panel's Wi-Fi button, a terminal) would map under
  Home, which is in the drawer layer. So when a new toplevel window maps
  while Home is up, the compositor sends the shell client `app_activated`
  unasked (`map()` in `shell.c`), and Home slides away. Dialogs (windows
  with a parent) don't count.
- **The last app closes: Home comes back.** When no app window is left on
  screen (the last one closed or was minimized), the compositor sends
  `no_windows` (protocol version 6), and Home slides in.
  - The shell keeps a list of live app windows (`app_surfaces`). A window
    leaves it as it closes, even though its view still fades out.
  - An idle callback then checks whether any listed window is mapped in
    the workspace or fullscreen layer. Checking after the dispatch means a
    window replaced by another in the same dispatch doesn't bring Home
    back.
  - A first version scanned the layers' views instead. A closing window's
    fade-out view outlives its shell data, so that read freed memory.
- **Protocol:** `weston_desktop_shell` is now version 6:
  - version 5 adds `activate_app(app_id)` and the event
    `app_activated(app_id, found)`, also sent unasked when a new window
    maps;
  - version 6 adds `no_windows`.
- **Tested** headless:
  - opening a window moves Home aside;
  - closing one of two windows leaves the other;
  - closing the last brings Home back.
- **Tested** in the headless test build: both pages render as designed,
  with both pills. With test pokes (an edge dent on a tile, a push-down on
  a tile and on a pill) the membranes deform as on the droplet board. The radio check was forced on there, since the build
  chroot has no `/proc`. Touch, swipes, keys and `activate_app` need the
  phone.

## The new desktop: titan-comp and titan-shell (2026-11-11)

The desktop can run on our own compositor, titan-comp, with titan-shell as its shell, in place
of Weston: `titan-comp.service` (`userspace/debian/overlay/etc/systemd/system/`). It runs
`/usr/local/bin/titan-comp --drm --shell /usr/local/bin/titan-shell` as root on tty1 in a
logind session (PAMName, as Weston's unit), on Weston's socket `wayland-1`, so titan-powerkey,
titan-call-watch and the apps find it as before. titan-comp starts the shell itself and starts it
again 1 s after it exits (10 s if it lasted under 5 s), so the shell and the apps it opens share
the login session's environment (`DBUS_SESSION_BUS_ADDRESS`, `XDG_*`). The two units conflict;
if titan-comp keeps failing (4 starts in 60 s), Weston's unit starts instead (OnFailure).

    systemctl disable --now titan-desktop && systemctl enable --now titan-comp     # to titan-comp
    systemctl disable --now titan-comp && systemctl enable --now titan-desktop     # back to Weston

What changed around it:
- titan-comp applies titan-input's settings itself (`/var/lib/titan-input/input.ini`, watched):
  the key repeat (else weston.ini's `[keyboard]`, else 40/s after 400 ms) and the shortcuts (a
  key while exactly its modifiers are held runs its command; the key is swallowed), as Weston's
  shell did (`userspace/titan-comp/src/shortcuts.rs`).
- The Display app's SIGUSR1 (reload the wallpaper) and titan-input's SIGUSR2 ("Open the app
  drawer": shows or hides Home) reach titan-shell as they reached Weston's shell.
- The rootfs build installs titan-comp, titan-shell and gtk4-layer-shell 1.3; Weston's unit
  stays the default there.

On the phone (2026-11-11), switched live with the screen off and the session locked: Weston
stopped, titan-comp and titan-shell came up, the shell locked at once (the screen was off), and
with the screen woken the new lock screen showed (the lock wallpaper, the signal and the
battery, the bubble). titan-comp composited in about 3 ms a frame. The lock screen's float costs
titan-shell 19 % of one core while the screen is lit (Cairo, the whole surface at 20 fps; Weston's
drew only the bubble's band, with the compositor's lens); with the screen off it stops. Boot: the user
made titan-comp the boot default the same day (the rootfs build enables it too when it's built);
Weston's unit stays installed as the fallback. Not there yet: the screenshot
chord (titan-powerkey's fbgrab reads the framebuffer device).

**Quick settings** (2026-11-12; `userspace/titan-shell/src/quick.rs`): a tap on the top bar's
right pill (the signal and the battery) opens a pool of water under the top bar, on a menu's
dark glass frosted by titan-comp (the `titan-quick` namespace; titan-comp built before then
frosts only the power menu). It grows out of the pill like a drop (380 ms, a little overshoot,
longer than wide at first) and shrinks back into it when dismissed: a tap outside it (the pill
again too), the pool swiped up, Escape or Back; at once when the session locks.

It is made of the shell's water, the droplet buttons' material (`water.rs`), drawn clear: over
a surface titan-comp frosts, what's behind is the lens, so `Water::draw_clear` draws the body,
the dimple, the rim, the shine, the caustic and the shadow without a wallpaper lens of its own,
and can light the water white (the theme's "toggled on"). In the pool float:
- five switches, round drops with their state under the name (Wi-Fi's network): clear water
  with a white icon while off, lit white water with a dark icon while on, easing between. Their
  skins are the droplet's membrane: the finger dents a drop where it touches and pushes it down
  toward the middle (it spreads, a dimple forms, the icon sinks), the dent follows the finger,
  and the skin springs back with ripples on release. **Wi-Fi**, **Mobile data** and **Airplane
  mode** go through titan-net (`titan-net wifi|cell|airplane on|off`, read back from
  `/var/lib/titan-net/state.json`), **Bluetooth** by starting or stopping `titan-bt` and
  `bluetooth` (as airplane mode does), **Torch** by lighting both rear flash LEDs
  (`/sys/class/leds/white:flash` and `yellow:flash`, Linux 6.12's `leds-mt6370-flash`) at
  175 mA each, the Camera app's torch level (brightness 13: the driver's torch is 25 mA at 1,
  12.5 mA a step). Torch reads On while either LED is lit, so the Camera app's torch shows there
  too; the driver refuses it (EBUSY, logged) while the camera's strobe is lit, and without the
  LEDs (4.14) it reads "None" and does nothing. A switch shows its new state at once, with a bead of
  light running round it until the system agrees (20 s at most). Held 0.55 s, a switch opens its
  settings app instead (Wi-Fi, Phone Settings);
- **Brightness** (`titan-brightness set`) and **Volume** (the shared speaker level, written as
  the Sound app's "All apps" slider does: the level file, and the amp through tinymix unless
  the headphones own it): channels of water lit up to the level, with a droplet riding at the
  level that the finger pushes down while it drags; the icon, name and value are dark where they
  lie on the lit water. They follow the finger's travel, not where it lands, so a shaky touch
  moves them only as far as it moves; a drag's values are applied off the main thread, the
  newest only.

The pool is drawn once and cached; the drops, channels and droplets are drawn live while their
water moves. For shaky hands, as the power menu: a switch acts on release with the finger still
within 24 px, and touches are ignored for 0.25 s after it opens. Keyboard: arrows and Tab move a
ring, Return switches, Left/Right move a slider 5 %, W, B, M, A, T switch. Tested headless with
`TITAN_SHELL_QUICK` holding the state (nothing is run): it opened from the pill; Bluetooth, held,
spread with a dimple, then lit with the bead running and settled On; a drag took brightness from
45 to 79 % with its droplet pushed down; a tap outside closed it and left the screen as before
(frames in `out/quick/`). Torch (added the same day): a tap lit it with the bead running, then
On; T switched it Off again (frames in `out/quick-torch/`). Not yet tried on the phone.

**The left edge closes an app (2026-11-21, `titan-comp/src/edge.rs`):** a swipe in from the
left 24 px slides the top app to the right with the finger, over Home: as the swipe starts the
shell is told `home`, and while it lasts Home's layer (otherwise on top of the apps) is drawn just
behind the app, which is drawn from a live snapshot through the rounded shader. Up to 70 % of the
width it greys as it goes (`desat`); from 70 % to 90 % it turns back into its icon, shrinking toward
its tile on Home (the shell asked where, as the close animation asks: `closing N NAMES`, answered
`dock N ...`; the tile is hidden meanwhile), corners rounding, colour coming back; still undone by
going back or letting go. At 90 %, or let go with a flick faster than 900 px/s from anywhere, it's
confirmed: it lands in the tile (`docked N 1`, the tile shows again) and the app is asked to close,
its window kept out of sight until it goes. Let go short and it springs back, un-turning, with
`docked N 0` (tile back) and `raised` (Home away at once). An app that doesn't close within 1.5 s
comes back. After Home is asked for, the switcher's safety net runs (0.7 s on, Home must be drawn,
else the shell remakes it): once seen, Home sometimes didn't return after an edge close. As the
bottom edge, the touch is claimed before the app sees it and replayed to it when it's a tap or
moves more up or down than right. Apps with a left-to-right swipe of their own keep the edge: the
browser while its page shows (its back swipe), and the app_ids in `TITAN_COMP_EDGE_KEEP`. Installed
2026-11-21 evening; not yet tried by touch.

**The card flip (2026-11-21, `titan-comp/src/flip.rs`):** an app and its Home tile are the two
faces of one card, turned about its upright axis with perspective (a fragment shader maps each
pixel back onto the turned card, seen from 3 half-widths away; the face darkens a little as it
turns), and the turn always happens mid-screen, where a launching tile hovers (1.8 times a tile):
- launching: the shell floats the tile there as before; once the app's first frame is in, the icon
  turns edge-on and the app comes round from its back, the card staying put and its size (170 ms a
  half; the shell, told `flipping ID`, stops drawing its lifted tile); then the window grows out
  from the middle;
- closing into a tile (by the left edge or the app's own close): the shell answers `closing` with
  that mid-screen place (and its tile's picture); the app shrinks to it, turns and the icon comes
  round; at `docked N 1` the shell floats the tile from there back into its slot (the launch's own
  float back, `LAUNCH_BACK_MS`), so nothing jumps. The left edge's 70-90 % turn heads for the same
  place.
Every stage (the shrink, the turn, the growth, the edge's grey) is drawn by the flip's shader, so the
picture's look doesn't change between them. The icon face is the shell's own tile picture: it
writes it (the cell, no shadow) to `$XDG_RUNTIME_DIR/titan-tile-*.bgra` as raw Cairo ARGB32 ("TTL1",
width, height, stride, rows) and names it as a last word of `dock N X Y W H` and `launch ID X Y W H`;
titan-comp uploads it and removes the file. Without a picture both fall back to the old shrink into
the slot and the fade. Second version installed 2026-11-21 evening (the first turned at the slot and
grew while turning: it jumped).

Recorded on the phone the same evening (`tools/phone/fliprec.py`: a uinput touchscreen taps Clock,
then swipes in from the left edge past 90 %, while every frame drawn is grabbed through
`/run/titan/comp.grab`, about 6 a second since each is saved as a PNG) and fixed from the frames:
- the flip's texture element left its source out, so Smithay took the element's size for it and
  drew the texture 1:1 (switcher.rs had noted this): the icon face showed at a tile's size in the
  card's top-left corner, the app's face zoomed into its top-left, and the growing window rose up
  and left. The source is now the whole texture;
- hand-overs: the card's face stays flat where the turn starts or ends until the shell's Home
  surface (`titan-home`) has committed two frames since `flipping ID` or `docked N 1` (200 ms at
  most; titan-comp counts Home's commits). Before, the shell's lifted tile showed behind the
  card as it turned, and after a close there was a frame with neither;
- the tile's float back into its slot after a close no longer dims Home (it wasn't dimmed while
  the app turned into it; the dim came on at once and faded).
In the last recording each step follows the one before without a jump.

**The switcher's hold, for shaky hands** (2026-11-11, the user found it hard to reach): swiping
up from the bottom edge and holding opens the switcher. The hold used to need the finger nearly
still (under 160 px/s for 0.15 s, 60 px up): a tremor's quick small moves kept resetting it, and
letting go then went Home. Now it counts while the finger's travel stays within a 48 px box for
0.22 s anywhere from 40 px up, however it shakes inside the box, and the vibration motor ticks
(`titan-vibrate tick`) the moment the switcher locks in, to say the finger can let go. Tested
headless with a scripted finger shaking ±15 px at 8 Hz: it locked in 0.47 s after the swipe began;
a quick flick didn't.

**Home and apps coming and going** (2026-11-11, from the user's use on the phone):
- Opening an app from Home, Home stays up until the app is there: until titan-comp has raised it
  (`activated ID 1`), or, for one just started, until its first frame (titan-comp now sends
  `mapped ID` at a new window's first buffer, not at its first configure). The app that was open
  behind Home no longer shows through while the new one starts.
- **Opening an app from its tile** (user design, 2026-11-12): the tile lifts out of its slot
  toward the eye and floats to the middle of the screen, 1.8× its size, while Home dims behind it
  (380 ms; a little bigger mid-flight, its shadow further down and softer the higher it is), and
  hovers there with a slow bob until the app is there. titan-shell tells titan-comp where it hovers
  (`launch ID X Y W H`). When the app's window is there (raised, if it ran; else the next new
  window's first frame: a tile's command is often a wrapper whose app has another name),
  titan-comp grows that frame out of the tile (`userspace/titan-comp/src/launch.rs`): from the
  tile's rounded square to the window's area in 340 ms, easing out, corners squaring off, the app
  cropped to the shape and fading in over the first quarter, over Home and under the top bar. Then
  it sends `expanded ID` and Home goes at once. An app that never comes: the tile floats back
  after 10 s.
- When the last app window goes (closed, or popped in the switcher), the switcher closes and Home
  always comes back.
- **Closing an app back onto Home** (user design, 2026-11-15; `userspace/titan-comp/src/close.rs`,
  launch.rs the other way round). When an app's window goes (it quit or closed its window; not
  one popped in the switcher, which pops it), titan-comp draws its last frame into a texture and
  asks the shell where its tile is: `closing N NAME...` (the window's app_id and its client's
  command line's file names, kept at its first frame). titan-shell answers `dock N X Y W H`, the
  tile's place on the page Home shows (off the screen for another page), or `dock N none`, and
  hides that tile. The frame then shrinks over 420 ms, easing in and out, its corners rounding
  to the tile's, the app cropped to the shape about its middle, drawn over Home under the top bar:
  - its tile on the page shown: into the tile, fading over the last fifth while the tile comes
    back with a splash (`docked N 1`): the app becomes its icon;
  - its tile on another page: toward that side of the screen, at the tile's height, fading out;
  - no tile (or no answer within 120 ms): up off the top, a quarter of its size, fading out.

  A tile matches by its command's file name, or that with `titan-` before it (titan-chromium
  runs chromium). titan-ui's apps now set the program's name from argv[0] (they passed GTK no
  arguments, so their windows' app_id was `<unknown>`): a Rust app's app_id is its binary's name.
  Tested headless (`out/.close-test.sh here|page|none`, frames in `out/close-*/`): the Calendar
  closed into its tile, toward the right side with its tile on page 2, and up off the top with
  no tile. In the chroot there is no `/proc`, so only the app_id matched there; on the phone the
  command line matches too.
- **Home after the last app, a safety net** (2026-11-15). On the phone, after closing the last
  two apps (just after using the switcher over Home), Home didn't come back: titan-comp sent
  `no-windows`, but no Home surface was mapped and the screen stayed black until titan-shell was
  restarted. Not yet reproduced headless. Now titan-comp checks 0.7 s after `no-windows`: no
  windows and no `titan-home` layer surface, it logs a warning and sends `home-gone`, and the
  shell makes Home's window again (hidden at once, then shown). titan-shell also logs every event
  from titan-comp with Home's state (`titan-shell: home: ...` in the journal) to find the cause.
- **The cause: a toplevel that never draws** (found the same day, from an "OpenGL" bubble in the
  switcher). The Camera's preview runs through GStreamer GL; on Wayland its GL context opens a
  toplevel of its own, titled "OpenGL Renderer", and never gives it a buffer. titan-comp counted
  every toplevel as an app window: the newest, this one took the keyboard from the Camera (Back
  and Esc went nowhere), the switcher showed it as the current app (a blank card) or a bubble, and
  while it lived the last app's close sent no `no-windows`, so Home stayed away over a black
  screen. Now only a window that has drawn is an app's (`has_drawn` in titan-comp's handlers.rs:
  the first-frame mark): the switcher's card and bubbles, keyboard focus (given at a window's
  first frame), `activate` and the "no windows left" check use those. Tested headless with
  `out/.ghost.py` (a GstGL context, as the Camera makes one) next to the Calendar
  (`out/.ghost-test.sh`): with the old titan-comp the switcher's card was the blank GL window and
  Esc never reached the Calendar (`out/ghost-old/`); now the Calendar is the card, Esc closes it
  and Home comes back with the GL window still there (`out/ghost/`).
- **Home asked for but not shown** (the same evening, with the Radio): opened from its tile,
  then a swipe up a second later, Home's new surface was mapped and the shell had it up (progress
  1) but the Radio stayed on screen; closing the Radio left black. Not reproduced headless (the
  same steps there show Home). Two things for it in titan-comp: the stats line now ends with
  Home's state in the frame (`home 720x720 at 1 (top window at 3)`: its buffer and its place
  among the frame's elements, front first, against the top window's; `none`, `no buffer`), and
  the safety net now follows `home` as well as `no-windows`: 0.7 s on, Home missing or with no
  buffer, it sends `home-gone`, unless an app was opened or raised meanwhile (`home_away`
  counts those).
- Picking an app's bubble in the switcher brings that app back even when the switcher was opened
  from Home (2026-11-12, found on the phone: Home stayed over the raised app, so a tap seemed to
  go Home). titan-comp raised the window under Home, a full-screen surface above all windows,
  and told the shell nothing; now it sends `raised ID` as the bubble starts growing back, and the
  shell takes Home away at once, unseen under the switcher. Tested headless: two apps open, Home
  up, a swipe and hold, a bubble picked: the app was on screen after it (`out/raise/`).
- Popping a bubble in the switcher is the lock screen's pop: the bubble is gone at once, a ring
  spreads and fades where its skin was (0.35 s), 22 droplets fly outward, more the way it was
  pulled, falling and shrinking (0.55 s), with a tick of the vibration motor and the pop sound.

Tested headless: a tile whose app took 1.5 s to show its window floated up, hovered, and the
app grew out of it once it drew (frames in `out/launch2/`); before the launch transition, such a
tile kept Home on screen until it did, with another app open behind; when both apps closed, Home came back; a popped bubble showed
the ring and the spray frame by frame.

**Pages** (2026-11-16; `userspace/titan-comp/src/page.rs`): an app whose content is another
client's window. The browser, titan-web, is a titan-ui app (its bar and pickers) and Chromium's
kiosk window is its page; Chromium can't be embedded in a GTK window, so titan-comp puts the two
together. On `$XDG_RUNTIME_DIR/titan-comp-page.sock` (`TITAN_COMP_PAGE_SOCK`) the host says, a
line at a time, `page APP_ID X Y W H` (windows with that app_id go at that place in the host's
window) and `show 0|1`. The host is the window of the socket's peer process (`SO_PEERCRED`).
- The page sits just above its host and moves with it; hidden (`show 0`, while the host shows
  a picker), it is placed off the screen. It is configured full screen at its size: Chromium in
  kiosk mode asks for full screen and then draws no frame of its own.
- It isn't an app of its own: no bubble in the switcher, no `mapped` to the shell, no launch or
  close animation, and Home doesn't come back when it closes (`app_windows` leaves it out).
- The switcher's bubble and the launch and close animations draw the host with its shown page
  over it (each host keeps a list of them, `PagesOf`, filled where the windows are placed).
- The keyboard goes to the shown page while its host is the top app, else to the host.
- The connection closing ends it: a page left behind becomes an ordinary window.
- **The back swipe** (2026-11-16): titan-comp watches one finger that lands on a shown page and
  tells the host, on the same connection, `swipe far` (it has moved right 40% of the page's width,
  less than 30% of its height up or down), `swipe near` (back short of that, a second finger, a
  cancel) and `swipe done` (let go while far). The clients get the touches as before. A page's
  app can't see such a swipe whole: Chromium takes it for its own back gesture, and its page
  scripts saw nothing.

**Typing through an input method** (2026-11-16; `userspace/titan-comp/src/ime.rs`). titan-comp
offers text-input-v3 to the apps (GTK 4; Chromium with `--enable-wayland-ime
--wayland-text-input-version=3`, which `titan-chromium` now passes; foot) and input-method-v2
to an input method, titan-ime (word prediction and the Sym bar; it runs under titan-comp's
`--keep`, restarted like the shell). The protocols carry the text around the cursor and what
the field is for; the rest comes on `$XDG_RUNTIME_DIR/titan-comp-ime.sock`
(`TITAN_COMP_IME_SOCK`), a line to every connection: `on APP_ID PURPOSE` (normal, terminal or
secret) when a field takes input, `off`, and `sym`. titan-ime answers `bar H`, the visible
bar's height: its surface keeps one height, clear above the bar (on the phone, partial redraws
after a resize left black patches in GTK's frames; see private notes), so the slide-up goes by
what it says.
- **Sym** is Control on this keyboard (the xkb layout), so a tap of Sym alone, pressed and
  released with no other key between, is `sym`; Sym held with a key is still Control.
- **The bar covers the apps** (titan-ime's `titan-ime` layer surface, at the bottom): our apps
  ask for the whole screen as their least size, so they can't be made shorter. When the text
  cursor would be under the bar, the top app (with its page) slides up until the cursor clears
  it by 12 px, and back down when the field lets go or the bar shrinks; the slide is eased
  (an ease-out over 220 ms). Once titan-ime has told a height, that height counts, 0 too (before,
  0 fell back to its surface's full 358 px).
- The cursor's place reaches the compositor only through an input-method popup surface (Smithay
  passes the text input's cursor rectangle to popups): titan-ime makes one and never draws it.
  GTK sends a caret 0 px wide, which Smithay dropped; `patches/smithay-0001-text-input-zero-width-cursor.patch`
  keeps it (applied by `build.sh` to a copy of the pinned Smithay in `out/smithay-titan`, which
  `Cargo.toml`'s `[patch]` points at).
- **A press on a layer surface keeps the keyboard where it is** (`input.rs`, `focus_at`): a press
  used to focus the window under the finger even with a layer surface over it, so tapping the
  bar took the field's focus away (on the phone the field was deactivated and the Sym bar closed
  as it opened). Now only a press on a window focuses, and a press on a host or its page raises
  the host and focuses its shown page.
- Tested headless (`userspace/titan-ime/test.sh`, a GTK text field near the bottom of the
  screen): typing showed the word bar and slid the window up 73 px; Sym opened the Sym bar and
  slid it further; a second Sym tap closed it; ☺ opened it by touch with the field still
  focused. On the phone (nested, Panfrost): the same, with colour emoji; and with titan-web,
  Chromium's text box took input from the bar (the Sym bar's characters).

Also new: **wp_viewporter** and **wp_presentation** (feedback when the frame is on screen: at
the page flip on the display, at the swap nested), and some tools for looking at frames:
`grab=PATH` in `TITAN_COMP_SCRIPT` reads back the frame as drawn (partial redraws and all), and
on the display a path written to `/run/titan/comp.grab` does the same for the next frame;
`TITAN_COMP_FULL_REDRAW=1` draws every frame whole; `TITAN_COMP_DMABUF_MODS=linear|tiled|afbc`
offers clients only those modifiers; `TITAN_COMP_TRACE_BUFFERS=1` logs each commit's buffer and,
for a linear dmabuf, a hash of its pixels. Nested, the buffer age is now read with the window's
surface made current first: before, client buffer imports left the context on no surface, so
every nested frame was drawn whole and partial redraw bugs couldn't show there.

## The session user (2026-11-25)

The desktop and its apps run as an ordinary user, not as root. Becoming root stays one
deliberate step away (sudo, with the user's password), and an app can't do it by accident.
The services (the modem, IMS, networking, power, sensors, the NFC bridge) stay root.

- **The user is named per device**: `userspace/debian/devices/<device>.conf` sets
  `SESSION_USER` (`pocket` on the Titan Pocket). `setup-session-user.sh` makes it in the image
  (both builds run it) or on a running phone. It writes the name to
  `/etc/default/titan-session` (`TITAN_USER=pocket`), and titan-comp.service's drop-in
  `session-user.conf` runs the desktop as it. Without that file everything runs as root, as
  before.
- **Groups**: titan, input, video, render, audio, bluetooth, netdev, plugdev, dialout,
  pipewire, sudo. The password is locked until the owner sets one (`passwd pocket` as root);
  until then sudo works only for the commands below.
- **The titan group** is what the user shares with the services:
  - the services' sockets and FIFO (`/run/titan-ims.sock`, `titan-ims-sos.sock`,
    `titan-alarm.sock`, `titan-sensors.sock`, `titan-powerkey.ctl`): root:titan, 0660
    (`titan_session::share`);
  - `/run/titan/` (2775): what the session writes for the services, since root's `/run` is
    closed to it: `screen.off`, `locked`, `lock.request`, `power-menu.request`,
    `call.answer`, `call.decline`, `volume-keys.grab`, `proximity.off`, the music player's
    `nowplaying` and `music.sock`, the shell's `glance.sock`, `comp.grab`. These were
    `/run/titan-*` before;
  - the shared state, setgid so new files are the group's: `/var/lib/titan-audio`,
    `-charge`, `-clock`, `-contacts` and `-ims` (2770: contacts and messages), `-display`,
    `-dnd`, `-input`, and `/etc/xdg/weston`, `/etc/wireguard`
    (`usr/lib/tmpfiles.d/titan-session.conf`). The contacts store, the call log and the
    messages database are 0660 (they were 0600); SQLite gives the database's `-wal` and
    `-shm` the same mode. The units that write there have `UMask=0002`;
  - devices (`71-titan-session.rules`): the backlight's `brightness`, the torch's and the
    notification LED's attributes, `/dev/st21nfc`, `/dev/fm`, `/dev/irtx`; FIDO keys
    (`70-titan-fido.rules`) and the NFC bridge's wake-up file. `/dev/udmabuf` goes to the video
    group: libcamera's software ISP allocates its buffers there, and Debian gives it to kvm, so
    the Camera couldn't save a photo as the user ("Failed to create DmaBufAllocator object").
    The user confirmed saving works with the rule.
- **polkit** (`50-titan-session.rules`) lets the titan group, without a password: power off,
  restart and suspend, also with other sessions open; set the time zone and network time
  (Time zone uses `timedatectl`); start, stop and restart `titan-*` units, Bluetooth,
  `systemd-timesyncd` and `wg-quick@` units. `manage-unit-files` is not granted: with it,
  systemd 252 also let the user restart any unit (measured with `systemd-journald`).
- **sudo without a password** (`sudoers.d/titan`) covers the few programs that need root.
  They re-run themselves through `sudo -n` from the session (`titan_session::elevate`,
  `as_root`):
  - `titan-net` (the radios);
  - `titan-usb-storage`;
  - `titan-airdrop`, which gives received files to the user;
  - `modprobe fmradio_drv`;
  - `wg show`;
  - `systemctl enable|disable wg-quick@NAME.service`.

  Checked with a user in titan only: a second unit after the VPN's, another unit, `wg set` and
  another module were refused. The backlight is not on the list, because the shell sets it on
  every slider step. It has the group's udev rule instead, and `titan-brightness` skips its
  `/dev/mem` read-back when it can't open it.
- **The services find the session** through the `titan-session` crate: its runtime directory
  (`/run/user/<uid>`), its home, and `command()`, which runs a program as the user with its
  environment. The services that run programs this way:
  - titan-powerkey: the volume tones and `pactl`;
  - titan-headphones;
  - titan-ims: the call audio (`pw-cat`);
  - titan-alarmd: the chime and the alarm window;
  - titan-call-watch: the dialer.

  Screenshots go to the user's `~/Pictures/Screenshots`. titan-usb-storage mounts the SD card
  with the user's uid over `~/Pictures` and `~/Documents`.
- **PipeWire** runs in the user's own manager. Its realtime limits (95-pipewire.conf, for the
  pipewire group) don't reach that manager, so a drop-in on `user@<uid>.service` sets them.
  PipeWire then runs at nice −11, as it did as root. Root's own PipeWire is masked for root,
  because two instances fight over the speaker's PCM.
- **The browser launchers** (`titan-webkit`, `titan-chromium`, `titan-music-player`,
  `titan-thunderbird`) run the browser as the session's user when started by it. Their
  separate users, ACLs and bind mounts are only for a root session.

**On the phone (2026-11-25):** a staged `switch.sh` did the following:
- installed the programs and files;
- ran `setup-session-user.sh`;
- copied the desktop's data from `/root` to `/home/pocket`: `.config/titan-*`,
  `.local/share/titan-*`, WirePlumber's state and the caches. Root's copy stays.

Results:
- titan-comp, titan-shell, titan-ime, PipeWire and WirePlumber ran as pocket.
- The speaker sinks came up.
- Nothing in the journal was refused.
- titan-net, brightness and the time zone worked as pocket.

`switch.sh --back` returns to root's session. Weston (the fallback) still runs as root.

## Screen lock secret and fingerprint (2026-11-26)

An optional PIN or password on titan-shell's lock screen. Without one,
pulling the bubble unlocks as before.

- **titan-authd** (root, `userspace/titan-auth`, `titan-authd.service`) holds
  it and answers on `/run/titan-auth.sock` (root:titan 0660), one line per
  request. The hash is PBKDF2-HMAC-SHA256, 100 000 rounds and a 16-byte
  random salt, in `/var/lib/titan-auth/secret` (root 0600). A verify takes
  0.15 s on the phone (measured from the CLI). Which kind is set (`pin` or
  `password`) is in `/var/lib/titan-auth/kind` (0644). The lock screen reads
  that file itself, so a stopped daemon can't turn the lock off: the pane
  stays locked and says how to recover. The backend is our own hash, not
  PAM for `pocket`: that password is locked and belongs to sudo, and a PIN
  shouldn't double as it.
- **Typos and lockouts:** the first 5 wrong answers in a row are free.
  - **The waits** (2026-11-27): each wrong answer after those makes the next try wait exponentially longer:
    30 s, then doubling with each further wrong answer (1, 2, 4, 8, 16 and 32 min, 1 h 04, ...,
    1 d 11 h at the 17th, 3 y 360 d at the 27th), up to **6 years** from the 28th wrong answer on
    (the user's choice; Android stops at a day). Until then the waits stopped at 5 minutes, which
    let a 4-digit PIN be guessed on the phone in about a month. In practice a long run of wrong
    answers now locks the phone until `titan-auth reset-tries` is run over ssh.
  - **Never permanent.** The count is kept in `/var/lib/titan-auth/failures`, so a restarted daemon
    doesn't reset it. A right answer once the wait is over clears it; during a wait even the right
    one is refused.
  - **What the pane shows.** It counts the wait down (minutes, hours, days, years). It asks the daemon for
    the wait when it opens, so the countdown survives the screen going off.
  - **Always open:** emergency calls stay reachable from the pane whatever the wait ("Emergency",
    [modem.md](modem.md), "Emergency calls").
  - **Checked** against the real daemon in the build tree: free tries, then 30 s; at the 12th
    1 h 04 min; at the 28th 6 years; the right PIN after the wait cleared the count.
- **Recovery over ssh** (as root): `titan-auth clear --force` removes the
  secret (the lock screen then opens with a pull; an open entry pane opens
  on its next Enter), `titan-auth reset-tries` forgets the wrong tries.
  `titan-auth status` shows the state.
- **The lock screen** (`titan-shell/src/auth.rs`): with a secret set, the
  pop brings the entry pane instead of the unlock. Over a dark veil it shows
  "Enter PIN" (or password), a dot per character, a status line, and for a
  PIN a 3 × 4 keypad of 150 × 96 px keys (1-9, backspace, 0, OK). The
  keyboard works in both modes: text, Backspace, Enter, Escape (back to the
  bubble). Typing on the bubble opens the pane at once, with what was typed.
  A wrong answer shakes the dots and clears them, and a wait counts down.
  The screen going off closes the pane and drops what was typed. Answering
  a ringing call still works by popping; the pane follows.
- **Fingerprint:** while the lock screen shows, the screen is lit and a
  secret is set, the shell asks titan-authd to `identify` (a request that
  waits). A match pops the bubble and unlocks, or unlocks from the pane.
  Closing that request's socket ends the scan. Today titan-authd reports
  the sensor `unavailable` (see [fingerprint.md](fingerprint.md)), and the
  shell asks again once a minute.
- **Settings:** Display's Lock tab (once its own Screen lock tile;
  `titan-lock-settings` is now a link that opens Display on that tab, since
  2026-11-28) sets a PIN or password (typed twice), changes it or removes it
  (both need the current one), and shows the fingerprint's state.
- **Tested** 2026-11-26 on the phone, with a throwaway PIN and a uinput
  keyboard: the pane opens on typing, a wrong PIN shows "Wrong PIN" and
  clears the dots, the right one unlocks. The daemon was also tested from
  the CLI as `pocket`: 5 free tries, then a 30 s wait (refused
  even with the right PIN until it ran out or root ran `reset-tries`); set,
  verify and clear. Not tested yet: the
  keypad by touch, the password mode on the phone, and how the Settings app
  looks.

## Lock screen and Screen timeout

With `[shell] home=true` the session locks:
- on a short press of the power key: `titan-powerkey` asks for the lock
  (it creates `/run/titan/lock.request`, which the compositor takes and
  deletes), waits until the lock screen is up, then turns the screen off.
  On Linux 6.12 "off" is the backlight at level 0 (`pwm-backlight`): the
  panel is linked to its backlight, so `bl_power` is set back to on by
  every panel enable, and an fbdev blank does nothing while Weston holds
  the DRM card.
  The compositor has no power key binding since 2026-10-30: it locked on
  the key going down, so a key held for the power menu (below) locked the
  session first;
- whenever the screen goes off without it (`/run/titan/screen.off`
  appears);
- from the power menu's **Lock** (the same request, the screen stays on);
- after `[core] idle-time` seconds without input (Weston's idle signal;
  apps can inhibit it, e.g. Chromium playing video).

**What plays** (titan-shell's lock screen, 2026-11-16): while
`/run/titan/nowplaying` names something (titan-music writes it; see
"Music"), a glass player bar sits above the hint, under the flip clock and
the date, which stay as they are.
- The bar has the album art (88 px), the title and artist (cut with "…"),
  and three 88 px buttons: previous, play/pause and next.
- A tap writes `prev`, `toggle` or `next` to the player's control socket
  (the file's `ctl`, only under `/run/`) and gives a vibration tick.
  Play/pause flips its icon at once.
- The bubble then floats between the clock and the bar, so the buttons are
  never under it.
- The bar steps aside for any call, ringing or active, and comes back after.
- The lock screen reads the file by its mtime, every 300 ms like the call
  info (`src/media.rs`).

**A ringing alarm** (titan-alarmd's `/run/titan-alarm`, 2026-11-16) takes the
player bar's place while it rings, and the player comes back after:
- the alarm's time and label, a Snooze pill (when the alarm snoozes) and a
  yellow Stop pill, each 170 × 88 px;
- a tap writes `snooze` or `stop` to titan-alarmd's socket, with a
  vibration tick, and the bar goes at once;
- it steps aside for a call.

**Screen timeout.** The Display app's **Lock after** row offers 30 s, 1 min,
2 min, 5 min and Never (writes `[core] idle-time`, 60 by default; 0 never
locks by itself). It then sends `SIGUSR1` to the shell. The shell's
`reload_config` request makes the compositor reread the key and rearm its
idle timer, with no restart (`titan_idle_load`).

**Locking** (`titan_lock` in `shell.c`):
- **As Weston's `lock()`:** it hides the panel, dock, Home, fullscreen and
  workspace layers and shows the lock layer.
- **Without the sleep:** it never calls `weston_compositor_sleep`.
  `titan-powerkey` owns screen power (mtkfb blank, then suspend), and
  Weston's DPMS would fight it.
- **On idle:** it also writes `off` into `/run/titan-powerkey.ctl`, a FIFO
  `titan-powerkey` creates. That does what a short press does while the
  screen is on, and nothing while it's off. Writers open it non-blocking,
  so a request with nobody reading is lost. Until 2026-11-17 a second
  `titan-powerkey` started by hand deleted the FIFO and made its own, and
  the service kept reading the deleted one (its fd showed `(deleted)`):
  idle screen-off, the screen on for calls and alarms all stopped. Now it
  opens a FIFO already there instead of replacing it, a second instance
  exits at once (`/run/titan-powerkey.lock`), and every 10 s the service
  checks its FIFO is still the one at the path and opens it again if not.
- **The lock screen at once:** it asks the shell client for it
  (`prepare_lock_surface`) right away, so it's already there when the
  screen comes back on.
- **No black fades:** Weston's fades from and to black are skipped (the
  wake handler, `resume_desktop`, `lock_surface_committed`).
- **The keyboard:** the lock surface gets keyboard focus.
- **The flag:** `/run/titan/locked` exists while the lock screen is up
  (created once the lock surface is mapped, or at once when the one kept
  from the last unlock is still there; removed on unlock and when the
  compositor starts or stops). `titan-powerkey` waits for it (at most
  0.6 s, then 80 ms for the frame) before blanking, and ignores a held
  key while it exists.

**The lock screen** (the shell client, `titan_lock_*`):
- **The background:** the Home wallpaper under a light veil.
- **A flip clock:** two dark glass cards (hours and minutes, 300 × 250,
  Atkinson Hyperlegible 200 px) with a hinge across the middle.
  - When a card's number changes, the old top half folds down over the
    hinge, darkening and speeding up.
  - Then the new bottom half unfolds and lands with a small bounce.
  - It takes 700 ms.
- **The date,** and at the bottom "Pull the bubble to unlock".
- **Its own wallpaper** (2026-10-28): `[shell] lock-wallpaper` in the
  Weston config, set by Display ("Wallpaper" → Lock screen): `home` (the
  default, Home's), one of Home's wallpapers by name, an image's path
  (scaled to cover) or a colour (`0xAARRGGBB`). Read each time the lock
  screen comes up (the shell rereads the config on Display's SIGUSR1),
  under the same light veil.
- **The battery,** top right (2026-10-28): "87 %" and the panel's battery
  (the design's 26 x 16 box, drawn at 30 px), green while charging, red at
  15 % and below. Read as the panel reads it (`status_read_power`) when the
  lock screen comes up and every 20 s while it runs; a change redraws the
  static layer, as a new date does.
- **A water bubble** (radius 52) floats all over the space from just under
  the cards (over the date, which it refracts) down to the hint:
  - **Flat,** it wanders on a slow path that never quite repeats: two sines
    a little out of step on each axis, slow and lazy, typically 15 px/s (the
    median), under 32 px/s nine tenths of the time. Each lock starts it
    somewhere new along the path.
  - **Tilted,** it behaves like the bubble in a spirit level: it floats
    toward whichever edge is up, faster the more you tilt (buoyancy of
    90 px/s² on edge, drag 1.6/s, so about 55 px/s at full tilt), held by
    only a weak spring (0.15/s²) to its lazy path. The walls are soft
    springs; arriving at one faster than 12 px/s flattens the skin on that
    side for a moment.
  - The tilt comes from the accelerometer (MediaTek's sensor hub: enabled
    at 25 Hz in `/sys/class/sensor/m_acc_misc/accbatch` and `accactive`,
    packed `struct sensor_event` records read from `/dev/m_acc_misc`,
    low-passed). Android axes: at rest it reads gravity's reaction, so "up"
    on the screen is (x, -y). The sensor runs only while the lock screen is
    lit: off when the screen goes off (`/run/titan/screen.off`) and on
    unlock. Without a sensor the bubble just wanders.
  - It runs at 60 fps while it slides faster than 30 px/s, 20 fps for the
    lazy float.
  - every 3-7 s it gets a soft squash along a random axis, and jiggles like
    a bubble in the air;
  - the float stops while you hold it.
  - **It sounds.** Popped, it plays a bubble pop (`pop.wav`, see audio.md,
    "UI sounds"); pressing it starts waking the speaker so the pop isn't
    cut off.

  It's the dock droplet's membrane, allowed to bulge further.
- **It refracts, on the GPU:** what's behind it (the wallpaper, and the date
  when it floats near) is drawn through a lens.
  - Near the middle the light comes almost straight through, a touch
    magnified.
  - Toward the edge it comes from further and further out (1.65 radii at
    the rim), so the surroundings bend and squeeze into the rim, a little
    brighter.
  - Red, green and blue bend differently there, for a faint rainbow fringe.

  How it's split up:
  - **The bubble's own surface.** The bubble lives on a subsurface covering
    the band it floats in (from just under the cards) (desynchronized, with an empty input region so
    touches reach the lock screen's surface; it's set again with every frame,
    because toytoolkit drops a surface's input region when the window
    resizes). toytoolkit then finds a touch's widget by position over all the
    window's surfaces, so the bubble's widget gets the touches in its band:
    it has the lock screen's touch and pointer handlers too. Miss either
    and the bubble can't be gripped). Each frame the client redraws only that
    band: the droplet's rim and lights, cached while its skin is still. It
    tells the compositor where the drop is with `weston_desktop_shell.set_lens`
    (protocol v7: surface, centre, radius).
  - **The compositor.** For a surface with a lens, the GL renderer
    (`lens_backdrop` in `gl-renderer.c`, beside the glass blur) copies the
    scene below it and runs a fragment shader per pixel inside the
    surface's non-transparent part:
    - it finds the drop's edge along the ray from the centre (a binary
      search on the surface's alpha), so a pulled or wobbling drop
      refracts with its shape;
    - then it samples the three channels at their bent positions.
  - **The surface's view** is translated (it's a subsurface), which the
    lens allows, unlike the blur.
  - **The big lock surface** is only redrawn for flips and a new date.
  - **Fallback.** With an older compositor (shell protocol below 7), the
    client still refracts on the CPU (`titan_lock_refract`), which costs
    5-6 ms a frame on the phone.
- **From the keyboard:** Enter or Space pops it.
- **Locked again while falling away** (fixed 2026-11-05). Locking during
  the 0.9 s fall after an unlock left only the wallpaper: the compositor saw
  the falling lock screen still mapped and asked for no new one, and then the
  client destroyed it. When the lock surface goes while the session is still
  locked, the compositor now clears `/run/titan/locked` and sends
  `prepare_lock_surface` again (`handle_lock_surface_destroy`). Checked by
  locking 0.3 s after a Space unlock.
- **Calls and texts** (2026-11-05). `titan-call-watch` keeps
  `/run/titan-lockinfo` (replaced whole, `key=value` lines: `call=ringing`,
  `active` or `none`; `caller=` the number; `since=` a call's start in epoch
  seconds; `texts=` how many came in since the lock). The lock screen looks at
  it every 300 ms (`titan_lock_info`).
  - **A ringing call** grows the bubble from radius 52 to 84 and puts the
    number in it (17 px bold, shortened from the left with "…" when it's
    wider than the bubble) over "Incoming call"; the hint reads "Pull the
    bubble to answer". Popping it creates `/run/titan/call.answer`, which
    `titan-call-watch` takes (it accepts the call), and unlocks into the
    dialer, already in the call. A short press of the power key declines
    instead of locking (`/run/titan/call.decline`, see `titan-powerkey`).
  - **A call in progress** (the screen locked during it) shows the number
    and the call's time (m:ss) in the bubble; popping it only unlocks.
  - **Texts:** "3 new messages" in a glass pill under the date. A count only:
    never the sender or the words, on the lock screen or in the file. The
    count goes back to 0 when the phone unlocks (`/run/titan/locked` goes).
  - There is no contact list yet, so a call shows its number.
  - Screenshots without a phone: a headless Weston (pixman, no GPU lens) built
    from the same patch in the rootfs chroot, fed fake numbers:
    `userspace/weston/lock-screenshots.sh` (2026-11-05).
- **Unlocking: down the shaft** (2026-10-28). When the bubble has popped,
  the lock screen falls away into the middle of the screen like a tile
  dropped down a deep shaft. The compositor does it (`titan_fall` in the
  shell plugin), since only it sees what's behind:
  - over 700 ms the lock screen shrinks toward the centre on a gravity
    curve (depth 1 + 14 t²: slow at first, then plunging), tumbles about
    7° and fades out as it goes (2026-10-30): its opacity follows a
    smoothstep from t = 0.1 to 0.95, so it stays solid while the fall gets
    going, is about half there at mid-fall (when it's a fifth of its size)
    and is gone just before the end;
  - Home is behind it the whole time. Until 2026-10-30 the screen also
    darkened with depth (a black copy over it, up to 90 %) over a black
    shaft that gave way to the desktop late in the fall, and it stayed
    opaque, winking out in the last 15 %. Once it faded as well, those
    black layers dimmed the whole screen mid-fall (and the copy left a
    dark square over the desktop seen through it), so they went;
  - the lock layer stays up during the fall and takes the input; the
    client keeps its window 900 ms (`TLOCK_LEAVE_MS`) so there's something
    to drop. Locking again mid-fall ends it at once.
- **Frames:**
  - the wallpaper, date, card shadows and both cards (between flips) are
    one cached opaque layer;
  - the droplet's drawing is cached while its skin is still;
  - it runs at 20 fps for the slow float, 60 while pulling, flipping or
    popping, and once a second while `/run/titan/screen.off` exists.

  With the GPU lens, a float frame is only the bubble's band: clearing it
  and drawing the cached droplet. The refraction runs in the compositor's
  shader. With CPU refraction a frame took 8-10 ms. Before the caching it
  was 18.5 ms at 27 fps, because every redraw also re-armed the timer.
  `tools/home-bench/lockbench.pl` measures the lock surface's frames.
- **Safety:**
  - If the shell client goes away while locked, Weston unlocks (as
    before).
  - A shell client that connects while the session is locked is asked for
    the lock screen.
  - Weston started with the screen off locks at once. Until 2026-10-30 the
    `/run` watch started before the workspaces existed, and that lock
    dereferenced a missing workspace and crashed Weston (systemd's restart
    then usually came up). Tested since: a restart with the screen off
    comes up locked on the first try.
  - It isn't a security lock: there is no PIN.

### In the new shell (titan-shell on titan-comp, 2026-11-11)

The lock screen is ported call for call to titan-shell (`userspace/titan-shell/src/lock.rs`,
with `drop.rs` for the bubble's membrane) and locks through ext-session-lock-v1 (titan-comp's
`lock.rs`). What changed from Weston's:

- **Resting bubble (2026-11-21):** untouched for 6 s, the bubble floats back over 1.2 s (to 72 %
  of its size and 55 % opacity, its drift and wobble settling) and holds still: no physics, the
  accelerometer closed, the frame timer at 1 s and a frame drawn only when something on the screen
  changes (the clock, the status, a call or text, what plays). A touch anywhere, the screen coming
  on or a ringing call brings it forward (0.35 s). Not while it's held, during a call, or with
  `TITAN_SHELL_LOCK_FLOAT`. Installed and confirmed good by the user 2026-11-21.

- **Status:** top right, the cellular signal bars and other status glyphs from the top bar sit
  left of the battery, at the battery's scale (30/26). They are a layer of their own over the
  background: when the bubble pops they fade out first (300 ms of the pop's 520), so they are
  gone before the unlock brings the top bar's own glyphs, which would otherwise sit just under
  them while the background fades.
- **The contract with titan-powerkey is unchanged:** the shell takes `/run/titan/lock.request`
  (a GIO file monitor), creates `/run/titan/locked` when the compositor confirms the lock and
  removes it on unlock, and locks when `/run/titan/screen.off` appears. `SIGHUP` locks too.
- **Idle:** titan-comp counts the time since the last input (`[core] idle-time`, read each
  second; 300 s when unset; `TITAN_COMP_IDLE` overrides) and tells the shell `idle` once until
  the next input. The shell locks and, once locked, writes `off` to `/run/titan-powerkey.ctl`.
  Apps can hold it off as under Weston (2026-11-11): titan-comp offers the idle-inhibit protocol
  (`zwp_idle_inhibit_manager_v1`, which Chromium uses while video plays, and mpv), and the idle
  time doesn't run while a surface holding an inhibitor shows: a layer surface, or a window no
  opaque window covers and with Home not over it; while locked, only the lock screen counts. It
  starts from zero when the inhibitor goes (looked at once a second).
- **Screen off** (`userspace/titan-comp/src/screen.rs`, 2026-11-11): titan-comp follows
  titan-powerkey's `/run/titan/screen.off` (inotify on `/run`). While it exists, nothing is drawn
  and no client gets a frame callback, so the apps stop drawing too; touches and the pointer are
  dropped (a phone in a pocket; the keys pass, the QWERTY being titan-powerkey's then); the idle
  time doesn't count. When it goes, every client is asked for a frame at once and the screen is
  drawn; titan-powerkey lights the backlight after removing the flag, so new content is usually
  up first. The display keeps scanning out the last frame meanwhile (no DPMS).
- **While locked** titan-comp draws only the lock surface (black until it has a frame), sends
  frame callbacks only to it, and routes touch and keys only to it; the bottom-edge gesture and
  the switcher are off, and an open menu or the switcher closes. The lock is confirmed after the
  first frame that holds the lock surface, or after 300 ms of black frames.
- **Unlocking onto Home: the clock falls into Home's** (user design, 2026-11-11). The lock
  screen's background (everything but its cards and their shadows) fades out over Home
  (smoothstep over the first 55 %), while its two cards drop into Home's flip clock: from 300 ×
  250 at the lock's place to 104 × 80 at Home's, on a gravity curve (t², slow then plunging)
  over 320 ms, then land with a 6 % squash over 80 ms (400 ms in all; 800 until 2026-11-15). The cards are drawn at
  each size (`flip::card_face` with the size, corner radius and font interpolated), so they
  stay sharp, and their shadows go from the lock's to Home's, so they land as Home's own. Home
  draws this (`home.rs`, `draw_trans`, from what the lock screen hands it); titan-comp holds the
  lock screen's last frame, opaque, until Home commits its first frame of it (at most 400 ms),
  so nothing flashes in between. **Home's clock is brought up to date as the unlock starts**
  (2026-11-12, `clock_sync`, also when Home is shown): its cards are set to the current time
  and drawn again, with no flip, before its first frame. Before this, Home's clock followed a
  1 s timer, which runs late after a suspend (its monotonic clock stops while the phone
  sleeps). So an unlock soon after waking showed the minute from before the lock, then
  flipped. Tested headless with the minute moved on (`TITAN_SHELL_TIME` naming a file) about
  70 ms before the unlock completed: before the change the falling cards read the old minute
  and changed partway down; after it they read the new one from the first frame.
- **Unlocking onto an app** (Home not mapped): the compositor's fall, as before: it draws the
  lock surface's last frame into a texture and drops it over the desktop on Weston's curve and
  fade (350 ms; 700 until 2026-11-15), without Weston's few degrees of tumble. Input waits
  until it is gone.
- **Twice as fast** (user, 2026-11-15: the unlock felt drawn out): the pop, the fall onto an app
  and the cards into Home all take half as long. The pop runs at `POP_SPEED` 2 (titan-shell's
  lock.rs): 260 ms before the unlock, the ring 0.175 s, the droplets twice as fast with four
  times the gravity, so they trace the same arcs in half the time, the status glyphs fading in
  150 ms. Tested headless (`out/.unlock-fast-test.sh`, `out/unlock-fast/`): from the drag's start
  to Home at rest in about 0.8 s.
- **Safety:** a shell that goes away while locked leaves the session locked on a black screen
  (Weston unlocked); a shell that connects then is told `lock` and locks again. Locking again
  mid-fall ends the fall.

Idle inhibit and screen off were tested headless with a small Wayland client (a window, with or
without an inhibitor, static or redrawing on every frame callback): the inhibitor held the idle
time off for its 8 s; with the flag there for 5 s titan-comp drew nothing and the redrawing
client drew nothing either, then both resumed at once; idle didn't fire while off and counted
from zero after. Not yet checked with Chromium or on the display.

Tested headless (titan-comp nested in the headless Weston, `TITAN_COMP_SCRIPT` with the new
`key=` and `drag=` steps, fake call data): outside the status corner and the bubble (whose
place on its path is random in Weston's run) the plain, texts, ringing and active-call screens
are pixel-identical to Weston's (0 differing pixels each). The request file, the flag, idle and
the FIFO, a drag that pops the bubble, Space, the clock falling into Home's, the fall onto an
app, and a shell killed while locked (black, then relocked by the next shell) behaved as above.
Not yet run on the display.

### The power menu (2026-10-30)

Holding the power key **3 s** while the screen is on and the session
unlocked opens the power menu: `titan-powerkey` counts the hold, clicks the
vibration motor and creates `/run/titan/power-menu.request`. Let go after
that, the key does nothing more. A short press (< 1.5 s) still locks and
turns the screen off; a press between 1.5 and 3 s does nothing; on the lock
screen (`/run/titan/locked`) a hold does nothing.

**Built into the shell** (2026-10-30, the second version). The compositor's
`/run` watch (the same one that takes `titan-lock.request`) takes the
request, deletes it and sends the shell client `power_menu` (protocol v9,
which has `set_power_menu` too). The client (`titan_power_*` in
`clients/desktop-shell.c`) makes a full-screen surface, and the compositor
puts it in its own layer above everything but the lock screen (fullscreen
apps and the on-screen keyboard included), blurred behind like the drawer.
The menu takes the keyboard when it maps and gives it back to whatever had
it when it goes. It opens at once: there's no Python and GTK to start. If
no shell client can show it (an older shell, or v6 without the GL
renderer), the compositor leaves the file. After 1 s `titan-powerkey`
deletes it and starts the old app, `/usr/local/bin/titan-power-menu`,
instead. That app is unchanged.

The menu is dark glass with "Power" at the top and five 72 px capsule
buttons in a column:

| Button | Does |
|---|---|
| **Power off** (red) | asks, then `systemctl poweroff` |
| **Restart** | asks, then `systemctl reboot` |
| **Suspend** | `off` into `/run/titan-powerkey.ctl`: what a short press does |
| **Lock** | creates `/run/titan/lock.request`: the lock screen, screen on |
| **Cancel** | closes it (so do Back and Esc) |

A question ("Power off?", "Restart?") has Cancel and the action side by
side at the bottom, well away from the menu's Power off and Restart. Its
Escape or Back goes back to the menu.

**For shaky hands:**
- A button acts when the finger lifts, if it's still within 24 px of the
  button. Sliding further off cancels, and sliding back arms it again.
- While a finger is on a button, other fingers are ignored.
- For 350 ms after the menu or a question comes up, touches are ignored,
  so a double tap can't answer the question its first tap opened.

The keyboard:
- Up/Down, Left/Right and Tab move between the buttons, in a question too,
  with a focus ring.
- Return or Space presses the focused one (Cancel at first).
- P, R, S, L pick an action; in a question the same letter again says yes
  (P P powers off).

The compositor closes the menu when the session locks, which includes the
screen going off.

**Testing:** the file `/run/titan/power-menu.dry-run` (gone at boot), there
when the menu opens, makes Power off and Restart only log what they would
run. The menu logs its actions as `titan-power-menu`
(`journalctl -t titan-power-menu`), like the app. Over SSH the key can be
held by writing `input_event`s into the `mtk-kpd` node
(`/dev/input/event1`), and keys typed into the keyboard's (`aw9523-key`,
`/dev/input/event2`): evdev passes written events on to every reader,
`titan-powerkey` and Weston included. Tested that way on the phone
2026-10-30:
- a short press woke the panel, and Space popped the lock screen's bubble;
- a 3.3 s hold opened the menu: the compositor took the request, and
  `titan-powerkey` didn't fall back to the app;
- L logged `lock` and the session locked.

Not yet checked by eye or by touch: the look, the questions and the touch
handling. Power off and Restart weren't run, not even dry.

**In the new shell** (titan-shell on titan-comp, 2026-11-11;
`userspace/titan-shell/src/power.rs`): the same menu ported call for call
(buttons, questions, shaky-hands guards, keyboard, dry run, journal tag),
with these differences:
- **System wide:** a layer surface on the overlay layer, over apps, Home
  and the top bar, with the keyboard while it's up; only the lock screen
  is above it. The shell takes `/run/titan/power-menu.request` itself (a
  GIO file monitor) unless the session is locked, so titan-powerkey's
  fallback to the app only runs without the shell. Locking closes it at
  once.
- **It falls in from above, along the z axis** (user design): the glass
  darkens in place over the screen while the menu drops onto it from near
  the eye. It starts 55 % bigger and invisible, shrinks and comes into view
  on a gravity curve (450 ms, slow then quick), and lands with a 2.5 %
  squash (200 ms); only then does it take touches (plus the 350 ms guard).
  The buttons' shadows lie on the screen under them: while the menu is high
  they are further down (up to 50 px), wider and softer (up to 64 px of
  blur) and fainter, and they tighten as it lands. Dismissed (Cancel,
  Escape or Back, Suspend, Lock, or after a dry run) it lifts back off the
  same way (340 ms, slow then quick), fading as the glass clears. It's drawn
  inside a full-screen transparent surface, so the compositor does nothing
  for it.
- **A glass of water, from titan-comp** (2026-11-11, user design): the
  compositor shows what's behind the menu as if through a glass of water
  (`userspace/titan-comp/src/blur.rs`), under Weston's glass (58-74 %
  opaque). A layer surface whose namespace is in `TITAN_COMP_BLUR`
  (comma-separated, default `titan-power`) gets an element drawn just under
  it. When the frame reaches it, the framebuffer (everything beneath,
  already drawn) is copied to a texture and a blurred copy made (dual
  Kawase: three halvings to 1/8 size and back up to 1/2). It is drawn back
  only where the surface itself has alpha (its own buffer is the mask,
  smoothstep 0-0.5 of its alpha), so it follows the surface's shape and
  fades in and out with the glass as the menu falls in and lifts away. What
  shows there:
  - the sharp copy, refracted by a water surface of three slow crossing
    waves (300, 210 and 140 px long, bending the light up to 7, 5 and
    3.5 px), magnified 1.04× about the middle;
  - red and blue bent a little apart (0.92× and 1.10× of the shift): faint
    colour fringes where the surface curves;
  - 22 % of the blurred copy, for wetness; caustics (light, up to +10 %,
    where the crests meet); a faint green-blue;
  - the water's level tips with the phone (up to 14 px at a full tilt, on
    a damped spring, so it sways and settles) and the waves grow, up to
    3×, when the phone is moved, calming over about a second (titan-comp's
    motion filter: a tremor doesn't stir it).

  The copies are read by screen position, so the output's transform doesn't
  matter. It moves, so while it shows its area is redrawn every frame.
  `TITAN_COMP_GLASS=frost` gives frosted glass instead (the blurred copy
  with Weston's 1.35× saturation boost). Weston's rim refraction at a
  surface's edges isn't done.

Tested headless (titan-comp nested in the headless Weston, the request
file, scripted keys and a scripted tap; frames every 25 ms of the open and
the dismissal in `out/power-anim/`): the fall and the squash, R to the
Restart question and Escape back, P P in a dry run (the status line, then
it lifts away after 1.5 s), a tap on Cancel, and L locking (the menu gone
at once, not there after unlocking). Not yet run on the display, and not
yet tried by touch; the water's cost on the phone's GPU isn't measured yet, nor its tilt and
slosh with real motion
(headless it runs on llvmpipe).



`[shell] blur=true` (the default) makes the panel, dock and app drawer
frosted glass over whatever is behind them. `blur=false` restores the
opaque look.

**Compositor (`gl-renderer.c`).** The shell marks its panel, dock and
drawer surfaces `blur_behind`. When the GL renderer draws such a surface,
everything beneath it is already in the framebuffer:
1. Its bounding box plus a 32 px margin is copied to a texture.
2. The copy is blurred with dual Kawase on the GPU: three halvings, to
   1/8 size, and back up to 1/2.
3. It is composited back with a 1.35× saturation boost, only where the
   surface's own alpha is above zero, so rounded corners follow the
   client's drawing.
4. Near the rim (16 px) the backdrop is sampled up to 12 px further out,
   bending the scene like a water droplet's edge, with a soft highlight.
5. The surface itself then blends on top as usual.

**Live.** Each repaint's damage is widened: any glass surface it touches
is repainted whole, over freshly drawn content from the surfaces below,
margin included. The glass therefore tracks moving content underneath
and never blurs its own previous frame.

Limits:
- It applies only to untransformed surfaces at scale 1 on an unrotated
  output.
- The alpha mask comes from RGBA surfaces; other formats count as filling
  their box.

**Shell client.** With glass on:
- the panel's default colour becomes a light tint (`0x50101828`;
  `panel-color` still overrides it);
- the dock tray gets a gloss gradient and a bright edge;
- the drawer sheet is a translucent tinted gradient.

**Droplet buttons.** Each dock icon floats in a water droplet: clear in
the middle, a brighter rim, a highlight up left and a caustic down right.

The droplet's skin is a membrane:
- 40 points around the rim, each on a spring back to the circle
  (K 250);
- each coupled to its neighbours like surface tension (T 200);
- damped (D 9).

Poking and releasing:
- **Press toward the rim:** the skin dents there, deeper and narrower
  the further out. The rest bulges so the volume stays the same, and the
  icon drifts away from the dent.
- **Press toward the middle:** the drop is pushed down. It spreads (up to
  14 % wider), a dimple with a bright ring forms in the centre, the
  highlight flattens and moves out, and the icon sinks (12 % smaller,
  slightly dimmer).
- In between, the two blend smoothly with the finger's distance from the
  centre.
- **Drag:** the dent follows the finger (touch or pointer); dragging
  inward turns a dent into a push-down and back.
- **Release:** the skin springs back and ripples settle in about 0.6 s.
- **Never breaks:** dents stop at 45 % of the radius and bulges at 35 %.

`TITAN_DROP_DEMO=1` in the environment of a Weston started from a shell
pokes the dock icons at changing spots, every third poke in the middle,
for demos.

**Tested** in a headless test build of this Weston, on the build
container's software renderer (llvmpipe, OpenGL ES 3.2), 720 × 720, using
`weston-screenshooter`:
- the panel, dock and drawer blur the wallpaper and the windows beneath;
- frames 0.5 s apart differ only where content moves under the glass
  (mean difference 10.8 over a spinning triangle, 0.0 over static
  wallpaper), so the glass is live and doesn't feed back on itself;
- the membrane dents, follows and settles frame by frame (demo mode).

Not yet tested on the phone's Mali-G72.

## Starting it

**At boot**, `titan-desktop.service` starts Weston on tty1 (about 20 s from
power-on to the desktop). Our Weston has no libseat, so it uses the direct
launcher, which needs root and a VT:

| Piece | What it does |
|---|---|
| `User=root`, `TTYPath=/dev/tty1`, `StandardInput=tty-fail` | Weston runs on tty1, as the direct launcher needs |
| `PAMName=titan-desktop` (`/etc/pam.d/titan-desktop`) | a real logind session for root on seat0/tty1, without a password. It creates `XDG_RUNTIME_DIR=/run/user/0` and starts root's user manager, which runs PipeWire (see [audio.md](audio.md)) |
| `ExecStartPre` | waits up to 10 s for the KMS card and the GPU render node: on 4.14 `mtkfb_kms` and `panfrost` (modules), on 6.12 `mediatek-drm` and `panfrost` (built in; the card's by-path name varies, so it is matched by pattern) |
| `Restart=always` | Weston comes back if it exits or crashes (Ctrl+Alt+Backspace included) |
| `OnFailure=getty@tty1.service` | after 4 failed starts in 60 s, the auto-login root shell takes tty1 instead, so the phone never boots to a dead screen |

`getty@tty1` is disabled; its auto-login drop-in remains for that fallback.
Weston logs to the journal: `journalctl -u titan-desktop`.

By hand (over SSH):

```sh
systemctl restart titan-desktop                          # restart the desktop
systemctl stop titan-desktop && systemctl start getty@tty1   # console on tty1 instead
weston --tty=2    # a second Weston on tty2 (XDG_RUNTIME_DIR=/run/user/0)
weston-log        # same, logging to /tmp/weston.log
```

Clients started over SSH need `XDG_RUNTIME_DIR=/run/user/0` and
`WAYLAND_DISPLAY=wayland-1` (the socket Weston picks; check
`ls /run/user/0`).

### The boot logo (2026-11-30)

What the screen shows from power-on, measured on kernel #19 with image
deb13-20261129c:

| From | What | Where it comes from |
|---|---|---|
| power-on | LK's boot picture | picture 0 of the `logo` partition |
| ~1.6 s (kernel time) | Tux and the kernel's messages | fbcon on `mediatekdrmfb` (`console=tty0`, `CONFIG_LOGO`) |
| ~9.6 s after the kernel | the desktop | titan-comp |

pOSidian's logo comes from `userspace/debian/branding/gen-logo.py`.
`render.sh` there makes the splash's files in `out/logo/`:

- `posidian-splash-dry.png`: the splash, 720x720, without the water in its
  two rings.
- `posidian-splash-water.json`: the water as numbers. Each layer of water
  is a sine wave in a clip circle, filled with a vertical gradient.
- `posidian-splash.png`: the still splash, which is the animation's first
  frame drawn by `titan-splash --frame 0 --png`.

The SVGs are drawn with gdk-pixbuf's SVG loader in the Debian build tree.
The first frame matches librsvg's drawing of the full logo. The splash can
fill two of the three stretches above:

- **`titan-splash`** (`userspace/titan-splash`, Rust): it draws the logo,
  centred on black, on `/dev/fb0` and puts tty1 in graphics mode, so neither
  the kernel nor systemd draws text over it.
  - It then moves the water (`src/water.rs`). It redraws only the rows from
    the highest crest down, about 30 times a second, written through a
    mapping of the framebuffer.
  - It stops when a compositor takes the console, which it sees as the
    console's keyboard turned off (`K_OFF`): titan-comp and Weston both do
    that. It also stops on SIGTERM, or after 90 s. The last frame stays until
    the compositor's first frame, which titan-comp fades from (the hand-over
    below).
  - Without the water files it draws the still picture and exits.
  - Both compositors take tty1 in graphics mode themselves and give it back
    in text mode when they stop.
  - `titan-splash.service` runs it early (`DefaultDependencies=no`, before
    `sysinit.target`, `Type=simple`). The unit isn't part of the boot's
    chain, and a missing picture or framebuffer skips it.
  - `getty@tty1.service.d/splash.conf` stops the splash and runs
    `titan-splash --text` before the fallback console login, so that login
    is never hidden behind the picture.
  - The image installs these files and enables `titan-splash.service`
    (`build-slim.sh`). To turn it off: `systemctl disable titan-splash`.
  - On this phone (image deb13-20261129c, which predates it), the files are
    in `/var/local`: `bin/titan-splash` and `share/titan/splash*`. The unit
    is in the live `/etc`, with a drop-in (`until-image.conf`) that points
    it at those files. `titan-until-image.service` lists them, to be removed
    once an image carries them.
  - Tested on the phone on kernel #20, without drawing on the screen:
    - `--info` reads the framebuffer as 720x720 XRGB8888, stride 2880.
    - `--out FILE --size 720x720x2880` composes the same pixels as the PNG.
    - A 6 s run without the console (`--no-vt`) drew 181 frames, then
      stopped on SIGTERM. It used 0.45 s of CPU in 3 s (about 15% of a
      core), after it was limited to redrawing from the crest down
      (35% before).
    - With tty1 held by titan-comp, it stopped before its first new frame
      ("the console was taken").
    - Missing water files fall back to the still picture.
    - `--text` on an idle VT works.
    - The framebuffer isn't on screen while titan-comp runs: it held the
      boot console's old content.
  - The hand-over, tried by hand with titan-comp stopped:
    - The splash drew on the screen; the framebuffer held the moving logo.
    - titan-comp started, and the splash stopped 0.6 s later ("the console
      was taken").
    - The first version never stopped. Starting titan-comp's unit, systemd
      hung up tty1, after which the splash's open file only answered EIO. It now opens the console again when that
      happens.
  - Then one boot (2026-11-30, kernel #20, the files' md5 checked against
    the build first):
    - The splash ran from about 2.9 s to 9.3 s: 192 frames.
    - It stopped 0.16 s after titan-comp started.
    - No units failed, `titan-boot-ok` reset the boot tries to 0, and the
      boot took 12.5 s in all.
  - The hand-over to titan-comp (2026-12-01). On the boot above it looked
    janky. A sampler measured it on the phone with a hand-over started by
    hand, verbose kernel (`out/hosample`, not shipped). Every 2 ms it logged
    tty1's console mode (`KDGETMODE`) and keyboard mode, the primary plane's
    framebuffer (debugfs `dri/0/state`: 65 is fbcon's) and rows of
    `/dev/fb0`. titan-comp grabbed its first frame (`/run/titan/comp.grab`).
    Between the splash and Home were three gaps:
    1. 0.05 s after systemd began starting titan-comp, tty1 went back to
       text mode: `TTYReset=yes` in the unit. fbcon drew the console's text
       over the picture, and the splash went on drawing its water discs on
       that text until titan-comp took the console, 0.43 s later. At boot
       this lasts about 1.7 s, while the unit's `ExecStartPre` waits for the
       display and GPU devices.
    2. 0.5 s with no framebuffer on the plane. Smithay's
       `DrmDevice::new(fd, true)` turns the display off when it opens it.
    3. 0.9 s of titan-comp's first frame, all black: it drew before the
       shell had.

    The fixes:
    - `titan-comp.service` has `TTYReset=no`. titan-comp sets the console
      up itself and restores it as it stops.
    - titan-comp opens the display as it is (`DrmDevice::new(fd, false)`).
      The splash stays on the fbdev plane until titan-comp's first page flip
      replaces it.
    - titan-comp's first frame waits until the shell has drawn Home and the
      top bar (the lock screen, if locked), for at most 6 s.
      - Only then does titan-comp take the console, so the water keeps moving
        until that frame.
    - If the console was in graphics mode when titan-comp started (the
      splash's doing), it waits 40 ms and reads the splash's last frame back
      from `/dev/fb0`. It then fades from that frame into the desktop over
      0.45 s (`userspace/titan-comp/src/splash.rs`).
    - The splash, if the console goes back to text mode under it anyway
      (Weston's unit still resets it), switches back to graphics and redraws
      the whole frame.

    The same test with the fixes:
    - tty1 stayed in graphics mode throughout.
    - The splash drew until titan-comp took the console.
    - 87 ms later the plane went from fbcon's framebuffer straight to
      titan-comp's, with no empty plane and no black frame.
    - Frames flipped at 60 fps until "splash faded".
    - titan-comp's first frame was the splash's last frame, and a grab
      0.3 s later showed the logo fading over Home.

    Then one boot on the release's quiet kernel command line (2026-12-01,
    kernel #20, `boot-6.12.118-20-quiet.img`). The md5 sums of the new
    titan-comp and titan-splash were checked against the build first.
    - The splash moved from 2.4 s to 10.3 s (239 frames).
    - titan-comp started at 6.7 s, and the console stayed in graphics mode:
      the splash never logged finding it back in text mode.
    - titan-comp waited for the shell from 9.0 s, drew its first frame at
      10.32 s and logged "splash faded" at 10.78 s.
    - No units failed, the boot tries were reset to 0, and the boot took
      11.7 s.
    - On this phone the fix is in `/var/local`, with earlier copies kept as
      `.prev-20261201`: titan-comp in a plug-in's directory, which that
      plug-in's drop-in mounts over `/usr/local/bin/titan-comp`, and
      titan-splash in `bin/titan-splash`. `TTYReset=no` is in the drop-in
      `titan-comp.service.d/no-tty-reset.conf`, listed in
      `titan-until-image.service`.
- **The logo partition**: `branding/mklogo.py DUMP PNG OUT` puts the splash
  in picture 0 and leaves the other 144 pictures (charging, battery
  warnings) byte for byte as they were.
  - `--roundtrip` rebuilds the phone's partition identically from its own
    picture 0.
  - The input is a dump of the phone's partition, and the output carries the
    vendor's pictures, so it is never published.
  - Flashing it is a separate decision. The partition was backed up on
    2026-11-30 to `backups/logo_20261130.bin`, with its sha256 alongside.
    The backup is byte for byte the older `logo_dump.bin`.
  - The community release keeps the stock logo partition ([debian.md](debian.md),
    "The stock boot logo").

The Tux and messages in the first second after the kernel starts would need
a kernel change: a different `CONFIG_LOGO` picture, or a quiet console.

About (`titan-about`) shows the wordmark at the top of its Phone tab, 84 px
tall.
- It is drawn the same way as the splash: the wordmark without the water in
  its O (`titan-about/data/`, compiled into the app, copied there by
  `render.sh`), with the water painted on by titan-splash's `water.rs`.
- gdk-pixbuf's SVG loader (`librsvg2-common`, in the image) draws the SVG.
  If the loader is missing, About shows the system's name as text, as
  before.
- The water is still. 67 taps in a row on the wordmark, each within 1.5 s
  of the last, set it moving for as long as About stays open. It redraws at
  about 30 frames a second, and only while the wordmark is on screen.

## Configuration: `/etc/xdg/weston/weston.ini`

| Section / key | Value | Meaning |
|---|---|---|
| `[core] idle-time` | `0` | never idle: the KMS driver has no DPMS, and the idle lock would only show a dialog |
| `[shell] background-image`, `background-type`, `background-color` | `pattern.png`, `tile` | wallpaper; `titan-wallpaper` rewrites these |
| `[shell] clock-position` | `center` | new; `right` is Weston's layout |
| `[shell] panel-font-size` | `16` | new; clock + battery text in pixels (8–24, stock 14); the clock box widens to fit |
| `[shell] status-indicators` | `true` | new; battery + Wi-Fi in the top bar |
| `[shell] status-command` | `titan-wifi-gui` | new; run when the indicators are tapped |
| `[shell] status-wifi-interface` | (`wlan0`) | new |
| `[shell] volume-indicator` | `true` | new; speaker icon + level on the left of the top bar |
| `[shell] volume-file`, `volume-max` | (`/var/lib/titan-audio/volume`, `224`) | new; level file written by `titan-powerkey` (volume keys), and the level shown as 100 % |
| `[keyboard] keymap_layout` | `titanpocket` | Alt + letter types the keycap symbol ([drivers/aw9523-keyboard.md](drivers/aw9523-keyboard.md)) |
| `[dock] icon-size` | `58` | new; 24–128 px (Adwaita's legacy icons are 48 px, so 48 is sharpest) |
| `[dock-item]` × n | `name`, `icon` (PNG), `path` (shell command) | new; one per dock button, in order |

A user's `~/.config/weston.ini` replaces this file completely. With dock
items configured, the panel shows no launcher icons (Weston would otherwise
add a default terminal button).

## Top bar indicators

- **Headphones**: a headphone icon while a cable is in the jack. The panel opens
  the input device with the jack's `SW_HEADPHONE_INSERT` or `SW_LINEOUT_INSERT`
  switch itself (named `ACCDET` on 4.14, `... Headset Jack` on 6.12) and follows
  its events, so the icon changes at once and needs no daemon. It says what is
  plugged in, not where the sound goes.
- **LTE**: four rising bars left of the Wi-Fi bars, from `/run/titan-signal`,
  read on the 10 s refresh (`titan-signal`, see [modem.md](modem.md)). No bars
  while the modem is off.
- **Wi-Fi**: four bars from wpa_supplicant (`STATUS` and `SIGNAL_POLL` on
  `/run/wpa_supplicant/<iface>`), dim when not connected.
- **Battery**: outline filled to the level, plus a percentage. Green while
  USB or AC is plugged in, red below 15 %. The level comes from the first
  `power_supply` of type Battery with a real `capacity` (the OZ8806 gauge;
  MediaTek's own `battery` node reports -1).
- Refreshed every 10 s. A tap runs `status-command`.

## Sound app (`titan-mixer`)

Home's **Sound** tile. At the top, "All apps": the shared speaker level
(see [audio.md](audio.md#volume)), with a mute button. Under **Calls**,
"Earpiece" (2026-11-15): the level calls play at on the earpiece, -10 to
+8 dB in 1 dB steps, the MT6358's `Handset Volume`. It sends
`{"cmd": "volume", "db": n}` to `titan-ims`, which keeps the level in
`/var/lib/titan-ims/earpiece-db` (so it survives a restart; the next call
starts at it) and, during a call on the earpiece, sets the gain at once; the
line under the slider then reads "this call now at ... dB". The volume keys
in a call step the same level by 2 dB, and the slider follows the file.
Without `titan-ims` running the line says the level was not kept. Under
**Apps**, one row per PipeWire playback stream (volume and mute,
remembered per app by WirePlumber).

**Output** (2026-11-15) picks where sound plays, in a water radio group
("Play sound on"): the phone (*Phone speaker*, or *Headphones* while the
jack is in use) and each Bluetooth audio sink, under its BlueZ name with
what it is for and its codec. A pick makes that sink PipeWire's default
(`pactl set-default-sink`) and moves the apps playing now to it
(`move-sink-input`); WirePlumber remembers the default and falls back to the
phone when the device goes. The phone is `titan-speaker-limited` (the
limiter's input), or `titan-speaker` without it. The section shows only
while there is more than one place to choose, so with nothing connected it
is not there.

**Wired headphones** (2026-11-16, Linux 6.12): while something is in the
jack they have their own sink, `titan-headphones` on DL2
([audio.md](audio.md#headphones-on-linux-612)), so they are an output like a
Bluetooth device: *Headphones* ("Wired, in the jack") next to *Phone
speaker* under "Play sound on" and on each app's page, and an app can play
on the speaker while another plays on the headphones. Plugging in makes
them the default. "All apps" and the volume keys work on the default
output's level ("Headphones · volume keys"). On Linux 4.14 the headphones
share the speaker's sink, and the phone's row is named for the one playing.
Not yet tried by touch.

**Per app** (2026-11-15): each app's row ends in a "›" button that opens
the app's own page (a second page in the window, Back returns): its volume
and mute, and under Output a "Play on" radio of the same places. A pick
there moves that app alone (`move-sink-input`); WirePlumber's
`restore-stream` keeps it for the app by name (`restore-target` is on in
Debian's WirePlumber 0.4.13), so it plays there next time too, and falls back
to the default while that place is gone. While there is a choice, the row
in the list ends with where the app plays ("99.5 MHz · on Phone speaker").
A pick under Output now moves only the apps that were on the old default:
an app sent somewhere of its own stays. If the app stops while its page is
open, the window goes back to the list.

**A Bluetooth device's page** (2026-11-15): each Bluetooth row also ends in
"›": the device's volume and mute, and for AirPods (the Apple accessory
service `74ec2172-0bad-4d01-8f77-997b2be0722a` among their BlueZ UUIDs)
**Noise control**: Noise Cancellation, Transparency, Adaptive or Off, and
the batteries under the volume ("Left 94 % · Right 96 %", the case while it
reports). They speak Apple's accessory protocol (AAP) over L2CAP PSM
0x1001, as documented by the LibrePods project: a handshake, a request for
notifications, then setting packets (`04 00 04 00 09 00 <id> <value>`, id
`0x0d` the listening mode: 1 off, 2 noise cancellation, 3 transparency,
4 adaptive) and battery packets (op `0x04`: per part kind, percent,
status). The link is open only while the page is; a change made on the
stem moves the choice. `titan-mixer --aap ADDRESS [MODE]` runs the same
code without the window (a check on the phone). On the phone with AirPods
Pro: the mode read as 3 (Transparency) with about 25 other settings and the
batteries; set to 2, the AirPods reported 2 within a second, and 3 again
when set back. Headless, against a stand-in on a unix socket
(`TITAN_MIX_AAP`): the page showed the batteries and Transparency, a tap
sent `04 00 04 00 09 00 0d 02 ...`, and Back closed the link. Not yet tried
by touch on the phone.

**Bluetooth** (2026-11-15) appears above Calls only while a Bluetooth audio
device is connected, and goes when the last one disconnects. Each device
gets a row: its BlueZ name, the volume and mute of its PipeWire sink
(`device.api` `bluez5`; PipeWire hands the volume to the device when it
takes AVRCP absolute volume), and what the sink is for and its codec
("Bluetooth · music · AAC", "Bluetooth · headset"). BlueZ, followed over
the system bus, says which devices are connected and are for audio (A2DP
sink, HSP or HFP among their services); a keyboard or a phone does not count.
A connected audio device without a sink keeps its row with the slider off
and the reason under it: PipeWire's Bluetooth plugin is not installed
(`libspa-0.2-bluetooth`), or no sound has gone to it yet. "All apps" stays the speaker's level, and the app no
longer holds the default sink at 100 % when that sink is Bluetooth (it did so
for any default sink, which would have pinned a headset at full volume).

Since 2026-11-15 the app is Rust, on `titan-ui` (`userspace/titan-mixer`,
`build.sh` -> `out/titan-mixer`, installed over the overlay's Python one by
`build-rootfs.sh`). The Rust app is the Sound app from now on: the Python
one is kept in the overlay for history only, not on the phone (it has
neither the per-app nor the device pages)
and the checks below that compare the two date from before that. Checked headless
under titan-comp with a mock `titan-ims` (`out/.mixer-test.sh`): the Rust
and Python windows are pixel-identical (0 of 518 400 pixels differ, at rest,
after a drag and after a file change); a drag on Earpiece sent
`{"cmd": "volume", "db": -3}` ... `3`, coalesced to one every 60 ms, and a
change to the file moved the slider. On the phone (2026-11-15, kernel #136,
no call): `{"cmd": "volume", "db": -5}` answered `handled`, `live: false`
and the file read -5; `db` 20 was kept as +8; a volume key outside a call
is still declined; the level read back after a restart of `titan-ims`. The
Rust app started on the phone with its `pactl subscribe` and left nothing
running when stopped. Not yet checked: the slider by touch, and a level
change heard during a real call.

The Bluetooth section was checked headless with a stand-in `pactl` (sinks
in a JSON file) and a stand-in `bluetoothd` on a private bus
(`out/.mixer-bt-test.sh`): two connected audio devices, one with a sink, one
without; a connected keyboard and a disconnected headset were left out. A
drag sent `set-sink-volume` to the headphones' sink in steps up to 85 %, the
mute button toggled it, and with both devices disconnected and the sink
gone the section went away. Rust and Python frames are pixel-identical at
rest, before and after the section comes and goes. That check found a
`titan-ui` quirk, in both languages: a glass bead or vial bakes the
wallpaper's offset under it into its drawing, and GTK keeps a widget's
drawing when the widget only moves, so the beads under a section that
appeared still refracted the wallpaper from their old place. The app now
redraws the page on the next frame whenever rows come or go. Installed on
the phone 2026-11-15 20:21 (the Rust app, and the Python one under
`/usr/local/lib/titan-py/`; the builds before it kept as
`titan-mixer.earpiece`). The Python copies were removed from the phone on
2026-11-15; the overlay keeps the Python app for history only. The phone now has PipeWire's Bluetooth plugin
(A2DP endpoints, AAC among them, registered with `bluetoothd`). Not yet
checked with a real device: the paired AirPods had disconnected, and a
reconnect from the phone timed out (`br-connection-page-timeout`, out of
reach or in their case).

**With AirPods Pro** (2026-11-15, connected from the phone with
`bluetoothctl connect`): WirePlumber made a `bluez5` card and an A2DP sink
(`a2dp-sink`, codec `aac`) a few seconds after the connection, at 25 %.
pactl's JSON gives `(null)` for any property it can't encode as ASCII (the
device's name has a typographic apostrophe), so both apps now treat
`(null)` as missing and take BlueZ's name. While audio flows the sink's
volume reaches the AirPods by AVRCP: with digital silence playing, 30 % set
the transport's `Volume` to 38 of 127 and 25 % back to 32; with nothing
playing the transport is idle and its volume does not change. Mute is
PipeWire's own. Routing, checked with a silent stream: moved to the
AirPods' sink, the transport went `active`; moved back, `idle`. The Output
section was checked headless as above: a tap on each output sent
`set-default-sink` and `move-sink-input` for the playing app, in both apps,
and the frames match. The per-app page, headless in both apps: Output's
pick sent only `set-default-sink` (the playing app was not on the old
default), the app's "Play on" sent `move-sink-input` for that app alone,
Back returned to the list, whose row then named the new place; the two
apps' frames differ by at most 13 of 255 (the scrollbar fading). Installed
on the phone 2026-11-15. Not yet tried by touch on the phone.

## Volume indicator

Left of the top bar: a speaker with 0–3 sound waves (a cross when muted),
or headphones (struck through when muted) while the jack is in use, and
the level in percent of the volume cap. Each output keeps its own level,
so plugging in shows the headphone level. Hidden at rest: it appears when
the volume changes, stays 3 s, then fades out over 0.5 s. It reads the level file that
`titan-powerkey` writes when the volume keys are pressed, and that the Sound
app's "All apps" slider writes too (see [audio.md](audio.md#volume) and
[power.md](power.md)) and watches its directory with inotify, so it updates
immediately.

## Dock

A rounded translucent bar, centered at the bottom (58 px icons, padding = a
quarter of the icon size: 72 px of the 720 px screen). Hover shows the name; a tap shows pressed
feedback and runs `path` through `/bin/sh -c`. Maximized windows end above
it.

## Apps

All are Python 3 + GTK 4 (since 2026-10-28; GTK 3 before), large touch
targets, one window at a time (lock file in `$XDG_RUNTIME_DIR`). They run as
root, like the session. Each is a `titan_ui4.AppWindow` built from
`titan_water4`'s GPU water controls (below); the GTK 3 versions and
`titan_ui` are kept in `backups/gtk3-apps-2026-10-28/` (and on the phone in
`/root/gtk3-apps/`).

### The GTK 4 app frame: `titan_ui4` (2026-10-28)

`/usr/local/lib/python3.11/dist-packages/titan_ui4.py`: the design's app
frame around `titan_water4`'s controls (see "GTK 4 and GPU water" below).
An app is `ui.run(app_id, build, lock=name)` (one copy at a time, GTK on the
A73s, maximized once mapped) and a window class:

- **`AppWindow(app, title, subtitle, on_back, actions)`**: Home's wallpaper
  (`[shell] home-wallpaper` in the Weston config: one of the board's, an
  image cropped to fill, or a colour) as a texture the water refracts; the
  header; then `self.body`, a column for the content. Esc and Back do what
  the back button does (`on_back`, else close; a question open is cancelled
  first). The phone's tilt runs the water while the window is active
  (`tilt=False` for the compass and the maze, which read the accelerometer
  themselves: one reader at a time).
  - `float_over(content)`: content fills the window under the header, which
    floats over it (the photo grid edge to edge; the camera, with
    `show_header(False)`).
  - `confirm(title, detail, ok, on_ok)`: a glass card over the dimmed
    window (it replaces `Gtk.MessageDialog`, which has no `run()` in GTK 4).
- **`Header`**: the 60 px glass pill (CSS), a droplet back button
  (`RoundButton`: a small `titan_water4.Droplet`), title and subtitle
  (`set_title`, `set_subtitle`), actions on the right.
- **`GlassButton(label, icon, kind, toggle, height)`** (in `titan_water4`):
  a capsule of the clear-vial glass (the nav pill's `VIAL` shader through
  `push_vial`): the wallpaper shows through under a light tint and bends in
  its outline. Pressed, the finger pushes the liquid down: the capsule
  squashes 10 %, the surface shows and sloshes, and let go it fills back
  with a ripple. Kinds: clear, `suggested` (the accent), `destructive`,
  `lit` (bright water, dark text: a toggle that's on). A squeezed label
  ends in an ellipsis. `set_label`, `set_icon`, `set_kind`, `set_active`.
- **`Choice(labels)`**: one of a few options as glass buttons, the chosen
  one lit (the battery graph's range, the charge limit, the lock timeout).
- The rest are `titan_water4`'s: `WaterSlider` (now any range: `lo`, `hi`,
  `step`, `fmt`; `set_value(v, notify=False)` for a value from the app: no
  "value-changed" echo, no bubble), `WaterCheck` (the switches; `set_active`
  without "toggled"), `NavSlider` (segmented navigation: NFC's modes,
  Input's pages, the photo filter), `water_scroll` (`ui.scroll(page)`),
  `panel()`. `ICONS` holds the board's stroke icons by name.
- **The water sees what's around it.** A water widget announces itself when
  it's realized (`adopt_on_realize`): the window gives it the wallpaper and
  the tilt, so lists filled in later get them too. What it refracts is the
  wallpaper with the surfaces it sits in laid over it (`SURFACES`: a panel's
  12 % white, the header's 15 %, the dialog's dark glass, the camera's black
  bars), so the view through a button matches what's around it.
- **The theme** (`THEME_CSS`): GTK's own widgets (labels, entries, lists,
  progress and level bars, popovers, the drop-down) in the TitanWater look,
  ported from the GTK 3 theme. It must load just under the apps' CSS
  (priority 599): with dark mode preferred, GTK 4.8 loads Adwaita's dark
  sheet at the settings' priority (400), above the theme's 200, so at 300
  Adwaita's dark lists and entries won.
- **Per app, what changed:**
  - Switches are `WaterCheck` rows; sliders are water sliders (Display's
    brightness, the radio's dial and volume, Input's repeat and backlight,
    the mixer's levels, the camera's focus); segmented radios are `Choice`.
  - Display lists the pictures at once and decodes their thumbnails in the
    idle loop (52 photos took 3.4 s before the window showed).
  - Photos: the viewer is a `PhotoView` widget that draws the photo texture
    scaled and panned by the GPU (pinch, double-tap, drag); GTK 3 rescaled
    a pixbuf on the CPU for every zoom step. The full-size photo is decoded
    on the first zoom.
  - Camera: GTK 4 has no GStreamer GL sink in Debian 12 (gtk4paintablesink
    is in trixie), so the preview is converted, turned and scaled to about
    the screen (404 x 540 portrait, 720 x 540 landscape) on the GPU,
    downloaded by an appsink and shown as a texture (`VideoView`), ~30 fps.
    The shutter is a big droplet of lit water.
- **Testing with the screen off** (`TITAN_WATER_SHOT`): no frame clock runs
  while the screen is off, so animations, stack transitions and anything
  started from a tick callback (the maze's first level) don't happen, and a
  `Gtk.WidgetPaintable` reuses render nodes that a change since (a new
  label) has thrown away: it drew nothing. The capture now lays the window
  out (`allocate`) and snapshots the tree itself (`snapshot_child`).
  `/root/water4/appprobe.py APP "code"` runs code on an app's window 1.5 s
  in (open a page, start a level) before a capture.
- `_svg_path`'s arc put the centre on the wrong side for anything but half
  circles (the speaker waves came out mirrored, the refresh icon vanished);
  fixed. Smooth curves (`s`) aren't supported: the location pin is redrawn
  with `C`.

### Look and feel (GTK 3, until 2026-10-28): the TitanWater theme and `titan_ui`

Every app is drawn in the Home screen's design (the Titan Pocket UI canvas:
the "App frame" and "Controls" boards), with the Home screen's water.

- **The theme, `/usr/share/themes/TitanWater/gtk-3.0/gtk.css`.** It is built
  on Adwaita dark, from GTK's resources.
  - The Aurora wallpaper behind every window, from the design's CSS
    gradients.
  - Controls made of water:
    - a clear body that brightens toward the edge (inset glow);
    - a 1 px bright rim;
    - a shine up left and a caustic down right;
    - a soft shadow;
    - pressed, a dimple in the middle;
    - toggled on, lit white water with dark text.
  - Widgets:
    - Buttons, fields, sliders: a water channel, the level lit, a droplet
      knob.
    - Switches, check and radio beads, scroll bars, progress and level
      bars.
    - Tabs: the design's nav slider, a glass pill with the page lit.
    - Lists and `.titan-card` / `.panel` groups: pools of water.
    - Menus, popovers and tooltips: dark glass.
  - Atkinson Hyperlegible everywhere.
  - Every rule also names its `:backdrop` twin. Under Weston an app loses
    focus easily, and Adwaita's backdrop look would otherwise win.
  - It covers every GTK 3 app, `pocket-muse` (C) included.
- **Selecting it.** On Wayland, GTK 3 takes its theme and font from
  GSettings, not from `/etc/gtk-3.0/settings.ini`.
  - `/usr/share/glib-2.0/schemas/90_titan-pocket.gschema.override` makes
    TitanWater and "Atkinson Hyperlegible 16" the system defaults.
    `build-rootfs.sh` runs `glib-compile-schemas`.
  - A user's own `gsettings set` still wins.
  - `settings.ini` says the same, for X11 and for setups without
    GSettings (like the build chroot).
  - `librsvg2-common` must be installed: Adwaita's symbolic icons (check
    marks, arrows) are SVG.
- **`titan_ui.py`** (`/usr/local/lib/python3.11/dist-packages`). It adds
  what CSS can't do, for our Python apps:
  - `install(window)`, called before the window is shown:
    - replaces GTK's title bar with nothing;
    - gives every button the water's membrane, including buttons added
      later (an emission hook on `realize`). A press near the edge dents
      the button there; a press in the middle pushes it down, and it
      spreads. The dent follows the finger, and on release the skin
      ripples back. It never breaks.
    - The physics port the shell's `struct water`. At rest the theme draws
      the button; while it moves, `titan_ui` draws the water (tinted with
      the button's CSS colour) and then the button's content, floating and
      squeezed like the Home screen's icons.
  - `header(title, subtitle, on_back, actions)`: the design's app frame. A
    60 px glass pill holds:
    - a round back button (closes, or `on_back` for a page inside the app);
    - the title (21 px) and a subtitle;
    - action buttons on the right.

    `escape_closes(window, on_back)` binds Esc and Back to the same action.
    The header's sizes load at user priority, above the apps' own CSS.
- **The apps.**
  - Every app has the header instead of its old "Title … Close" row. Its
    status line is the subtitle.
  - Wi-Fi's join and saved-network pages have their own headers, whose
    back button returns to the list.
  - Remote's back goes up a level, and closes at the top.
  - The apps' own colours (dark cards, Adwaita greens and blues) now use
    the theme's: dim white, the accent `#FFD24A`, `.titan-card`.
  - NFC's modes are a segmented control.
  - Camera keeps its full-screen viewfinder, with:
    - a floating round back button;
    - a dark glass control bar with water buttons;
    - a lit-water shutter;
    - glass chips.
  - Photos is the design's photo frame (see below).
  - **Width:** a maximized window must fit 720 px, or Weston kills it
    with a protocol error ("xdg_surface geometry does not match").
    `tools/device/titan-minwidth.py APP CLASS` (on the phone or in the test chroot) lists an app's widest
    widgets. NFC's status label now wraps; a long error line was too wide.
- **Testing without the phone.** In the build chroot, the headless test
  Weston plus GTK (`python3-gi`, `gir1.2-gtk-3.0`, `librsvg2-common`) runs
  the real apps: with `weston-apps.ini`, start one with
  `WAYLAND_DISPLAY=wayland-test` and screenshot it.

### GTK 4 and GPU water: `titan_water4` (2026-10-27, in progress)

The apps are moving to **GTK 4** (4.8, Debian 12: `libgtk-4-1`,
`gir1.2-gtk-4.0`), whose GL renderer draws every widget on the GPU, with the
water controls as custom shader nodes (`GskGLShader`). GTK 3 draws in software,
so today each app frame is CPU pixels uploaded to the GPU, and the water's
membrane is redrawn with Cairo while it moves.

**First milestone: one droplet end to end** (the "Droplet buttons" board).
`/usr/local/lib/python3.11/dist-packages/titan_water4.py` has the droplet;
`titan-droplets4` is the board as an app (six droplets, the Aurora wallpaper,
the board's autoplay until the first touch).

- **The split.** The membrane physics (the board's 40-point spring: K 250,
  T 1800, D 9) stays in Python, while it moves. A fragment shader draws the rest
  per pixel: the outline from the offsets, the refracted backdrop, the body,
  rim, dimple, shine, caustic and the shadow. The icon is a texture, floated
  and squeezed by a transform.
- **The offsets as a Fourier series.** A custom shader gets at most 8 uniforms,
  so the 40 offsets go in as their mean and 9 cosine/sine pairs (19 floats, 5
  `vec4`s). Surface tension keeps the skin smooth: even the narrowest dent's
  harmonics above the 9th are under 0.1 % of it. The shader sums the series
  from the pixel's direction vector by rotation, with no `atan`.
- **Refraction.** GTK can't read back the window, so the window hands the
  droplet its wallpaper texture (`set_backdrop`), which the droplet draws as
  the shader's child texture, offset to its place in the window. As the
  compositor's water: magnified 4 %, bent outward within 18 px of the rim with
  the channels a little apart, graded like CSS `saturate(210%)
  brightness(1.14) contrast(1.06)`.
- **Measured on the phone:** the shader compiles and runs on the Mali-G72
  (Panfrost, GTK's `GLRenderer`); 60 fps (with the repaint window below; 30
  before); about 47 % of one core while droplets animate at 60 fps (the Python
  physics), 1 % at rest.

- **The phone's motion (`Slosh`).** One accelerometer reader per window
  (`titan_sensors.Sensor("acc")`, only while the window is active and the
  screen on):
  - a low-pass (0.4 s) tracks gravity, so a still or steadily tilted phone
    leaves the water alone;
  - **jiggle:** the rest is the phone's own motion. The water feels its
    opposite, along each membrane point's normal: the side it's pushed toward
    bulges, the other flattens (no volume change), the drop stretches along
    the motion, and motion in or out of the screen squashes it. The springs
    make it wobble back. Each droplet takes it ±15 % differently;
  - **not tremor-sensitive, with a dead zone:** the motion is low-passed
    first (2.5 Hz, two poles), then 0.6 m/s² is ignored
    (`TITAN_WATER_DEADZONE`; `TITAN_WATER_SLOSH` scales the rest). Fed
    synthetic motion, the filter passes nothing of a 6-12 Hz tremor up to
    2 m/s² (0.03 m/s² of a 4 Hz one), while a 1.5 Hz shake of 3 m/s² comes
    through at 1.9 and a 0.15 s jolt at 2.8; tremor on top of a shake adds
    nothing;
  - **tilt:** the low-passed gravity's in-plane part swings the shine toward
    the edge that's up (the caustic opposite) and shifts the view through
    the lens toward the low side, up to 6 px in the middle, none at the rim
    (the shader's two spare uniform components).
- **The accelerometer froze (2026-10-27).** The sensor hub returned one
  cached sample at ~60 Hz (first (1.74, 5.32, 14.30), |a| = 15.4 m/s²; after
  a disable / batch / enable, (−1.19, 7.94, 4.54) and frozen again) while the
  phone was moved, through every rate and `accflush`; the gyroscope and the
  magnetometer kept working. **A reboot recovered it** (149 distinct readings
  in 3 s, following the phone). The trigger is unknown (the hub had run 11 h;
  that day it had seen many enable/disable cycles and a Weston restart). On
  live data after the reboot: the tilt follows the phone, and a phone held
  in the hand feels no force once the filter has settled.

- **numpy (2026-10-27).** The membrane is arrays: the springs and the
  surface tension as one precomputed 40 × 40 matrix; the press's target and
  the slosh force cached until the press or the motion changes; the clamp as
  in-place `np.minimum`/`np.maximum` (`np.clip`'s scalar checks cost more
  than the clamp). The Fourier series is one 19 × 40 matrix product, and the
  shader's arguments are written into a float32 block at GTK's own uniform
  offsets (`get_uniform_offset`; byte-identical to `ShaderArgsBuilder`'s)
  and passed as the GBytes. With only 40 points numpy's per-call cost is
  what counts on the phone: a straight port made the step *slower* (157 →
  220 µs); fewer, bigger calls made it 52 µs. Per droplet per frame on the
  phone: physics + series 531 → 57 µs (9×); six droplets moving at 60 fps
  (shaking the phone) 19 % → 2 % of a core. Identical to the old code to
  1e-16 over random presses and motion.
- **Where the rest of the CPU goes.** The demo with its autoplay still uses
  ~47 % of a core, all on the main thread, and it didn't change with numpy:
  there one or two droplets move at a time, so the physics was a small part.
  An empty GTK 4 window redrawn at 60 fps costs 18 % (frame clock, GL
  renderer, Mesa/Panfrost, Wayland); the droplets add ~30 %: GTK re-renders
  the whole window each frame, with each droplet's backdrop drawn offscreen
  for its shader. Python is ~1.4 ms a frame of it (cProfile).

- **The controls (the "Controls" board), `titan-controls4`.** In
  `titan_water4`: `NavSlider`, `WaterSlider`, `WaterRadio`, `WaterCheck`,
  `WaterScrollBar` (via `water_scroll(child)`), glass `panel()`s,
  `wallpaper_texture("aurora"|"lagoon"|"dusk")` (the board's CSS gradients).
  Every moving part is the board's damped `Spring`; `Springy` runs a widget's
  springs each frame (two half steps) until they rest. Each control works
  from the keyboard too (Tab; Left/Right, Up/Down, Space).
  - Drawn with GTK's render nodes (rounded clips, gradients, shadows,
    borders, Pango text: on the GPU in the GL renderer). The slider's thumb
    is a droplet (`push_drop`, the shared water shader, now scaling its
    shadow and refraction band with the radius) refracting the channel
    under it; the checkbox's liquid, wave and check mark are a second shader
    (`LIQUID`); its wave slides while the level moves and 1.5 s after, then
    stands (the board's slides forever: a redraw every frame).
  - `TITAN_WATER_SCRIPT=1` drives the demo by itself (a throw to Sound, a
    flick, a toggle, a radio change, a scroll) for the debug captures.
- **Frame rate of the controls.** Painted frames counted per 250 ms
  (`after-paint`) and each control's snapshot timed, while it animates:
  - **Pango layouts** cost ~0.5 ms each on the phone and were made every
    frame (the radio drew 13): now cached per widget (`layout()`). Radio
    7.4 → 5.7 ms a frame, slider 6.3 → 4.9, nav 3.3 → 2.3.
  - **No shader node under a scale.** The slider at 28 fps was its thumb:
    drawn under the speed stretch's scale, GTK rendered the shader node
    offscreen every frame, with the channel's blurred shadows re-blurred
    inside. Now the stretch is the drop's own shape (an ellipse's radii as
    its skin, `ellipse()`) and the thumb refracts a lean channel (no
    shadows): 47 fps on a bench that undercounts (55 with no shader at all).
    The radio's droplet is an ellipse (elliptical corners), not a scaled
    circle.
  - **Moving parts as their own widgets.** A child's `queue_draw` re-runs
    its parents' snapshots, but GTK keeps every other widget's render: the
    radio's rows and its travelling droplet are separate child widgets
    (`_Part`), so only the droplet is redrawn as it travels (45 → 52 on the
    bench, in line with the rest).
  - The scripted demo now runs at 53-60 fps. (`get_fps()` reads 0 at times
    while frames are still painted: count `after-paint` instead.)
- **More pull (2026-10-27, after trying it).**
  - **The slider's thumb has a membrane** (`Membrane`, allowed to bulge to
    0.8 of its radius): held, it lags the finger on a softer spring, and the
    gap and its speed pull it into a teardrop toward where it's going (a
    broad bulge at the front, the rest flattening, the volume kept) and
    stretch it along the pull (the membrane's slosh force); let go it flies
    teardrop-first, bounces off the ends, and wobbles round again.
  - **Everything grippable is that glass** (2026-10-28): the droplet
    shader now draws the vial's material (the view as it is under a 35 %
    tint, white coming to the accent at the bottom; a refracting outline,
    9 px at R 54, bending up to 7 px, scaled with the radius; the bright
    rim; a lighter shadow), keeping what makes it a droplet: the membrane,
    the press dimple, a softer shine that follows the tilt, the tilt's shift
    of the view. Gone: the board droplet's vivid grade, its magnification,
    the body glow and the caustic (its uniform now carries the accent; the
    dimple's radius is worked out in the shader, freeing u_shine.w for the
    tint; a negative tint means *dyed*, a droplet of the accent itself).
    `push_drop(..., tint, accent, dyed)`. So:
    - the droplet buttons and the slider thumbs (its outline bends the
      channel under it);
    - the **radio group**: each ring a clear droplet (tint 0.18, the rows
      stay light) refracting the wallpaper (`set_backdrop`), with a membrane
      that's pushed down when pressed and ripples back; the choice a dyed
      accent droplet (0.85), see-through by alpha over the ring, pulled out
      along its path as it travels and wobbling round when it lands;
    - the **scroll bar**, now grippable: an upright vial (the `VIAL` shader
      with its axes swapped, `u_look.w`), the page showing through its tint
      by alpha. A capture-phase drag gesture on `water_scroll`'s overlay
      claims only presses on the bar (so the rest of the edge still reaches
      the page) and drags the page; held, the bar widens 8 → 14 px and stays
      shown. It grips where it sits even when faded out: an idle bar is
      invisible and must still be grippable.
  - **Droplets lean with the tilt** (2026-10-28), as a drop on a slope does
    just before it rolls off: the downhill side swells, the sides pinch,
    the uphill side draws in, and the drop sits a little down the slope.
    The membrane's springs now pull toward a *rest shape* instead of a
    circle: `Membrane.set_lean(lx, ly)` (the downhill vector, its length
    the tilt) sets `rest = LEAN·t·(c + LEAN_TAPER·(2c² − 1))`, c the cosine
    from downhill (0.132 and 0.35: on edge the front swells 0.18 R; both
    terms average 0, so the volume holds). `step()` subtracts `L @ rest`
    (cached) and rests relative to it, so a change of tilt springs the skin
    into the new lean with a little jiggle (about 1.2 s to settle). The
    drop is drawn `LEAN_SHIFT` (0.072) of its radius downhill, at least of
    24 px so the small beads show it, and a button's icon drifts with the
    swollen side. Each droplet's `set_tilt` does it: the buttons, the
    slider thumbs, the radio rings and the choice (the demo now attaches
    the radio groups to `Slosh` too). It runs off `Slosh`'s 0.4 s gravity
    low-pass, so a tremor doesn't reach it; changes under 0.02 of tilt
    (< 0.3 px) are ignored so a hand's drift doesn't keep the skins
    ticking. (First 0.22 and 0.12; the user asked for 40 % more subtle.) Held normally (~45°) everything sags a little toward the bottom
    of the screen; flat on a table they're round. `TITAN_WATER_TILT="x,y"`
    (the screen's up) holds a tilt for screenshots and starts the skins
    already leaning: with the screen off no frame ticks.
  - **The nav pill is a clear vial** (2026-10-28, asked for more
    transparency with a refractive outline): the wallpaper and the track's
    glass (`set_backdrop`, the shader's child texture) show through it as
    they are, under a 35 % tint (`tint`; the board's milky white coming to
    the accent at the bottom); within 9 px of its outline (`rim`) the view
    bends outward up to 7 px (`bend`), the channels a little apart, a touch
    brighter. The track's own lines are in the child on purpose: bending a
    smooth gradient shows nothing, its bright border bending into the rim is
    what reads as refraction. Dark tab text stays readable (35 % white over
    Lagoon is ~6:1). `TITAN_WATER_TINT` in the demo.
  - **The nav pill is a vial of liquid** (`VIAL` shader): its shape is drawn
    there, so it can distort without a transform. The trailing edge is
    softer (it stretches further, and wobbles on arriving); stretched, it
    squashes and necks in the middle like a liquid bridge. Its liquid is a
    fixed volume (the pill at rest), so stretched it no longer fills it: the
    surface shows, tilts against the pill's acceleration (the liquid lags)
    and carries a wave while it moves, and sloshes level as it settles. At
    rest it's full, and the tab's text dark on it.
  - The demo switches the page 260 ms after a tab is chosen, as the pill
    lands: showing a page the first time builds it (~200 ms), which froze
    the pill at the start of its throw.
- **Frame-rate lessons from it:**
  - **No local arrays indexed in loops in a shader.** The droplet shader kept
    the skin's 19 Fourier terms in `float f[19]` read in a loop: Bifrost's
    compiler left it in scratch memory, and a larger thumb node (89 px)
    halved the slider's frame rate. The series is now written out term by
    term (`dot`s of the uniform vec4s with the harmonics), all in registers.
  - **Pin the UI to the big cores** (`use_big_cores()`, every thread, from
    `cpu_capacity`: the A73s are 1024, the A53s 604). `schedutil` kept GTK's
    main thread on the A53s, where a frame with a live droplet thumb didn't
    fit: 30 fps; pinned, 58. (Android does the same with its top-app cpuset;
    a compositor-driven version is for later.)
  - Colours and gradient stops are cached (`rgba`, `stops`): a control made
    ~20 Gdk.RGBA a frame.
  - With all of it, slider, nav, radio and checkbox each paint 59-60 frames
    a second while they move.
  - A debug capture stalls the app a moment, so several close together show
    slow motion: one capture per run (`TITAN_WATER_SHOT_AT=<t>`) to see a
    motion at its real pace.
- **Testing on the phone:** animations advance only on frame callbacks, so
  the screen must be on: `/root/camcap/keepawake.sh` sends a harmless F24
  through `/root/camcap/key.py` (uinput) every 20 s, which resets Weston's
  idle timer (it can't wake a screen that's off: that's the power button).
  Stop it with `pkill -f "^/bin/sh /root/camcap/keepawake.sh"` (a looser
  pattern matches the ssh command running it).

**GTK 4.18 has no `GskGLShader` nodes** (2026-11-28; Debian 13). GTK deprecated them in 4.16 and
removed the old GL renderer, the only one that ran them, in 4.18. So the Rust water
(`titan-ui`) and the shell's lens now run their shaders themselves, in `titan-ui/src/gl.rs`:
- They use one GL context of their own per display. GDK makes every context share textures
  with its renderer's.
- Each shader is drawn into a texture the size of its node, and the node is that texture (a
  `GdkGLTexture`, in GTK since 4.0). So the same path works on GTK 4.8 and 4.18.
- The GLSL files are unchanged. A prelude stands in for GSK's: `mainImage`, `fragCoord`
  top-down in node px, `uv` counting up, and `GskTexture` on `u_source`.
- What a shader sees through it is described rather than drawn (`gl::Behind`): a texture placed
  in the widget (the wallpaper, the lock screen's back) and up to six layers over it (fills,
  rounded fills and gradients, inset lines, borders). The prelude composites them wherever the
  shader samples, so a node is one pass with no offscreen child.
- `TITAN_UI_GSK_SHADERS=1` takes the old path (GTK 4.8 only) for comparisons.

Measured headless (Mesa llvmpipe, 720 × 720, `titan-comp` + `titan-shell` + the app):

| Page | New path against GSK, Debian 12: largest pixel difference / pixels > 8 |
|---|---|
| dialer call screen | 2 / 0 |
| dialer with the drawer open | 35 / 625 (the tab bar's 1 px outline lines) |
| titan-ui-demo droplets | 2 / 0 |
| titan-ui-demo glass | 2 / 0 |
| titan-ui-demo water | 117 / 1039 (outline lines; the slider channel's edges inside the bead) |
| titan-ui-demo water2 | 28 / 56 |
| lock screen, bubble at rest | 2 / 0 |

On Debian 13 (GTK 4.18) the same binaries draw the water the same way. What differs there is
text: GTK 4.18 places glyphs a little differently. Not measured yet: the cost on the phone's
Mali (an extra texture per node, and a `glFlush` so GTK's context can read it), and the old GSK
path's cost to compare it with. The Python `titan_water4` still uses `GskGLShader`, so on GTK
4.18 its apps fall back to their CSS look. The slim system has no Python apps left.

**GTK 4.8 `GskGLShader` traps** (each cost a failed run):
- At most **8 uniforms** ("Tried to use 13 uniforms, while only 8 is
  supported").
- GTK finds uniforms by parsing the source: **a `uniform` line with a trailing
  comment is skipped**. Put comments on their own lines.
- Child textures: GTK *counts* them from `uniform sampler2D u_textureN`
  declarations, but its GL renderer *binds* them as `u_source`,
  `u_source2`…`4` (declared in its preamble; `u_texture1` itself is
  undeclared). So declare `u_texture1` for the count and sample `u_source`.
- `uv` counts up from the bottom (GL); `fragCoord` is top-down pixels. Work
  in `fragCoord`, and flip y to sample a texture.
- PyGObject can't pass GTK 4.8's render nodes (`GskClipNode` etc.), so the
  demo's debug screenshots (`TITAN_WATER_SHOT=/tmp/x` saves PNGs through the
  window's own GL renderer; Weston keeps screenshots to itself) call
  `gtk_snapshot_to_node`/`gsk_renderer_render_texture` through `ctypes`.
- **Maximizing a GTK 4 window before it's mapped kills it**: Weston's first
  configure says maximized at 0 × 0 (no output yet), GTK commits its default
  200 × 200, and Weston raises "xdg_surface geometry does not match the
  configured maximized state". Maximize from the `map` signal.

**60 fps needs `[core] repaint-window=14`.** Everything on Weston used to run
at 30 fps: a GTK 4 window drawing a plain colour, through the GL or the Cairo
renderer, got 30 frame callbacks a second, while `kmscube` flips at 60 and the
mode says 60 Hz (`mtkfb_kms`: clock = 720 × 720 × 60). Each flip copies 2 MB
and then waits out a frame in `fb_pan_display`, and Weston started compositing
only 7 ms (its default repaint window) before the next vblank: composite, copy
and pan missed it and every flip slipped a frame. With a 14 ms window
(compositing starts about 2.7 ms after a flip) the plain window, a full-screen
custom shader and the droplet demo all run at 59.6-60 fps. It applies to
everything Weston shows: Home's water, the lock bubble, the apps. Set in
`/etc/xdg/weston/weston.ini` (read at start-up). At 60 fps the droplet demo's
Python physics takes about 47 % of a core while droplets move.

### Wi-Fi: `titan-wifi-gui`

Talks to wpa_supplicant over its control socket (the `wpa_cli` protocol);
no NetworkManager.

- List of networks by signal, with band (2.4/5 GHz), security, and whether
  each is saved or connected. Rescans every 30 s while open.
- **New network** → passphrase (hardware keyboard) → Connect. Saved
  (`SAVE_CONFIG`) only after it really connects; a wrong passphrase is
  reported and the entry removed.
- **Saved network** → Connect / Forget.
- **Persistence**: `/etc/wpa_supplicant/wpa_supplicant-wlan0.conf`.
  `wpa_supplicant@wlan0` joins saved networks at boot; systemd-networkd does
  DHCP.
- **Secrets**: WPA2 passphrases are stored only as the derived PSK (PBKDF2,
  like `wpa_passphrase`). WPA3-only (SAE) networks need `sae_password`. The
  file stays mode 600: `wpa_supplicant@.service.d/private-config.conf` sets
  `UMask=0077`, and the app re-applies 600 after saving.
- Not supported: WEP, enterprise, hidden networks.

Verified: joined a WPA2 network on 5 GHz, got an address by DHCP, and the
network was saved with a hashed PSK.

### Bluetooth: `titan-bluetooth` (2026-11-15)

Bluetooth settings in Rust on `titan-ui` (`userspace/titan-bluetooth`, built
by its `build.sh` into `out/titan-bluetooth`). It drives BlueZ over the
system bus with gio's own D-Bus (`src/bluez.rs`; no other crates), so it
needs `bluetoothd` and `hci0` from `titan-bt`
([drivers/connectivity.md](drivers/connectivity.md#bluetooth)). Home's tile
is **Bluetooth** (J), on the Settings page.

- **The switches.** *Bluetooth* starts or stops `titan-bt` and `bluetooth`,
  as quick settings' switch does, and powers the controller once `hci0`
  appears. *Visible to nearby devices* sets `DiscoverableTimeout` to 180 s,
  `Pairable` and `Discoverable`; the line under them counts down
  ("visible for 2:52") and BlueZ turns it off at the end. Under them, the
  adapter's name as others see it, and *Change this phone's name* (shown
  while `hci0` is there, on or off).
- **Names** are changed on their own page (2026-11-16): a text field holding
  the current name, selected so typing replaces it, then Save (or Return)
  and Cancel (or Esc), full width. The phone's name is the adapter's `Alias`,
  which BlueZ keeps in `/var/lib/bluetooth/` across restarts; it can't be
  saved empty. A paired device's *Rename* sets its `Alias`, which only this
  phone sees; saving it empty brings back the device's own name. A failed
  Set is shown in words under the field. Names are cut at 40 characters.
- **Paired devices**, connected first, then by name: an icon for the kind
  (BlueZ's `Icon`, else the class of device), connected or not, the battery
  level when the device reports one (`Battery1`).
- **Nearby**: Scan (S, or the header's button) runs BlueZ's discovery for
  40 s; devices are listed strongest first with a signal word. Devices
  without a name (beacons, trackers) are counted but hidden unless
  *Show devices without a name* is on.
- **A device** opens on a tap: its kind, address (and whether it is a random
  LE address), signal, Trusted, and Pair, Connect, Disconnect and Forget
  (asked first). Tapping a nearby device starts pairing at once; the scan is
  stopped first (one radio). After pairing the device is made trusted and
  connected.
- **Pairing agent.** While the app is open it is BlueZ's default agent
  (`org.bluez.Agent1` at `/org/titanpocket/bluetooth/agent`, capability
  `KeyboardDisplay`), so each pairing method has a page: a passkey to type on
  a keyboard (with "3 of 6 typed" as BlueZ reports keypresses), a PIN for
  older devices (typed on the phone's keyboard), a six-digit code to compare
  for phones and computers, a yes or no for a device pairing to the phone
  while it is visible, and for an untrusted device asking to use a service
  ("audio", "calls", "input"...). Return answers yes, Esc no. A pairing the
  user accepts makes the device trusted. Calls to the agent from anyone but
  `bluetoothd`'s bus name are refused. With the app closed nothing answers,
  so pairing from another device needs the app open.
- Errors are put in words ("The device didn't answer: is it on and in
  range?", "Pairing failed: the codes didn't match, or the device said no").

**Kernel.** Devices of every kind need options the 6.12 build lacked:
arm64's `defconfig` turns `CONFIG_BT_LE` off (no LE at all: no BLE scan,
no LE keyboards, mice or tags), and `BT_RFCOMM` (HFP headsets, phones) and
`UHID` (BLE HID, HOGP) were not set. `titanpocket.config` now sets
`BT_LE`, `BT_RFCOMM` (+ `BT_RFCOMM_TTY`), `UHID` and `HIDRAW`; classic HID is
`BT_HIDP`, already a module. Kernel #136 is the first with them. The
modules `hidp`, `rfcomm` and `uhid` are installed under
`/lib/modules/6.12.115-titanpocket/kernel/` (`depmod` run); `bluetoothd`
loads them on demand. No game-controller drivers (the user's choice: no TV
out, a small screen); a controller that speaks plain HID still works through
`hid-generic`. `bnep` (Bluetooth networking) is not built.

**Audio** devices pair, but their audio profiles need PipeWire's BlueZ
plugin (`libspa-0.2-bluetooth`, which brings `liblc3-0` and
`libldacbt-abr2`); without it, Connect reports that there is no service on
the phone for them. `build-rootfs.sh` installs it, and it was installed on
the phone from apt on 2026-11-15 (0.3.65-3+deb12u1, the same version as
PipeWire). After WirePlumber restarted and Bluetooth came back up, BlueZ
logged 19 media endpoints and the adapter listed A2DP source and sink,
AVRCP and HFP (both roles) among its UUIDs; WirePlumber's logind check
passes because the desktop's session on seat0 is active. Restart
PipeWire, `pipewire-pulse` and WirePlumber together: restarting WirePlumber
alone left it logging "pending linkable(s) not activated" and no stream
(the desktop's own sounds included) was linked until the whole stack was
restarted.

**AAC.** Debian leaves PipeWire's AAC codec out (its encoder, fdk-aac, is
in non-free). `userspace/spa-aac/build.sh` builds it from source in the
rootfs tree: fdk-aac 2.0.2 (`fdk-aac_2.0.2.orig.tar.gz`) compiled as a
static, position-independent library, linked into
`libspa-codec-bluez5-aac.so` from PipeWire 0.3.65's own source
(`pipewire_0.3.65.orig.tar.bz2`; Debian's patches do not touch the
Bluetooth codecs), both from deb.debian.org and unpacked in `out/aac-src/`.
The result needs only libc and exports only `spa_handle_factory_enum`.
`build-rootfs.sh` installs it; on the phone it was copied into
`spa-0.2/bluez5/` on 2026-11-15. After the audio stack restarted, BlueZ
listed an AAC endpoint next to SBC, and a connected headset that offers AAC
picks it on its own (it is the highest-priority codec the AirPods share
with the phone).

A pair of AirPods Pro (3rd generation) paired through the app, came up
connected and trusted, and appeared as their own sink (the default sink
stayed the loudspeaker). Over SBC (48 kHz joint stereo, bitpool 53), two
440 Hz tones at 25 % sink volume (AVRCP volume 32/127), at −22 and −6 dBFS,
were not heard, although btmon showed AVDTP Start accepted and every media
packet completed; the cause was not found. Over AAC (LC, 48 kHz stereo,
VBR up to 256 kb/s), the same −6 dBFS tone at the same volume was heard by
the user. HFP's call audio
would also need the SCO path (BT CVSD) wired into PipeWire, not yet looked
at; WirePlumber logs `AT+NREC=0` arriving with no modem behind it.

**Power.** While the adapter is powered (BlueZ's `AutoEnable`), the
connectivity chip wakes each deep sleep within about 100 ms; `titan-powerkey`
switches Bluetooth off for its own screen-off sleeps. The app itself only
wakes while a scan or the visible countdown runs.

**Tested** headless against a stand-in `bluetoothd`
(`tests/mock_bluez.py`: GDBus on a private bus, two paired devices, four that
appear on a scan, each pairing a different way through the app's agent),
driven by titan-comp's script with keys and taps (`out/.bluetooth-test.sh`,
frames in `out/bluetooth/`): the lists, a scan, a keyboard paired by
displayed passkey, a phone by comparison (Return), an old headset by PIN
`0000` typed on the keyboard, an incoming pairing accepted and one refused,
Trusted set after each, visible with its countdown, Forget's question, the
phone renamed by typing over its name and Return (the mock logged `Alias`
set on `hci0` and the status line followed), a paired device renamed from
its page (its page and title followed). Five
unit tests (property parsing, the object tree and its signals, ordering,
words) run in the rootfs tree from `build.sh`.

**On the phone** (2026-11-15, kernel #136, BlueZ 5.66): the adapter reports
`le` among its current settings; a 15 s discovery found 34 devices, most of
them LE with random addresses; `Discoverable` (with `DiscoverableTimeout`)
switched on and off; `Pairable` is off until the app makes the phone
visible. The app started on the phone's screen and registered its agent
without errors, and its tile is on Home. The user paired and connected a
pair of AirPods through the app (see Audio above). The name page was
installed on 2026-11-16 (over Wi-Fi) and opened on the screen. **Not yet
checked on the phone:** renaming by touch, and a touch test of the other
pages beyond pairing.

Headless, two glass buttons side by side on the question page drew the
right-hand one without its glass (the label only); the page stacks its
buttons full width instead. Whether that happens on the phone's GPU is
unknown.


**Staying off** (fixed 2026-11-16):
- **What happened.** Switched off, Bluetooth came back on by itself.
  `bluetooth.service` stopped, and 60 ms later it started again. The D-Bus
  daemon logged `Activating via systemd: service name='org.bluez' ...
  requested by ... comm="/usr/bin/wireplumber"`.
- **Why.** WirePlumber's Bluetooth monitor (since Bluetooth audio) asks for
  `org.bluez` as soon as bluetoothd exits. D-Bus activation, through the
  `dbus-org.bluez.service` alias that enabling `bluetooth.service` makes,
  started it again.
- **The fix.** On and off (quick settings, this app) start and stop the
  services by name and don't need activation, so the alias is masked
  (`/etc/systemd/system/dbus-org.bluez.service` → `/dev/null`, by
  `build-rootfs.sh` too).
- **Checked on the phone.** Off, WirePlumber's two attempts were refused
  ("Unit dbus-org.bluez.service is masked") and it didn't try again. Both
  services stayed inactive for 30 s. On started both and powered `hci0`.

### Time zone: `titan-timezone`

Searchable list of every zone (city, region, current UTC offset). A tap
points `/etc/localtime` at the zone (atomic symlink swap) and writes
`/etc/timezone`, which is what `timedatectl set-timezone` does, but without
systemd-timedated/D-Bus. The panel clock notices the new file within a
minute (glibc only rereads `/etc/localtime` when `$TZ` changes, so the shell
alternates `TZ` between two spellings of the same file). Clock sync is
systemd-timesyncd.

### Display: `titan-wallpaper`

In the dock as **Display**: screen brightness on top, the wallpaper below.
A **Home | Lock screen** choice over the wallpapers picks which one a tap
sets; for the lock screen there's also **Same as Home** (2026-10-28, see
the lock screen's "Its own wallpaper").

**Brightness:** a slider (1-100 %) applied live through `titan-brightness`;
it follows changes made elsewhere (brightness shortcuts, the CLI).

```sh
titan-brightness              # the level, 1-100 %
titan-brightness set 60
titan-brightness up|down [N]  # step, default 10 (also Input shortcut actions)
titan-brightness apply        # re-apply the saved level
```

The level is kept in `/var/lib/titan-display/brightness` and applied by
`titan-powerkey` at start and every time the screen comes back on. The
hardware: `/sys/class/leds/lcd-backlight` is MediaTek's LED class in
`CUST_BLS_PWM` mode, which calls `disp_bls_set_backlight()` (a real
function, unlike `button-backlight`'s GPIO mode): 0-255 becomes the 10-bit
high time of DISP_PWM0 (`0x1100e000`, `CON_1[28:16]`, period 1023), which
dims the MT6370 backlight driver (`mt6370_pmu_bled` stays at 255). On this
board **the PWM is inverted**: a longer high time is darker, 255 is black,
1 is brightest. The bootloader leaves ~12 % duty (lcd 31), the normal
brightness. `titan-brightness` maps the level onto luminance with gamma 1.8
and a 3 % floor, clamps the LED value to 1-250 (never black, never PWM-off),
and reads `CON_1` back through `/dev/mem` and retries, because one write was
seen not to reach the hardware. That check can't see the PWM being *powered off*: at a
blank the display driver turns the backlight PWM off while `CON_1` keeps its
value, and a write of the cached value is skipped, so after an unblank
titan-powerkey first steps the LED value away
([power.md](power.md#power-button-titan-powerkey)).

**Wallpaper:** first the Home screen's own three, Aurora, Lagoon and Dusk,
drawn like the shell draws them. A tap writes `home-wallpaper=aurora`
(lagoon, dusk). Then a grid of the images in `/usr/local/share/backgrounds` (five generated
gradients, `userspace/debian/wallpapers/gen-wallpapers.py`),
`/usr/share/backgrounds`, `/usr/share/wallpapers`, `~/Pictures`, Weston's
own two, and six solid colors. A tap on one of those writes the `[shell]` background keys
(tile for small images, scale-crop for photos) and `home-wallpaper=image`.
Either way it sends `SIGUSR1` to `weston-desktop-shell`, which rereads its
config and redraws the background and the Home screen (wallpaper, water and
all) without restarting. With `home-wallpaper=image` and no image, Home
uses `background-color`.

### Input: `titan-input`

Keyboard settings, in the app drawer. Everything goes into
`/var/lib/titan-input/input.ini`, which the compositor and `titan-kbd` read:

| Tab | Settings | Applied by |
|---|---|---|
| Keyboard | repeat delay (150-1000 ms), repeat rate (0 = off, up to 60/s) | the compositor, live (see below) |
| Backlight | light the keys while typing on/off, brightness 1-16, turn off after 1-30 s or stay on while the screen is on | `titan-kbd`, at once (inotify); a change lights the keys to show it |
| Shortcuts | **Record keys**: hold one or more modifiers (Alt, Sym, Shift, Fn) and press a key; then pick an app from the dock/drawer, an action (open the app drawer, toggle the keyboard backlight, brightness up/down) or a custom command | the compositor, live |

```ini
[keyboard]
repeat-rate=40
repeat-delay=400

[backlight]
enabled=true
brightness=10
timeout=5

[shortcut]            ; one section per shortcut
label=Alt + T
action=Open Terminal
key=20                ; evdev codes
modifiers=100
command=/usr/bin/foot
```

**Shortcuts are matched on raw keys**, because this keyboard's modifiers
mostly aren't XKB modifiers: Alt is the level-3 symbol switch, Sym is
Control in the layout (`KEY_COMPOSE` on the raw key), and Fn is F13. There is no Ctrl key. Our Weston adds
`weston_compositor_add_key_combo_binding()` (`libweston/bindings.c`): a
binding fires when exactly its modifier keys plus its key are down, and like
any key binding it swallows the key, so Alt+T runs the shortcut instead of
typing "(". The desktop-shell plugin loads the `[shortcut]` sections at
start and on the `reload_config` request (desktop-shell protocol v4), which
the shell client sends when it gets `SIGUSR1`; the panel sends that signal.
Commands run through `/bin/sh -c` in their own session.

**Repeat rate:** Weston only reads `[keyboard]` at start. `reload_config`
sets the compositor's repeat values and sends `wl_keyboard.repeat_info` to
every connected client, so GTK apps and foot pick it up at once. Without an
`input.ini`, weston.ini's `[keyboard]` values apply.

Signal the shell with an **anchored** pattern:
`pkill -USR1 -f '^/usr/local/libexec/weston-desktop-shell'`. An unanchored
`pkill -f libexec/weston-desktop-shell` also matches any shell whose own
command line contains the name (an SSH command, the `sh -c` running a
shortcut) and kills it.

### Keyboard backlight: `titan-kbd`

`titan-kbd daemon` (`titan-kbd.service`, Rust, static) lights the keys while
typing: any key on a keyboard (an input device with letter keys) lights them
at the set brightness, and they go dark `timeout` seconds after the last key
(timeout 0: on whenever the screen is on). While the screen is off they stay
dark: `titan-powerkey` creates `/run/titan/screen.off` when it blanks the
panel. Hardware: [drivers/aw9523-keyboard.md](drivers/aw9523-keyboard.md#backlight).

```sh
titan-kbd status          # settings
titan-kbd toggle|on|off   # the feature (edits input.ini; the daemon follows)
titan-kbd level 1..16     # light for 3 s at that level (daemon stopped)
```

### Photos: `titan-gallery`

A photo gallery, **Photos** in the app drawer.

- **Grid:** every JPEG/PNG under `~/Pictures` (the Camera app saves into
  `~/Pictures/Camera`) and `~/Documents/Received` (AirDrop), newest first. It is the design's photo frame:
  - four 177 px square thumbnails per row, 3 px apart, edge to edge on
    near-black;
  - a glass header floating over the grid: back, "Photos", and what's shown
    with its count;
  - a floating segmented filter at the bottom: **All**, **Camera** (the
    Camera folder) and **With QR** (photos the QR scan found codes in);
  - the grid scrolls under both.
  - Thumbnails are made on a worker thread and cached as PNGs in
    `~/.cache/titan-gallery`, keyed by path, mtime and size.
  - A rescan (a delete, a new photo) updates the grid in place: tiles of
    photos that went are taken out, new ones are inserted where they
    belong, and the rest aren't touched (no reflow, the scroll position
    kept).
    - It used to empty the grid and add every tile back. A flow box child
      that is taken out is destroyed, and in GTK 3 that destroys the tile
      inside it. After a delete from the viewer, the photos disappeared.
  - A rescan starts a new generation, and the old thumbnail worker stops.
    Tiles still waiting for a thumbnail are queued again.
  - File monitors on each folder pick up new and deleted photos, including
    ones the Camera app takes while the gallery is open.
- **Selecting:** hold a photo (a long press; the phone ticks), or tap
  **Select** in the header.
  - Every photo gets a ring; picked ones get a white check and dim.
  - Taps pick and unpick. The header says "N selected", with **All** (or
    **None** once all the shown photos are picked) and a red trash
    button.
  - Delete asks once for all of them and moves them to the trash.
  - Back or Escape ends selecting; Delete on the keyboard deletes.
  - The hold is a `Gtk.GestureLongPress` on the grid. It claims the touch,
    so the flow box doesn't also open the photo.
- **Viewer:** tap a thumbnail.
  - The photo fits the window, with its EXIF orientation applied.
  - Swipe or ◀/▶ go to the previous/next photo.
  - Pinch or double-tap zooms (2×, 4×, back to fit), keeping the tapped
    point in place; when zoomed, drag pans.
  - ⓘ shows the size, file size, date and folder.
  - The trash button asks first, then moves the photo to the freedesktop
    trash (`~/.local/share/Trash`). It is not erased.
- **QR codes:**
  - A background thread (low priority) scans every photo once, newest
    first; the photo being viewed jumps the queue.
  - Decoders, QR only: zxing-cpp (`python3-zxing-cpp`) at full
    resolution, then libzbar (ctypes) at 2000 px on the long side if that
    found nothing. About 0.25 s per 4 MP photo and 1.1 s per 16 MP one,
    mostly JPEG decoding.
  - Results are cached in `~/.cache/titan-gallery/qr.json` (path and
    mtime).
  - Grid tiles of photos with a code get a yellow "QR" badge; the viewer
    shows each code as a chip, as in the Camera app (kind and contents;
    Copy, and Open for web links, which opens only on a tap). Since
    2026-11-30 (the Rust app) a chip also has **NFC**: it opens the NFC
    app sharing the code for a minute as a tag another phone reads
    (`titan-nfc-gui --share-qr`; [nfc.md](nfc.md), "The apps"): links,
    `mailto:`, `tel:`, `sms:` and `geo:` as a URI record, a contact as a
    vCard, anything else (a Wi-Fi code too) as text.
  - Limits: the label QR in two out-of-focus or curved bottle photos
    didn't decode with either library, nor after cropping, sharpening or
    flattening the bottle's curve. A sharp, flat code does (a 370 px code
    in a 4000×3000 test photo: 0.4 s).
- **Finger-sized controls** (2026-11-23): the viewer's toolbar buttons are
  68 px circles (56 before) with 28 px icons (the shared button draws 22),
  16 px apart; the header's back droplet, Select, All/None, Share and Delete
  are 52 px (the shared header's 46); the picking ring is 34 px (26); the QR
  chips' Copy and Open 50 px (42). Photos only: a `BigButton` subclass and a
  replaced back droplet, so other apps keep the design's sizes. Checked in
  headless renders (grid, picking, viewer); not touch-tested.
- `titan-gallery PATH` opens the viewer on that photo.
- Keys: ←/→ previous/next, Esc/Backspace back to the grid (Esc on the grid
  closes), Delete delete, I info, +/− zoom.
- **Share** (the viewer's share button, or Share while picking photos) opens
  the share sheet, `titan-share`, with them; AirDrop is its first target.
- **Delete** moves photos to the trash. On the SD card (where `~/Pictures`
  is) that's the card's own `.Trash-0`: GIO refuses to trash on the
  `~/Pictures` bind mount ("Trashing on system internal mounts is not
  supported"), so the app finds the same file through `/media/sdcard` in
  `/proc/self/mountinfo` and trashes it there. Nothing empties the trash yet.

### Maze: `titan-maze`

Tilt the phone to roll a drop of water through a maze; a test of the motion
sensors as much as a game (**Maze**, key A on Home).
- **Tilt:** a complementary filter. The gyro turns the gravity vector at
  ~93 Hz, the accelerometer pulls it back (2 % per reading, ~1 s), so the drop
  answers a turn at once and still settles level. The gyro's first 0.6 s and
  its offset are dropped (`titan_sensors.GyroBias`); without the gyro the
  accelerometer alone (25 % per reading).
- **Physics:** in cell units: downhill gravity × 420 px/s² per m/s², rolling
  loss 0.7/s, capsule walls (ball 0.29 cells, walls 0.14), bounce 0.38,
  sub-steps so it never tunnels. A hard knock squashes the drop and buzzes
  the vibration motor (25–40 ms).
- **Levels:** a recursive-backtracker maze, 7 columns + 2 per level (cells at
  least 34 px); the goal is the cell farthest from the start. From level 3,
  holes off the solution path (dead ends first) send the drop back.
- **Level** takes the way the phone is held as flat; **Sensors** shows each
  sensor's rate, the gyro's rates and offset, and the tilt fused and from
  the accelerometer alone. Arrows/WASD tilt too; R, N, L, H.
- Paused (sensors off) while the window isn't active or the screen is off.
  Best times: `~/.local/share/titan-maze/best.json`.

### Compass: `titan-compass`

A compass with the GPS beside it (**Compass**, key O).
- **Heading:** tilt-compensated (Android's getRotationMatrix: east = field ×
  gravity, north = gravity × east). The top edge's direction while it's
  fairly flat, the camera's when upright (55–125° of tilt, with hysteresis;
  face down is the top edge again).
- **Magnetometer:** calibration state, field strength (red outside 20–70
  µT: a magnet or steel nearby), rates. **Calibrate** gathers readings again:
  turn the phone through a figure eight until it says Good
  (`titan_sensors.MagCal`).
- **Disturbance check:** the field's total and dip, and its horizontal part.
  Earth's horizontal field is 12 µT or more outside the polar regions; less
  (or a total outside 20–70 µT) means a magnet or steel next to the phone,
  and the dial dims. Found on 2026-10-19: lying on its usual spot on the desk,
  the horizontal field fell to ~5 µT within a second of setting the phone
  down (the vertical stayed ~43 µT), and the heading there was noise (349°
  for a real 218°). Turned in the hand it read 20 µT horizontal, 65° dip, and
  its heading tracked the gyro.
- A bubble level in the middle of the dial.
- **True north** is the default once the declination is known: gpsd's
  `magvar` (3.22 computes it from its World Magnetic Model) with a fix, else
  the last fix's, kept in `~/.local/share/titan-sensors/declination.json`.
- **GPS** switches the receiver (`titan-location`, as the Location app does)
  and shows gpsd's fix, position, altitude, speed and course. With a fix
  gpsd also gives the declination; tap the dial to switch between true and
  magnetic north.

### Maps: `titan-maps`

A map with the phone on it (**Maps**, added 2026-10-30).
- **The map:** OpenStreetMap's raster tiles, edge to edge under the floating
  header (dark glass here, so its text reads over the map). Each tile is a
  texture drawn by the GPU at whole-pixel edges (no seams); zoom 2-19, in
  between the nearest level's tiles are scaled. A tile not there yet is
  stood in for by a coarser one stretched (from memory, or read from the
  disk cache; never fetched for that); with none, the land colour and a
  faint grid. A scale bar bottom left; the attribution bottom right.
- **Position:** gpsd's fix (`titan-gnss-open` feeds it) as a blue dot, its
  accuracy (`eph`, else the larger of `epx`/`epy`) as a circle and as
  "±N m" in the readout. No fix for 10 s, or the GPS off: the dot greys
  and the readout says how old the last fix is. **GPS** in the header
  switches the receiver (`titan-location`, as Location and Compass do; off
  by default). With `titan-gnss-open` gpsd's `eph` comes from the HDOP the
  daemon sends (the fix's satellite geometry), so the circle shows gpsd's
  estimate, not a measured error.
- **Heading:** a cone from the dot, where the phone points:
  `titan_sensors.Heading`, the compass's tilt-compensated heading (the top
  edge flat, the camera upright), to true north with gpsd's `magvar` or the
  compass's saved declination. 50° wide when the magnetometer is calibrated,
  90° when not; dimmed when the field says a magnet or steel is near (the
  readout then says so). The sensors run only while the window is active
  and the screen on (`tilt=False`: the app reads the accelerometer itself).
- **Calibration is checked, not trusted** (2026-10-30): `Heading.quality()`
  is 0 when the dip (the field's angle to gravity) wanders by more than 8°
  (sd) across three or more orientations held still, and 1 when the
  corrected field is more than 12 % stronger or weaker than the saved fit
  (good again under 8 %); the cone is then 90° wide with "calibrate in
  Compass". Found that day: pointing north the cone showed ~305° true. The
  saved fit (2026-10-18) was 15 µT off what the figure eights gave, the
  hub's own calibration (status 3) left ~6-8 µT, and quality said 3 all
  along. Held north, east, south, north (by hand, top edge flat, the hub
  calibrated) it read 298°, 12°, 97°, 297° true: clockwise and repeatable,
  but 60-80° low throughout, and the dip went 50°, 54°, 70°, 50° (it
  should stay put); a fresh fit from the figure eights didn't change that
  (291°, 6°, 102°, 291°). An axis mix-up between the magnetometer and the
  accelerometer was ruled out (of all 48 axis mappings the one used keeps
  the dip steadiest). Not settled: how good the reference north was, and
  whether something on or near the phone bends the field.
- **Touch:** drag pans; pinch zooms about the fingers (and pans with them);
  a double tap zooms in there; **+**, **−** and the target button on the
  right. The target goes back to the fix and follows it (lit while it
  does); a pan or pinch stops following. Keys: `+`/`-`, arrows, `C`
  (centre), `G` (GPS); a mouse wheel zooms.
- **Tiles and the OSM tile policy:** only tiles on screen are requested,
  nearest the middle first; tiles scrolled past are dropped from the queue
  (no prefetch, no bulk download); two connections at most, kept alive;
  `User-Agent: titan-maps/1.0 (...)`. A tile is cached in
  `~/.cache/titan-maps/tiles/z/x/y.png` (its `ETag`/`Last-Modified` and
  expiry beside it in `y.json`) for the server's `max-age`/`Expires`, at
  least 7 days; after that it is shown while it is revalidated with
  `If-None-Match`/`If-Modified-Since`. The cache is kept under 300 MB
  (least recently used out, at start). 404: not asked again this run;
  403/429: no requests for 5 minutes (logged on stderr); a network error:
  20 s; 5xx: 30 s; the readout says "Offline: cached map only" meanwhile.
- **Settings:** `~/.config/titan-maps.json` may set `tile_url` (any
  `{z}/{x}/{y}` raster server), `user_agent` (worth adding a contact to,
  as the policy asks) and `attribution`.
- **State:** the view and the last fix in
  `~/.local/share/titan-maps/state.json` (mode 600), so it opens where it
  was. That file and the tile cache locate the phone: never copy them
  off it.
- **Tested** (2026-10-30, over SSH, screen off: the window's own scene
  rendered with `TITAN_WATER_SHOT`): tiles fetched and cached (16 for one
  view), a simulated fix and heading at a public place drawn with circle,
  cone and readout, coarse tiles standing in with the tile server
  unreachable, "Offline" on a refused connection. gpsd to the app: NMEA
  for a public place sent to gpsd's UDP input gave a 3D fix with `eph` 19 m
  (HDOP 1.0), shown as ±19 m. A live fix wasn't had: indoors at night
  `titan-gnss-open` got no answer to its first session and no fix in 208 s
  of the second, and the app said "Searching for satellites…" throughout.
  `titan_sensors.Heading` read 44 headings in 2.5 s (calibrated, on the
  desk: disturbed, as above). Touch gestures and the fly-to-fix animation
  not yet tried on the screen (with it off GTK draws no frames).
- On Home it is a design tile (green to teal, a folded map) after Compass,
  key G (M, A, P and S are taken); the drawer and dock use `maps.png`, from
  `userspace/debian/icons/gen-icons.py`.

### Recorder: `titan-recorder`

A voice recorder (**Recorder**, key V): the main microphone into AAC
`.m4a` (48 kHz mono, 96 kbit/s, ~0.7 MB a minute) on the microSD card,
`/media/sdcard/Recordings/Recording_<date>_<time>.m4a`; the computer sees
them there when the card is lent as a USB drive. A record button, a timer,
a level strip (the last 6 s of peaks, dB scale, red when clipping) and the
recordings with play (GStreamer `playbin` → `pulsesink`) and delete.
- `titan-mic on main 30` before, `titan-mic off` after; `arecord` reads ALSA
  device 1 and the left channel goes to GStreamer: `appsrc` → `voaacenc` →
  `mp4mux`.
- While recording it is a hidden fragmented MP4 (`.<name>.part`, a fragment
  a second, playable however it ends); stopping remuxes it without
  re-encoding into an ordinary `.m4a` (a 4 s test: 50 KB, 3.97 s). A
  `.part` left by a crash is finished the next time the app starts.
  (`reserved-max-duration` instead padded a 4 s file to 15.9 MB, and
  `first-moov-then-finalise` left the duration at the first fragment.)
- No recording while the card is lent to a computer.

### Battery: `titan-battery-gui`

**Battery** (Settings page, key B):
- **Now:** the percentage and state (charging, full, held at the limit, on
  battery) from the OZ8806, current, voltage, temperature, and an estimate:
  time to full (or to the limit) from the charging current, or time left
  from the drain rate.
- **Graph:** the level over the last 24 h or 7 days from titan-charge's log
  (`/var/log/titan-charge/*.csv`), a step line (the percentage holds until it
  changes), with two rows under it as Android draws them: when it was
  charging and when the screen was on. Below it the average drain on battery
  over the last 12 h. Nothing is logged while the phone sleeps, so a drop
  during sleep appears at the next wake.
- **Charge limit:** 80, 85, 90, 95 % or off; it runs `titan-charge limit N`
  ([power.md](power.md#charging)).

### USB drive: `titan-storage-gui`

**USB drive** (Settings page, key U) lends the microSD card, where Pictures
lives, to the computer the phone is plugged into: a switch and the state
from `titan-usb-storage` (`/usr/local/sbin`, `titan-usb-storage.service`),
which does the work.
- **On the phone** the card is mounted at `/media/sdcard` (vfat, `utf8,flush`,
  `time_offset` = the zone's UTC offset: FAT keeps local time, as computers
  write it) and its `Pictures` and `Documents` folders are bound on
  `~/Pictures` and `~/Documents` (Documents since 2026-11-16: AirDrop's
  `Received` folder is there).
- **The gadget** always has a mass-storage function (`mass_storage.usb0`, a
  removable LUN, inquiry "Unihertz Titan Pocket SD") next to ACM and NCM.
  It is empty while the phone has the card, so sharing needs no re-plug; the
  service adds it at boot, rebinding the UDC once.
- **Switched on** with a computer connected (UDC state `configured`): the
  phone unmounts the card (refused if something keeps it busy) and puts
  `/dev/mmcblk0` in the LUN. macOS mounts it as **TITAN**.
- **It comes back** when the computer ejects it (the LUN's file goes empty),
  the cable comes out (`not attached` for 1.5 s) or the switch goes off:
  `fsck.vfat -a`, mount, and whatever was saved into the bare `~/Pictures`
  or `~/Documents` meanwhile (photos, screenshots, received files) is moved
  onto the card (a name taken gets
  " (n)"). The first start moved the old `~/Pictures` the same way (backup:
  `/root/Pictures-backup-20261018.tar`).
- **Switching off while the computer has it locked:** this kernel has no
  `forced_eject`, but any USB reset clears the lock, so the UDC is unbound
  and bound again (serial and network over USB drop for a second). Eject on
  the computer first.
- Gotcha: an empty write never reaches a sysfs/configfs store (Python writes
  no bytes), so clearing the UDC or the LUN's file takes `"\n"`.
- `titan-usb-storage on|off|status` from a shell; the state is
  `/run/titan-usb-storage/state` (JSON). Sharing is off at every boot.

### Chromium: `titan-chromium`

Debian's Chromium (154) on native Wayland. Chromium refuses to run as root
with its sandbox, and a browser shouldn't run as root without one, so
`titan-chromium` runs it as the **`browser`** system user:
- no password, home `/var/lib/browser`, groups `video` + `render` for the
  GPU;
- ACLs give it access to just the session's Wayland socket;
- it gets its own `XDG_RUNTIME_DIR`.

This kernel has no user namespaces (`CONFIG_USER_NS`), so Chromium uses its
setuid sandbox (`chromium-sandbox`).

**Audio** goes to the session's PipeWire through its PulseAudio socket.
`titan-chromium` bind-mounts `/run/user/0/pulse/native` onto
`/run/titan-browser-pulse/native`: the directory is `root:browser`, mode 0750,
and `PULSE_SERVER` points there. It used to set an ACL on
`/run/user/0/pulse` instead. That ACL didn't last, because every libpulse
client run as root (`pactl` from the volume keys, the Sound app) chmods the
directory back to 0700 (`pa_make_secure_dir`), and that empties the ACL mask.
Chromium's next stream then failed to connect: the media element went on
"playing" with no audio output stream (seen 2026-11-15 after
`titan-powerkey` began calling `pactl` for Bluetooth volume). The mount is
redone at each start, so it follows a restarted pipewire-pulse.
`titan-thunderbird` still uses the ACL.

**Look.** Chromium draws its own window (tab strip, toolbar), not with GTK,
so the TitanWater theme can't reach it. The design comes in as a **Chromium
theme**: an unpacked extension of images and colours in
`/usr/local/share/titan/chromium-theme`. It gives:
- the Aurora wallpaper behind the tabs (under a light dark-glass tint) and
  on the new tab page;
- glassy blue toolbars, a dark omnibox, white text, yellow links.

The images come from `userspace/debian/wallpapers/gen-chromium-theme.py`.

`titan-chromium` loads it with `--load-extension` (Debian's unbranded
Chromium still allows that). It loads from a copy in the browser user's home
(`~/.titan/chromium-theme`), refreshed when the system copy is newer, because
Chromium writes its `Cached Theme.pak` into an unpacked theme's directory.
**Flicker.** `titan-chromium` sets `PAN_MESA_DEBUG=noafbc`. With Mesa 22.3.6's Panfrost and default settings, Chromium's window
flickered and the rest of the screen did not. Tried one at a time, judged by eye on the phone (2026-11-04): GPU compositing off stopped it, GPU
rasterization off did not, AFBC off stopped it with the GPU left fully on. The kernel logged no Panfrost faults. Why AFBC flickers is not known. The cost in memory bandwidth or
battery has not been measured.

**Stale frames: GPU compositing off** (2026-11-16). Under titan-comp, Chromium 156 with GPU
compositing shows old frames: a page scrolling by script (rows 37 px every 50 ms) stood on the
same rows for seconds at a time, then jumped ahead. How it was measured:
- titan-comp read back the frame it had just drawn (`grab=`, below) every 0.4 s, on the display
  and nested: GPU compositing showed rows 47 to 52 for 2.4 s, then row 90; software compositing
  (`--disable-gpu-compositing`) moved steadily, rows 70 to 107 over the same 3.2 s.
- Drawing every frame whole (`TITAN_COMP_FULL_REDRAW=1`) changed nothing, so titan-comp's
  partial redraws weren't the cause.
- With linear buffers (`TITAN_COMP_DMABUF_MODS=linear`), titan-comp hashed each committed buffer's
  pixels through the CPU (`TITAN_COMP_TRACE_BUFFERS=1`). Chromium commits its three buffers in
  turn at the page's 20 Hz, but their contents changed only in bursts about every 4.45 s: in 20 s,
  about 400 commits held 21 different images. With software compositing every commit was new.
  The buffers are stale before titan-comp reads them.
- Not the cause, tried one at a time: AFBC (the buffers were ARM's 16x16 u-interleaved, then
  linear), Panfrost's `nocrc` and `sync` in Chromium, `sync` in titan-comp, `--use-angle=gles`,
  `--use-gl=egl` (worse: 3 images), `--use-cmd-decoder=validating`,
  `--use_virtualized_gl_contexts`, and titan-comp offering wp_viewporter and wp_presentation.
  Chromium's GPU process was idle in those seconds (all threads in futex or epoll waits), and the
  kernel logged no GPU faults. Mesa 22.3's Panfrost EGL has no `EGL_ANDROID_native_fence_sync`.

So the fault lies between Chromium and Mesa 22.3's Panfrost, not in titan-comp. `titan-chromium`
now passes `--disable-gpu-compositing`; rasterizing and compositing then run on the CPU (the A73s).
A newer Mesa is the likely real fix and hasn't been tried.

Chromium runs maximized with its touch UI. Its tab strip keeps its own
window buttons; closing the last window brings Home back. Home's Web tile now opens the
browser built around it, `titan-web` (Chromium in kiosk mode under a titan-ui bar, put together
by titan-comp's pages, below); `titan-chromium` stays for "Open in Chromium" and Music's sign-in.

### Calendar: `titan-calendar` (2026-11-12)

A calendar in Rust on `titan-ui` (`userspace/titan-calendar`, built by its
`build.sh` into `out/titan-calendar`) that syncs with **Google Calendar**
through the Calendar API v3 and with **CalDAV** servers (iCloud, Fastmail,
Nextcloud, Radicale, ...) since 2026-11-16. Its accounts are the Accounts
app's (see "Accounts" below). Home's tile is **Calendar** (Y).

- **The month** is a grid of the six weeks around it: today ringed in the
  water's blue, the chosen day lit, a dot per event (four at most) in its
  calendar's colour. Under it, the chosen day's events: all-day ones first, then
  by start, each with its time ("From 22:40" and "Until 06:15" for the two days
  of an overnight one), title, place, and "Repeats" for an occurrence of a
  repeating event. A tap picks a day, a sideways swipe on the grid turns the
  month. Keys: arrows a day or a week, Page Up/Down a month, T today, N a new
  event, Return the day's first event, A the account page, R sync now.
- **An event** opens in a form: title, calendar (new events: a button that
  cycles through the calendars you can write to), all day, start and end (dates
  as `YYYY-MM-DD`, times as `HH:MM`; `9`, `930` and `9.30` work too), how it
  repeats (new events: once, daily, weekly, monthly, yearly, sent as an
  `RRULE`), place and notes; Save, and Delete (asked first). A change to an
  occurrence of a repeating event changes that occurrence only (Google keeps it
  as an exception to the series). Events in read-only calendars open read only.
- **Offline first.** The phone keeps a copy of the calendars
  (`~/.local/share/titan-calendar/store.json`, mode 0600). A change applies to
  it at once and is queued; a sync sends the queue in order, then fetches the
  calendar list and each calendar's events from a year back to two years ahead
  (`singleEvents=true`: Google expands repeating events into occurrences), and
  puts the changes still waiting back on top. A change Google refuses (a 4xx) is
  dropped and named in the header; no answer (offline) keeps the queue. An
  event added offline then changed or deleted before it is sent folds into its
  insert; one changed while its insert is being sent waits for Google's id.
  Syncs run when the app opens, every 15 minutes while it is open, 1.5 s after
  a change, and on request. The header's subtitle says how it went ("Synced
  14:02 · 1 change waiting", "Offline").
- **Accounts** (2026-11-16): every account with Calendar turned on in the
  Accounts app, side by side. A calendar's id is its account's and the
  server's (`ACCOUNT|ID`), so the copy holds several. Changes wait per
  account: one that's offline, or whose sign-in is refused, keeps its own and
  the others are sent. Google's come from the API with the shared token
  (refreshed when it runs out, and once more when Google refuses it; refused
  again: "sign in again (Accounts)"). The account page lists each account's
  calendars to show or hide, "Account settings" (the Accounts app on that
  account), Sync now and Add account. The app reads the accounts again when
  it's next in front. The first time, Calendar's own Google sign-in from
  before is brought into the Accounts app, and the calendars kept under it
  become that account's.
- **CalDAV** (`src/caldav.rs`, titan-account's `dav` and `ical`): discovery
  from the account's address (its current-user-principal, else
  `/.well-known/caldav`; then the calendar-home-set and the calendars there
  holding events), then a calendar-query for the window. Repeating events are
  expanded on the phone (FREQ daily to yearly, INTERVAL, COUNT, UNTIL, BYDAY,
  BYMONTHDAY, BYMONTH; EXDATE; a moved or changed occurrence is the series'
  exception), not by the server: Radicale 3.2.3's expansion gives every
  occurrence the series' first start and drops a moved one. Writes: a new
  event is a PUT with If-None-Match (a weekly one keeps its zone's wall time,
  a one-off goes as UTC); a change GETs the object and PUTs it back with
  If-Match its ETag (a server that changed meanwhile refuses with 412: the
  change is dropped and named); a change to one occurrence adds or changes
  its exception (RECURRENCE-ID); deleting one occurrence adds an EXDATE.

**Tested** (before 2026-11-16, Google only): unit tests, run in the rootfs
tree by `build.sh`, among them the token asked for again on refusal, paging, sending a queue in order with an insert's new id
used by the change after it, a refused change dropped, offline keeping the
queue, and the store's folding and re-applying. Headless with demo data
(`TITAN_CALENDAR_FAKE=1`, `TITAN_CALENDAR_TODAY=2026-11-12`, everything in
`TITAN_CALENDAR_DIR`; `out/.calendar-test.sh`, frames in `out/calendar/`), by
keys: the month, an occurrence's form, a new event typed and saved onto the
next day, the account page, the next month, and a read-only holiday. Not yet
tried against a real Google account.

**Tested with CalDAV** (2026-11-16): 23 unit tests (`build.sh`), among them a
weekly series expanded here with an EXDATE and a moved occurrence across a
time zone, occurrences a server sent expanded, a new event's text (zone kept
for a repeating one), an occurrence changed into an exception and changed
again, one deleted into an EXDATE, a single event's change; the sync sending
each account's changes in order while another is offline; accounts side by
side in the store (the old unqualified calendars brought under the Google
account, an account removed). Headless against Radicale (`out/.mail-test.sh`
with `APP=titan-calendar`, frames in `out/cal/`): the month from Radicale (a
standup Mondays, Wednesdays and Fridays, one Wednesday taken out, one Friday
moved), the account page, a new event saved (PUT, on the server after), an
occurrence's title changed (an exception with that RECURRENCE-ID on the
server). Since then in daily use on the phone with real accounts.

### Music: `titan-music` (2026-11-15)

**Apple Music** in Rust on `titan-ui` (`userspace/titan-music`, built by its
`build.sh` into `out/titan-music`). Home's tile is **Music** (Q). Playback
goes to the default PipeWire sink, AirPods (AAC) included.

**Why a browser plays it.** Every full-length Apple Music stream is
encrypted. Off Apple's platforms the decryptor is Widevine, and Widevine is
a closed binary. MusicKit JS (Apple's web SDK) is the only player Apple
offers outside its apps, and it needs that CDM in the browser. WebKitGTK has
no Widevine. A MusicKit developer token, from a paid Apple Developer account,
doesn't change this. It is the one binary in the music path:
- The CDM is `WidevineCdm/` from Google's Chrome 157 arm64 package
  (`google-chrome-stable_157.0.8103.78-1_arm64.deb`, checked against the
  repository's SHA-256). Only that folder is copied, into
  `/usr/lib/chromium/WidevineCdm`, version 4.10.3112.0 (`linux_arm64`).
  Chrome itself isn't installed, and the image doesn't carry the CDM. On
  the read-only Debian 13 image the player uses a copy in
  `/var/lib/widevine/WidevineCdm` (kept across image updates) when
  `/usr/lib/chromium/WidevineCdm` is missing; the copy came from the old
  root on the phone's data partition (2026-11-28; Chromium 156 logged
  "Registering hinted Widevine 4.10.3112.0" from it).
- Debian's Chromium 156 loads it from there. Its log says "Choosing hinted
  Widevine 4.10.3112.0".
- Measured 2026-11-15 on music.apple.com, through the DevTools Media log: AAC
  with CENC encryption, key system `com.widevine.alpha`, "key was added,
  resuming decrypt", the full 219 s of a track (not a 30 s preview). The user
  confirmed by ear on AirPods.

**How it fits together:**
- **The player** is MusicKit JS v3 (`src/player.html`) in Chromium, run as
  the `browser` user by `titan-music-player`, with its own profile
  (`/var/lib/browser/.titan/music`).
- It runs on Chromium's **headless Ozone platform**: no window, but real
  audio. `--headless` was tried first and has no audio output (no PipeWire
  stream appeared). On `--ozone-platform=headless`, a test tone made a
  PipeWire stream, and Widevine's `createMediaKeys` succeeded.
- **The bridge** is an HTTP server the app runs on a free 127.0.0.1 port
  (`src/bridge.rs`). Paths start with a random key made at each start.
  - It serves the page, with the developer token filled in.
  - The page long-polls `cmd` for commands: queue, toggle, next, previous,
    seek, and API calls.
  - The page posts what happens to `up`: ready, sign-in, state about once a
    second while playing, replies and errors.
  - A poll whose page has gone gives up rather than take the next player's
    commands.
- **Browsing** goes through the player (`music.api.music`), so its MusicKit
  instance holds the only sign-in. The navigation slider (`NavSlider`)
  switches between four sections: Listen, Library, Search and Playing.
  An album or playlist opened from one keeps the pill on that section, and
  Back returns to it. Back from a section other than Listen goes to Listen.
  - Listen lists Recently played and Recently added; Library lists your
    playlists and albums (the first 100 of each).
  - An album or playlist page has Play, Shuffle and its tracks (the first
    100).
  - Search covers the catalog (songs, albums, playlists) and the library.
  - Now playing has the artwork, the position (a water slider; it seeks once
    the finger rests), and previous, play/pause and next.
- **Artwork** is fetched by the app over HTTPS (ureq, rustls), only from
  `*.mzstatic.com`. It is kept in `/root/.cache/titan-music/art`, trimmed to
  1500 files.
- **The developer token** is an ES256 JWT signed on the phone at each start,
  lasting 12 h (`src/token.rs`, the `p256` crate). It is signed with the
  user's own MusicKit key: `AuthKey_<KEY ID>.p8` and
  `config.json` (`{"team_id": "..."}`) in `/root/.config/titan-music/`
  (0700). The app ships with no key. The setup page says what's missing.
- **The Apple ID sign-in** happens once, in a window:
  - `titan-music-player --visible` is `titan-chromium` on the player's
    profile, with GPU compositing off.
  - MusicKit's `authorize()` needs a tap, for its popup.
  - MusicKit keeps the user token in that profile. The app then restarts the
    player without a window.
- **Staying signed in:** MusicKit keeps the sign-in in the player's origin
  storage, and that didn't last on its own:
  - the sign-in window was stopped before Chromium wrote its storage to disk;
  - the bridge's port, so the page's origin, changes at each start.

  So the page sends its `localStorage` (and cookies) to the app after a
  sign-in and on each authorized start. The app keeps them in
  `/root/.config/titan-music/session.json` (0600), and the player's page puts
  them back before it loads MusicKit. The sign-in window starts without them,
  so a stale copy can't pass for a sign-in. Verified on the phone 2026-11-16:
  restarting the app kept the sign-in.
- **The lock screen and Home:** what plays goes to `/run/titan/nowplaying`
  (`src/nowplaying.rs`). It is key=value lines: `app`, `title`, `artist`,
  `playing`, `art` (the cached 128 px artwork, once fetched) and `ctl`.
  - The file is rewritten only when one of those changes, and removed when
    nothing is loaded or the app quits.
  - `ctl` is `/run/titan/music.sock` (0600), which takes `toggle`, `play`,
    `pause`, `next` and `prev`, a line each.
  - The lock screen draws a player bar from it (see "Lock screen").
  - Home gets a glance pill: "Title · Artist", or "Paused · Title". It is
    id `music`, priority 20, and a tap opens Music.
- **Its sound is "Music"**, not "Chromium", in PipeWire (the Sound app, the
  Bluetooth sink, `pactl`). `titan-music-player` sets
  `PULSE_PROP_OVERRIDE` (`application.name="Music"`,
  `application.icon_name="titan-music"`, `media.role="music"`). libpulse,
  inside Chromium's audio process, puts that over the name Chromium gives
  itself: checked with `pactl list clients`, where it replaced pactl's own
  name.
  - The icon needed more. Chromium also sets `application.icon_name`
    ("chromium-browser") on each stream. In PipeWire 0.3.65's pulse server,
    a stream starts from its client's properties, and the app's stream
    proplist then overrides them. `pulse.rules`' `update-props` only
    changes the client (`quirks.c`), so no rule can fix the stream.
  - So the Sound app (`titan-mixer`, `app_icon`) takes the stream's
    client's icon first, then the stream's, the program's, the name's. For
    other apps the client's and the stream's icon are the same.
  - The icon itself is the Music tile's, installed as `titan-music` in
    hicolor (`128x128/apps`, by `build-rootfs.sh`). GTK finds it on the
    phone. Embedding Chromium (CEF) instead was considered: its prebuilt
  arm64 builds have no AAC (no proprietary codecs) and no Widevine, and
  building it from source is a very large build.
- **Stopping:** closing the window stops the music (`titan-music-player
  --stop`). The player also gets SIGTERM if the app dies.
- **Keys:** Space play/pause, S search, N next, P previous, Esc back.

**Chromium on titan-comp** draws garbage unless started with
`--disable-gpu-compositing` (seen 2026-11-15, Chromium 156). The sign-in
window passes it, and `titan-chromium` now does too. The stale frames come from
Chromium's own buffers, not from titan-comp (2026-11-16; "Chromium", "Stale frames").

**Tested:** 8 unit tests run by `build.sh`:
- the JWT's header, claims and signature, checked against the public key;
- loading the key and team ID, and what's missing;
- the bridge: page, wrong key, a command reaching a waiting poll, a message
  arriving;
- parsing Apple's resources;
- the artwork URL template and its host check.

On the phone (2026-11-16): signed in with the user's own key, played through
the AirPods, and stayed signed in across a restart of the app. The lock
screen's player bar was tested headless (`out/.lock-music-test.sh`, frames
in `out/lock-music/`): playing with artwork, together with the messages
pill, a long title cut, no artwork, hidden during a ringing call and back
after it. Taps on play/pause and next reached a stand-in socket as `toggle`
and `next`. Not yet tried by touch on the phone.

### Clock: `titan-clock` and `titan-alarmd` (2026-11-16)

**Alarms and a world clock** in Rust (`userspace/titan-clock`, built by its
`build.sh` into `out/titan-clock` and `out/titan-alarmd`). Home's tile is
**Clock** (0: every letter is taken).

**The app** (`titan-clock`, on `titan-ui`): the navigation slider (`NavSlider`,
the liquid pill, as Phone settings uses) switches between Alarms and World
clock.
- **Alarms:** a list, each with its time, its label and days ("Work ·
  Weekdays", "Once"), and an On/Off button. The page and the header say
  which alarm is next ("Next: Today 6:45, in 4 h 37 min"), a snooze
  included. Add alarm starts at the next full hour.
- **The editor** is built for a shaky finger:
  - the time, set with big buttons (Hour −/+, −5 min, −1, +1, +5 min) or
    typed on the keyboard: one or two digits are the hour, three or four
    the hour and minutes ("730" and "0730" are 7:30);
  - the days it repeats (seven toggles; none: once, and it then turns
    itself off);
  - a label, and snooze on or off (9 minutes);
  - Save, and Delete (asked first).
- **World clock:** here (the time, the city of `/etc/localtime`, the date),
  then the chosen cities, each with its time and how it stands to here
  ("Tomorrow, +14 h", "Yesterday, −3 h", "Today, +10 h 30 min"). A tap
  removes one (asked first). Add city searches every zone in
  `zone1970.tab` by its city, and 43 big cities that share another's zone
  (San Francisco, Mumbai, Beijing, ...). The times move on at each minute.
  The cities are kept in `/root/.config/titan-clock/cities.json`.
- **Ringing:** the alarm's time and label, Snooze and Stop, 104 px tall
  each. The app follows `/run/titan-alarm` (a file monitor), and closes
  when the alarm is done if it was opened for it.
- **Keys:** A a new alarm, W the world clock, L the alarms, Esc back. In
  the editor, digits type the time and Return saves. Ringing: S snoozes,
  Space or Return stops.

**The alarms' file** is `/var/lib/titan-clock/alarms.json`. The app
writes it, and so does `titan-alarmd`, to turn a one-time alarm off once
it has rung. Both write it whole (a rename) and follow it. Times are wall
clock in the phone's zone (jiff, the system tzdb):
- an alarm keeps its 7:00 across time zone and DST changes;
- in the spring-forward gap, 2:30 rings at 3:30;
- in the fall-back hour, the first 1:30 rings.

**titan-alarmd** (`titan-alarmd.service`, root):
- **Waking the phone.** It holds the next alarm on a timerfd on
  `CLOCK_REALTIME_ALARM`. The kernel's alarm timers program the RTC (the
  MT6358's, wake-enabled) before the phone suspends, and the timer fires
  as it resumes.
  - This is a different path from titan-powerkey's single
    `/sys/class/rtc/rtc0/wakealarm` slot (titan-ims's re-registration).
    The RTC core keeps both timers.
  - The timer is absolute and cancelled when the clock is set
    (`TFD_TIMER_CANCEL_ON_SET`).
  - inotify follows the alarms' file and `/etc/localtime`, and the next
    alarm is worked out again.
- **Ringing:**
  - It holds the userspace wakelock `titan-alarm`, which titan-powerkey
    checks before suspending.
  - It writes `on` into titan-powerkey's FIFO. After a wake that isn't the
    power key, titan-powerkey waits 3 s for that (as for a call), then
    lights the screen.
  - It writes `/run/titan-alarm` (`ringing`, `id`, `label`, `time`,
    `snooze`, `ctl`) for the lock screen and the app. When the session
    isn't locked, it starts `titan-clock --ringing`.
  - It plays the chime: synthesized at start (`src/chime.rs`: C-E-G-C
    plucked tones, 2.6 s a phrase, into `/run/titan-alarm.wav`) and played
    with pw-play phrase after phrase. The stream's volume goes from 0.12
    to 1 over a minute, so how loud it ends up is the speaker level's.
    `titan-vibrate 350,250,350` with each phrase.
  - It stops by itself after 10 minutes.
- **Commands** on `/run/titan-alarm.sock` (0600), a line each: `snooze`,
  `stop`, and `test` (rings "Test alarm" now, touching no alarm). A snooze
  waits in `/var/lib/titan-clock/state.json` until it rings, so a restart
  keeps it. An alarm woken for more than 30 minutes late (the phone was
  off) is skipped.

**The lock screen** shows a ringing alarm in place of the player bar (see
"Lock screen").

**Tested:**
- 11 unit tests run by `build.sh`: the next ring time (today or tomorrow,
  repeating days, off), DST (the gap and the overlap), the soonest alarm
  and a snooze, the texts, the files, the cities' search and how they
  stand to here, the chime's shape, typed times.
- Headless (`out/.clock-test.sh`, frames in `out/clock/`): the alarms, the
  world clock, the editor with a time typed, Escape back, the ringing page
  coming and going with `/run/titan-alarm`.
- The lock screen's alarm bar headless (`out/.lock-alarm-test.sh`,
  `out/lock-alarm/`): it takes the player bar's place, a tap on Snooze
  reached the socket as `snooze`, and the player bar came back after.
- In the first headless frames, only one glass button of a row in the
  editor was drawn as glass. That was the page sliding in, a titan-ui
  bug, fixed (see "Glass that moved").
- Not yet run on the phone: the wake from deep sleep, the chime, touch.

### Mail: `titan-mail` (2026-11-16)

Mail in Rust on `titan-ui` (`userspace/titan-mail`, built by its `build.sh`
into `out/titan-mail`). Home's tile is **Mail** (H); Thunderbird stays, as its
own tile. It reads **IMAP**, **POP3** and sends by **SMTP**; Google accounts
sign in by OAuth 2.0 and use XOAUTH2 on both, iCloud uses an app-specific
password.

**The app.** The navigation slider (`NavSlider`) switches between four
sections:
- **Mail:** the chosen folder's messages, newest first: the sender (bold and
  dotted while unread), the time, the subject, ↩ once answered. The first 100
  show; "Older messages" shows more, then fetches 50 more from the server. A
  tap opens one: subject, from, to and cc, the date, attachments by name and
  size, and the mail: HTML mail in a WebKitGTK view (below), text/plain as
  text (also what a reply quotes). Opening marks
  it read. Under it Reply, All, Forward and Delete (each 62 px tall), and Mark
  unread. Delete moves it to the account's Trash; in Trash, or with no Trash
  (POP3), it asks first and deletes it for good.
- **HTML mail** (`src/html.rs`, 2026-11-28): the message's own HTML part (not
  one made from its text) in WebKitGTK 6, under the header, the web view
  scrolling by itself. Mail is someone else's page, so: no scripts (JavaScript
  and its markup off), no plugins, media, WebGL or storage, an ephemeral
  network session; a Content-Security-Policy put first in the document lets
  images come only from the message itself (`cid:`, served from its parts by
  a URI scheme of the view's own context) and `data:`. "Load remote images"
  shows when the mail asks for any and allows http(s) images and styles for
  that message only (remote images tell the sender it was read). A tapped
  link opens in the Web app (`titan-webkit URL`), mailto: in Write; nothing
  navigates inside Mail. On a white page, images and tables kept within its
  width. `PAN_MESA_DEBUG=noafbc` as the Web app runs. Unit-tested (the policy,
  remote content spotted, links, the HTML part and inline images); headless the
  layout showed but WebKit's page process crashes in the test chroot (no
  `/proc`), so the rendering is to be checked on the phone. On the phone it
  first aborted: Home's apps inherit the session service's ambient
  `CAP_WAKE_ALARM`, and bubblewrap (WebKit's sandbox) refuses to run with any
  capability when it isn't setuid ("Unexpected capabilities but not setuid";
  reproduced with `setpriv --ambient-caps=+wake_alarm bwrap ...`). Mail now
  clears its ambient set and empties its own at startup. The Web app failed
  the same way when started from Home (bubblewrap's error, then "Failed to
  fully launch dbus-proxy", and the page never loaded); started from a link in
  Mail, which had dropped the capability, it worked. It now drops them at
  startup too (checked on the phone 2026-11-28 by starting it with
  `setpriv --ambient-caps=+wake_alarm`: no capabilities left, the page
  process came up). titan-comp also clears its ambient set at startup, so
  nothing it starts inherits one (built, in the next image). The page was then
  short (about 190 of the 720 px under the app's bar, the header and the
  buttons): over a web view the header is the subject (two lines at most) and
  "From Name · date", Load images and Mark unread share a row (about 295 px
  for the page). A tapped link shows "Opening in Web…" at once. The Web app's
  window first came up hidden: it was mapped about a second before it drew,
  a touch on Mail meanwhile raised Mail over it (titan-comp raises the window
  touched), so titan-comp now raises a new app when it first draws.
- **Folders:** each account's folders, Inbox and the special ones first
  (RFC 6154 flags, else the usual names), with unread counts (IMAP STATUS);
  Gmail's "[Gmail]/" is left off the names. A tap shows one.
- **Write:** From (a tap changes the account), To, Cc, Subject and the text;
  Send, Discard (asked first). Addresses can be typed as `Name <a@b>`, split by
  commas. A reply is addressed to Reply-To or the sender (All: everyone else
  on it too, not you), quotes the text, and carries In-Reply-To and
  References. What's sent is UTF-8 text/plain, quoted-printable when it isn't
  plain ASCII, headers as encoded words. IMAP accounts keep a copy in Sent
  (APPEND), except Google's, which keeps its own.
- **Accounts:** the accounts used for mail. Since 2026-11-16 they're kept by
  the Accounts app (see "Accounts" below): All accounts and Add account open
  it, and a tap on one opens its form there. Mail reads them again when it's
  next in front: a changed or removed account's worker stops, a new one's
  starts.

**Keys** (when not typing): N write, R refresh (in a message: reply), A reply
all, F forward, D or Delete delete, U mark unread, 1 to 9 open the list's
first nine, Esc back. Ctrl+Return sends.

**Under it** (the library, `src/lib.rs`, tested on its own):
- `net`: TCP, TLS from the start (993, 995, 465) or after STARTTLS/STLS, or
  none. rustls (ring) with the Mozilla roots built in.
- `imap`: LOGIN (quoted, or a literal when the password isn't plain ASCII)
  or AUTHENTICATE XOAUTH2; LIST, STATUS, SELECT, FETCH of headers and flags
  by sequence range (the newest 50), the whole message by UID with
  BODY.PEEK, STORE, MOVE (else COPY, \Deleted and UID EXPUNGE), APPEND.
  Responses are parsed into values, literals read by their length; folder
  names are decoded from modified UTF-7.
- `pop3`: USER/PASS or AUTH XOAUTH2, UIDL, LIST, TOP for the list, RETR to
  open, DELE. A session per job: a POP3 server locks the mailbox while one is
  open. Flags (read, answered) are the phone's own.
- `smtp`: EHLO (as `[127.0.0.1]`), STARTTLS, AUTH PLAIN, LOGIN or XOAUTH2,
  each recipient (an error names the one refused), DATA with dots doubled.
- `mime`: reading with mail-parser (MIME, charsets, encoded words), writing
  as above.
- `sync`: a worker thread per account takes jobs one at a time (folders,
  refresh, older, open, flag, move, delete, send). An IMAP account keeps its
  session open between jobs and opens it again once if it dropped. The app
  reads the answers on the main thread.

**Offline first.** What was last fetched shows at once and the server's
answer replaces it: each folder's newest messages, and every message opened
(at most 400 an account), in `~/.cache/titan-mail/` (0700, files 0600). It
refreshes when the app opens, every 5 minutes while it's the active window,
and on request (R, or the header's button). A folder whose UIDVALIDITY
changed starts again.

**Accounts and secrets** are the Accounts app's, in
`/root/.config/titan-accounts/` (see "Accounts"). A Google account needs its
sign-in to cover mail (`https://mail.google.com/`: Google has no narrower
scope for IMAP and SMTP); a sign-in that doesn't says so.

**Test settings:** `TITAN_ACCOUNTS_DIR` and `TITAN_MAIL_CACHE` move the files,
`TITAN_MAIL_CA` adds a PEM file of trusted roots (a test server's own CA),
`TITAN_MAIL_TRACE=1` prints the protocol to stderr (passwords included: never
on a real account).

**Tested:**
- 34 unit tests (28 since the account and Google ones moved to titan-account)
  run by `build.sh`, the protocols against scripted servers:
  IMAP's values (literals, `BODY[HEADER.FIELDS (...)]`, response codes),
  sign-in with a quoted and a literal password, XOAUTH2 refused (the reason
  read from the challenge), SELECT, FETCH, MOVE, APPEND; modified UTF-7;
  POP3's dot unstuffing; SMTP's AUTH PLAIN and LOGIN, a refused recipient,
  dot stuffing; reading a multipart message in ISO-8859-1 with an
  attachment, HTML-only mail, writing and reading back a UTF-8 message;
  replies (Reply-To, reply all without you, References); the Google
  sign-in's PKCE, state check and token refresh; the account files' modes;
  the worker reopening an IMAP session that dropped, POP3's refresh dropping
  what's gone, sending with the copy in Sent.
- 2 live tests (`tests/live.rs`, run with `TITAN_MAIL_LIVE=1`;
  `out/.titan-mail-live.sh`) against a local test server
  (`out/.mail-server.sh`: Dovecot 2.3 with IMAP 1143/1993 and POP3
  1110/1995, a small SMTP server on 1587 with STARTTLS, its own CA, two test
  users): sign-in over IMAPS, IMAP + STARTTLS, POP3S and POP3 + STLS, a wrong
  password refused on both, the account check, and a message with UTF-8 and
  a line starting with a dot sent, received over POP3 and read back the same,
  its copy in Sent.
- Headless (`out/.mail-test.sh`, titan-comp nested in a headless Weston,
  frames in `out/mail/`, `out/mailpop/`, `out/mailacct/`) against the same
  server: the inbox; a message opened; a reply typed and sent with
  Ctrl+Return (delivered, with In-Reply-To and References, a copy in Sent,
  ↩ on the original); HTML mail; an attachment named; a delete moved to
  Trash; the Work folder; the folders and accounts pages; a POP3 inbox, a
  message opened (RETR) and deleted from the server after the question; the
  add-account choices, the Google form without a client, the POP3 form.
  Home's new tiles with the image's `weston.ini` (`out/.home-mail-test.sh`).
- Found on the way: a text view filled while its page has never been shown
  leaves GTK 4.8's page unallocated (blank) when it slides in. The reply's
  text now goes in once the page is up.
- Since then in daily use on the phone, by touch, with real accounts.

### Accounts: `titan-accounts` (2026-11-16)

One place for the accounts **Mail**, **Calendar** and **Notes** use, a
Settings app in Rust on `titan-ui` (`userspace/titan-accounts`, built by its
`build.sh` into `out/titan-accounts`). Home's tile is **Accounts** on the
Settings page (2). The model, the files, Google's sign-in, CalDAV and
iCalendar are a library crate the apps share, `userspace/titan-account`.

**The app.** The navigation slider switches between:
- **Accounts:** each account (its address, kind and what it's used for, or
  what it still needs: "not signed in", "no password"), and Add account: a
  choice of Google, iCloud, Fastmail, IMAP, POP3 and CalDAV, each with a line
  on what it is.
- **Mail**, **Calendar**, **Notes:** a switch per account that can carry the
  service. Calendar's is greyed out for an IMAP account without a CalDAV
  server; Notes says where notes are kept. A Google account turned on for a
  service its sign-in doesn't cover says "sign in again".
- **An account's form:** your name (sender), the address, the password
  (app-specific for iCloud, an app password for Fastmail, each with where to
  make one), what it's used for (Mail, Calendar, Notes, as the kind allows),
  the servers for IMAP and POP3 (filled in from the address until changed;
  the port follows the security), a CalDAV server for an IMAP account
  (optional, same user and password), the server address and user for a
  CalDAV account, where notes are kept (a mail folder, "Notes" by default, or
  CalDAV journal entries, where both are possible), and for Google, Sign in
  with Google. Save signs in to each server the account is used with first
  (IMAP or POP3 and SMTP, through titan-mail's library; CalDAV discovery and
  the calendar list) and says what it found; a failure says why, and Save
  again keeps it anyway. Remove asks first and takes the password or sign-in
  and Mail's copy with it.
- `--add` and `--edit ID` open the choice of kinds or one account's form
  (Mail and Calendar open them so); Back then closes the app.

**What each kind carries:**

| Kind | Mail | Calendar | Notes |
|---|---|---|---|
| Google | IMAP + SMTP, XOAUTH2 | Calendar API | IMAP folder (Gmail's “Notes” label), or Google Keep (Workspace accounts only) |
| iCloud | `imap.mail.me.com` 993, `smtp.mail.me.com` 587 | `caldav.icloud.com` | IMAP folder (older notes only) |
| Fastmail | `imap.fastmail.com` 993, `smtp.fastmail.com` 465 | `caldav.fastmail.com` | IMAP folder or CalDAV journal |
| IMAP | any | a CalDAV server, if given | IMAP folder or CalDAV journal |
| POP3 | any | no | no |
| CalDAV | no | any CalDAV server | CalDAV journal |

Newer iCloud Notes and Google Keep for personal accounts have no open
protocol. Google's Keep API serves Google Workspace accounts only, and the form
says so. The Notes app (`titan-notes`, 2026-11-20) uses these settings; its notes are in
private/notes.md.

**Google's sign-in** is the loopback redirect with PKCE, in `titan-chromium`
(`TITAN_MAIL_BROWSER` names another), with the user's own OAuth client
("Desktop app"), `client.json` in the accounts' directory (Calendar's or
Mail's from before is used when there's none). One sign-in covers the
services turned on: `https://mail.google.com/`, `calendar.readonly` +
`calendar.events`, `keep`, always with `openid email` (the ID token names the
address, which fills in the account). The token keeps the scopes Google
granted, so turning a service on later asks for a new sign-in.

**The files** (`/root/.config/titan-accounts/`, 0700; `TITAN_ACCOUNTS_DIR`
moves them): `accounts.json` (no secrets), `secrets.json` (passwords, 0600),
`token-ID.json` (0600). The first time any of the apps runs, Mail's accounts
from before (`/root/.config/titan-mail/`, with their passwords and Google
tokens) and Calendar's Google sign-in (`/root/.config/titan-calendar/
token.json`) are copied in. Mail and Calendar read the file again when
they're next in front.

**Tested:**
- titan-account: 14 unit tests (the account file's modes and services, the
  import from Mail and Calendar, the scopes per service and a token's cover,
  the sign-in's PKCE and state check, the token refresh, CalDAV's
  multistatus and component sets, discovery through `/.well-known/caldav`
  with a redirect, PUT with If-None-Match and DELETE with If-Match, a
  refused password and no connection, iCalendar read and written back,
  folding, the date forms, repeating rules across a DST change) and a live
  test against Radicale (`tests/live.rs`, `out/.titan-account-live.sh`):
  discovery, the three calendars and what they hold, journals, a write, a
  second "new" one refused (412), a change, a stale ETag refused, a delete.
- Headless (`out/.mail-test.sh` with `APP=titan-accounts`, frames in
  `out/acc/`, `out/accsave/`): the list with IMAP + CalDAV, POP3, CalDAV and
  an unsigned Google account; the Mail, Calendar and Notes pages; an IMAP
  account's form, its name changed and saved with Return (signed in to
  Dovecot's IMAP, the SMTP server and Radicale first, then saved). Home's
  Settings page with the tile (`out/.home-mail-test.sh`).
- The test servers (`out/.mail-server.sh`) now include Radicale 3.2.3 on
  http://127.0.0.1:5232 with test calendars (`out/mailtest/seed-dav.py`).
- Since then in daily use on the phone, by touch, with real accounts.

### Thunderbird: `titan-thunderbird`

Debian's Thunderbird (153 ESR) on native Wayland, made for the 720 × 720 screen
without patching it (2026-11-05). `titan-thunderbird` runs it as the
**`thunderbird`** system user, the way `titan-chromium` runs Chromium (no
password, home `/var/lib/thunderbird`, groups `video` + `render`, ACLs on just
the Wayland and PipeWire-Pulse sockets, `PAN_MESA_DEBUG=noafbc`), with one
fixed profile, `/var/lib/thunderbird/profile`.

**The pocket layout** is Thunderbird's own autoconfig, system-wide:
- `/usr/share/thunderbird/defaults/pref/titan-pocket.js` names the config
  (`/usr/lib/thunderbird/defaults` is Debian's link to that directory: copying
  a `defaults` directory over it replaces the link and Thunderbird loses its
  own prefs).
- `/usr/lib/thunderbird/titan-pocket.cfg` (privileged JavaScript, run at every
  start):
  - defaults the user can still change: the default theme dark
    (`ui.systemUsesDarkTheme`), `layout.css.devPixelsPerPx` 1.25, touch
    density, the cards message list, no start page, no default-client check,
    no telemetry, no updater (Debian's packages), messages open in their tab;
  - **one pane at a time** in the mail tab: the folders, then a folder's
    messages, then the message, each filling the screen (`data-pocket` on
    about:3pane's body; both of Thunderbird's panes stay "open", since a
    collapsed message pane loads nothing). A tap or Enter goes forward (Enter
    in the list shows the message here instead of in a new tab); Back,
    Escape, Backspace or Alt+Left go back, from about:message too, and so
    does a round button bottom left;
  - the main window maximized once it's loaded: the size mode Thunderbird
    keeps in `xulstore.json` isn't taken on Wayland before the window maps.
- `/usr/lib/thunderbird/titan-pocket/pocket.css`, a user sheet scoped with
  `@-moz-document`: the panes' grid, the back button, the accent `#FFD24A`
  for selections; in the main window no spaces column (the spaces stay in the
  toolbar's pinned button) and no status bar; the account hub (the first-start
  setup, a dialog 800 px wide) as the whole window, scrolling.
- Thunderbird's single-key shortcuts (N, P, R, A, Delete, C) work on the
  keyboard in the list and the message.

Home's tile is Thunderbird (key 1). Mail (H) is `titan-mail` since 2026-11-16.

### Terminal: `foot`

`foot` is styled in `/root/.config/foot/foot.ini` as a full-screen app:
- `initial-window-mode=maximized` and `[csd] preferred=none`: no title bar.
  `exit` closes it, or swipe up for Home.
- IBM Plex Mono (the design's monospace).
- A palette from the design: the Aurora's deep blue background `#0E1838`,
  white text, and the tile tints as the ANSI colours (red `#FF6B7A`, green
  `#7BE07B`, yellow `#FFD24A`, blue `#4FC3FF`, magenta `#9B7BFF`, cyan
  `#44E0C0`), with a yellow cursor and 12 × 10 px of padding.

### Muse: `pocket-muse`

The Muse chat client is its own project (`/root/pocket-muse`, GTK 3 in C).
The TitanWater theme styles it like every GTK app. Its source now also has:
- the design's glass header: back button, Ember's avatar in a ring, "Ember"
  and "Muse · Pocket chat";
- no title bar, and it opens maximized; Esc closes it;
- chat bubbles as drops of water (yours tinted Ember orange), and pushed
  cards as dark glass with the orange edge.

The header's CSS is loaded at user priority + 1, above
`~/.config/gtk-3.0/gtk.css`. The change is
`out/pending/pocket-muse-titan-look.patch` (applied on the phone; the old
binary and source are kept as `*.bak-20261018-1806`). It was built in the
build chroot, after `apt-get install libgtk-3-dev` there.

## Reloading without restarting Weston

- Background: `titan-wallpaper` (or `kill -USR1` the shell client).
- Anything else in the panel/dock:
  `pkill -f '^/usr/local/libexec/weston-desktop-shell'` (anchored: see Input).
  Weston relaunches it (but gives up after 5 restarts in 30 s).
- Replace a running binary by rename, not by overwriting it in place.

## Screenshots for debugging

`fbgrab > frame.raw` dumps the visible 720×720 XRGB area of the
framebuffer (source `userspace/src/tests/fbgrab.c`). Pixel byte order is B,
G, R, X; `tools/device/fbgrab2png.py frame.raw frame.png` converts it.

## GTK apps in Rust: the messages app as a test (2026-11-04)

`userspace/titan-messages` is a GTK 4 app in Rust (`gtk4-rs`, `rusqlite`), built against the phone's Debian 12 libraries with the rootfs tree as a sysroot (`build.sh`). It has the Python apps' CSS, but not their GPU water controls or wallpaper texture. As with `titan_ui4`, it must maximize only once mapped, or Weston ends it with protocol error 71. The composer has a message-class selector (Normal, or Flash/Phone/SIM/Terminal = TP-DCS classes 0-3; Flash shows on the recipient's screen without being stored), which rides the `class` field of the `sms` control command. It is a small "Std" button that slides a segmented row up over the composer, inside the window: a popover is an `xdg_popup`, and Weston 10 does not flip or slide popups to fit the screen, so one anchored at the bottom edge was drawn off screen whichever side it asked for. Pickers in apps should stay in-window for the same reason. It reads every message body with a lossy UTF-8 conversion, so a mis-decoded binary SMS (e.g. an MMS/WAP-push notification) can never make the conversation list fail to load.

Measured on the phone with `tools/mainline/test/appcompare.py`: medians of 5 runs, 100 conversations and 5000 made-up messages, opening a 500-message one, on the A73s. "First" is process start to the second frame clock tick, CPU is the process's time at that point, and memory is RSS after 30 ticks, which counts shared libraries and the GL driver.

| | First frame | CPU to it | RSS | Open thread | Scrolling |
|---|---|---|---|---|---|
| Rust | 0.88 s | 0.72 s | 112 MB | 124 ms | 30.2 fps |
| Python, same widgets | 1.18 s | 1.57 s | 145 MB | 188 ms | 30.3 fps |
| Python in `titan_ui4` | 1.35 s | 1.73 s | 150 MB | 180 ms | 30.3 fps |

Rust starts 25-35 % faster, using less than half the CPU, with about 25 % less memory. Scrolling is the same in all three, so the limit is not the language. It is near half the display's rate, with the GPU read at 300 MHz afterwards; what sets it was not measured. The "same widgets" twin has no wallpaper, and Rust's is a CSS gradient, so the rows are close but not identical. Most of the memory and frame time are GTK's and the GL driver's in all of them.

**On `titan-ui` (2026-12-12).** Messages now uses the crate's frame like the other apps: the
wallpaper, `AppWindow`'s header (back, title, the status as its subtitle, a round "plus" for a new
message), the conversations in a water panel under `frame::scroll`, a conversation under
`water_scroll`, and glass buttons for Send, the message class and Continue; the class row is a
`Choice`. Its own `theme.css` and `edge.rs` are no longer used by it, but titan-camera still
includes both. Built and its 8 tests run in the sysroot; installed on the phone (from
`/var/local/bin`, bound by `titan-until-image.service` until the next image). Not measured again
with `appcompare.py`, and not yet rendered headless (the headless Weston is not in the rebuilt
build tree).

## The shared UI files and the Rust port, `titan-ui` (2026-11-10)

**Shared files.** The theme's CSS, the water's GLSL, the icons and the
wallpapers' recipes moved out of `titan_ui4.py` and `titan_water4.py` into
`/usr/local/share/titan/ui` (`theme4.css`, `water4.css`, `droplet.glsl`,
`vial.glsl`, `liquid.glsl`, `icons.json`, `wallpapers.json`; overlay path
`usr/local/share/titan/ui`). Both Python modules read them through
`titan_water4.asset()` (`TITAN_UI_ASSETS` overrides the directory), so
copying the modules to a phone now needs that directory too. Measured: the
controls page and the test app render pixel-identical before and after
(0 of 518 400 pixels differ).

**`userspace/titan-ui`** is the same frame and water controls as a Rust
crate for the GTK 4 apps in Rust, reading the same shared files. Python
apps stay on `titan_ui4`; the two are kept identical by comparing renders:
`userspace/titan-comp/uirender.sh NAME 'COMMAND'` renders a page headless
(titan-comp nested in a headless Weston, Mesa's software renderer, nothing
animating) and `pixdiff.py A.png B.png` counts the pixels that differ by
more than 3 of 255. `titan-shell-test PAGE` and `titan-ui-demo PAGE` draw
the same pages.

| Stage | What | Checked |
|---|---|---|
| foundation | asset loading, theme, the board's wallpapers, the SVG-path icons, `Wallpaper` | page `foundation`: 0 pixels differ |
| physics | `Spring`, `Membrane` (press, lean, slosh), `fourier` | `tests/golden.json` from the Python (`tests/golden.py`): 5 cases x 90 frames, all 40 offsets and 19 Fourier terms within 1e-9 |
| droplet | `push_drop` (the shader's arguments as the Python writes them), the backdrop and glass layers, `Droplet` | page `droplets` (still, pressed at the rim, pushed in the middle, leaning, in a glass panel): 0 pixels differ |
| glass button | `push_vial`, `GlassButton` (kinds, toggle, path and theme icons, squeezed label with an ellipsis), the `Springy` ticker, cached Pango text | page `glass` (the four kinds, a lit toggle, icon alone and with a label, pressed, sloshing while tilted, disabled, three squeezed into a panel): 0 pixels differ |
| app frame | `AppWindow` (edge to edge, Esc, `float_over`, `confirm`), `Header`, `round_button`, `Choice`, `row`, `section`, `water::panel` | pages `frame` (header with two actions, a choice, a panel with a section and rows) and `dialog` (the same under a question): 0 pixels differ each |
| water controls | `Slosh` (the tilt and the motion felt, from the accelerometer: `sensors::Accel`, IIO only), `WaterCheck` (`liquid.glsl`), `WaterSlider`, `WaterRadio`, `NavSlider`, `WaterScrollBar` and `water_scroll` (and `frame::scroll`) | pages `water` (the navigation, checkboxes with one caught filling, sliders with one held and its value bubble up) and `water2` (the pill stretched mid-travel, a radio group with a ring pressed and the choice between rows, a scrolled page with its bar showing): 0 pixels differ each; `water` and `frame` again with `TITAN_WATER_TILT=0.4,-0.6` (every droplet, button and thumb leaning): 0 pixels differ each |

Python's `round()` rounds halves to even; the port does the same wherever
the Python rounds (a skin sample, a slider's steps, the tab a throw lands
on: `water::round_half_even`), and `slider::fmt_g` writes the value bubble
as Python's `"%g"`. The builder methods of `GlassButton` are `with_*`
(`with_height`, `with_kind`, ...): `height` and `size` are already GTK
widget methods. Each control has a `hold(...)` that sets a state without
animating, for these checks. The water widgets attach themselves to their
window's `Slosh` when realized (`slosh::adopt_on_realize`), as
`adopt_on_realize` does in the Python; an `AppWindow` reads the
accelerometer while it's the active window (`set_tilt_reader(false)` for an
app that reads it itself). The Rust accelerometer reader opens the 6.12
IIO device only, not the 4.14 kernel's misc devices.

All of `titan_ui4`'s and `titan_water4`'s widgets are ported. Not checked:
the live tilt and motion from the sensor (the render check holds the tilt
with `TITAN_WATER_TILT`; it has no sensor), and anything by touch or on the
phone. Next: the Rust apps (Messages, Dialer, Camera) move onto the crate;
Messages moved 2026-12-12 (below).

**The first app on `titan-ui`: Radio** (2026-11-12). `userspace/titan-radio`
ports `titan-radio-gui` (docs/drivers/fm.md). It needed three additions to
the crate: `app::run` (as `titan_ui4.run`: one copy at a time through a lock
file in `$XDG_RUNTIME_DIR`, the threads pinned to the big cores by
`app::use_big_cores`, then the window), `WaterSlider::held()` (a finger on
the thumb, so the dial isn't moved under it), and a public
`GlassButton::activate_button()` (a key doing what a tap does). Rendered
from the same state file, the Rust window matches the Python one except for
the wording of an error line (2833 of 518 400 pixels, all in that line).

**Glass that moved** (fixed 2026-11-16):
- **What happened.** Glass buttons on a page that slid in (a `Gtk.Stack`
  page change, as every app has) showed empty, or with a stale seam, until
  touched. In a row, often all but one were empty. The Bluetooth app saw it
  headless, as did Clock's editor.
- **Why.** The water widgets draw the slice of the wallpaper behind them,
  at their position when they're drawn (`water::snapshot_wallpaper`). GTK
  keeps a widget's drawing when only its position changes, so the slices
  from mid-slide, off the screen, stayed. After a scroll the bend was
  slightly off for the same reason.
- **The fix.** `water::follow_position` redraws a widget whenever its place
  in the window changes. It is checked once per frame that has a layout
  (the frame clock's `layout` signal), from realize to unrealize.
  `GlassButton`, `Droplet`, `WaterSlider`, `NavSlider` and `WaterRadio`
  use it.
- **Checked:** `titan-ui-demo rows` (glass buttons side by side, four
  ways) with `TITAN_UI_ROWS_SLIDE=1` (the rows slide in from another
  page). Before: in every row, all but the first button had no glass, and
  the first had a seam. After: the frame matches the page drawn without a
  slide, 0 bytes differ.
- **Apps pick it up when rebuilt.** On the phone 2026-11-16: Clock, Music,
  Calendar, Bluetooth, Sound and Radio. Phone settings not yet.

