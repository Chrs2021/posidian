#!/bin/bash
# Build the Titan Pocket Weston: Debian 12's Weston 10.0.1 source plus
# titan-weston.patch (dock protocol + shell plugin support, panel with
# battery/Wi-Fi indicators, centered clock, dock, wallpaper reload). Installs
# to /usr/local in a staging tree: out/weston-stage/usr/local/...
#
#   container exec titan_build_ubuntu bash /workspace/userspace/weston/build.sh
#
# Runs inside the Debian rootfs build chroot, which needs deb-src, the source
# in /src (apt-get source weston) and apt-get build-dep weston.
#
# The whole compositor is rebuilt (not only the shell client) because the
# shell plugin must match libweston exactly.
set -euo pipefail
CHROOT=/tmp/debian-rootfs
HERE=/workspace/userspace/weston
STAGE=/workspace/out/weston-stage

cp "$HERE/titan-weston.patch" "$CHROOT/tmp/"
chroot "$CHROOT" /bin/bash -euo pipefail <<'IN'
umask 022
cd /src
rm -rf weston-titan /tmp/weston-stage
tar xzf weston_10.0.1.orig.tar.gz
mv weston-10.0.1 weston-titan
cd weston-titan
patch -p1 < /tmp/titan-weston.patch
meson setup build --buildtype=release --prefix=/usr/local \
	--libdir=lib/aarch64-linux-gnu \
	-Dbackend-rdp=false -Dpipewire=false -Dremoting=false \
	-Dxwayland=false -Dcolor-management-lcms=false \
	-Dcolor-management-colord=false -Dsystemd=false \
	-Dtest-junit-xml=false -Ddemo-clients=false -Dsimple-clients= \
	-Dbackend-x11=false -Dbackend-wayland=false -Dbackend-headless=false \
	-Dbackend-default=drm -Dshell-fullscreen=false -Dshell-ivi=false \
	-Dshell-kiosk=false -Dimage-jpeg=true -Dimage-webp=true \
	>/tmp/weston-meson.log
# the logs stay quiet; a failure shows its errors (and stops the build)
ninja -C build >/tmp/weston-ninja.log ||
	{ grep -B2 -A6 -E "error|FAILED" /tmp/weston-ninja.log | head -60 >&2; exit 1; }
DESTDIR=/tmp/weston-stage meson install -C build --strip >/tmp/weston-install.log
IN
rm -rf "$STAGE"
cp -a "$CHROOT/tmp/weston-stage" "$STAGE"
chmod -R u+rwX,go+rX-w "$STAGE"
du -sh "$STAGE"
# install on a running phone (as root:root, without macOS metadata):
#   container exec titan_build_ubuntu tar -C /workspace/out/weston-stage \
#     --owner=0 --group=0 -cf - usr/local | ssh root@PHONE 'tar -C / -xf - && ldconfig'

