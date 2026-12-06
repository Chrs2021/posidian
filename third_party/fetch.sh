#!/bin/sh
# Fetch the upstream sources userspace/build.sh builds but the repository doesn't carry:
# e2fsprogs 1.47.1, unpacked unchanged into third_party/e2fsprogs (tinyalsa 2.0.0 is carried,
# with our patch applied). The tarball is checked against the one the phone's tools were built
# from (kernel.org's) or SourceForge's copy of the release, packed differently with the same
# files (compared 2026-12-05): GitHub's runners can't always reach kernel.org.
# Run from anywhere:  userspace/third_party/fetch.sh
set -eu
D="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$D/dl"
E=e2fsprogs-1.47.1
SUMS="0d2e0bf80935c3392b73a60dbff82d8a6ef7ea88b806c2eea964b6837d3fd6c2
9afcd201f39429d2db2492aeb13dba5e75d6cc50682b732dca35643bd5f092e3"
if [ ! -f "$D/dl/$E.tar.gz" ]; then
	for u in https://cdn.kernel.org/pub/linux/kernel/people/tytso/e2fsprogs/v1.47.1 \
		https://mirrors.edge.kernel.org/pub/linux/kernel/people/tytso/e2fsprogs/v1.47.1 \
		https://downloads.sourceforge.net/project/e2fsprogs/e2fsprogs/v1.47.1; do
		curl -fsSL --connect-timeout 20 -o "$D/dl/$E.tar.gz.part" "$u/$E.tar.gz" && break
	done
	mv "$D/dl/$E.tar.gz.part" "$D/dl/$E.tar.gz"
fi
got=$( (shasum -a 256 "$D/dl/$E.tar.gz" 2>/dev/null || sha256sum "$D/dl/$E.tar.gz") | cut -d' ' -f1)
echo "$SUMS" | grep -qx "$got" || { echo "$E: checksum mismatch" >&2; exit 1; }
if [ ! -d "$D/e2fsprogs" ]; then
	tar -C "$D" -xzf "$D/dl/$E.tar.gz"
	mv "$D/$E" "$D/e2fsprogs"
fi
echo "third_party: e2fsprogs ready"

# Waydroid and the binder libraries it needs (userspace/debian/build-waydroid.sh; docs/waydroid.md),
# each at a pinned commit
git_at() { # dir url commit
	[ -d "$D/$1/.git" ] || git clone -q "$2" "$D/$1"
	git -C "$D/$1" cat-file -e "$3^{commit}" 2>/dev/null || git -C "$D/$1" fetch -q origin
	git -C "$D/$1" checkout -q "$3"
}
git_at libglibutil https://github.com/sailfishos/libglibutil.git 200226596c201bb9e8a768284137c3ed33e2303f
git_at libgbinder https://github.com/mer-hybris/libgbinder.git 75bb35c210f705a8ecd767f341d6dfae5ed529b9 # 1.1.56
git_at gbinder-python https://github.com/waydroid/gbinder-python.git 86b8feba4cacd0952b010d1c3af6a29a0c146ced # 1.3.1
git_at waydroid https://github.com/waydroid/waydroid.git 5b7e2e71be3f6bfaaaab3b461251dacaf1ce4991 # 1.6.3
echo "third_party: Waydroid sources ready"
