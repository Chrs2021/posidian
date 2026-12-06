#!/bin/bash
# Screenshots of Home and the apps without a phone, for the READMEs: titan-comp nested in a
# headless Weston (as settings-shots.sh), each app a client of its own run, one shot after it has
# settled. The home folder is empty: no accounts, contacts, messages, networks or positions, so
# nothing personal can show. From the project root, after each app's build.sh (Debian 12 builds
# in out/, the headless tree's) and userspace/weston/lock-screenshots.sh once:
#   userspace/titan-comp/app-shots.sh [APP...]   -> out/app-shots/APP.png
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
# name:command (from /tmp/tc):seconds to settle, one per line
DEFAULT="home:titan-shell:10
dialer:titan-dialer:8
messages:titan-messages:8
calendar:titan-calendar:8
clock:titan-clock:8
notes:titan-notes:8
mail:titan-mail:8
accounts:titan-accounts:8
files:titan-files:8
photos:titan-gallery:8
about:titan-about:8
display:titan-wallpaper:8
wifi:titan-wifi-gui:8
phone-settings:titan-phone-settings:8
power-menu:titan-power-menu:6
maze:titan-maze:8
compass:titan-compass:8
nfc:titan-nfc-gui:8
setup:titan-setup --mock --windowed:8"
WANT="$*"
cat > "$ROOT/out/.titan-app-shots.sh" <<IN
set -euo pipefail
C=/tmp/debian-rootfs
OV=/workspace/userspace/debian/overlay
[ -x \$C/opt/weston-hl/bin/weston ] || { echo "no headless Weston: run userspace/weston/lock-screenshots.sh once"; exit 1; }
rm -rf \$C/tmp/tc && mkdir -p \$C/tmp/tc/home/.local/share/fonts \$C/tmp/tc/shots \$C/tmp/tc/lib
cp /workspace/out/titan-comp \$C/tmp/tc/
cp -a /workspace/out/gtk4-layer-shell/stage/usr/local/lib/aarch64-linux-gnu/. \$C/tmp/tc/lib/
cp \$OV/usr/local/share/fonts/atkinson-hyperlegible/*.ttf \$C/tmp/tc/home/.local/share/fonts/
mkdir -p \$C/tmp/tc/ui && cp \$OV/usr/local/share/titan/ui/* \$C/tmp/tc/ui/
# Home's tiles: the image's list, less the personal apps' (as build-slim.sh's COMMUNITY=1, which
# also takes no plug-ins, whose tiles aren't in the list), with
# the generated icons
mkdir -p \$C/tmp/tc/icons \$C/tmp/tc/home/.config
python3 /workspace/userspace/debian/icons/gen-icons.py \$C/tmp/tc/icons >/dev/null
cp \$OV/usr/local/share/titan/icons/*.png \$C/tmp/tc/icons/ 2>/dev/null || true
cp \$OV/etc/xdg/weston/weston.ini \$C/tmp/tc/home/.config/weston.ini
for p in /usr/local/bin/titan-matrix /usr/bin/pocket-muse /usr/local/bin/titan-remote; do
	awk -v p=\$p -f /workspace/userspace/debian/drop-tile.awk \$C/tmp/tc/home/.config/weston.ini > \$C/tmp/tc/ini.new && mv \$C/tmp/tc/ini.new \$C/tmp/tc/home/.config/weston.ini
done
sed -i 's#/usr/local/share/titan/icons/#/tmp/tc/icons/#' \$C/tmp/tc/home/.config/weston.ini
cat > \$C/tmp/tc/list <<'LIST'
$DEFAULT
LIST
: > \$C/tmp/tc/run
while IFS=: read -r name cmd secs; do
	[ -n "$WANT" ] && ! echo " $WANT " | grep -q " \$name " && continue
	bin=\${cmd%% *}
	[ -f /workspace/out/\$bin ] || { echo "\$name: no out/\$bin, skipped"; continue; }
	cp /workspace/out/\$bin \$C/tmp/tc/
	echo "\$name:\$cmd:\$secs" >> \$C/tmp/tc/run
done < \$C/tmp/tc/list
mountpoint -q \$C/proc || mount -t proc proc \$C/proc 2>/dev/null || true
trap 'umount \$C/proc 2>/dev/null || true' EXIT
chroot \$C /bin/bash -euo pipefail <<'RUN'
export HOME=/tmp/tc/home XDG_RUNTIME_DIR=/tmp/tc/xdg TITAN_UI_ASSETS=/tmp/tc/ui TITAN_LS_LIB=/tmp/tc/lib
export LD_LIBRARY_PATH=/tmp/tc/lib LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe NO_AT_BRIDGE=1 GTK_A11Y=none
rm -rf \$XDG_RUNTIME_DIR && mkdir -p -m700 \$XDG_RUNTIME_DIR
fc-cache -f \$HOME/.local/share/fonts >/dev/null 2>&1 || true
printf '[core]\nidle-time=0\n[shell]\nhome=false\npanel-position=none\nbackground-color=0xff000000\n' > /tmp/tc/hl.ini
LD_LIBRARY_PATH=/opt/weston-hl/lib/aarch64-linux-gnu /opt/weston-hl/bin/weston \
	--backend=headless-backend.so --use-pixman --width=720 --height=720 \
	--config=/tmp/tc/hl.ini --socket=wl-hl > /tmp/tc/weston.log 2>&1 &
W=\$!
sleep 3
while IFS=: read -r name cmd secs; do
	WAYLAND_DISPLAY=wl-hl TITAN_COMP_SIZE=720x720 TITAN_COMP_SOUNDS=0 TITAN_COMP_STATS=0 \
		TITAN_COMP_SCRIPT="\$secs:shot=/tmp/tc/shots/\$name.png; \$((secs + 1)):quit" \
		timeout 120 /tmp/tc/titan-comp -c "/tmp/tc/\$cmd" > /tmp/tc/\$name.log 2>&1 || true
	[ -f /tmp/tc/shots/\$name.png ] && echo "\$name: shot" || { echo "\$name: no shot"; grep -E 'panic|rror' /tmp/tc/\$name.log | head -3; }
done < /tmp/tc/run
kill \$W 2>/dev/null || true
RUN
mkdir -p /workspace/out/app-shots
cp \$C/tmp/tc/shots/*.png /workspace/out/app-shots/ 2>/dev/null || true
ls /workspace/out/app-shots
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-app-shots.sh
