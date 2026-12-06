#!/bin/bash
# titan-ime headless: in the Debian rootfs chroot, a headless Weston hosts titan-comp nested at
# 720x720 (llvmpipe), which runs titan-ime and a GTK 4 text field near the bottom
# (test/entry-app.py). TITAN_COMP_SCRIPT types, taps a word, taps Sym, taps an emoji; frames go to
# out/ime-test/. From the project root, after userspace/titan-comp/build.sh and
# userspace/titan-ime/build.sh:   userspace/titan-ime/test.sh
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-ime-test.sh" <<'IN'
set -eu
C=/tmp/debian-rootfs
OV=/workspace/userspace/debian/overlay
T=/tmp/tc/ime
rm -rf $C$T && mkdir -p $C$T/shots $C$T/home/.local/share/fonts $C$T/dict $C/tmp/tc/ui $C/tmp/tc/lib
cp /workspace/out/titan-comp /workspace/out/titan-ime /workspace/userspace/titan-ime/test/entry-app.py $C$T/
cp /workspace/out/titan-ime-dict/* $C$T/dict/
cp $OV/usr/local/share/titan/ui/* $C/tmp/tc/ui/
cp -a /workspace/out/gtk4-layer-shell/stage/usr/local/lib/aarch64-linux-gnu/. $C/tmp/tc/lib/
cp $OV/usr/local/share/fonts/atkinson-hyperlegible/*.ttf $C$T/home/.local/share/fonts/
echo "$IME_SCRIPT" > $C$T/script
# the phone's keymap (Sym is Control_R there; without it Sym is Menu and opens the field's menu)
cp $OV/usr/share/X11/xkb/symbols/titanpocket $C/usr/share/X11/xkb/symbols/titanpocket
chroot $C /bin/bash -eu <<'RUN'
T=/tmp/tc/ime
export HOME=$T/home XDG_RUNTIME_DIR=/tmp/tc/xdg-ime LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe NO_AT_BRIDGE=1 GTK_A11Y=none TITAN_UI_ASSETS=/tmp/tc/ui
rm -rf $XDG_RUNTIME_DIR && mkdir -p -m700 $XDG_RUNTIME_DIR
fc-cache -f $HOME/.local/share/fonts >/dev/null 2>&1 || true
printf '[core]\nidle-time=0\n[shell]\nhome=false\npanel-position=none\nbackground-color=0xff000000\n' > $T/hl.ini
LD_LIBRARY_PATH=/opt/weston-hl/lib/aarch64-linux-gnu /opt/weston-hl/bin/weston --backend=headless-backend.so --use-pixman --width=720 --height=720 --config=$T/hl.ini --socket=wl-ime > $T/weston.log 2>&1 &
W=$!; sleep 3
RUST_LOG=info,titan_comp::ime=debug WAYLAND_DISPLAY=wl-ime TITAN_COMP_SOCKET=tc-ime TITAN_COMP_SIZE=720x720 TITAN_COMP_STATS=0 TITAN_COMP_IDLE=0 TITAN_COMP_SOUNDS=0 \
 TITAN_COMP_SHELL_SOCK=$T/shell.sock TITAN_COMP_PAGE_SOCK=$T/page.sock TITAN_COMP_IME_SOCK=$T/ime.sock TITAN_COMP_SCRIPT="$(cat $T/script)" \
 timeout -k 5 70 $T/titan-comp --keep "LD_LIBRARY_PATH=/tmp/tc/lib TITAN_IME_DICT=$T/dict TITAN_COMP_IME_SOCK=$T/ime.sock $T/titan-ime" -c "sleep 3; python3 $T/entry-app.py" > $T/comp.log 2>&1 || true
kill $W 2>/dev/null || true
sed "s/\x1b\[[0-9;]*m//g" $T/comp.log | grep -iE "panic|critical|error|warn|ime|Traceback" | grep -v -E "xkbcommon|smithay::backend" | cut -c1-220 | head -30
echo "--- learned"; cat $T/home/.local/share/titan-ime/learned.json 2>/dev/null || true; echo
echo "--- recent"; cat $T/home/.local/share/titan-ime/recent.json 2>/dev/null || true; echo
RUN
mkdir -p /workspace/out/ime-test; rm -f /workspace/out/ime-test/*.png; cp $C/tmp/tc/ime/shots/*.png /workspace/out/ime-test/ 2>/dev/null || true; ls /workspace/out/ime-test
IN
container exec titan_build_ubuntu env IME_SCRIPT="${IME_SCRIPT:?set IME_SCRIPT}" bash /workspace/out/.titan-ime-test.sh
