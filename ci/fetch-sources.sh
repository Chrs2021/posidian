#!/bin/bash
# Fetch the upstream sources the release build needs and the repository doesn't carry (on the Mac
# they were fetched once into out/): e2fsprogs and Waydroid's (third_party/fetch.sh), libcamera
# v0.7.2 with our patch (out/libcamera-src, for debian/build-libs13.sh) and gtk4-layer-shell
# 1.3.0 (out/gtk4-layer-shell), checked against the checksum of the one the phone's builds used.
# Then gtk4-layer-shell in the Debian 13 tree into out/gtk4-layer-shell/stage, which titan-shell
# and titan-ime link against (on the Mac built once by hand, for Debian 12; same options as
# build-libs13.sh's). Needs /tmp/debian13-rootfs (ci/sysroot.sh). Run on the build host:
#   ci/fetch-sources.sh
set -euo pipefail
O=/workspace/out
sh /workspace/userspace/third_party/fetch.sh

if [ ! -f $O/libcamera-src/meson.build ]; then
	rm -rf $O/libcamera-src
	git clone -q --depth 1 --branch v0.7.2 https://git.libcamera.org/libcamera/libcamera.git $O/libcamera-src
	git -C $O/libcamera-src apply /workspace/userspace/libcamera/0001-titan-pocket.patch
fi

L=$O/gtk4-layer-shell
mkdir -p $L
if [ ! -f $L/v1.3.0.tar.gz ]; then
	curl -fsSL -o $L/v1.3.0.tar.gz https://github.com/wmww/gtk4-layer-shell/archive/refs/tags/v1.3.0.tar.gz
fi
echo "1ebb01ab14e98afd1727f68f64981c37bd23305b1f131f5667c02b94cf593192  $L/v1.3.0.tar.gz" | sha256sum -c --quiet
[ -d $L/gtk4-layer-shell-1.3.0 ] || tar -C $L -xzf $L/v1.3.0.tar.gz

if [ ! -f $L/stage/usr/local/lib/aarch64-linux-gnu/libgtk4-layer-shell.so.1.3.0 ]; then
	C=/tmp/debian13-rootfs
	rm -rf $C/src/gtk4-layer-shell $C/stage-ls
	mkdir -p $C/src
	cp -a $L/gtk4-layer-shell-1.3.0 $C/src/gtk4-layer-shell
	chroot $C /bin/bash -euo pipefail <<'IN'
export DEBIAN_FRONTEND=noninteractive
apt-get install -y -qq --no-install-recommends meson ninja-build pkg-config gcc libgtk-4-dev \
	libwayland-dev wayland-protocols >/dev/null
cd /src/gtk4-layer-shell
meson setup build --prefix=/usr/local --buildtype=release \
	-Dexamples=false -Ddocs=false -Dtests=false -Dsmoke-tests=false \
	-Dintrospection=false -Dvapi=false >/dev/null
ninja -C build >/dev/null
DESTDIR=/stage-ls ninja -C build install >/dev/null
IN
	rm -rf $L/stage && cp -a $C/stage-ls $L/stage
	rm -rf $C/stage-ls $C/src/gtk4-layer-shell
fi
# the tests of the programs that link it run in the tree with it in /tmp/tc/lib (as
# titan-comp/screenshots.sh leaves it on the Mac)
mkdir -p /tmp/debian13-rootfs/tmp/tc/lib
cp -a $L/stage/usr/local/lib/aarch64-linux-gnu/. /tmp/debian13-rootfs/tmp/tc/lib/
echo "sources ready"
