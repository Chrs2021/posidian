#!/bin/bash
# titan-comp screenshots without a phone: in the Debian rootfs chroot, a headless Weston
# (pixman; built by userspace/weston/lock-screenshots.sh into /opt/weston-hl) hosts titan-comp
# nested at 720x720 on Mesa's software renderer (llvmpipe), with the test panel and apps as its
# clients; TITAN_COMP_SCRIPT walks through the gesture and the switcher and saves frames.
# From the project root, after userspace/titan-comp/build.sh:
#   userspace/titan-comp/screenshots.sh          -> out/comp-shots/*.png
# Software rendering is slow, so the timeline is generous; the look is the GPU's (same shaders).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-comp-shots.sh" <<'IN'
set -euo pipefail
C=/tmp/debian-rootfs
OV=/workspace/userspace/debian/overlay
[ -x $C/opt/weston-hl/bin/weston ] || { echo "no headless Weston: run userspace/weston/lock-screenshots.sh once"; exit 1; }
rm -rf $C/tmp/tc && mkdir -p $C/tmp/tc/py $C/tmp/tc/lib $C/tmp/tc/home/.local/share/fonts $C/tmp/tc/shots
cp /workspace/out/titan-comp /workspace/userspace/titan-comp/shell/titan-shell-test $C/tmp/tc/
cp $OV/usr/local/lib/python3.11/dist-packages/titan_{ui4,water4,sensors,vibrator}.py $C/tmp/tc/py/ 2>/dev/null || true
cp -a /workspace/out/gtk4-layer-shell/stage/usr/local/lib/aarch64-linux-gnu/. $C/tmp/tc/lib/
cp $OV/usr/local/share/fonts/atkinson-hyperlegible/*.ttf $C/tmp/tc/home/.local/share/fonts/
# the theme and the water's shaders (titan_water4 reads them there: TITAN_UI_ASSETS)
mkdir -p $C/tmp/tc/ui && cp $OV/usr/local/share/titan/ui/* $C/tmp/tc/ui/
mountpoint -q $C/proc || mount -t proc proc $C/proc 2>/dev/null || echo "(no /proc in the chroot: fine for Weston and GTK)"
trap 'umount $C/proc 2>/dev/null || true' EXIT
chroot $C /bin/bash -euo pipefail <<'RUN'
export HOME=/tmp/tc/home XDG_RUNTIME_DIR=/tmp/tc/xdg PYTHONPATH=/tmp/tc/py TITAN_LS_LIB=/tmp/tc/lib TITAN_UI_ASSETS=/tmp/tc/ui
export LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe NO_AT_BRIDGE=1 GTK_A11Y=none
rm -rf $XDG_RUNTIME_DIR && mkdir -p -m700 $XDG_RUNTIME_DIR
fc-cache -f $HOME/.local/share/fonts >/dev/null 2>&1 || true
printf '[core]\nidle-time=0\n[shell]\nhome=false\npanel-position=none\nbackground-color=0xff000000\n' > /tmp/tc/hl.ini
LD_LIBRARY_PATH=/opt/weston-hl/lib/aarch64-linux-gnu /opt/weston-hl/bin/weston \
	--backend=headless-backend.so --use-pixman --width=720 --height=720 \
	--config=/tmp/tc/hl.ini --socket=wl-hl > /tmp/tc/weston.log 2>&1 &
W=$!
sleep 3
T=/tmp/tc/titan-shell-test
S=/tmp/tc/shots
run() {	# name, script, clients...
	local name=$1 script=$2; shift 2
	local args=()
	for c in "$@"; do args+=(-c "$c"); done
	WAYLAND_DISPLAY=wl-hl TITAN_COMP_SIZE=720x720 TITAN_COMP_SOUNDS=0 TITAN_COMP_STATS=0 \
		TITAN_COMP_SCRIPT="$script" timeout 120 /tmp/tc/titan-comp "${args[@]}" > /tmp/tc/$name.log 2>&1 || true
}
# 1: the panel (layer shell) over an app; the app's bottom-right popover, flipped up
run popover "16:shot=$S/1-app-and-panel.png; 22:shot=$S/2-popover-flipped.png; 30:shot=$S/3-panel-popover.png; 32:quit" \
	"TITAN_SHELL_TEST_POPOVER=panel TITAN_SHELL_TEST_POPOVER_AT=26 $T panel" \
	"TITAN_SHELL_TEST_POPOVER=right TITAN_SHELL_TEST_POPOVER_AT=12 $T app 'Compositor test'"
# 2: four apps: the lift, the tray (the other three as bubbles), drifting and bumping, a poke,
# a pull up out of the tray, a pop, a raise
run switcher "20:shot=$S/4-top-app.png; 21:swipe=0.35; 23:shot=$S/5-squish-35.png; 24:swipe=0.7; 26:shot=$S/6-squish-70.png; 27:open; 30:shot=$S/7-ocean.png; 32.2:shot=$S/8a-bubbles-drift.png; 33.5:shot=$S/8-bubbles-later.png; 34:poke=1,0.45,0.2; 34.3:shot=$S/9-poke.png; 35:release; 36:pull=2,1.5,-2.5; 38:shot=$S/10-pull.png; 38.5:pop=2; 38.62:shot=$S/11-pop.png; 41:release; 42:shot=$S/12-after-pop.png; 42.2:tilt=0.75,-0.55; 43.3:shot=$S/12a-tilt-right.png; 45:shot=$S/12b-tilted-settled.png; 45.2:tilt=0,-1; 47:raise=0; 47.12:shot=$S/13-raising.png; 50:shot=$S/14-raised.png; 52:quit" \
	"$T panel" \
	"$T app Messages lagoon" \
	"sleep 1; $T app Music aurora" \
	"sleep 2; $T app Camera dusk" \
	"sleep 4; $T app 'Compositor test'"
kill $W 2>/dev/null || true
ls $S
grep -h -E 'screenshot|WARN|ERROR|error' /tmp/tc/*.log | sort | uniq -c | sort -rn | head -20 || true
RUN
mkdir -p /workspace/out/comp-shots
rm -f /workspace/out/comp-shots/*.png
cp $C/tmp/tc/shots/*.png /workspace/out/comp-shots/ 2>/dev/null || true
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-comp-shots.sh
ls -1 "$ROOT/out/comp-shots"
