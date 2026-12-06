#!/bin/bash
# The Settings apps changed on 2026-11-28 (Android, Wi-Fi with its VPN tab, Display with its Lock
# tab) without a phone: titan-comp nested in a headless Weston, as android-shots.sh, each app a
# client of its own run, its tabs tapped (TABS_Y: the tab bar's height on the screen), and a
# stand-in for titan-waydroid's daemon (a Python socket answering `info` with a download under
# way). From the project root, after each app's build.sh:
#   userspace/titan-comp/settings-shots.sh   -> out/comp-shots/settings-*.png
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-comp-settings-shots.sh" <<'IN'
set -euo pipefail
C=/tmp/debian-rootfs
OV=/workspace/userspace/debian/overlay
[ -x $C/opt/weston-hl/bin/weston ] || { echo "no headless Weston: run userspace/weston/lock-screenshots.sh once"; exit 1; }
rm -rf $C/tmp/tc && mkdir -p $C/tmp/tc/home/.local/share/fonts $C/tmp/tc/shots
cp /workspace/out/titan-comp /workspace/out/titan-android-settings /workspace/out/titan-wifi-gui /workspace/out/titan-wallpaper $C/tmp/tc/
ln -s titan-wifi-gui $C/tmp/tc/titan-vpn
cp $OV/usr/local/share/fonts/atkinson-hyperlegible/*.ttf $C/tmp/tc/home/.local/share/fonts/
mkdir -p $C/tmp/tc/ui && cp $OV/usr/local/share/titan/ui/* $C/tmp/tc/ui/
cat > $C/tmp/tc/fake-daemon.py <<'FAKE'
# titan-waydroid's daemon, as far as the settings app asks it: canned answers
import json, os, socket, threading
P = "/tmp/tc/waydroid.sock"
INFO = {"state": "STOPPED", "running": False, "images_ready": True, "system_type": "GAPPS", "system_version": "20.0",
        "system_filename": "lineage-20.0-20260927-GAPPS-waydroid_arm64-system.zip", "system_datetime": 1790466910,
        "vendor_filename": "", "vendor_datetime": 1792664309, "images": {"system": 1326476767, "vendor": 147676229},
        "headless": "stop-sf", "props": {"ro.sf.lcd_density": "260", "persist.waydroid.multi_windows": "false"},
        "job": {"running": True, "what": "Android system", "got": 531000000, "total": 1326476767, "error": "", "finished": 0}}
ANS = {"info": json.dumps(INFO), "sizes": json.dumps({"images": 1474152996, "data": 2147483648, "overlay": 1048576}),
       "pids": "system_server 412 surfaceflinger 388 (running)",
       "versions": json.dumps([{"version": "20.0", "datetime": 1790466910, "size": 1326476767},
                               {"version": "18.1", "datetime": 1751042640, "size": 884683409},
                               {"version": "17.1", "datetime": 1658539234, "size": 908680142}])}
def serve(c):
    f = c.makefile("rw")
    for line in f:
        cmd = line.split(" ", 1)[0].strip()
        f.write("ok %s\n" % ANS.get(cmd, "") if cmd in ANS else "ok\n"); f.flush()
if os.path.exists(P): os.remove(P)
s = socket.socket(socket.AF_UNIX); s.bind(P); s.listen(8)
while True:
    c, _ = s.accept(); threading.Thread(target=serve, args=(c,), daemon=True).start()
FAKE
mountpoint -q $C/proc || mount -t proc proc $C/proc 2>/dev/null || true
trap 'umount $C/proc 2>/dev/null || true' EXIT
chroot $C /usr/bin/env TABS_Y="${TABS_Y:-150}" /bin/bash -euo pipefail <<'RUN'
export HOME=/tmp/tc/home XDG_RUNTIME_DIR=/tmp/tc/xdg TITAN_UI_ASSETS=/tmp/tc/ui TITAN_WAYDROID_SOCK=/tmp/tc/waydroid.sock
export LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe NO_AT_BRIDGE=1 GTK_A11Y=none
rm -rf $XDG_RUNTIME_DIR && mkdir -p -m700 $XDG_RUNTIME_DIR
fc-cache -f $HOME/.local/share/fonts >/dev/null 2>&1 || true
python3 /tmp/tc/fake-daemon.py & F=$!
printf '[core]\nidle-time=0\n[shell]\nhome=false\npanel-position=none\nbackground-color=0xff000000\n' > /tmp/tc/hl.ini
LD_LIBRARY_PATH=/opt/weston-hl/lib/aarch64-linux-gnu /opt/weston-hl/bin/weston \
	--backend=headless-backend.so --use-pixman --width=720 --height=720 \
	--config=/tmp/tc/hl.ini --socket=wl-hl > /tmp/tc/weston.log 2>&1 &
W=$!
sleep 3
S=/tmp/tc/shots
Y=$TABS_Y
tap() { echo "$1:drag=$2,$Y,$2,$Y,60"; }
# each app: its first tab, then each other tab tapped (the tab bar spans the width)
run() { # name, command, tab count
	local name=$1 cmd=$2 n=$3 t=9 i
	local script="7:shot=$S/settings-$name-1.png"
	for i in $(seq 2 "$n"); do
		local x=$(( (2 * i - 1) * 720 / (2 * n) ))
		script="$script; $(tap $t $x); $((t + 2)):shot=$S/settings-$name-$i.png"
		t=$((t + 3))
	done
	script="$script; $((t + 1)):quit"
	WAYLAND_DISPLAY=wl-hl TITAN_COMP_SIZE=720x720 TITAN_COMP_SOUNDS=0 TITAN_COMP_STATS=0 TITAN_COMP_SCRIPT="$script" \
		timeout 90 /tmp/tc/titan-comp -c "$cmd" > /tmp/tc/$name.log 2>&1 || true
	grep -E 'screenshot|panic|error' /tmp/tc/$name.log | sed 's/^.*\(INFO\|WARN\|ERROR\) //' | head -8
}
run android /tmp/tc/titan-android-settings 4
run wifi /tmp/tc/titan-wifi-gui 2
run vpn /tmp/tc/titan-vpn 1
run display /tmp/tc/titan-wallpaper 2
kill $W $F 2>/dev/null || true
RUN
mkdir -p /workspace/out/comp-shots
rm -f /workspace/out/comp-shots/settings-*.png
cp $C/tmp/tc/shots/settings-*.png /workspace/out/comp-shots/ 2>/dev/null || true
ls /workspace/out/comp-shots/settings-*.png
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-comp-settings-shots.sh
