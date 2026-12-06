#!/bin/bash
# Make the Debian 13 tree every program's build.sh links against and runs its tests in
# (ci/README.md): /tmp/debian13-rootfs, arm64, with the packages of both of the Mac's build trees
# (ci/sysroot-trixie.txt: apt-mark showmanual in its Debian 13 tree, plus what its Debian 12 one
# has under Debian 13's names). /tmp/debian-rootfs, the Debian 12 tree the older build.sh scripts
# name, is a link to it: a release is all Debian 13. Run as root on the build host:
#   ci/sysroot.sh
set -euo pipefail
CI=$(cd "$(dirname "$0")" && pwd)
SUITE=trixie
C=/tmp/debian13-rootfs
M=http://deb.debian.org/debian
# the host's own Debian keys on a Debian host, else the repository's copy (as build-rootfs.sh)
K=/usr/share/keyrings/debian-archive-keyring.gpg
[ -f $K ] || K=/workspace/userspace/debian/keys/bookworm-keyring.gpg
if [ ! -x "$C/usr/bin/apt-get" ]; then
	rm -rf "$C"
	/workspace/userspace/debian/debootstrap.sh --arch=arm64 --variant=minbase --components=main,contrib \
		--keyring=$K --include=ca-certificates \
		"$SUITE" "$C" "$M" > /tmp/debootstrap-$SUITE.log 2>&1 ||
		{ tail -40 /tmp/debootstrap-$SUITE.log; tail -40 "$C/debootstrap/debootstrap.log" 2>/dev/null; exit 1; }
fi
cat > "$C/etc/apt/sources.list" <<EOF
deb $M $SUITE main contrib non-free-firmware
deb $M $SUITE-updates main contrib non-free-firmware
deb http://security.debian.org/debian-security $SUITE-security main contrib non-free-firmware
EOF
cp /etc/resolv.conf "$C/etc/resolv.conf"
# no daemons start in the tree
printf '#!/bin/sh\nexit 101\n' > "$C/usr/sbin/policy-rc.d"; chmod 755 "$C/usr/sbin/policy-rc.d"
for m in proc sys dev; do mountpoint -q "$C/$m" || mount --bind "/$m" "$C/$m"; done
trap 'for m in dev sys proc; do umount -l "$C/$m" 2>/dev/null || true; done' EXIT
chroot "$C" apt-get update -qq
chroot "$C" env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
	$(grep -v '^#' "$CI/sysroot-$SUITE.txt") >/dev/null
chroot "$C" apt-get clean
rm -f "$C/usr/sbin/policy-rc.d"
for m in dev sys proc; do umount -l "$C/$m"; done
trap - EXIT
rm -rf /tmp/debian-rootfs && ln -s debian13-rootfs /tmp/debian-rootfs
du -sxh "$C"
