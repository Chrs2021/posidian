#!/bin/bash
# Debian's copyright files for the packages installed on a phone whose image dropped them (images
# before build-slim.sh kept /usr/share/doc/*/copyright): taken from the Debian 13 build tree, and
# for packages it lacks, from the package itself (apt-get download in that tree, which installs
# nothing). titan-about reads them from licenses/debian/
# beside itself (titan-systems/deploy.sh copies them). From the project root:
#   userspace/titan-about/debian-copyrights.sh [HOST]   -> out/deb13/licenses/debian/PACKAGE
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
H=root@${1:-172.16.42.1}
ssh -o ConnectTimeout=6 -o BatchMode=yes $H "dpkg-query -W -f='\${db:Status-Abbrev} \${Package}\n'" \
	| awk '$1 == "ii" { sub(/:.*/, "", $2); print $2 }' | sort -u > "$ROOT/out/.phone-packages.txt"
echo "$(wc -l < "$ROOT/out/.phone-packages.txt") packages on the phone"
cat > "$ROOT/out/.debian-copyrights.sh" <<'IN'
set -euo pipefail
T=/tmp/debian13-rootfs; OUT=/workspace/out/deb13/licenses/debian
rm -rf $OUT && mkdir -p $OUT
missing=()
while read -r p; do
	if [ -f $T/usr/share/doc/$p/copyright ]; then
		cp -L $T/usr/share/doc/$p/copyright $OUT/$p
	else
		missing+=("$p")
	fi
done < /workspace/out/.phone-packages.txt
if [ ${#missing[@]} -gt 0 ]; then
	echo "from the packages: ${missing[*]}"
	rm -rf $T/tmp/cr && mkdir -p $T/tmp/cr
	chroot $T sh -c "cd /tmp/cr && apt-get update -qq >/dev/null 2>&1; apt-get download -qq ${missing[*]} >/dev/null 2>&1 || true"
	for p in "${missing[@]}"; do
		d=$(ls $T/tmp/cr/${p}_*.deb 2>/dev/null | head -1)
		[ -n "$d" ] || { echo "  not found: $p"; continue; }
		x=$(mktemp -d)
		dpkg-deb --fsys-tarfile "$d" | tar -x -C $x ./usr/share/doc/$p/copyright 2>/dev/null || true
		if [ -f $x/usr/share/doc/$p/copyright ]; then cp $x/usr/share/doc/$p/copyright $OUT/$p; else echo "  no copyright file: $p"; fi
		rm -rf $x
	done
	rm -rf $T/tmp/cr
fi
echo "$(ls $OUT | wc -l) copyright files, $(du -sh $OUT | cut -f1) -> $OUT"
IN
container exec titan_build_ubuntu bash /workspace/out/.debian-copyrights.sh
