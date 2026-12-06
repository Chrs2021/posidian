#!/bin/bash
# Render one UI page to a PNG, headless, for pixel-for-pixel comparisons (the Rust titan-ui port
# against the Python titan_ui4/titan_water4 it copies). Runs inside the build container, in the
# Debian rootfs chroot that userspace/titan-comp/screenshots.sh prepares (/tmp/tc: the headless
# Weston, fonts, gtk4-layer-shell), on Mesa's software renderer, nothing animating:
#   container exec titan_build_ubuntu bash /workspace/userspace/titan-comp/uirender.sh NAME 'COMMAND'
# -> /workspace/out/ui-diff/NAME.png. COMMAND runs in the chroot as titan-comp's only client, e.g.
# '/tmp/tc/titan-shell-test controls'. The Python modules come from the overlay (PY_SRC
# overrides) and the shared UI files from /usr/local/share/titan/ui in it (copied to /tmp/tc/ui,
# TITAN_UI_ASSETS); AT (default 10) is when the frame is taken, in seconds.
set -euo pipefail
NAME=$1
CMD=$2
C=/tmp/debian-rootfs
OV=/workspace/userspace/debian/overlay
PY_SRC=${PY_SRC:-$OV/usr/local/lib/python3.11/dist-packages}
[ -d $C/tmp/tc/lib ] || { echo "run userspace/titan-comp/screenshots.sh once first"; exit 1; }
mkdir -p $C/tmp/tc/py $C/tmp/tc/ui $C/tmp/tc/shots /workspace/out/ui-diff
cp $PY_SRC/titan_*.py $C/tmp/tc/py/
rm -rf $C/tmp/tc/ui/* && cp -a $OV/usr/local/share/titan/ui/. $C/tmp/tc/ui/ 2>/dev/null || true
cp /workspace/out/titan-comp /workspace/userspace/titan-comp/shell/titan-shell-test $C/tmp/tc/
[ -x /workspace/out/titan-ui-demo ] && cp /workspace/out/titan-ui-demo $C/tmp/tc/ || true
rm -f $C/tmp/tc/shots/ui.png
chroot $C /usr/bin/env NAME="$NAME" CMD="$CMD" AT="${AT:-10}" /bin/bash -eu <<'RUN'
export HOME=/tmp/tc/home XDG_RUNTIME_DIR=/tmp/tc/xdg-ui PYTHONPATH=/tmp/tc/py TITAN_LS_LIB=/tmp/tc/lib
export LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe NO_AT_BRIDGE=1 GTK_A11Y=none
export TITAN_UI_ASSETS=/tmp/tc/ui TITAN_SHELL_TEST_STATIC=1
rm -rf $XDG_RUNTIME_DIR && mkdir -p -m700 $XDG_RUNTIME_DIR
LD_LIBRARY_PATH=/opt/weston-hl/lib/aarch64-linux-gnu /opt/weston-hl/bin/weston --backend=headless-backend.so \
	--use-pixman --width=720 --height=720 --config=/tmp/tc/hl.ini --socket=wl-ui > /tmp/tc/ui-weston.log 2>&1 &
W=$!
sleep 3
WAYLAND_DISPLAY=wl-ui TITAN_COMP_SIZE=720x720 TITAN_COMP_STATS=0 \
	TITAN_COMP_SCRIPT="$AT:shot=/tmp/tc/shots/ui.png; $((${AT%.*} + 1)):quit" \
	timeout 60 /tmp/tc/titan-comp -c "$CMD" > /tmp/tc/ui-$NAME.log 2>&1 || true
kill $W 2>/dev/null || true
grep -h -A4 Traceback /tmp/tc/ui-$NAME.log | head -12 || true
RUN
cp $C/tmp/tc/shots/ui.png /workspace/out/ui-diff/$NAME.png
echo "/workspace/out/ui-diff/$NAME.png"
