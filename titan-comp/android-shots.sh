#!/bin/bash
# Android's fades without Android (android.rs): titan-comp nested in a headless Weston, as
# screenshots.sh, with a stand-in session (TITAN_WAYDROID: a script that opens a test app whose
# app_id is Android's, waydroid.test, and logs what titan-comp tells it). The script shows it,
# swipes up from the bottom edge (Home: it fades out), waits for `headless on`, shows it again.
# From the project root, after userspace/titan-comp/build.sh:
#   userspace/titan-comp/android-shots.sh   -> out/comp-shots/android-*.png, the session's log
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-comp-android-shots.sh" <<'IN'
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
# Android's descriptor (world.rs reads the worlds from them: TITAN_SYSTEMS_DIRS)
mkdir -p $C/tmp/tc/systems && cp /workspace/userspace/titan-waydroid/systems/android.conf $C/tmp/tc/systems/
cat > $C/tmp/tc/fake-waydroid <<'FAKE'
#!/bin/bash
# a stand-in for `titan-waydroid session`: Android's window is a test app
echo "fake session $*" >> /tmp/tc/android-in.log
echo started
TITAN_SHELL_TEST_APP_ID=waydroid.test /tmp/tc/titan-shell-test app Android dusk > /tmp/tc/android-app.log 2>&1 &
sleep 2; echo ready
while read -r l; do echo "$l" >> /tmp/tc/android-in.log; echo "$l: ok"; done
echo stopped
FAKE
chmod +x $C/tmp/tc/fake-waydroid
mountpoint -q $C/proc || mount -t proc proc $C/proc 2>/dev/null || true
trap 'umount $C/proc 2>/dev/null || true' EXIT
chroot $C /usr/bin/env FRAMES="${FRAMES:-0}" /bin/bash -euo pipefail <<'RUN'
export HOME=/tmp/tc/home XDG_RUNTIME_DIR=/tmp/tc/xdg PYTHONPATH=/tmp/tc/py TITAN_LS_LIB=/tmp/tc/lib TITAN_UI_ASSETS=/tmp/tc/ui TITAN_SYSTEMS_DIRS=/tmp/tc/systems
export LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe NO_AT_BRIDGE=1 GTK_A11Y=none
rm -rf $XDG_RUNTIME_DIR && mkdir -p -m700 $XDG_RUNTIME_DIR
fc-cache -f $HOME/.local/share/fonts >/dev/null 2>&1 || true
printf '[core]\nidle-time=0\n[shell]\nhome=false\npanel-position=none\nbackground-color=0xff000000\n' > /tmp/tc/hl.ini
LD_LIBRARY_PATH=/opt/weston-hl/lib/aarch64-linux-gnu /opt/weston-hl/bin/weston \
	--backend=headless-backend.so --use-pixman --width=720 --height=720 \
	--config=/tmp/tc/hl.ini --socket=wl-hl > /tmp/tc/weston.log 2>&1 &
W=$!
sleep 3
S=/tmp/tc/shots
# 8 s: an app; 10 s: Android asked for; its window fades in; 26 s: a swipe up from the bottom edge
# (Home): it fades out; 3 s later `headless on`; 34 s: shown again (headless off, then the fade)
if [ "${FRAMES:-0}" = 1 ]; then
	# frames for an animation: the fade out (the swipe at 22.5 s) and the fade back in (asked at
	# 30 s; it waits for a frame, 1.5 s at most), a shot every 30-40 ms
	SCRIPT="9:shot=$S/android-0-app.png; 10:shell=android show; 21:shot=$S/f-000.png; 22.5:drag=360,712,360,560,250"
	n=1
	for t in $(seq 22.55 0.03 23.05) $(seq 30.02 0.03 30.6) 31.5; do
		SCRIPT="$SCRIPT; 0$t:shot=$S/f-$(printf %03d $n).png"; n=$((n+1))
	done
	SCRIPT="$SCRIPT; 30:shell=android show; 34:quit"
else
SCRIPT="9:shot=$S/android-0-app.png; 10:shell=android show"
for t in 18 18.1 18.2 22; do SCRIPT="$SCRIPT; $t:shot=$S/android-1-in-$t.png"; done
SCRIPT="$SCRIPT; 22.5:drag=360,712,360,560,250"
for t in 22.85 22.95 23.2 25; do SCRIPT="$SCRIPT; $t:shot=$S/android-2-out-$t.png"; done
SCRIPT="$SCRIPT; 30:shell=android show"
for t in 31.4 31.6 32.5; do SCRIPT="$SCRIPT; $t:shot=$S/android-3-back-$t.png"; done
SCRIPT="$SCRIPT; 34:quit"
fi
WAYLAND_DISPLAY=wl-hl TITAN_COMP_SIZE=720x720 TITAN_COMP_SOUNDS=0 TITAN_COMP_STATS=0 \
	TITAN_WAYDROID=/tmp/tc/fake-waydroid TITAN_COMP_SCRIPT="$SCRIPT" \
	timeout 120 /tmp/tc/titan-comp -c "/tmp/tc/titan-shell-test panel" -c "/tmp/tc/titan-shell-test app Messages lagoon" \
	> /tmp/tc/android.log 2>&1 || true
kill $W 2>/dev/null || true
echo "== titan-comp"; grep -E 'android|script: shell|screenshot' /tmp/tc/android.log | sed 's/^.*INFO //' | head -40
echo "== the session got"; cat /tmp/tc/android-in.log
RUN
mkdir -p /workspace/out/comp-shots/frames
rm -f /workspace/out/comp-shots/frames/*.png
cp $C/tmp/tc/shots/f-*.png /workspace/out/comp-shots/frames/ 2>/dev/null || true
rm -f /workspace/out/comp-shots/android-*.png
cp $C/tmp/tc/shots/android-*.png /workspace/out/comp-shots/ 2>/dev/null || true
IN
container exec titan_build_ubuntu env FRAMES="${FRAMES:-0}" bash /workspace/out/.titan-comp-android-shots.sh
ls -1 "$ROOT/out/comp-shots" | grep android
