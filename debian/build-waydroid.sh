#!/bin/bash
# Build Waydroid and the binder libraries it needs as Debian 13 packages, from source
# (docs/waydroid.md). Debian 13 carries none of them. Sources: userspace/third_party/fetch.sh
# (libglibutil, libgbinder, gbinder-python, waydroid; pinned). From the project root:
#   userspace/debian/build-waydroid.sh   -> out/deb13/waydroid/*.deb
# Built in a copy of the Debian 13 tree (/tmp/waydroid-build), so the phone's sysroot doesn't
# get the build tools; build-slim.sh installs the packages from out/deb13/waydroid.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.build-waydroid.sh" <<'IN'
set -euo pipefail
B=/tmp/waydroid-build OUT=/workspace/out/deb13/waydroid TP=/workspace/userspace/third_party
[ -d $B ] || cp -a /tmp/debian13-rootfs $B
TOOLS="build-essential debhelper dh-python python3-all-dev python3-setuptools cython3 dpkg-dev
	fakeroot libglib2.0-dev pkgconf flex bison dh-apparmor"
if ! chroot $B dpkg -s $TOOLS >/dev/null 2>&1; then
	cp /etc/resolv.conf $B/etc/resolv.conf
	chroot $B apt-get update -qq
	chroot $B env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends $TOOLS >/dev/null
fi
rm -rf $B/src; mkdir -p $B/src $OUT; rm -f $OUT/*.deb
for p in libglibutil libgbinder gbinder-python waydroid; do
	# a clean copy: the packaging writes into the tree
	cp -a $TP/$p $B/src/$p; rm -rf $B/src/$p/.git
	echo "== $p"
	chroot $B sh -c "cd /src/$p && dpkg-buildpackage -b -uc -us -j\$(nproc)" > $B/src/$p.log 2>&1 ||
		{ tail -30 $B/src/$p.log; exit 1; }
	# the next one builds against this one's libraries
	debs=$(ls $B/src/*.deb | grep -v -E 'dbgsym|-tools_')
	chroot $B sh -c "dpkg -i $(echo $debs | sed "s#$B##g") >/dev/null 2>&1 || apt-get -f install -y -qq >/dev/null"
done
cp $B/src/*.deb $OUT/; rm -f $OUT/*dbgsym*
ls -la $OUT
IN
container exec titan_build_ubuntu bash /workspace/out/.build-waydroid.sh
