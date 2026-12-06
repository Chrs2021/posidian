#!/bin/bash
# debootstrap for the suite being built: the container's own (Ubuntu 20.04, 1.0.118) for
# bookworm; for trixie, trixie's debootstrap: the old one has no trixie script, and trixie's
# base-files carries the merged-/usr links itself, which it can't unpack over its own ("file
# already exists"). Trixie's is fetched once into /opt/debootstrap-trixie, checked against the
# trixie index, whose hash is checked against the Release signed by the 12/bookworm archive key
# (keys/bookworm-keyring.gpg).
# Usage: debootstrap.sh [debootstrap options] SUITE TARGET MIRROR
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
suite=
for a in "$@"; do case $a in -*) ;; *) suite=$a; break ;; esac; done
# the host's own where it knows the suite (a Debian 13 host, the release build's: ci/README.md)
if [ "$suite" != trixie ] || [ -f /usr/share/debootstrap/scripts/trixie ]; then
	exec debootstrap "$@"
fi
D=/opt/debootstrap-trixie
if [ ! -x $D/usr/sbin/debootstrap ]; then
	M=http://deb.debian.org/debian
	T=$(mktemp -d)
	curl -sfL $M/dists/trixie/InRelease -o $T/InRelease
	# exit status 2: the 13/trixie keys' signatures can't be checked here; the 12 one must be good
	v=$(gpgv --keyring "$HERE/keys/bookworm-keyring.gpg" --output $T/Release $T/InRelease 2>&1 || true)
	grep -q 'Good signature from "Debian Archive Automatic Signing Key (12/bookworm)' <<<"$v" ||
		{ echo "trixie Release: no good signature" >&2; exit 1; }
	curl -sfL $M/dists/trixie/main/binary-arm64/Packages.xz -o $T/Packages.xz
	want=$(awk '/^SHA256:/{f=1;next} /^[A-Z]/{f=0} f && $3=="main/binary-arm64/Packages.xz"{print $1}' $T/Release)
	echo "$want  $T/Packages.xz" | sha256sum -c --quiet
	read -r file sum < <(xzcat $T/Packages.xz | awk '/^Package: debootstrap$/{p=1} p&&/^Filename:/{f=$2} p&&/^SHA256:/{print f, $2; exit}')
	curl -sfL "$M/$file" -o $T/debootstrap.deb
	echo "$sum  $T/debootstrap.deb" | sha256sum -c --quiet
	rm -rf $D && mkdir -p $D && dpkg-deb -x $T/debootstrap.deb $D
	rm -rf $T
fi
DEBOOTSTRAP_DIR=$D/usr/share/debootstrap exec $D/usr/sbin/debootstrap "$@"
