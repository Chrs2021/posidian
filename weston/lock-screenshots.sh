#!/bin/bash
# Home and lock screen screenshots without a phone: a headless Weston (pixman, so no
# GPU lens) built from the same titan-weston.patch in the Debian rootfs
# chroot, fed fake call and text data. PNGs in out/lock-shots/.
#   container exec titan_build_ubuntu bash /workspace/userspace/weston/lock-screenshots.sh
set -euo pipefail
CHROOT=/tmp/debian-rootfs
OUT=/workspace/out/lock-shots
cp /workspace/userspace/weston/titan-weston.patch "$CHROOT/tmp/"
chroot "$CHROOT" /bin/bash -euo pipefail <<'IN'
cd /src
rm -rf weston-hl /opt/weston-hl
tar xzf weston_10.0.1.orig.tar.gz
mv weston-10.0.1 weston-hl
cd weston-hl
patch -p1 -s < /tmp/titan-weston.patch
meson setup build --buildtype=release --prefix=/opt/weston-hl \
	-Dbackend-rdp=false -Dpipewire=false -Dremoting=false -Dxwayland=false \
	-Dcolor-management-lcms=false -Dcolor-management-colord=false -Dsystemd=false \
	-Dtest-junit-xml=false -Ddemo-clients=false -Dsimple-clients= \
	-Dbackend-x11=false -Dbackend-wayland=false -Dbackend-drm=false \
	-Dbackend-headless=true -Dbackend-default=headless \
	-Dshell-fullscreen=false -Dshell-ivi=false -Dshell-kiosk=false \
	-Dimage-jpeg=true -Dimage-webp=true >/tmp/hl-meson.log
ninja -C build >/tmp/hl-ninja.log
meson install -C build >/tmp/hl-install.log

export LD_LIBRARY_PATH=/opt/weston-hl/lib/aarch64-linux-gnu
export XDG_RUNTIME_DIR=/tmp/xdg
rm -rf "$XDG_RUNTIME_DIR" /tmp/shots; mkdir -p -m700 "$XDG_RUNTIME_DIR" /tmp/shots
cd /tmp/shots
printf '[core]\nidle-time=0\n[shell]\nhome=true\nhome-wallpaper=aurora\n' > /tmp/hl.ini
rm -f /run/titan-lockinfo /run/titan/locked /run/titan/lock.request
/opt/weston-hl/bin/weston --backend=headless-backend.so --use-pixman --width=720 \
	--height=720 --config=/tmp/hl.ini --debug --socket=wl-hl >/tmp/hl-weston.log 2>&1 &
W=$!
sleep 4
# Home first, with 2 unread texts (its glance pill), then the lock screen
printf 'call=none\ntexts=0\nunread=2\n' > /run/titan-lockinfo
sleep 6
WAYLAND_DISPLAY=wl-hl /opt/weston-hl/bin/weston-screenshooter >/dev/null 2>&1
mv "$(ls -t /tmp/shots/wayland-screenshot*.png | head -1)" /tmp/shots/0-home.done
touch /run/titan/lock.request
sleep 3
shot() {	# name, lockinfo lines (fake number: 555 0100)
	printf "$2" > /run/titan-lockinfo.new
	mv /run/titan-lockinfo.new /run/titan-lockinfo
	sleep 2
	WAYLAND_DISPLAY=wl-hl /opt/weston-hl/bin/weston-screenshooter >/dev/null 2>&1
	mv "$(ls -t /tmp/shots/wayland-screenshot*.png | head -1)" "/tmp/shots/$1.done"
}
shot 1-plain 'call=none\ntexts=0\n'
shot 2-texts 'call=none\ntexts=3\n'
shot 3-ringing 'call=ringing\ncaller=+1 555 0100\ntexts=3\n'
shot 4-active "call=active\ncaller=+1 555 0100\nsince=$(( $(date +%s) - 83 ))\ntexts=0\n"
kill $W
rm -f /run/titan-lockinfo /run/titan/locked
for f in /tmp/shots/*.done; do mv "$f" "${f%.done}.png"; done
IN
mkdir -p "$OUT"
cp "$CHROOT"/tmp/shots/*.png "$OUT/"
ls "$OUT"
