#!/bin/bash
# Build the two libraries the image needs newer than Debian 13 has, for Debian 13, into
# out/deb13-libs (a /usr/local tree build-slim.sh copies in; docs/debian.md, "The community
# edition"):
#   libcamera 0.7.2 with our patch (userspace/libcamera/0001-titan-pocket.patch): the simple
#     pipeline, the software ISP, the GStreamer element, cam and the V4L2 compatibility layer
#     (Debian 13 has 0.4.0)
#   gtk4-layer-shell 1.3.0, which titan-shell and titan-ime link against (Debian 13 has 1.0.4)
# Built natively in the container's Debian 13 tree (/tmp/debian13-rootfs, arm64), which gets
# their build dependencies. Sources, both already on hand (nothing is downloaded here but Debian's
# packages):
#   out/libcamera-src         libcamera v0.7.2 with our patch applied (from the phone's
#                             /root/src/libcamera; the patch reverses cleanly)
#   out/gtk4-layer-shell/gtk4-layer-shell-1.3.0   upstream's v1.3.0 release
# Run on the Mac from the project root:  userspace/debian/build-libs13.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
[ -f out/libcamera-src/meson.build ] || { echo "missing out/libcamera-src (libcamera v0.7.2 + 0001-titan-pocket.patch)" >&2; exit 1; }
grep -q "version : '0.7.2'" out/libcamera-src/meson.build || { echo "out/libcamera-src isn't libcamera 0.7.2" >&2; exit 1; }
(cd out/libcamera-src && patch -p1 -R --dry-run -s < ../../userspace/libcamera/0001-titan-pocket.patch) ||
	{ echo "out/libcamera-src lacks userspace/libcamera/0001-titan-pocket.patch" >&2; exit 1; }
[ -f out/gtk4-layer-shell/gtk4-layer-shell-1.3.0/meson.build ] || { echo "missing out/gtk4-layer-shell/gtk4-layer-shell-1.3.0" >&2; exit 1; }
container exec titan_build_ubuntu bash -c '
set -euo pipefail
C=/tmp/debian13-rootfs
[ -d $C/etc/apt ] || { echo "no Debian 13 tree at $C" >&2; exit 1; }
# (no /proc or /dev mounts: the container may not mount, and apt and meson manage without, as
# the chroot in build-slim.sh does)
cp /etc/resolv.conf $C/etc/resolv.conf
rm -rf $C/src/libcamera $C/src/gtk4-layer-shell $C/stage
mkdir -p $C/src
cp -a /workspace/out/libcamera-src $C/src/libcamera
rm -rf $C/src/libcamera/build
cp -a /workspace/out/gtk4-layer-shell/gtk4-layer-shell-1.3.0 $C/src/gtk4-layer-shell
chroot $C /bin/bash -euo pipefail <<IN
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq meson ninja-build pkg-config g++ python3-yaml python3-ply python3-jinja2 \
	libyaml-dev libudev-dev libevent-dev libgnutls28-dev openssl \
	libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
	libjpeg-dev libtiff-dev libdrm-dev libegl-dev libgles-dev libgbm-dev \
	libgtk-4-dev libwayland-dev wayland-protocols >/dev/null
cd /src/libcamera
meson setup build --prefix=/usr/local --buildtype=release \
	-Dpipelines=simple -Dipas=simple -Dsoftisp-gpu=enabled \
	-Dgstreamer=enabled -Dcam=enabled -Dqcam=disabled -Dv4l2=enabled \
	-Dpycamera=disabled -Ddocumentation=disabled -Dtest=false \
	-Dlc-compliance=disabled -Dtracing=disabled >/dev/null
ninja -C build >/dev/null
DESTDIR=/stage ninja -C build install >/dev/null
cd /src/gtk4-layer-shell
meson setup build --prefix=/usr/local --buildtype=release \
	-Dexamples=false -Ddocs=false -Dtests=false -Dsmoke-tests=false \
	-Dintrospection=false -Dvapi=false >/dev/null
ninja -C build >/dev/null
DESTDIR=/stage ninja -C build install >/dev/null
IN
rm -rf /workspace/out/deb13-libs
cp -a $C/stage /workspace/out/deb13-libs
find /workspace/out/deb13-libs -name "*.so*" -type f | sed "s#/workspace/out/deb13-libs##"
'
