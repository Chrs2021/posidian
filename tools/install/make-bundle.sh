#!/bin/bash
# Put a release folder together for tools/install/posidian-install.py (docs/install.md):
#   tools/install/make-bundle.sh BOOT_IMG RESCUE_IMG SYSTEM_EROFS NAME [OUT]
# BOOT_IMG: a 6.12 boot image with the AVB footer (tools/mainline/mkboot.sh, QUIET=1 DEBIAN=1);
# RESCUE_IMG: the same kernel's rescue image (mkboot.sh without DEBIAN=1: always the ramdisk's
# rescue shell), which the installer's uninstall step boots to put the partition table back;
# SYSTEM_EROFS: a community image (COMMUNITY=1 IMAGE=1 SUITE=trixie build-slim.sh);
# NAME: the image's name on the phone (e.g. deb13-20261201a). OUT defaults to out/release/NAME.
# Adds the static mkfs.ext4 the phone's ramdisk lacks (userspace/build.sh builds it), NAME and
# SHA256SUMS.
set -euo pipefail
cd "$(dirname "$0")/../.."
[ $# -ge 4 ] || { sed -n 2,10p "$0" >&2; exit 1; }
BOOT=$1 RESCUE=$2 IMG=$3 NAME=$4 OUT=${5:-out/release/$4}
MKFS=userspace/build/bin/mkfs.ext4
[[ $NAME =~ ^[A-Za-z0-9._-]+$ ]] || { echo "bad name $NAME" >&2; exit 1; }
for f in "$BOOT" "$RESCUE" "$IMG" "$MKFS"; do [ -f "$f" ] || { echo "missing $f" >&2; exit 1; }; done
[ "$(tail -c 64 "$BOOT" | head -c 4)" = AVBf ] || { echo "$BOOT has no AVB footer (tools/mainline/avb-footer.py)" >&2; exit 1; }
CMDLINE=$(strings -n 8 "$BOOT" | grep -m1 'bootopt=' || true)   # (grep -m1 ends the pipe early: SIGPIPE)
[[ " $CMDLINE " == *" titan.root "* ]] || { echo "$BOOT: no titan.root on its command line (DEBIAN=1 mkboot.sh)" >&2; exit 1; }
# a release boots quietly (QUIET=1 mkboot.sh; the image's half is COMMUNITY=1)
[[ " $CMDLINE " == *" quiet "* ]] || { echo "$BOOT: not a quiet boot image (QUIET=1 mkboot.sh)" >&2; exit 1; }
[ "$(tail -c 64 "$RESCUE" | head -c 4)" = AVBf ] || { echo "$RESCUE has no AVB footer" >&2; exit 1; }
RCMD=$(strings -n 8 "$RESCUE" | grep -m1 'bootopt=' || true)
[[ " $RCMD " != *" titan.root "* ]] || { echo "$RESCUE boots Debian (titan.root): not a rescue image" >&2; exit 1; }
file -L "$MKFS" | grep -q 'ARM aarch64.*statically linked' || { echo "$MKFS isn't a static arm64 program" >&2; exit 1; }
mkdir -p "$OUT"
cp "$BOOT" "$OUT/boot.img"
cp "$RESCUE" "$OUT/rescue.img"
cp "$IMG" "$OUT/system.erofs"
cp "$MKFS" "$OUT/mkfs.ext4"
echo "$NAME" > "$OUT/NAME"
(cd "$OUT" && shasum -a 256 boot.img rescue.img system.erofs mkfs.ext4 > SHA256SUMS)
du -sh "$OUT"; cat "$OUT/SHA256SUMS"
