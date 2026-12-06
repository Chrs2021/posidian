#!/bin/bash
# Put the Rust NFC app (titan-nfc-gui) and the titan-nfc it runs on the image-mode phone before an
# image carries them: both in /var/local/titan-apps (/usr is the read-only image; the app runs the
# titan-nfc beside it), and the NFC tile pointed there through the live /etc's weston.ini, in its
# place. The shell rereads its tiles (SIGUSR1); nothing restarts. From the project root, after
# userspace/titan-nfc-gui/build.sh and userspace/titan-nfc/build.sh:
#   userspace/titan-nfc-gui/deploy.sh [HOST]
#   userspace/titan-nfc-gui/deploy.sh --undo [HOST]     the tile back on the image's app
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
OLD=/usr/local/bin/titan-nfc-gui

if [ $UNDO = 1 ]; then
	$SSH "set -e
	sed 's|^path=$D/titan-nfc-gui\$|path=$OLD|' $INI > $INI.new && mv $INI.new $INI
	grep -A2 '^name=NFC\$' $INI
	pkill -USR1 -x titan-shell || true"
	echo "undone: the NFC tile runs the image's app"
	exit 0
fi

for f in out/deb13/titan-nfc-gui out/titan-nfc; do
	[ -f "$ROOT/$f" ] || { echo "missing $f"; exit 1; }
done
echo "== copying"
$SSH "mkdir -p $D/new"
scp -q -o BatchMode=yes "$ROOT/out/deb13/titan-nfc-gui" "$ROOT/out/titan-nfc" "$H:$D/new/"
echo "== installing"
$SSH "set -e
cd $D
for f in titan-nfc-gui titan-nfc; do mv -f new/\$f \$f; done
rmdir new
chmod 755 titan-nfc-gui titan-nfc
ldd titan-nfc-gui | grep 'not found' && exit 1 || true
sed 's|^path=$OLD\$|path=$D/titan-nfc-gui|' $INI > $INI.new && mv $INI.new $INI
grep -A2 '^name=NFC\$' $INI
pkill -USR1 -x titan-shell || true"
echo "done: the NFC tile runs $D/titan-nfc-gui"
