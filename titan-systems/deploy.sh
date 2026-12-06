#!/bin/bash
# Put Other systems (titan-systems: Android's settings, and those of each system whose own deploy put
# its descriptor in /var/local/share/titan/systems) and About
# (titan-about, with its licenses.json) on the image-mode phone before an image carries them:
# everything in /var/local/titan-apps (/usr is the read-only image), the tiles through the live
# /etc's weston.ini. The tile it replaces (Android settings) is taken off the Settings page; the shell rereads its tiles (SIGUSR1), nothing restarts. From the
# project root, after titan-systems' and titan-about's build.sh:
#   userspace/titan-systems/deploy.sh [HOST]
# (and before it, for an image without Debian's copyright files: titan-about/debian-copyrights.sh HOST)
#   userspace/titan-systems/deploy.sh --undo [HOST]
# HOST defaults to the phone over USB (172.16.42.1).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
UNDO=0
[ "${1:-}" = --undo ] && { UNDO=1; shift; }
H=root@${1:-172.16.42.1}
D=/var/local/titan-apps
SSH="ssh -o ConnectTimeout=6 -o BatchMode=yes $H"
INI=/etc/xdg/weston/weston.ini

# drop-tile.awk takes a tile's [drawer-item] section out of weston.ini, leaving the rest as it is
scp -q -o BatchMode=yes "$ROOT/userspace/debian/drop-tile.awk" "$H:/tmp/titan-drop-tile.awk"
DROP="awk -f /tmp/titan-drop-tile.awk -v p="

if [ $UNDO = 1 ]; then
	$SSH "set -e
	cp $INI $INI.new
	for p in $D/titan-systems $D/titan-about; do $DROP\$p $INI.new > $INI.tmp && mv $INI.tmp $INI.new; done
	if [ -x /usr/local/bin/titan-android-settings ] && ! grep -q '^path=/usr/local/bin/titan-android-settings\$' $INI.new; then
		printf '\n[drawer-item]\nname=Android settings\nicon=/usr/local/share/titan/icons/android.png\npath=/usr/local/bin/titan-android-settings\nsettings=1\n' >> $INI.new
	fi
	mv $INI.new $INI
	pkill -USR1 -x titan-shell || true
	echo 'undone: Android settings is back'"
	exit 0
fi

for f in out/deb13/titan-systems out/deb13/titan-about out/deb13/licenses/licenses.json; do
	[ -f "$ROOT/$f" ] || { echo "missing $f"; exit 1; }
done

echo "== copying"
ICONS=$(mktemp -d)
python3 "$ROOT/userspace/debian/icons/gen-icons.py" "$ICONS" >/dev/null
$SSH "mkdir -p $D/new $D/licenses"
scp -q -o BatchMode=yes "$ROOT/out/deb13/titan-systems" "$ROOT/out/deb13/titan-about" "$ROOT/out/deb13/licenses/licenses.json" \
	"$ICONS/systems.png" "$ICONS/about.png" "$ICONS/android.png" "$H:$D/new/"
rm -rf "$ICONS"
# Debian's copyright files, for an image that dropped them (titan-about/debian-copyrights.sh)
if [ -d "$ROOT/out/deb13/licenses/debian" ]; then
	COPYFILE_DISABLE=1 tar -C "$ROOT/out/deb13/licenses" -c --no-xattrs debian | $SSH "rm -rf $D/new/debian && tar -x -C $D/new"
fi

echo "== installing"
$SSH "set -e
cd $D
mv -f new/licenses.json licenses/
if [ -d new/debian ]; then rm -rf licenses/debian && mv new/debian licenses/; fi
for f in titan-systems titan-about systems.png about.png android.png; do mv -f new/\$f \$f; done
rmdir new
chmod 755 titan-systems titan-about
for b in titan-systems titan-about; do ldd \$b | grep 'not found' && exit 1 || true; done
# the Settings page: the old tile off, Other systems and About on (About last)
cp $INI $INI.new
for p in /usr/local/bin/titan-android-settings $D/titan-about; do
	$DROP\$p $INI.new > $INI.tmp && mv $INI.tmp $INI.new
done
if ! grep -q '^path=$D/titan-systems\$' $INI.new; then
	printf '\n[drawer-item]\nname=Other systems\nicon=$D/systems.png\npath=$D/titan-systems\nsettings=1\n' >> $INI.new
fi
printf '\n[drawer-item]\nname=About\nicon=$D/about.png\npath=$D/titan-about\nsettings=1\n' >> $INI.new
mv $INI.new $INI
grep -E '^name=(Other systems|About|Android settings)\$' $INI
pkill -USR1 -x titan-shell || true"
echo "done: Settings has Other systems and About"
