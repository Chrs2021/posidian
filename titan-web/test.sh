#!/bin/bash
# titan-web headless: in the Debian rootfs chroot, a headless Weston hosts titan-comp nested at
# 720x720 (llvmpipe), which runs titan-web; Chromium is stood in for by test/mock-engine.py (the
# DevTools protocol on fds 3 and 4, a window with app_id titan-web-page). TITAN_COMP_SCRIPT taps
# the bar, types into the address page and opens the switcher; frames go to out/web-test/.
# From the project root, after userspace/titan-comp/build.sh and userspace/titan-web/build.sh:
#   userspace/titan-web/test.sh
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-web-test.sh" <<'IN'
set -eu
C=/tmp/debian-rootfs
OV=/workspace/userspace/debian/overlay
rm -rf $C/tmp/tc/web && mkdir -p $C/tmp/tc/web/shots $C/tmp/tc/web/home/.local/share/titan-web $C/tmp/tc/web/home/.local/share/fonts $C/tmp/tc/ui
cp /workspace/out/titan-comp /workspace/out/titan-web /workspace/userspace/titan-web/test/mock-engine.py $C/tmp/tc/web/
cp $OV/usr/local/share/titan/ui/* $C/tmp/tc/ui/
cp $OV/usr/local/share/fonts/atkinson-hyperlegible/*.ttf $C/tmp/tc/web/home/.local/share/fonts/
echo '{"tabs": ["https://example.org/news", "https://titan.test/docs"], "active": 1}' > $C/tmp/tc/web/home/.local/share/titan-web/session.json
chroot $C /bin/bash -eu <<'RUN'
export HOME=/tmp/tc/web/home XDG_RUNTIME_DIR=/tmp/tc/xdg-web LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe NO_AT_BRIDGE=1 GTK_A11Y=none TITAN_UI_ASSETS=/tmp/tc/ui
rm -rf $XDG_RUNTIME_DIR && mkdir -p -m700 $XDG_RUNTIME_DIR
fc-cache -f $HOME/.local/share/fonts >/dev/null 2>&1 || true
printf '[core]\nidle-time=0\n[shell]\nhome=false\npanel-position=none\nbackground-color=0xff000000\n' > /tmp/tc/web/hl.ini
LD_LIBRARY_PATH=/opt/weston-hl/lib/aarch64-linux-gnu /opt/weston-hl/bin/weston --backend=headless-backend.so --use-pixman --width=720 --height=720 --config=/tmp/tc/web/hl.ini --socket=wl-web > /tmp/tc/web/weston.log 2>&1 &
W=$!; sleep 3
S=/tmp/tc/web/shots
# the bar's centres (y 664): pill x 299, tabs 552, menu 662; evdev: Esc 1, Enter 28, r 19 u 22 s 31 t 20
SCRIPT="9:shot=$S/1-browse.png; 9.5:drag=299,664,299,664,80; 12:shot=$S/2-address.png; 12.5:key=19; 12.8:key=22; 13.1:key=31; 13.4:key=20; 15:shot=$S/3-typed.png; 15.5:key=28; 18:shot=$S/4-searched.png; 18.5:drag=552,664,552,664,80; 22:shot=$S/5-tabs.png; 22.5:key=1; 24:drag=662,664,662,664,80; 27:shot=$S/6-menu.png; 27.5:key=1; 29:shot=$S/7-browse-again.png; 29.5:open; 33:shot=$S/8-switcher.png; 34:quit"
WAYLAND_DISPLAY=wl-web TITAN_COMP_SOCKET=tc-web TITAN_COMP_SIZE=720x720 TITAN_COMP_STATS=0 TITAN_COMP_IDLE=0 TITAN_COMP_SOUNDS=0 \
 TITAN_COMP_SHELL_SOCK=/tmp/tc/web/shell.sock TITAN_COMP_PAGE_SOCK=/tmp/tc/web/page.sock TITAN_COMP_SCRIPT="$SCRIPT" \
 timeout -k 5 60 /tmp/tc/web/titan-comp -c "TITAN_WEB_ENGINE=/tmp/tc/web/mock-engine.py MOCK_LOG=/tmp/tc/web/engine.log /tmp/tc/web/titan-web" > /tmp/tc/web/comp.log 2>&1 || true
kill $W 2>/dev/null || true
sed "s/\x1b\[[0-9;]*m//g" /tmp/tc/web/comp.log | grep -iE "panic|critical|error|warn|page:|titan-web" | grep -v xkbcommon | cut -c1-200 | head -20
echo "--- engine calls"; cut -d' ' -f1-2 /tmp/tc/web/engine.log | sort | uniq -c | sort -rn | head -30
echo "--- navigations"; grep -E "Page.navigate |createTarget" /tmp/tc/web/engine.log | cut -c1-160
echo "--- session"; cat /tmp/tc/web/home/.local/share/titan-web/session.json; echo; cat /tmp/tc/web/home/.local/share/titan-web/history.json 2>/dev/null | cut -c1-300; echo
RUN
mkdir -p /workspace/out/web-test; rm -f /workspace/out/web-test/*.png; cp $C/tmp/tc/web/shots/*.png /workspace/out/web-test/ 2>/dev/null || true; ls /workspace/out/web-test
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-web-test.sh
