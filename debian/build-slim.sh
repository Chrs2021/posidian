#!/bin/bash
# Build the slim Debian root filesystem for the Titan Pocket as an ext4 image
# (docs/slim-system.md). Runs inside the titan_build_ubuntu container:
#   container exec titan_build_ubuntu bash /workspace/userspace/debian/build-slim.sh
# Options (environment):
#   SUITE=trixie Debian 13 (docs/debian.md, "Debian 13"); bookworm (Debian 12) by default
#   DEV=1       add the developer set (compilers, git, gdb, test tools)
#   COMMUNITY=1 the community edition: no plug-ins, without the apps that stay personal (Matrix,
#               Muse-ai), and with none of the phone's vendor files (Wi-Fi, Bluetooth and FM
#               firmware, the speaker preset, the GPS patch, the camera's and encoder's tables):
#               each phone copies its own at first boot (titan-vendor-files, docs/debian.md,
#               "The community edition")
#   PLUGINS=... the plug-ins to put in (docs/plugins.md): every userspace/*/plugin/install.sh by
#               default, none with COMMUNITY=1; PLUGINS=0 none, PLUGINS="a b" only those apps'
#   PRIVATE=1   copy the phone's secrets from out/slim/private.tgz (VPN, Wi-Fi networks, SSH keys)
#               into the image; the image is then personal and stays off any shared place
#   SIZE_MB=n   the image's size (default: what the tree holds, plus a third, plus 512 MB)
#   IMAGE=1     also a system image for the ramdisk's image mode (docs/mainline.md, "Image mode"):
#               titan-root.erofs, read-only, with the first-boot migration from the classic root
#   SLIM_OUT=d  inputs and outputs in d (default out/slim); SLIM_ROOT=d the tree (/tmp/slim-rootfs)
#   KMODS=d     the kernel's own modules from d (a modules_install tree: d/lib/modules/$KV) over
#               the harvested ones, for a kernel built after the harvest; the out-of-tree ones stay
#   HARVEST=0   without the phone's snapshot (system.tgz): every file comes from the repo's builds
#               and the lists in userspace/debian/slim/; the kernel's modules from its build
#               (KMODS, default /root/titan-6.12.118-build/staging). The default with COMMUNITY=1
# Inputs: out/slim/ from tools/slim/harvest.sh (system.tgz, packages.txt, enabled.txt): our
# programs, units, modules and firmware as they run on the phone, until each has a build in the
# repo. Outputs, in out/slim/:
#   titan-root.img   ext4, label titanroot, a sparse file (holes where the filesystem is empty)
#   titan-root.simg  the same in Android's sparse format, for fastboot flash or simg2img
#   harvest-debt.txt the files that came from the phone rather than a build in the repo
set -euo pipefail
COMMUNITY=${COMMUNITY:-0}
[ "$COMMUNITY" = 1 ] && [ "${PRIVATE:-0}" = 1 ] && { echo "COMMUNITY=1 and PRIVATE=1 don't go together" >&2; exit 1; }
HARVEST=${HARVEST:-$([ "$COMMUNITY" = 1 ] && echo 0 || echo 1)}
# (the community edition is built from source alone: a phone's snapshot would bring its plug-ins)
[ "$COMMUNITY" = 1 ] && [ "$HARVEST" = 1 ] && { echo "COMMUNITY=1 takes no phone snapshot (HARVEST=0)" >&2; exit 1; }
# a release takes no app older than its source (tools/slim/check-stale.py; STALE_OK=1 skips)
if [ "$COMMUNITY" = 1 ] && [ "${STALE_OK:-0}" != 1 ]; then
	python3 /workspace/tools/slim/check-stale.py /workspace || { echo "stale builds: rebuild them first" >&2; exit 1; }
fi

SUITE=${SUITE:-bookworm}
case $SUITE in bookworm | trixie) ;; *) echo "SUITE: bookworm or trixie" >&2; exit 1 ;; esac
MIRROR=http://deb.debian.org/debian
ROOT=${SLIM_ROOT:-/tmp/slim-rootfs}
HERE=/workspace/userspace/debian
S=${SLIM_OUT:-/workspace/out/slim}
KV=6.12.118-titanpocket

# SCOPE=1: only the Debian part, to measure what a minimal install takes (no phone snapshot)
if [ "${SCOPE:-0}" = 1 ]; then
	mkdir -p "$S"; touch "$S/packages.txt" "$S/enabled.txt"; : > "$S/harvest-debt.txt"
elif [ "$HARVEST" = 0 ]; then
	# the repo's lists in place of the phone's
	mkdir -p "$S"
	cp "$HERE/slim/packages.txt" "$HERE/slim/enabled.txt" "$HERE/slim/modules-used.txt" "$S/"
	KMODS=${KMODS:-/root/titan-6.12.118-build/staging}
else
	for f in system.tgz packages.txt enabled.txt; do
		[ -f "$S/$f" ] || { echo "missing $S/$f: run tools/slim/harvest.sh on the phone and copy /root/slim here" >&2; exit 1; }
	done
fi

# What the phone is used for (docs/slim-system.md, "Keep")
BASE=(
	systemd systemd-sysv systemd-timesyncd systemd-resolved udev dbus dbus-user-session kmod apparmor
	openssh-server sudo polkitd iproute2 iputils-ping netbase ca-certificates curl less vim-tiny
	locales e2fsprogs dosfstools procps psmisc busybox
	iw wpasupplicant wireless-regdb rfkill bluez modemmanager tayga wireguard-tools
	alsa-utils pipewire pipewire-pulse pipewire-alsa wireplumber pulseaudio-utils libspa-0.2-bluetooth libsbc1
	# ALSA's UCM top level (ucm.conf): without it no UCM profile loads (the card's is in the overlay)
	alsa-ucm-conf
	swh-plugins libopencore-amrnb0 libopencore-amrwb0 libvo-amrwbenc0
	libgl1-mesa-dri libegl1 libegl-mesa0 libgles2 libgbm1 seatd
	libgtk-4-1 gir1.2-gtk-4.0 adwaita-icon-theme fonts-ibm-plex fonts-noto-color-emoji librsvg2-common
	gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-gl
	gstreamer1.0-plugins-ugly gstreamer1.0-pulseaudio libzbar0
	chromium chromium-sandbox acl
	sqlite3 mobile-broadband-provider-info foot publicsuffix
	# titan-comp's input; the Web tile's engine (titan-webkit-app; the phone's package list, from
	# its programs' libraries, missed both)
	libinput10 libwebkitgtk-6.0-4
	# OWL's (AirDrop's AWDL, titan-awdl; /root/owl was built against them) until its Rust port
	# in titan-airdrop replaces it (2026-11-29)
	libpcap0.8t64 libev4t64
	# no Python, GTK 3 bindings or Weston: the last Python apps are Rust now (2026-11-24); GTK 3
	# itself still comes with Chromium
)
DEVSET=(
	gcc g++ make cmake meson ninja-build git gdb strace file man-db
	evtest i2c-tools usbutils pciutils htop v4l-utils mesa-utils kmscube
	# our analysis scripts (tools/, the Python reference apps)
	python3 python3-gi gir1.2-gtk-4.0 python3-numpy
	# cgps, gpspipe: its plotting tools pull in matplotlib, SciPy, SymPy and through Pythran
	# gcc, g++ and Boost's headers, about 550 MB (measured 2026-11-24)
	gpsd-clients
)
# packages the harvested programs link against, less what the slim system leaves out
# (installed after the base: their names are the phone's, Debian 12's, which Debian 13 may have
# renamed)
mapfile -t LINKED < <(grep -v -E -- '-dev$|^(gpsd|python3.*|thunderbird|linux-image|gcc|g\+\+|cpp|libgcc-[0-9]+-dev|libstdc\+\+-[0-9]+-dev)' "$S/packages.txt")
PKGS=("${BASE[@]}")
[ "${DEV:-0}" = 1 ] && PKGS+=("${DEVSET[@]}")
PKGS=($(printf '%s\n' "${PKGS[@]}" | sort -u))

apt-get install -y -qq debootstrap gnupg e2fsprogs android-sdk-libsparse-utils >/dev/null
rm -rf "$ROOT"
# Debian 13: debootstrap's resolver doesn't follow virtual packages (logind, dbus-session-bus,
# gir1.2-xlib-2.0 are provided by others there), so it makes the base system and apt installs
# the list below, without recommends as debootstrap would
INCLUDE=("${PKGS[@]}")
[ "$SUITE" = bookworm ] || INCLUDE=(ca-certificates)
# debootstrap.sh: trixie's own debootstrap for trixie (Ubuntu 20.04's can't make it); trixie's
# Release is signed with the 12/bookworm archive key too
"$HERE/debootstrap.sh" --arch=arm64 --variant=minbase --components=main,contrib,non-free-firmware \
	--keyring="$HERE/keys/bookworm-keyring.gpg" \
	--include="$(IFS=,; echo "${INCLUDE[*]}")" \
	"$SUITE" "$ROOT" "$MIRROR"

# gpsd without Python: Debian's package depends on python3 for one script, ubxtool (u-blox
# chips; ours is MediaTek's). Unless the dev set brings the real Python, a stub package named
# python3 (gpsd asks for python3 and python3:any: only a package of that name, Multi-Arch: allowed,
# satisfies both) stands in, an apt pin keeps Debian's Python from replacing it, and dpkg leaves
# ubxtool out, upgrades included.
# the host's resolver for apt (systemd-resolved's link points nowhere yet; set again below)
rm -f "$ROOT/etc/resolv.conf" && cp -L /etc/resolv.conf "$ROOT/etc/resolv.conf"
cat > "$ROOT/etc/apt/sources.list" <<EOF
deb $MIRROR $SUITE main contrib non-free-firmware
EOF
chroot "$ROOT" apt-get update -qq
if [ "$SUITE" != bookworm ]; then
	chroot "$ROOT" env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "${PKGS[@]}" >/dev/null
fi
# the harvested programs' libraries under this suite's names: the 64-bit time_t transition
# (Debian 13) renamed many (libfoo1 -> libfoo1t64); a name with neither is reported and left out
WANT=()
for p in "${LINKED[@]}"; do
	if chroot "$ROOT" apt-cache show --no-all-versions "$p" >/dev/null 2>&1; then WANT+=("$p")
	elif chroot "$ROOT" apt-cache show --no-all-versions "${p}t64" >/dev/null 2>&1; then WANT+=("${p}t64")
	else echo "WARN: no $p in $SUITE (from the phone's package list): left out" >&2
	fi
done
[ ${#WANT[@]} = 0 ] || chroot "$ROOT" env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "${WANT[@]}" >/dev/null
if [ "${DEV:-0}" = 1 ]; then
	chroot "$ROOT" apt-get install -y -qq --no-install-recommends gpsd >/dev/null
else
	# this suite's Python: python3.11 (12), python3.13 (13); the stub's version above Debian's
	PYV=$(chroot "$ROOT" apt-cache depends python3 | grep -o 'python3\.[0-9]*' | head -1)
	PYVER=$(chroot "$ROOT" apt-cache show --no-all-versions python3 | sed -n 's/^Version: //p')
	STUB=$(mktemp -d)
	mkdir -p "$STUB/DEBIAN"
	cat > "$STUB/DEBIAN/control" <<EOF
Package: python3
Version: $PYVER+titan1
Architecture: arm64
Multi-Arch: allowed
Maintainer: Titan Pocket <root@titanpocket>
Description: stands in for python3 on the slim system (no interpreter)
 Lets gpsd install without Python; its one Python script (ubxtool) is left out.
EOF
	dpkg-deb --build --root-owner-group "$STUB" "$ROOT/tmp/python3-stub.deb" >/dev/null
	rm -rf "$STUB"
	echo 'path-exclude=/usr/bin/ubxtool' > "$ROOT/etc/dpkg/dpkg.cfg.d/titan-no-python"
	cat > "$ROOT/etc/apt/preferences.d/titan-no-python" <<EOF
Package: python3 python3-minimal $PYV $PYV-minimal lib$PYV-minimal lib$PYV-stdlib
Pin: release o=Debian
Pin-Priority: -1
EOF
	chroot "$ROOT" dpkg -i /tmp/python3-stub.deb >/dev/null
	rm "$ROOT/tmp/python3-stub.deb"
	chroot "$ROOT" apt-get update -qq
	chroot "$ROOT" apt-get install -y -qq --no-install-recommends gpsd >/dev/null
	! chroot "$ROOT" dpkg -s "$PYV-minimal" >/dev/null 2>&1 || { echo "python3 came in after all" >&2; exit 1; }
fi

# the repo's own files first, then what came from the phone
cp -a "$HERE/overlay/." "$ROOT/"
# WirePlumber 0.5 (Debian 13) reads wireplumber.conf.d/ and only warns about 0.4's Lua scripts
[ "$SUITE" = bookworm ] || rm -rf "$ROOT"/etc/wireplumber/*.lua.d
chmod 755 "$ROOT"/usr/local/bin/* 2>/dev/null || true
[ "${SCOPE:-0}" = 1 ] || [ "$HARVEST" = 0 ] || tar --numeric-owner -C "$ROOT" -xzf "$S/system.tgz"

# the kernel's own modules from a later build than the harvested phone's (KMODS): its kernel/
# tree and module lists replace the harvested ones; extra/ and updates/ (built outside the tree)
# stay
if [ -n "${KMODS:-}" ]; then
	K="$KMODS/lib/modules/$KV"
	[ -f "$K/modules.builtin" ] || { echo "KMODS: no $K/modules.builtin" >&2; exit 1; }
	rm -rf "$ROOT/lib/modules/$KV/kernel"
	mkdir -p "$ROOT/lib/modules/$KV"
	cp -a "$K/kernel" "$K"/modules.builtin* "$K/modules.order" "$ROOT/lib/modules/$KV/"
	# the module list for this set (the harvested one names modules this kernel has built in)
	chroot "$ROOT" depmod -a "$KV"
fi
# the overlay's units over the phone's where the phone's copy predates them (the harvest is taken
# after the overlay, so a unit the phone has wins otherwise)
for u in titan-boot-ok.service titan-hfp.service titan-migrate.service; do
	install -m 644 "$HERE/overlay/etc/systemd/system/$u" "$ROOT/etc/systemd/system/$u"
done
# the Rust ports of the last Python apps (docs/slim-system.md), each built into out/ by its
# crate's build.sh, over the Python scripts of the same name
RUST_APPS=(titan-storage-gui titan-timezone titan-power-menu titan-battery-gui titan-input titan-wallpaper titan-recorder titan-remote
	titan-wifi-gui titan-compass titan-maze titan-gallery titan-maps)
for b in "${RUST_APPS[@]}"; do
	# (the IR remote is personal: the community edition takes it out below, so needs no build)
	[ "$COMMUNITY" = 1 ] && [ "$b" = titan-remote ] && continue
	[ -f "/workspace/out/$b" ] || { echo "missing out/$b: build its crate (userspace/*/build.sh)" >&2; exit 1; }
	install -m 755 "/workspace/out/$b" "$ROOT/usr/local/bin/$b"
done
# apps folded into others as a tab (2026-11-28): their names open those tabs (Wi-Fi's VPN,
# Display's Lock), over the phone's copies and the overlay's Python titan-vpn
ln -sf titan-wifi-gui "$ROOT/usr/local/bin/titan-vpn"
ln -sf titan-wallpaper "$ROOT/usr/local/bin/titan-lock-settings"
# the apps on titan-ui and the desktop, from the repo's builds over the phone's copies: they draw
# the water with titan-ui's own GL (gl.rs), which GTK 4.18 needs; where the phone keeps one
# (bin, sbin, libexec) it goes, else bin
REPO_APPS=(titan-shell titan-dialer titan-calendar titan-clock titan-alarmd
	titan-accounts titan-bluetooth titan-location-gui titan-music
	titan-phone-settings titan-share titan-touchpad titan-padguard titan-mail
	titan-files titan-notes titan-ime titan-radio-gui
	titan-mixer titan-web titan-camera titan-auth titan-authd titan-setup titan-nfc-gui)
if [ "${SCOPE:-0}" != 1 ]; then
	for b in "${REPO_APPS[@]}"; do
		# a Debian 13 build (out/deb13, SUITE=trixie build.sh) where there is one, for trixie
		src=/workspace/out/$b
		[ "$SUITE" != bookworm ] && [ -f "/workspace/out/deb13/$b" ] && src=/workspace/out/deb13/$b
		[ -f "$src" ] || { echo "missing out/$b: build its crate (userspace/*/build.sh)" >&2; exit 1; }
		d=/usr/local/bin
		for x in /usr/local/sbin /usr/local/libexec; do [ -e "$ROOT$x/$b" ] && d=$x; done
		case $b in titan-alarmd|titan-authd|titan-padguard) d=/usr/local/sbin ;; esac
		install -m 755 "$src" "$ROOT$d/$b"
	done
	# the first-boot setup's root helper (sudoers.d/titan names it in sbin)
	src=/workspace/out/titan-setup-ssh
	[ "$SUITE" != bookworm ] && [ -f /workspace/out/deb13/titan-setup-ssh ] && src=/workspace/out/deb13/titan-setup-ssh
	[ -f "$src" ] || { echo "missing out/titan-setup-ssh: userspace/titan-setup/build.sh" >&2; exit 1; }
	install -m 755 "$src" "$ROOT/usr/local/sbin/titan-setup-ssh"
	strip -o "$ROOT/usr/local/bin/titan-comp" /workspace/out/titan-comp && chmod 755 "$ROOT/usr/local/bin/titan-comp"
fi
# Phone service from the repo's builds, over what came from the phone (docs/modem.md, "The
# service in the image"): the modem driver and the WWAN core (modules/modem/build612.sh), the
# modem unit and its scripts (tools/modem), the phone daemons (userspace/titan-phone/build.sh),
# titan-ims and titan-hfp. A fresh image then boots to phone service with nothing harvested.
: > "$S/from-repo.txt"
put() { # mode, source, destination in the image
	install -D -m "$1" "$2" "$ROOT$3"
	echo "$3" >> "$S/from-repo.txt"
}
PHONE_BINS=(titan-mdd titan-radioinit titan-ltedata titan-net titan-signal titan-cellloc titan-call-watch
	titan-call-audio titan-powerkey titan-headphones titan-usb-storage)
for b in "${PHONE_BINS[@]}"; do
	[ -f "/workspace/out/titan-phone/$b" ] || { echo "missing out/titan-phone/$b: userspace/titan-phone/build.sh" >&2; exit 1; }
	d=sbin; case $b in titan-call-audio|titan-net|titan-ltedata|titan-mdd|titan-radioinit) d=bin ;; esac
	put 755 "/workspace/out/titan-phone/$b" "/usr/local/$d/$b"
done
# (the community edition's without the voice changer, which is personal)
IMS=/workspace/out/titan-ims/titan-ims; [ "$COMMUNITY" = 1 ] && IMS=/workspace/out/titan-ims/titan-ims-community
[ -f "$IMS" ] || { echo "missing $IMS: userspace/titan-ims-rs/build.sh" >&2; exit 1; }
put 755 "$IMS" /usr/local/sbin/titan-ims
if [ -f /workspace/out/titan-hfp/titan-hfp ]; then
	put 755 /workspace/out/titan-hfp/titan-hfp /usr/local/sbin/titan-hfp
else
	echo "WARN: out/titan-hfp/titan-hfp missing (userspace/titan-hfp/build.sh): no headset calls" >&2
fi
put 644 /workspace/tools/modem/titan-modem.service /etc/systemd/system/titan-modem.service
# NFC: titan-nfc (userspace/titan-nfc/build.sh, static), which the NFC app (titan-nfc-gui, Rust,
# in REPO_APPS over the overlay's Python one) and the FIDO bridge run
[ -f /workspace/out/titan-nfc ] || { echo "missing out/titan-nfc: userspace/titan-nfc/build.sh" >&2; exit 1; }
put 755 /workspace/out/titan-nfc /usr/local/bin/titan-nfc
# the camera's lens-shading tables (docs/camera.md, "Lens shading") and its pass-2 tuning (colour,
# gamma, noise reduction, sharpening: "Pass 2"), made from this phone's own vendor libraries
# (tools/camera/gen-lsc.py; titan-vendor-files copy --vendor): the stock tables, so never in the
# repo or anything published, only in this phone's image; without them the camera runs untuned
[ "$COMMUNITY" = 1 ] || for f in /workspace/out/firmware/titan/lsc-*.bin /workspace/out/firmware/titan/dip-*.bin; do
	[ -f "$f" ] && install -D -m 644 "$f" "$ROOT/lib/firmware/titan/${f##*/}"
done
# the reset ledger (/var/log/titan-boots.log, read by tools/power/sleepcrash.py): titan-bootlog
# records each boot and how the one before it ended, on by default; titan-sleeplog, the
# sleep-log follower that writes at every wake, stays a debug tool, off
put 755 /workspace/tools/mainline/sleeplog/titan-sleeplog /usr/local/sbin/titan-sleeplog
for u in titan-bootlog titan-sleeplog; do
	put 644 "/workspace/tools/mainline/sleeplog/$u.service" "/etc/systemd/system/$u.service"
done
for f in nvcopy.sh save-core.sh; do
	put 755 "/workspace/tools/modem/$f" "/usr/local/lib/titan-modem/$f"
done
# the other out-of-tree modules (connectivity, camera, video encoder, NFC) from the repo's builds
# (modules/*/build612.sh) over the harvested copies of the same name: a kernel with another
# config (kernel #18: PSI changes task_struct) needs them rebuilt against it
if [ "${SCOPE:-0}" != 1 ]; then
	for d in connectivity camera venc nfc vcam; do
		for k in /workspace/modules/$d/out612/*.ko; do
			[ -f "$k" ] || continue
			b=$(basename "$k")
			placed=0
			for sub in extra updates; do
				f="$ROOT/lib/modules/$KV/$sub/$b"
				if [ -f "$f" ]; then
					strip --strip-debug -o "$f" "$k"
					echo "/lib/modules/$KV/$sub/$b" >> "$S/from-repo.txt"
					placed=1
				fi
			done
			# without the harvest: NFC's in updates/ (as the phone has it), the rest in extra/
			if [ "$placed" = 0 ] && [ "$HARVEST" = 0 ]; then
				sub=extra; [ "$d" = nfc ] && sub=updates
				install -d "$ROOT/lib/modules/$KV/$sub"
				strip --strip-debug -o "$ROOT/lib/modules/$KV/$sub/$b" "$k"
				echo "/lib/modules/$KV/$sub/$b" >> "$S/from-repo.txt"
			fi
		done
	done
fi
MD=/workspace/modules/modem/out612
if [ "${SCOPE:-0}" != 1 ]; then # (no 6.12 module tree without the phone's)
	for f in titan_modem.ko wwan.ko; do
		[ -f "$MD/$f" ] || { echo "missing $MD/$f: modules/modem/build612.sh" >&2; exit 1; }
	done
	for m in "titan_modem.ko updates" "wwan.ko kernel/drivers/net/wwan"; do
		set -- $m
		install -d "$ROOT/lib/modules/$KV/$2"
		strip --strip-debug -o "$ROOT/lib/modules/$KV/$2/$1" "$MD/$1"
		echo "/lib/modules/$KV/$2/$1" >> "$S/from-repo.txt"
	done
fi
rm -f "$ROOT/etc/modprobe.d/titan-modem.conf" # the old blacklist, from before the open booted the modem
# the Web browser on WebKitGTK (Home's Web tile; its launcher, titan-webkit, is in the overlay)
[ -f /workspace/out/titan-webkit-app ] || { echo "missing out/titan-webkit-app: userspace/titan-webkit/build.sh" >&2; exit 1; }
install -D -m 755 /workspace/out/titan-webkit-app "$ROOT/usr/local/libexec/titan-webkit-app"
# without the harvest (HARVEST=0): the rest of what the phone's snapshot brought, from the repo
if [ "$HARVEST" = 0 ] && [ "${SCOPE:-0}" != 1 ]; then
	need() { [ -f "$1" ] || { echo "missing $1: $2" >&2; exit 1; }; }
	# programs from their crates (each crate's build.sh puts them in out/)
	for b in titan-airdrop titan-brightness titan-charge titan-contacts-sync titan-dnd titan-gnss-open titan-gps-probe \
		titan-ir titan-kbd titan-messages titan-sensors-cat titan-vibrate titan-wakelog; do
		[ "$COMMUNITY" = 1 ] && [ "$b" = titan-ir ] && continue   # (with Flipper's IR database: personal)
		need "/workspace/out/$b" "build its crate (userspace/*/build.sh)"
		put 755 "/workspace/out/$b" "/usr/local/bin/$b"
	done
	need /workspace/out/titan-sensord userspace/titan-sensord/build.sh
	put 755 /workspace/out/titan-sensord /usr/local/sbin/titan-sensord
	# the C programs (userspace/build.sh, static): the connectivity chip, FM, the speaker, tinyalsa
	for b in fbgrab reboot-bootloader spk-hold tinycap tinymix tinypcminfo tinyplay titan-btbridge \
		titan-fm titan-keymap titan-speakerd titan-wlan-cmd titan-wmt; do
		need "/workspace/userspace/build/bin/$b" userspace/build.sh
		put 755 "/workspace/userspace/build/bin/$b" "/usr/local/bin/$b"
	done
	# generated assets: app icons, UI sounds, wallpapers, the keyboard's word lists
	python3 "$HERE/icons/gen-icons.py" "$ROOT/usr/local/share/titan/icons"
	python3 "$HERE/sounds/gen-sounds.py" "$ROOT/usr/local/share/titan/sounds"
	python3 "$HERE/wallpapers/gen-wallpapers.py" "$ROOT/usr/local/share/backgrounds/titan"
	for f in words.tsv bigrams.tsv; do
		need "/workspace/out/titan-ime-dict/$f" "userspace/titan-ime/dict/make-dict.py"
		put 644 "/workspace/out/titan-ime-dict/$f" "/usr/local/share/titan/ime/$f"
	done
	put 644 /workspace/userspace/build/share/sounds/tone-440-48k.wav /usr/local/share/sounds/tone-440-48k.wav
	# the location engine: the open GNSS daemon (titan-gnss-open), not libmnl's
	printf 'ENGINE=open\n' > "$ROOT/etc/titan-location.conf"
	# libcamera 0.7.2 with our patch and gtk4-layer-shell 1.3.0, built for Debian 13 into
	# out/deb13-libs (userspace/libcamera/build13.sh, userspace/titan-shell/layer-shell13.sh)
	L=/workspace/out/deb13-libs
	need "$L/usr/local/lib/aarch64-linux-gnu/libcamera.so.0.7.2" userspace/libcamera/build13.sh
	need "$L/usr/local/lib/aarch64-linux-gnu/libgtk4-layer-shell.so.1.3.0" userspace/titan-shell/layer-shell13.sh
	# (the libraries and programs, not their headers, pkg-config files or the preload helper)
	( cd "$L" && find . \( -type f -o -type l \) ! -path './usr/local/include/*' ! -path '*/pkgconfig/*' \
		! -name 'liblayer-shell-preload.so' ) | sed 's#^\.##' | while read f; do
		install -d "$ROOT$(dirname "$f")"; cp -a "$L$f" "$ROOT$f"; echo "$f" >> "$S/from-repo.txt"
	done
	chroot "$ROOT" ldconfig
fi
# no Weston: titan-comp is the compositor (weston.ini stays: the shell and Display keep their
# settings there)
rm -rf "$ROOT"/usr/local/bin/weston* "$ROOT"/usr/local/libexec/weston-* \
	"$ROOT"/usr/local/lib/aarch64-linux-gnu/weston "$ROOT"/usr/local/lib/aarch64-linux-gnu/libweston* \
	"$ROOT"/usr/local/share/weston "$ROOT"/etc/systemd/system/titan-desktop.service
# Python programs left in the image: they can't run without the developer set (out/slim/python-left.txt)
if [ "${DEV:-0}" != 1 ]; then
	rm -rf "$ROOT"/usr/local/lib/python3*/dist-packages/titan_*.py
	# the design board's demos (Droplets, Controls) aren't ported: they stay Python, dev set only
	rm -f "$ROOT"/usr/local/bin/titan-droplets4 "$ROOT"/usr/local/bin/titan-controls4
	( cd "$ROOT" && for f in usr/local/bin/* usr/local/sbin/* usr/local/libexec/*; do
		[ -f "$f" ] && head -c 40 "$f" | grep -q python && echo "/$f"
	  done ) > "$S/python-left.txt" || true
	[ -s "$S/python-left.txt" ] && echo "WARNING: $(wc -l < "$S/python-left.txt") Python programs without a Python to run them (out/slim/python-left.txt)" >&2
	# Home's Camera tile names the Python camera; the Rust one takes its place
	if [ -x "$ROOT/usr/local/bin/titan-camera" ] && grep -qxF /usr/local/bin/titan-camera-gui "$S/python-left.txt"; then
		ln -sf titan-camera "$ROOT/usr/local/bin/titan-camera-gui"
	fi
fi
# programs from the phone outside /usr/local, which the harvest doesn't take (EXTRA: a tarball of
# them, made from the phone by hand; see docs/slim-system.md)
if [ -f "$S/extra.tgz" ]; then
	tar --numeric-owner -C "$ROOT" -xzf "$S/extra.tgz"
	tar -tzf "$S/extra.tgz" | sed 's#^#/#' >> "$S/from-repo.txt"
fi
# the community edition (COMMUNITY=1): the personal apps out, with their units, icons and tiles
# (drop-tile.awk takes a [drawer-item] out of weston.ini by its path)
if [ "$COMMUNITY" = 1 ]; then
	rm -f "$ROOT"/usr/local/bin/titan-matrix "$ROOT"/usr/local/bin/titan-matrix-browser \
		"$ROOT"/usr/bin/pocket-muse "$ROOT"/etc/systemd/system/musegadget.service \
		"$ROOT"/etc/systemd/system/*.wants/musegadget.service \
		"$ROOT"/usr/local/share/titan/icons/matrix.png
	rm -rf "$ROOT"/usr/share/pocket-muse
	# EVS: the 3GPP reference codec is patent-encumbered and never distributed (titan-ims runs
	# without it: AMR-WB); the IR remote with Flipper's IR database stays personal
	rm -f "$ROOT/usr/local/lib/libtitan-evs.so" "$ROOT/usr/local/bin/titan-ir" "$ROOT/usr/local/bin/titan-remote"
	rm -rf "$ROOT/usr/local/share/titan-ir"
	# none of the phone's vendor files: links to where titan-vendor-files puts the phone's own
	# at first boot (their names: titan-vendor-files status), and the unit that copies them
	[ -f /workspace/out/deb13/titan-vendor-files ] || { echo "missing out/deb13/titan-vendor-files: userspace/titan-vendor/build.sh" >&2; exit 1; }
	put 755 /workspace/out/deb13/titan-vendor-files /usr/local/sbin/titan-vendor-files
	FW="$ROOT/usr/lib/firmware"
	for n in WMT_SOC.cfg ROMv4_be_patch_1_0_hdr.bin ROMv4_be_patch_1_1_hdr.bin WIFI_RAM_CODE_6759 BT_FW.cfg \
		fm_cust.cfg mt6631_fm_v1_patch.bin mt6631_fm_v1_coeff.bin fs16xx_01s_mono.preset \
		titan/mt6631-gnss-patch.bin titan/venc_rc.bin titan/lsc-ov16880.bin titan/lsc-ov8865.bin \
		titan/dip-ov16880.bin titan/dip-ov8865.bin; do
		rm -f "$FW/$n"
		install -d "$(dirname "$FW/$n")"
		ln -s "/var/lib/titan-vendor/firmware/$n" "$FW/$n"
	done
	echo titan-vendor-files.service >> "$ROOT/tmp/community-units"
	# the MIFARE Classic key dictionary: nothing reads it since titan-nfc's classic-dump went
	rm -f "$ROOT/etc/profile.d/titan-nfc.sh" "$ROOT/usr/local/share/titan-nfc/mf_classic_dict.nfc"
	rmdir "$ROOT/usr/local/share/titan-nfc" 2>/dev/null || true
	INI="$ROOT/etc/xdg/weston/weston.ini"
	for p in /usr/local/bin/titan-matrix /usr/bin/pocket-muse /usr/local/bin/titan-remote; do
		awk -v p=$p -f "$HERE/drop-tile.awk" "$INI" > "$INI.new" && mv "$INI.new" "$INI"
	done
fi
# a quiet boot's second stage, every image (the first is the boot image's QUIET=1,
# tools/mainline/mkboot.sh): systemd shows a unit's status on the screen only when it fails, and
# once userspace sets the console's level, only the kernel's critical messages reach it
# (Debian's default shows errors)
install -d "$ROOT/etc/systemd/system.conf.d"
printf '[Manager]\nShowStatus=error\n' > "$ROOT/etc/systemd/system.conf.d/10-quiet-boot.conf"
printf 'kernel.printk = 3 4 1 3\n' > "$ROOT/etc/sysctl.d/20-quiet-console.conf"
# kernel modules: only the ones the phone loads (modules-used.txt from the harvest), what they
# depend on, and those loaded on demand (filesystems for the microSD card, the VPN, input
# injection, USB gadget functions); the rest of the 6.12 build stays out
M="$ROOT/lib/modules/$KV"
if [ "${SCOPE:-0}" != 1 ] && [ -f "$S/modules-used.txt" ] && [ -f "$M/modules.dep" ]; then
	# and the modem's: titan-net loads it only when calls or cellular data are on, so a phone
	# harvested in airplane mode wouldn't list it; likewise GPS's and FM's, loaded when Location or
	# the radio is turned on (the first Debian 13 image lacked both, 2026-11-28); and Android's
	# network (its bridge, veth pair and NAT) and the netfilter Android's netd sets up (titan-waydroid
	# loads them before the container starts: its conf::ANDROID_MODULES)
	ONDEMAND="vfat fat nls_cp437 nls_iso8859_1 nls_utf8 exfat wireguard uinput usb_f_ncm usb_f_ecm usb_f_rndis usb_f_acm usb_f_mass_storage libcomposite titan_modem wwan gps_drv fmradio_drv
		iptable_filter iptable_mangle iptable_nat iptable_raw ip6table_filter ip6table_mangle ip6table_nat ip6table_raw ipt_REJECT ip6t_REJECT ip6t_rpfilter xt_bpf xt_comment xt_connlimit xt_connmark xt_conntrack xt_ecn xt_hashlimit xt_helper xt_hl xt_iprange xt_length xt_limit xt_mac xt_mark xt_owner xt_pkttype xt_policy xt_quota xt_socket xt_state xt_statistic xt_string xt_time xt_u32 xt_tcpudp xt_MASQUERADE xt_nat xt_CLASSIFY xt_CT xt_IDLETIMER xt_NFLOG xt_NFQUEUE xt_TCPMSS xt_TPROXY xt_TRACE xt_NETMAP xt_REDIRECT nfnetlink_log nfnetlink_queue af_key xfrm_interface veth bridge"
	python3 - "$M" "$S/modules-used.txt" $ONDEMAND <<'PY'
import os, sys
m, used = sys.argv[1], sys.argv[2]
want = {l.strip().replace("-", "_") for l in open(used) if l.strip()} | {x.replace("-", "_") for x in sys.argv[3:]}
dep = {}
for l in open(os.path.join(m, "modules.dep")):
    k, _, v = l.partition(":")
    dep[k] = v.split()
name = lambda p: os.path.basename(p).split(".ko")[0].replace("-", "_")
keep = {p for p in dep if name(p) in want}
todo = list(keep)
while todo:
    for d in dep.get(todo.pop(), []):
        if d not in keep: keep.add(d); todo.append(d)
gone = [p for p in dep if p not in keep]
for p in gone:
    os.remove(os.path.join(m, p))
print("modules: kept %d of %d" % (len(keep), len(dep)))
PY
fi

# the harvest debt: files from the phone that the repo has no build or copy of
[ "${SCOPE:-0}" = 1 ] || [ "$HARVEST" = 0 ] || ( cd "$ROOT" && tar -tzf "$S/system.tgz" | sed 's#^#/#; s#/$##' | while read f; do
	[ -e "$HERE/overlay$f" ] || grep -qxF "$f" "$S/from-repo.txt" || echo "$f"
  done ) > "$S/harvest-debt.txt"
if [ "${PRIVATE:-0}" = 1 ]; then
	[ -f "$S/private.tgz" ] || { echo "PRIVATE=1 but no $S/private.tgz" >&2; exit 1; }
	tar --numeric-owner -C "$ROOT" -xzf "$S/private.tgz"
	echo "NOTE: the image carries this phone's VPN, Wi-Fi and SSH keys: keep it private" >&2
fi
# Android: Waydroid's container, run by titan-waydroid (Rust; private/waydroid.md). LXC, dnsmasq
# for the container's DHCP and iptables (legacy: the kernel has no nftables) from Debian; the
# binder libraries built from source (userspace/debian/build-waydroid.sh); the images come later,
# on the phone (`titan-waydroid init`). WAYDROID=0 leaves it out.
if [ "${WAYDROID:-1}" = 1 ] && [ "$SUITE" != bookworm ] && [ "${SCOPE:-0}" != 1 ]; then
	W=/workspace/out/deb13/waydroid
	for p in libglibutil libgbinder; do
		f=$(ls "$W/${p}"_*_arm64.deb 2>/dev/null | head -1)
		[ -n "$f" ] || { echo "missing $W/${p}_*.deb: userspace/debian/build-waydroid.sh" >&2; exit 1; }
		cp "$f" "$ROOT/tmp/"
	done
	[ -f /workspace/out/deb13/titan-waydroid ] || { echo "missing out/deb13/titan-waydroid: userspace/titan-waydroid/build.sh" >&2; exit 1; }
	chroot "$ROOT" sh -c 'dpkg -i /tmp/libglibutil_*.deb /tmp/libgbinder_*.deb >/dev/null && rm /tmp/lib*_arm64.deb'
	chroot "$ROOT" env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends lxc dnsmasq-base iptables >/dev/null
	put 755 /workspace/out/deb13/titan-waydroid /usr/local/bin/titan-waydroid
	# Android's radio switched on (a resource overlay the daemon puts in the container's vendor
	# partition: titan-waydroid ril.rs, build-rro.sh)
	[ -f /workspace/out/deb13/titan-radio-overlay.apk ] || { echo "missing out/deb13/titan-radio-overlay.apk: userspace/titan-waydroid/build-rro.sh" >&2; exit 1; }
	put 644 /workspace/out/deb13/titan-radio-overlay.apk /usr/share/titan-waydroid/titan-radio-overlay.apk
	ln -sf titan-waydroid "$ROOT/usr/local/bin/titan-android"
	# the world's descriptor, which titan-comp reads to fade into it (docs/worlds.md)
	put 644 /workspace/userspace/titan-waydroid/systems/android.conf /usr/local/share/titan/systems/android.conf
	# the phone's cameras for Android: titan_vcam's MJPEG nodes (the external camera HAL takes no
	# other format), fed by titan-vcam while Android streams (docs/camera.md, "Android")
	for f in /workspace/modules/vcam/out612/titan_vcam.ko /workspace/out/deb13/titan-vcam; do
		[ -f "$f" ] || { echo "missing $f: modules/vcam/build612.sh, userspace/titan-vcam/build.sh" >&2; exit 1; }
	done
	mkdir -p "$ROOT/lib/modules/$KV/extra"
	strip --strip-debug -o "$ROOT/lib/modules/$KV/extra/titan_vcam.ko" /workspace/modules/vcam/out612/titan_vcam.ko
	chroot "$ROOT" depmod -a "$KV"
	put 755 /workspace/out/deb13/titan-vcam /usr/local/bin/titan-vcam
	cat > "$ROOT/etc/systemd/system/titan-vcam.service" <<-'UNIT'
	# The phone's cameras for Android in Waydroid: titan_vcam's MJPEG nodes, fed by titan-vcam
	# while Android streams; idle it waits on the control nodes (docs/camera.md, "Android")
	[Unit]
	Description=Cameras for Android (titan-vcam feeding titan_vcam's MJPEG nodes)
	Before=titan-waydroid.service

	[Service]
	ExecStartPre=/sbin/modprobe titan_vcam
	ExecStart=/usr/local/bin/titan-vcam
	Restart=on-failure
	RestartSec=5

	[Install]
	WantedBy=multi-user.target
	UNIT
	# its settings are a page of Other systems (titan-systems, below)
	# its Home tile (the shell reads weston.ini's drawer items) and icon
	ICONS=$(mktemp -d)
	python3 /workspace/userspace/debian/icons/gen-icons.py "$ICONS" >/dev/null
	install -D -m 644 "$ICONS/android.png" "$ROOT/usr/local/share/titan/icons/android.png"
	rm -rf "$ICONS"
	INI="$ROOT/etc/xdg/weston/weston.ini"
	if [ -f "$INI" ] && ! grep -q '^path=/usr/local/bin/titan-android$' "$INI"; then
		printf '\n[drawer-item]\nname=Android\nicon=/usr/local/share/titan/icons/android.png\npath=/usr/local/bin/titan-android\n' >> "$INI"
	fi
fi

# Plug-ins (docs/plugins.md): apps kept in repositories of their own, each in the working tree as
# userspace/APP with a plugin/install.sh that puts everything the app needs in the image (its
# programs, units, icon, tile, descriptor, licenses). Each is sourced here, in this shell, with
# the helpers below; never in the community edition (COMMUNITY=1). PLUGINS=0 puts in none,
# PLUGINS="a b" only those apps'.
PLUGINS=${PLUGINS:-$([ "$COMMUNITY" = 1 ] && echo 0 || echo all)}
if [ "$PLUGINS" != 0 ] && [ "${SCOPE:-0}" != 1 ]; then
	[ "$COMMUNITY" = 1 ] && { echo "COMMUNITY=1 takes no plug-ins (PLUGINS=0)" >&2; exit 1; }
	build_of() { # NAME: a program's newest build (out/deb13 for Debian 13, else out), or fail
		local f=/workspace/out/$1
		[ "$SUITE" != bookworm ] && [ -f "/workspace/out/deb13/$1" ] && f=/workspace/out/deb13/$1
		[ -f "$f" ] || { echo "plug-in $PLUGIN_NAME: missing out/$1 (build it first)" >&2; return 1; }
		echo "$f"
	}
	tile() { # NAME ICON PATH [settings]: a tile on Home (on the Settings page: settings), once
		local ini="$ROOT/etc/xdg/weston/weston.ini" set=
		[ -f "$ini" ] || return 0
		grep -qx "path=$3" "$ini" && return 0
		[ "${4:-}" = settings ] && set='settings=1\n'
		printf "\n[drawer-item]\nname=%s\nicon=%s\npath=%s\n$set" "$1" "$2" "$3" >> "$ini"
	}
	enable() { printf '%s\n' "$@" >> "$ROOT/tmp/plugin-units"; } # UNIT...: started at boot
	packages() { # PACKAGE...: Debian's, into the image
		chroot "$ROOT" env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "$@" >/dev/null
	}
	for f in /workspace/userspace/*/plugin/install.sh; do
		[ -f "$f" ] || continue
		PLUGIN=$(cd "$(dirname "$f")/.." && pwd); PLUGIN_NAME=$(basename "$PLUGIN")
		[ "$PLUGINS" = all ] || [[ " $PLUGINS " == *" $PLUGIN_NAME "* ]] || continue
		echo "plug-in: $PLUGIN_NAME"
		. "$f"
	done
	unset -f build_of tile enable packages
fi

# Other systems (titan-systems): Android's settings, and those of any system that plugs in with a
# descriptor in /usr/local/share/titan/systems, in one tile on the Settings page, when any is in. Then About (titan-about), last on that page: the phone's facts
# and the licenses; licenses.json (gen-licenses.py, run by titan-about's build.sh) holds what's
# built from source, Debian's are read from /usr/share/doc/*/copyright on the phone (kept below).
INI="$ROOT/etc/xdg/weston/weston.ini"
if [ "$SUITE" != bookworm ] && [ "${SCOPE:-0}" != 1 ]; then
	ICONS=$(mktemp -d)
	python3 /workspace/userspace/debian/icons/gen-icons.py "$ICONS" >/dev/null
	if [ -x "$ROOT/usr/local/bin/titan-waydroid" ] || compgen -G "$ROOT/usr/local/share/titan/systems/*.conf" >/dev/null; then
		[ -f /workspace/out/deb13/titan-systems ] || { echo "missing out/deb13/titan-systems: userspace/titan-systems/build.sh" >&2; exit 1; }
		put 755 /workspace/out/deb13/titan-systems /usr/local/bin/titan-systems
		install -D -m 644 "$ICONS/systems.png" "$ROOT/usr/local/share/titan/icons/systems.png"
		if [ -f "$INI" ] && ! grep -q '^path=/usr/local/bin/titan-systems$' "$INI"; then
			printf '\n[drawer-item]\nname=Other systems\nicon=/usr/local/share/titan/icons/systems.png\npath=/usr/local/bin/titan-systems\nsettings=1\n' >> "$INI"
		fi
	fi
	for f in titan-about licenses/licenses.json; do
		[ -f /workspace/out/deb13/$f ] || { echo "missing out/deb13/$f: userspace/titan-about/build.sh" >&2; exit 1; }
	done
	put 755 /workspace/out/deb13/titan-about /usr/local/bin/titan-about
	put 644 /workspace/out/deb13/licenses/licenses.json /usr/local/share/titan/licenses/licenses.json
	install -D -m 644 "$ICONS/about.png" "$ROOT/usr/local/share/titan/icons/about.png"
	rm -rf "$ICONS"
	if [ -f "$INI" ] && ! grep -q '^path=/usr/local/bin/titan-about$' "$INI"; then
		printf '\n[drawer-item]\nname=About\nicon=/usr/local/share/titan/icons/about.png\npath=/usr/local/bin/titan-about\nsettings=1\n' >> "$INI"
	fi
	# the boot splash (titan-splash, its pictures from userspace/debian/branding/render.sh),
	# enabled below (tried at a boot on the phone 2026-11-30)
	for f in deb13/titan-splash logo/posidian-splash.png logo/posidian-splash-dry.png logo/posidian-splash-water.json; do
		[ -f /workspace/out/$f ] || { echo "missing out/$f: userspace/titan-splash/build.sh" >&2; exit 1; }
	done
	put 755 /workspace/out/deb13/titan-splash /usr/local/bin/titan-splash
	put 644 /workspace/out/logo/posidian-splash.png /usr/local/share/titan/splash.png
	put 644 /workspace/out/logo/posidian-splash-dry.png /usr/local/share/titan/splash-dry.png
	put 644 /workspace/out/logo/posidian-splash-water.json /usr/local/share/titan/splash-water.json
	put 644 /workspace/userspace/titan-splash/titan-splash.service /etc/systemd/system/titan-splash.service
	put 644 /workspace/userspace/titan-splash/getty@tty1.service.d/splash.conf /etc/systemd/system/getty@tty1.service.d/splash.conf
fi

# (the community edition without the personal apps' units, with its own; the plug-ins' units)
if [ "$COMMUNITY" = 1 ]; then
	{ grep -v -E '^musegadget([.@]|$)' "$S/enabled.txt" || true; cat "$ROOT/tmp/community-units"; } > "$ROOT/tmp/enabled.txt"
	rm -f "$ROOT/tmp/community-units"
else
	cp "$S/enabled.txt" "$ROOT/tmp/enabled.txt"
fi
if [ -f "$ROOT/tmp/plugin-units" ]; then
	cat "$ROOT/tmp/plugin-units" >> "$ROOT/tmp/enabled.txt"
	rm -f "$ROOT/tmp/plugin-units"
fi
cat > "$ROOT/etc/apt/sources.list" <<EOF
deb http://deb.debian.org/debian $SUITE main contrib non-free-firmware
deb http://deb.debian.org/debian $SUITE-updates main contrib non-free-firmware
deb http://security.debian.org/debian-security $SUITE-security main contrib non-free-firmware
EOF

chroot "$ROOT" /bin/bash -euo pipefail <<'CHROOT'
export DEBIAN_FRONTEND=noninteractive
echo titanpocket > /etc/hostname
printf '127.0.0.1\tlocalhost\n127.0.1.1\ttitanpocket\n' > /etc/hosts
sed -i 's/^# *en_US.UTF-8/en_US.UTF-8/' /etc/locale.gen && locale-gen >/dev/null
echo 'LANG=en_US.UTF-8' > /etc/default/locale

# no passwords: root locked, SSH by key only
passwd -l root >/dev/null
sed -i 's/^#\?PasswordAuthentication .*/PasswordAuthentication no/' /etc/ssh/sshd_config
sed -i 's/^#\?PermitRootLogin .*/PermitRootLogin prohibit-password/' /etc/ssh/sshd_config
install -d -m 700 /root/.ssh
# every phone gets its own host keys and machine id at its first boot
rm -f /etc/ssh/ssh_host_*
install -d /etc/systemd/system/ssh.service.d
printf '[Service]\nExecStartPre=/usr/bin/ssh-keygen -A\n' > /etc/systemd/system/ssh.service.d/host-keys.conf
: > /etc/machine-id

# the units enabled on the phone today, less the dropped ones
{ grep -v -E '^(musegadget|titan-mnld|titan-longsleep|titan-sleeplog|titan-desktop|apt-daily|man-db)' /tmp/enabled.txt || true; } |
while read u; do systemctl enable "$u" >/dev/null 2>&1 || echo "could not enable $u" >&2; done
rm /tmp/enabled.txt
# phone service, whatever the harvested phone had: titan-net starts the modem (and titan-ims)
# when calls are on (its default), and these follow ModemManager
for u in ModemManager titan-net titan-signal titan-call-watch titan-cellloc titan-powerkey titan-bootlog; do
	systemctl enable "$u" >/dev/null 2>&1 || echo "could not enable $u" >&2
done
[ -x /usr/local/sbin/titan-hfp ] && systemctl enable titan-hfp >/dev/null 2>&1
# the image-based system: a good boot resets the ramdisk's tries; the first one brings the phone's
# data over from the classic root (neither does anything on a classic boot)
systemctl enable titan-boot-ok titan-migrate >/dev/null 2>&1
# the boot splash, where the image has it (docs/desktop.md, "The boot logo")
[ -x /usr/local/bin/titan-splash ] && systemctl enable titan-splash >/dev/null 2>&1
# Android's daemon (idle until a session asks); LXC's own bridge and autostart unused
if [ -x /usr/local/bin/titan-waydroid ]; then
	systemctl enable titan-waydroid >/dev/null 2>&1
	[ -x /usr/local/bin/titan-vcam ] && systemctl enable titan-vcam >/dev/null 2>&1
	systemctl disable lxc-net lxc lxc-monitord >/dev/null 2>&1 || true
fi
systemctl disable getty@tty1 >/dev/null 2>&1 || true
systemctl disable wpa_supplicant >/dev/null 2>&1 || true
systemctl disable tayga >/dev/null 2>&1 || true
systemctl mask apt-daily.timer apt-daily-upgrade.timer apt-daily.service apt-daily-upgrade.service \
	systemd-networkd-wait-online >/dev/null 2>&1 || true
systemctl disable dpkg-db-backup.timer e2scrub_all.timer e2scrub_reap.service \
	keyboard-setup.service console-setup.service >/dev/null 2>&1 || true

[ -d /lib/modules/6.12.118-titanpocket ] && depmod -a 6.12.118-titanpocket
ldconfig
# libglib2.0-0 carries its own glib-compile-schemas (libglib2.0-bin isn't installed)
/usr/lib/aarch64-linux-gnu/glib-2.0/glib-compile-schemas /usr/share/glib-2.0/schemas
if command -v fc-cache >/dev/null; then fc-cache -f >/dev/null; fi
id browser >/dev/null 2>&1 || useradd --system --create-home \
	--home-dir /var/lib/browser --shell /usr/sbin/nologin --user-group --groups video,render browser
# QR-code passkeys (titan-webauthn) scan Bluetooth through BlueZ, which lets the bluetooth group
usermod -aG bluetooth browser
ln -sf ../run/systemd/resolve/stub-resolv.conf /etc/resolv.conf
apt-get clean
rm -rf /var/lib/apt/lists/* /var/cache/debconf/*-old /usr/share/man/* /usr/share/info/*
# of the packages' documentation, only their copyright files stay: the licenses (About shows them)
find /usr/share/doc -mindepth 1 -type f ! -name copyright -delete
find /usr/share/doc -mindepth 1 -xtype l -delete
find /usr/share/doc -mindepth 1 -type d -empty -delete
CHROOT

# the session's user, named per device (devices/$DEVICE.conf; docs/desktop.md, "The session user")
DEVICE=${DEVICE:-titan-pocket}
cp "$HERE/setup-session-user.sh" "$HERE/devices/$DEVICE.conf" "$ROOT/tmp/"
chroot "$ROOT" /bin/sh /tmp/setup-session-user.sh "/tmp/$DEVICE.conf"
rm -f "$ROOT/tmp/setup-session-user.sh" "$ROOT/tmp/$DEVICE.conf"

# mount points the tree must carry: an image's / is read-only, and titan-usb-storage mounts the
# microSD card here (the first Debian 13 image had an empty /media and retried every second)
mkdir -p "$ROOT/media/sdcard"

# every program of ours must find its libraries in the slim system
chroot "$ROOT" /bin/sh -c 'find /usr/local -xdev -type f -perm -u+x 2>/dev/null | while read f; do
	head -c 4 "$f" | grep -q ELF && ldd "$f" 2>/dev/null | grep "not found" | sed "s#^#$f: #"
done' > "$S/missing-libs.txt" || true
[ -s "$S/missing-libs.txt" ] && echo "WARNING: $(wc -l < "$S/missing-libs.txt") missing libraries (out/slim/missing-libs.txt)" >&2

# the image: ext4 labelled titanroot, filled from the tree; a sparse file, and Android's format
USED=$(du -sm "$ROOT" | cut -f1)
SIZE=${SIZE_MB:-$(( USED + USED / 3 + 512 ))}
rm -f "$S/titan-root.img" "$S/titan-root.simg"
truncate -s "${SIZE}M" "$S/titan-root.img"
mke2fs -q -t ext4 -L titanroot -E root_owner=0:0 -d "$ROOT" "$S/titan-root.img"
e2fsck -fn "$S/titan-root.img" >/dev/null
img2simg "$S/titan-root.img" "$S/titan-root.simg"
echo "tree ${USED} MB; image ${SIZE} MB (on disk $(du -m "$S/titan-root.img" | cut -f1) MB); sparse $(du -m "$S/titan-root.simg" | cut -f1) MB"
echo "packages: $(chroot "$ROOT" dpkg-query -W | wc -l); from the phone without a repo source: $(wc -l < "$S/harvest-debt.txt") files"

# the system image (IMAGE=1): the same tree, read-only (EROFS, uncompressed: the container's
# mkfs.erofs is 1.0), for the ramdisk's image mode. It mounts the partition at /sysroot and binds
# the phone's state over /var, /home and /root; its fstab mustn't remount / read-write.
if [ "${IMAGE:-0}" = 1 ]; then
	apt-get install -y -qq erofs-utils >/dev/null
	mkdir -p "$ROOT/sysroot" "$ROOT/var" "$ROOT/home" "$ROOT/root"
	cp "$ROOT/etc/fstab" "$S/fstab.classic"
	printf '%s\n' '# a system image (docs/mainline.md, "Image mode"): / is the read-only image; the ramdisk' \
		'# mounted the partition at /sysroot and the state over /var, /home, /root and /etc' > "$ROOT/etc/fstab"
	rm -f "$S/titan-root.erofs"
	mkfs.erofs "$S/titan-root.erofs" "$ROOT" >/dev/null
	mv "$S/fstab.classic" "$ROOT/etc/fstab"
	echo "image $(du -m "$S/titan-root.erofs" | cut -f1) MB: $S/titan-root.erofs"
fi
ls -l "$S"/titan-root.*
