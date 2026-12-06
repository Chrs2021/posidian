#!/bin/bash
# Put Photos (titan-gallery) on the image-mode phone before an image carries it: in
# /var/local/titan-apps (/usr is the read-only image), with the Photos tile pointed there through
# the live /etc's weston.ini, in its place (the Camera app still opens the image's copy). Its QR
# chips' NFC button runs the deployed NFC app (userspace/titan-nfc-gui/deploy.sh) or the image's.
# The shell rereads its tiles (SIGUSR1); nothing restarts. From the project root, after
# userspace/titan-gallery/build.sh:
#   userspace/titan-gallery/deploy.sh [HOST]
#   userspace/titan-gallery/deploy.sh --undo [HOST]     the tile back on the image's app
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
OLD=/usr/local/bin/titan-gallery

if [ $UNDO = 1 ]; then
	$SSH "set -e
	sed 's|^path=$D/titan-gallery\$|path=$OLD|' $INI > $INI.new && mv $INI.new $INI
	pkill -USR1 -x titan-shell || true"
	echo "undone: the Photos tile runs the image's app"
	exit 0
fi

[ -f "$ROOT/out/titan-gallery" ] || { echo "missing out/titan-gallery"; exit 1; }
$SSH "mkdir -p $D/new"
scp -q -o BatchMode=yes "$ROOT/out/titan-gallery" "$H:$D/new/"
$SSH "set -e
cd $D
mv -f new/titan-gallery titan-gallery
rmdir new
chmod 755 titan-gallery
ldd titan-gallery | grep 'not found' && exit 1 || true
sed 's|^path=$OLD\$|path=$D/titan-gallery|' $INI > $INI.new && mv $INI.new $INI
grep -B1 -A1 '^path=$D/titan-gallery\$' $INI || echo 'no Photos tile with path=$OLD: run it from $D/titan-gallery'
pkill -USR1 -x titan-shell || true"
echo "done: Photos runs $D/titan-gallery"
