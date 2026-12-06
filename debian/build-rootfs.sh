#!/bin/bash
# Build the Debian root filesystem (arm64) for the Titan Pocket: Debian 12 (bookworm), or
# Debian 13 (trixie) with SUITE=trixie (docs/debian.md, "Debian 13").
# Runs inside the titan_build_ubuntu container (native arm64, no emulation):
#   container exec titan_build_ubuntu bash /workspace/userspace/debian/build-rootfs.sh
#   container exec titan_build_ubuntu env SUITE=trixie bash /workspace/userspace/debian/build-rootfs.sh
# Output: /workspace/out/debian-rootfs.tar.gz, or debian13-rootfs.tar.gz (numeric owners
# preserved). The tree stays in /tmp/debian-rootfs (/tmp/debian13-rootfs), the sysroot the
# programs' build.sh scripts link against.
set -euo pipefail

SUITE=${SUITE:-bookworm}
MIRROR=http://deb.debian.org/debian
HERE=/workspace/userspace/debian
case $SUITE in
bookworm) ROOT=/tmp/debian-rootfs; OUT=/workspace/out/debian-rootfs.tar.gz; ZBAR=libzbar0 ;;
# the 64-bit time_t transition renamed libzbar0
trixie) ROOT=/tmp/debian13-rootfs; OUT=/workspace/out/debian13-rootfs.tar.gz; ZBAR=libzbar0t64 ;;
*) echo "SUITE: bookworm or trixie" >&2; exit 1 ;;
esac

PACKAGES=(
	systemd systemd-sysv udev dbus kmod
	systemd-timesyncd
	openssh-server sudo polkitd
	iproute2 iputils-ping netbase ca-certificates curl wget
	less vim-tiny nano bash-completion man-db
	locales console-setup kbd
	e2fsprogs dosfstools parted
	alsa-utils
	pipewire pipewire-pulse pipewire-alsa wireplumber pulseaudio-utils
	# realtime priority for PipeWire (in Debian 13 nothing else brings it)
	rtkit
	# Bluetooth audio: music (A2DP) through PipeWire's BlueZ plugin; headset calls through
	# titan-hfp and titan-ims, whose mSBC codec is libsbc
	libspa-0.2-bluetooth libsbc1
	gpsd gpsd-clients v4l-utils
	swh-plugins
	evtest i2c-tools usbutils pciutils
	htop procps psmisc file
	busybox
	iw wpasupplicant wireless-regdb rfkill systemd-resolved
	tayga
	libopencore-amrnb0 libopencore-amrwb0 libvo-amrwbenc0
	libgl1-mesa-dri libegl1 libegl-mesa0 libgles2 libgbm1 mesa-utils
	bluez
	weston foot kmscube
	python3-gi gir1.2-gtk-3.0 adwaita-icon-theme
	# GTK 4 (GPU rendering, custom GskGLShader nodes): the water UI, titan_water4
	libgtk-4-1 gir1.2-gtk-4.0
	# glib-compile-schemas (below); in Debian 13 only a recommends brings it
	libglib2.0-bin
	chromium chromium-sandbox acl thunderbird
	# titan-call-watch counts unread texts with it
	sqlite3
	# carrier names for operator codes (titan-signal, Phone Settings)
	mobile-broadband-provider-info
	# Camera app (titan-camera-gui): GStreamer with the GL/GTK sinks, numpy,
	# libzbar and zxing-cpp for QR codes. libcamera itself is built on the phone
	# (userspace/libcamera/build.sh), Debian's 0.0.3 predates the software ISP
	gstreamer1.0-tools gstreamer1.0-plugins-base gstreamer1.0-plugins-good
	gstreamer1.0-plugins-bad gstreamer1.0-gl gstreamer1.0-gtk3
	python3-gst-1.0 gir1.2-gst-plugins-base-1.0 python3-numpy "$ZBAR"
	python3-zxing-cpp fonts-ibm-plex fonts-noto-color-emoji librsvg2-common
	# video recording in titan-camera (Rust): x264enc until the hardware encoder
	# has a V4L2 driver (docs/video-encoder.md), pulsesrc for the microphone
	gstreamer1.0-plugins-ugly gstreamer1.0-pulseaudio
)

# Ubuntu 20.04's debian-archive-keyring predates bookworm; keys/ holds the
# official 12/bookworm keys from https://ftp-master.debian.org/keys/. Trixie's Release is
# signed with the 12/bookworm archive key too (and 13's), so the same keyring checks it.
apt-get install -y -qq debootstrap gnupg >/dev/null

rm -rf "$ROOT"
# debootstrap.sh: trixie's own debootstrap for trixie (Ubuntu 20.04's can't make it)
# contrib: trixie moved fonts-ibm-plex there
# Debian 13: debootstrap's resolver doesn't follow virtual packages (logind, dbus-session-bus,
# gir1.2-xlib-2.0 are provided by others there), so it makes the base system and apt installs
# the list, without recommends as debootstrap would
INCLUDE=("${PACKAGES[@]}")
[ "$SUITE" = bookworm ] || INCLUDE=(ca-certificates)
"$HERE/debootstrap.sh" --arch=arm64 --variant=minbase --components=main,contrib \
	--keyring="$HERE/keys/bookworm-keyring.gpg" \
	--include="$(IFS=,; echo "${INCLUDE[*]}")" \
	"$SUITE" "$ROOT" "$MIRROR"
cat > "$ROOT/etc/apt/sources.list" <<EOF
deb http://deb.debian.org/debian $SUITE main contrib non-free-firmware
deb http://deb.debian.org/debian $SUITE-updates main contrib non-free-firmware
deb http://security.debian.org/debian-security $SUITE-security main contrib non-free-firmware
EOF
if [ "$SUITE" != bookworm ]; then
	chroot "$ROOT" apt-get update -qq
	chroot "$ROOT" env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "${PACKAGES[@]}" >/dev/null
fi

# Board-specific files: config overlay + our static tools from userspace/build
cp -a "$HERE/overlay/." "$ROOT/"
# WirePlumber 0.5 (Debian 13) reads wireplumber.conf.d/ and only warns about 0.4's Lua scripts
[ "$SUITE" = bookworm ] || rm -rf "$ROOT"/etc/wireplumber/*.lua.d
# the overlay's Python modules go where this suite's Python looks (3.11 in 12, 3.13 in 13)
PY=$(cd "$ROOT/usr/lib" && ls -d python3.[0-9]* | sort -V | tail -1)
if [ "$PY" != python3.11 ]; then
	mkdir -p "$ROOT/usr/local/lib/$PY"
	mv "$ROOT/usr/local/lib/python3.11/dist-packages" "$ROOT/usr/local/lib/$PY/"
	rmdir "$ROOT/usr/local/lib/python3.11"
fi
# the overlay's programs must run whatever mode a checkout gave them
chmod 755 "$ROOT"/usr/local/bin/*
B=/workspace/userspace/build
install -d "$ROOT/usr/local/bin" "$ROOT/usr/local/share/sounds"
for t in titan-keymap titan-wmt titan-btbridge titan-fm titan-wlan-cmd fbgrab spk-hold titan-speakerd reboot-bootloader tinymix tinyplay tinypcminfo tinycap; do
	install -m 755 "$B/bin/$t" "$ROOT/usr/local/bin/$t"
done
# Debian's alsa-utils already has a speaker-test; ours gets a distinct name
install -m 755 /workspace/userspace/rootfs/bin/speaker-test "$ROOT/usr/local/bin/titan-speaker-test"
install -m 644 "$B/share/sounds/tone-440-48k.wav" "$ROOT/usr/local/share/sounds/"
sed -i 's#/usr/share/sounds/tone-440-48k.wav#/usr/local/share/sounds/tone-440-48k.wav#' \
	"$ROOT/usr/local/bin/titan-speaker-test"
# Optional: SSH public keys for root (local file, gitignored)
if [ -f "$HERE/authorized_keys" ]; then
	install -d -m 700 "$ROOT/root/.ssh"
	install -m 600 "$HERE/authorized_keys" "$ROOT/root/.ssh/authorized_keys"
fi
install -d "$ROOT/lib/firmware"
install -m 644 /workspace/Firmware/super_ext/vendor_ext/etc/smartpa_params/fs16xx_01s_mono.preset \
	"$ROOT/lib/firmware/"

# Wi-Fi, Bluetooth, FM: connectivity modules built from source (modules/connectivity/build.sh)
# and the CONNSYS firmware from the phone's vendor partition (not
# redistributable, like the speaker preset above)
KVER=4.14.186-titanpocket
CONN=/workspace/modules/connectivity/out
install -d "$ROOT/lib/modules/$KVER/extra"
for m in wmt_drv wmt_chrdev_wifi wlan_drv_gen3 bt_drv fmradio_drv gps_drv; do
	strip --strip-debug -o "$ROOT/lib/modules/$KVER/extra/$m.ko" "$CONN/$m.ko"
done
# Cameras: the V4L2 driver (modules/camera/v4l2/build.sh), loaded at boot by
# modules-load.d (docs/camera.md)
strip --strip-debug -o "$ROOT/lib/modules/$KVER/extra/titan_camera.ko" \
	/workspace/modules/camera/v4l2/titan_camera.ko
# GPU + display: Panfrost and the mtkfb KMS driver (in-tree modules, see
# docs/gpu.md); mtkfb_kms is loaded at boot by modules-load.d
KDRM=/workspace/kernel_vol_mnt/kernel_workspace/drivers/gpu/drm
for m in panfrost/panfrost mtkfb_kms/mtkfb_kms drm_kms_helper; do
	install -d "$ROOT/lib/modules/$KVER/kernel/drivers/gpu/drm/$(dirname $m)"
	strip --strip-debug -o "$ROOT/lib/modules/$KVER/kernel/drivers/gpu/drm/$m.ko" "$KDRM/$m.ko"
done
# Titan Pocket Weston (panel indicators, centered clock, dock): built from
# Weston's source in this chroot by userspace/weston/build.sh (run it after
# this script once; the staging tree is kept in out/ for later rootfs builds)
if [ "$SUITE" = bookworm ] && [ -d /workspace/out/weston-stage/usr/local ]; then
	cp -a /workspace/out/weston-stage/usr/local/. "$ROOT/usr/local/"
	chown -R root:root "$ROOT/usr/local"
else
	echo "WARN: out/weston-stage missing (userspace/weston/build.sh); only Debian's Weston (no dock/indicators)" >&2
fi
# IR remote: titan-ir (Rust, userspace/titan-ir/build.sh) + Flipper-IRDB (CC0)
if [ -x /workspace/out/titan-ir ]; then
	install -m 755 /workspace/out/titan-ir "$ROOT/usr/local/bin/titan-ir"
	# the Rust camera app (userspace/titan-camera/build.sh), beside titan-camera-gui
	# until it has been tried on the phone
	if [ -x /workspace/out/titan-camera ]; then
		install -m 755 /workspace/out/titan-camera "$ROOT/usr/local/bin/titan-camera"
	fi
	# the Rust phone app (userspace/titan-dialer/build.sh) is the phone app: titan-dialer, which
	# Home and titan-call-watch start (it turns the screen off at the ear, through
	# titan-sensord). The Python one stays as titan-dialer-py; titan-dialer-rs is the old name.
	if [ -x /workspace/out/titan-dialer ]; then
		mv "$ROOT/usr/local/bin/titan-dialer" "$ROOT/usr/local/bin/titan-dialer-py"
		install -m 755 /workspace/out/titan-dialer "$ROOT/usr/local/bin/titan-dialer"
		ln -sf titan-dialer "$ROOT/usr/local/bin/titan-dialer-rs"
	fi
	install -d "$ROOT/usr/local/share/titan-ir"
	tar -C /workspace/out --exclude=.git -cf - Flipper-IRDB | tar -C "$ROOT/usr/local/share/titan-ir" -xf -
	chown -R root:root "$ROOT/usr/local/share/titan-ir"
else
	echo "WARN: out/titan-ir missing (userspace/titan-ir/build.sh)" >&2
fi

# GNSS: titan-gnss (Rust) driving titan-mnld (ours, userspace/titan-mnld)
# hosting MediaTek's libmnl.so in a minimal bionic chroot
# (tools/gnss/stage-mnld.sh builds out/android-gps/root from the phone's own
# system/vendor partitions; not redistributable)
if [ -x /workspace/out/titan-gnss ] && [ -x /workspace/out/titan-mnld ] &&
   [ -f /workspace/out/android-gps/root/vendor/lib/libmnl.so ]; then
	install -m 755 /workspace/out/titan-gnss "$ROOT/usr/local/bin/titan-gnss"
	install -d "$ROOT/opt"
	cp -a /workspace/out/android-gps/root "$ROOT/opt/android-gps"
	install -m 755 /workspace/out/titan-mnld "$ROOT/opt/android-gps/vendor/bin/titan-mnld"
else
	echo "WARNING: GNSS not staged (userspace/titan-gnss/build.sh, tools/gnss/stage-mnld.sh, userspace/titan-mnld/build.sh)" >&2
fi
# Screen brightness: titan-brightness (Rust, userspace/titan-brightness/build.sh)
# the phone's services in Rust (userspace/titan-phone/build.sh), over the
# Python versions the overlay still carries
for b in titan-call-watch titan-signal titan-call-audio titan-usb-storage titan-net titan-ltedata titan-powerkey titan-mdd titan-radioinit titan-cellloc titan-headphones; do
	d=sbin; case $b in titan-call-audio|titan-net|titan-ltedata|titan-mdd|titan-radioinit) d=bin ;; esac
	if [ -x /workspace/out/titan-phone/$b ]; then
		install -m 755 /workspace/out/titan-phone/$b "$ROOT/usr/local/$d/$b"
	else
		echo "WARN: out/titan-phone/$b missing (userspace/titan-phone/build.sh): the Python one stays" >&2
	fi
done
if [ -x /workspace/out/titan-brightness ]; then
	install -m 755 /workspace/out/titan-brightness "$ROOT/usr/local/bin/titan-brightness"
else
	echo "WARNING: out/titan-brightness missing (run userspace/titan-brightness/build.sh)" >&2
fi
# Vibration motor: titan-vibrate (Rust, userspace/titan-vibrate/build.sh)
if [ -x /workspace/out/titan-vibrate ]; then
	install -m 755 /workspace/out/titan-vibrate "$ROOT/usr/local/bin/titan-vibrate"
else
	echo "WARNING: out/titan-vibrate missing (run userspace/titan-vibrate/build.sh)" >&2
fi
# Battery and charging (log, charge limit, LED): titan-charge (Rust, userspace/titan-charge/build.sh)
if [ -x /workspace/out/titan-charge ]; then
	install -m 755 /workspace/out/titan-charge "$ROOT/usr/local/bin/titan-charge"
else
	echo "WARNING: out/titan-charge missing (run userspace/titan-charge/build.sh)" >&2
fi
# Keyboard backlight: titan-kbd (Rust, userspace/titan-kbd/build.sh)
if [ -x /workspace/out/titan-kbd ]; then
	install -m 755 /workspace/out/titan-kbd "$ROOT/usr/local/bin/titan-kbd"
else
	echo "WARNING: out/titan-kbd missing (run userspace/titan-kbd/build.sh)" >&2
fi
# NFC: titan-nfc (Rust, userspace/titan-nfc/build.sh)
if [ -x /workspace/out/titan-nfc ]; then
	install -m 755 /workspace/out/titan-nfc "$ROOT/usr/local/bin/titan-nfc"
else
	echo "WARN: out/titan-nfc missing (userspace/titan-nfc/build.sh)" >&2
fi
# Sensors: titan-sensord, one owner of the SCP hub's sensors for every reader, and
# titan-sensors-cat (Rust, userspace/titan-sensord/build.sh; docs/sensord.md)
if [ -x /workspace/out/titan-sensord ]; then
	install -m 755 /workspace/out/titan-sensord "$ROOT/usr/local/sbin/titan-sensord"
	install -m 755 /workspace/out/titan-sensors-cat "$ROOT/usr/local/bin/titan-sensors-cat"
else
	echo "WARN: out/titan-sensord missing (userspace/titan-sensord/build.sh): apps read the sensors directly" >&2
fi
# Bluetooth headsets for calls: titan-hfp, the HFP Audio Gateway beside titan-ims (Rust,
# userspace/titan-hfp/build.sh; docs/modem.md, "Bluetooth headsets")
if [ -x /workspace/out/titan-hfp/titan-hfp ]; then
	install -m 755 /workspace/out/titan-hfp/titan-hfp "$ROOT/usr/local/sbin/titan-hfp"
else
	echo "WARN: out/titan-hfp/titan-hfp missing (userspace/titan-hfp/build.sh): no headset calls" >&2
fi
# The screen lock's PIN or password: titan-authd (root) and the titan-auth CLI (Rust,
# userspace/titan-auth/build.sh; docs/desktop.md, "Screen lock secret")
if [ -x /workspace/out/titan-authd ]; then
	install -m 755 /workspace/out/titan-authd "$ROOT/usr/local/sbin/titan-authd"
	install -m 755 /workspace/out/titan-auth "$ROOT/usr/local/bin/titan-auth"
	# Screen lock is Display's Lock tab now (2026-11-28): its name opens that tab
	ln -sf titan-wallpaper "$ROOT/usr/local/bin/titan-lock-settings"
else
	echo "WARN: out/titan-authd missing (userspace/titan-auth/build.sh): the lock screen has no PIN" >&2
fi

# The new desktop: titan-comp (the compositor) and titan-shell (Rust,
# userspace/titan-comp/build.sh, userspace/titan-shell/build.sh), with gtk4-layer-shell 1.3
# (built for GTK 4.8 into out/gtk4-layer-shell/stage). titan-comp.service runs them (the
# default desktop); Weston's titan-desktop.service is its fallback (docs/desktop.md).
if [ -x /workspace/out/titan-comp.stripped ] && [ -x /workspace/out/titan-shell ]; then
	install -m 755 /workspace/out/titan-comp.stripped "$ROOT/usr/local/bin/titan-comp"
	install -m 755 /workspace/out/titan-shell "$ROOT/usr/local/bin/titan-shell"
	LS=/workspace/out/gtk4-layer-shell/stage/usr/local/lib/aarch64-linux-gnu
	mkdir -p "$ROOT/usr/local/lib/aarch64-linux-gnu"
	cp -a "$LS"/libgtk4-layer-shell.so.0 "$LS"/libgtk4-layer-shell.so.1.3.0 "$ROOT/usr/local/lib/aarch64-linux-gnu/"
else
	echo "WARN: out/titan-comp.stripped or out/titan-shell missing: Weston only" >&2
fi
# Calendar (Rust, userspace/titan-calendar/build.sh), when built
if [ -x /workspace/out/titan-calendar ]; then
	install -m 755 /workspace/out/titan-calendar "$ROOT/usr/local/bin/titan-calendar"
else
	echo "WARN: out/titan-calendar missing: no Calendar" >&2
fi
# Bluetooth settings (Rust, userspace/titan-bluetooth/build.sh), when built
if [ -x /workspace/out/titan-bluetooth ]; then
	install -m 755 /workspace/out/titan-bluetooth "$ROOT/usr/local/bin/titan-bluetooth"
else
	echo "WARN: out/titan-bluetooth missing: no Bluetooth settings" >&2
fi
# AirDrop sessions and the share sheet (Rust, userspace/titan-airdrop, userspace/titan-share),
# when built; AirDrop itself also needs OWL and OpenDrop on the phone (docs/airdrop.md)
for b in titan-airdrop titan-share; do
	if [ -x /workspace/out/$b ]; then
		install -m 755 /workspace/out/$b "$ROOT/usr/local/bin/$b"
	else
		echo "WARN: out/$b missing: no AirDrop / share sheet" >&2
	fi
done
# the Location app (Rust, userspace/titan-location/build.sh), when built; over the Python one
# from the overlay, which no longer changes
if [ -x /workspace/out/titan-location-gui ]; then
	install -m 755 /workspace/out/titan-location-gui "$ROOT/usr/local/bin/titan-location-gui"
else
	echo "WARN: out/titan-location-gui missing: the Python Location app (no satellite list)" >&2
fi
# Apple Music (Rust, userspace/titan-music/build.sh), when built; its player is Chromium with
# a Widevine CDM, which the image doesn't carry (docs/desktop.md, "Music")
if [ -x /workspace/out/titan-music ]; then
	install -m 755 /workspace/out/titan-music "$ROOT/usr/local/bin/titan-music"
else
	echo "WARN: out/titan-music missing: no Music" >&2
fi
# The input method: word prediction and the Sym bar (Rust, userspace/titan-ime/build.sh, which
# also makes its word lists in out/titan-ime-dict); titan-comp keeps it running (--keep)
if [ -x /workspace/out/titan-ime ] && [ -f /workspace/out/titan-ime-dict/words.tsv ]; then
	install -m 755 /workspace/out/titan-ime "$ROOT/usr/local/bin/titan-ime"
	install -d "$ROOT/usr/local/share/titan/ime"
	install -m 644 /workspace/out/titan-ime-dict/words.tsv /workspace/out/titan-ime-dict/bigrams.tsv "$ROOT/usr/local/share/titan/ime/"
else
	echo "WARN: out/titan-ime or its word lists missing: no word prediction or Sym bar" >&2
fi
# Web: the browser (Rust, userspace/titan-web/build.sh), when built: Chromium in kiosk mode under
# its own bar, put together by titan-comp (private/titan-web.md); Home's Web tile runs it
if [ -x /workspace/out/titan-web ]; then
	install -m 755 /workspace/out/titan-web "$ROOT/usr/local/bin/titan-web"
else
	echo "WARN: out/titan-web missing: no Web" >&2
fi
# Clock: alarms and world clock (Rust, userspace/titan-clock/build.sh), when built; titan-alarmd
# rings the alarms and wakes the phone for them
if [ -x /workspace/out/titan-clock ] && [ -x /workspace/out/titan-alarmd ]; then
	install -m 755 /workspace/out/titan-clock "$ROOT/usr/local/bin/titan-clock"
	install -m 755 /workspace/out/titan-alarmd "$ROOT/usr/local/sbin/titan-alarmd"
	chroot "$ROOT" systemctl enable titan-alarmd >/dev/null 2>&1
else
	echo "WARN: out/titan-clock or out/titan-alarmd missing: no Clock, no alarms" >&2
fi
# Mail: IMAP, POP3 and SMTP, Google accounts by OAuth (Rust, userspace/titan-mail/build.sh), when
# built; Home's Mail tile runs it (Thunderbird stays, as its own tile)
if [ -x /workspace/out/titan-mail ]; then
	install -m 755 /workspace/out/titan-mail "$ROOT/usr/local/bin/titan-mail"
else
	echo "WARN: out/titan-mail missing: no Mail (Thunderbird only)" >&2
fi
# Notes: on the phone, or synced with an account's IMAP Notes folder or CalDAV journal entries
# (Rust, userspace/titan-notes), when built
if [ -x /workspace/out/titan-notes ]; then
	install -m 755 /workspace/out/titan-notes "$ROOT/usr/local/bin/titan-notes"
else
	echo "WARN: out/titan-notes missing: no Notes" >&2
fi
# Accounts (Settings): the accounts Mail, Calendar and Notes use (Rust,
# userspace/titan-accounts/build.sh), when built
if [ -x /workspace/out/titan-accounts ]; then
	install -m 755 /workspace/out/titan-accounts "$ROOT/usr/local/bin/titan-accounts"
else
	echo "WARN: out/titan-accounts missing: Mail and Calendar have no way to add accounts" >&2
fi
# BlueZ runs only when switched on: WirePlumber's Bluetooth monitor asks for org.bluez as soon as
# bluetoothd exits, and D-Bus activation (the dbus-org.bluez.service alias) started it again, so
# Bluetooth wouldn't stay off. On and off (quick settings, the Bluetooth app) start and stop it by
# name, so the alias is masked.
rm -f "$ROOT/etc/systemd/system/dbus-org.bluez.service"
ln -s /dev/null "$ROOT/etc/systemd/system/dbus-org.bluez.service"
# Bluetooth AAC codec for PipeWire (fdk-aac built in; userspace/spa-aac/build.sh), when built
if [ -f /workspace/out/libspa-codec-bluez5-aac.so ]; then
	install -m 644 /workspace/out/libspa-codec-bluez5-aac.so \
		"$ROOT/usr/lib/aarch64-linux-gnu/spa-0.2/bluez5/libspa-codec-bluez5-aac.so"
else
	echo "WARN: out/libspa-codec-bluez5-aac.so missing: Bluetooth audio without AAC" >&2
fi
# Sound (Rust, userspace/titan-mixer/build.sh), over the overlay's Python one
if [ -x /workspace/out/titan-mixer ]; then
	install -m 755 /workspace/out/titan-mixer "$ROOT/usr/local/bin/titan-mixer"
else
	echo "WARN: out/titan-mixer missing (userspace/titan-mixer/build.sh): the Python Sound app stays" >&2
fi
# app icons (generated)
python3 /workspace/userspace/debian/icons/gen-icons.py "$ROOT/usr/local/share/titan/icons"
# Music's icon in the icon theme too: its sound is named "Music" with this icon (titan-music-player)
install -D -m 644 "$ROOT/usr/local/share/titan/icons/music.png" "$ROOT/usr/share/icons/hicolor/128x128/apps/titan-music.png"
chroot "$ROOT" gtk-update-icon-cache -q -f /usr/share/icons/hicolor 2>/dev/null || true
# UI sounds (generated): the unlock pop, the volume keys' tones
python3 /workspace/userspace/debian/sounds/gen-sounds.py "$ROOT/usr/local/share/titan/sounds"
# built-in wallpapers (generated, redistributable)
python3 /workspace/userspace/debian/wallpapers/gen-wallpapers.py \
	"$ROOT/usr/local/share/backgrounds/titan"
VFW=/workspace/Firmware/super_ext/vendor_ext/firmware
for f in WMT_SOC.cfg ROMv4_be_patch_1_0_hdr.bin ROMv4_be_patch_1_1_hdr.bin WIFI_RAM_CODE_6759 BT_FW.cfg \
	 mt6631_fm_v1_patch.bin mt6631_fm_v1_coeff.bin fm_cust.cfg; do
	install -m 644 "$VFW/$f" "$ROOT/lib/firmware/"
done

chroot "$ROOT" /bin/bash -euo pipefail <<'CHROOT'
export DEBIAN_FRONTEND=noninteractive
echo titanpocket > /etc/hostname
printf '127.0.0.1\tlocalhost\n127.0.1.1\ttitanpocket\n' > /etc/hosts
sed -i 's/^# *en_US.UTF-8/en_US.UTF-8/' /etc/locale.gen && locale-gen >/dev/null
echo 'LANG=en_US.UTF-8' > /etc/default/locale

# No password is set for anyone: root stays locked. Bring-up access is
# auto-login on the screen (tty1) and the USB serial console (ttyGS0);
# SSH is key-only (add keys to /root/.ssh/authorized_keys).
passwd -l root >/dev/null
sed -i 's/^#\?PasswordAuthentication .*/PasswordAuthentication no/' /etc/ssh/sshd_config
sed -i 's/^#\?PermitRootLogin .*/PermitRootLogin prohibit-password/' /etc/ssh/sshd_config
install -d -m 700 /root/.ssh

systemctl enable systemd-networkd systemd-timesyncd ssh serial-getty@ttyGS0 \
	titan-keymap titan-wifi titan-bt titan-powerkey titan-speaker titan-headphones titan-kbd \
	titan-flash-pt titan-usb-storage titan-charge wpa_supplicant@wlan0 >/dev/null 2>&1
# the sensor server (without its binary, the unit would only fail and restart)
[ -x /usr/local/sbin/titan-sensord ] && systemctl enable titan-sensord >/dev/null 2>&1
[ -x /usr/local/sbin/titan-authd ] && systemctl enable titan-authd >/dev/null 2>&1
[ -x /usr/local/sbin/titan-hfp ] && systemctl enable titan-hfp >/dev/null 2>&1
# the image-based system's good-boot mark (it does nothing outside an image)
systemctl enable titan-boot-ok >/dev/null 2>&1
# the desktop owns tty1; the auto-login console there is only its fallback
# the desktop: titan-comp and titan-shell when built (the default since 2026-11-11), else
# Weston; Weston's unit stays installed as titan-comp's fallback (OnFailure)
if [ -x /usr/local/bin/titan-comp ] && [ -x /usr/local/bin/titan-shell ]; then
	systemctl enable titan-comp >/dev/null 2>&1
else
	systemctl enable titan-desktop >/dev/null 2>&1
fi
systemctl disable getty@tty1 >/dev/null 2>&1
# wlan0 is driven by wpa_supplicant@wlan0, not the D-Bus instance
systemctl disable wpa_supplicant >/dev/null 2>&1 || true
systemctl disable tayga >/dev/null 2>&1 || true	# titan-net runs it for IPv4 over LTE
# stock Debian timers and boot units a phone doesn't need (2026-11-21): no automatic updates
# (masked: a package upgrade would enable them again), no man-page index, no package-database
# backup, no LVM to scrub, no text console's keymap or font; fstrim and tmpfiles stay
systemctl mask apt-daily.timer apt-daily-upgrade.timer man-db.timer \
	apt-daily.service apt-daily-upgrade.service man-db.service >/dev/null 2>&1 || true
systemctl disable dpkg-db-backup.timer e2scrub_all.timer e2scrub_reap.service \
	keyboard-setup.service console-setup.service >/dev/null 2>&1 || true
depmod -a 4.14.186-titanpocket
ldconfig
# the TitanWater look: GTK on Wayland takes its theme from GSettings (the
# overlay's 90_titan-pocket.gschema.override), and the overlay's fonts
glib-compile-schemas /usr/share/glib-2.0/schemas
fc-cache -f >/dev/null
# Our Weston build (/usr/local) shadows Debian's libweston for every program,
# so Debian's own weston binary must not run with it: point /usr/bin/weston
# at ours (Debian's stays available as weston.debian)
if [ -x /usr/local/bin/weston ]; then
	dpkg-divert --local --rename --divert /usr/bin/weston.debian --add /usr/bin/weston >/dev/null
	ln -sf /usr/local/bin/weston /usr/bin/weston
fi
# unprivileged user for Chromium (titan-chromium): no password, GPU access
id browser >/dev/null 2>&1 || useradd --system --create-home \
	--home-dir /var/lib/browser --shell /usr/sbin/nologin --user-group \
	--groups video,render browser
# ... and for Thunderbird (titan-thunderbird)
id thunderbird >/dev/null 2>&1 || useradd --system --create-home \
	--home-dir /var/lib/thunderbird --shell /usr/sbin/nologin --user-group \
	--groups video,render thunderbird
systemctl mask systemd-networkd-wait-online >/dev/null 2>&1
# DNS through systemd-resolved (per-link servers, Wi-Fi as the DNS route;
# see 30-wlan0.network). debootstrap left the build host's resolv.conf.
ln -sf ../run/systemd/resolve/stub-resolv.conf /etc/resolv.conf
apt-get clean
rm -rf /var/lib/apt/lists/*
CHROOT

# the session's user, named per device (devices/$DEVICE.conf; docs/desktop.md, "The session user")
DEVICE=${DEVICE:-titan-pocket}
cp "$HERE/setup-session-user.sh" "$HERE/devices/$DEVICE.conf" "$ROOT/tmp/"
chroot "$ROOT" /bin/sh /tmp/setup-session-user.sh "/tmp/$DEVICE.conf"
rm -f "$ROOT/tmp/setup-session-user.sh" "$ROOT/tmp/$DEVICE.conf"

tar --numeric-owner -C "$ROOT" -czf "$OUT" .
ls -l "$OUT"

# The tree is also the sysroot the programs' build.sh scripts link against (and the chroot their
# tests run in): their headers, pkg-config files and tools, installed after the tarball is made so
# the phone's system doesn't carry them. Until 2026-11-28 these were added by hand to the Debian
# 12 tree; this is that set, less what only Weston's build needed.
SYSROOT_DEV=(
	build-essential pkg-config
	libcairo2-dev libpango1.0-dev libgdk-pixbuf-2.0-dev libgtk-3-dev libgtk-4-dev
	libdbus-1-dev libsystemd-dev libudev-dev libpam0g-dev libsqlite3-dev libxml2-dev
	libdrm-dev libgbm-dev libegl-dev libegl1-mesa-dev libgles-dev libgles2-mesa-dev
	libglu1-mesa-dev mesa-common-dev libva-dev
	libwayland-dev wayland-protocols libxkbcommon-dev libinput-dev libpixman-1-dev
	libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libpipewire-0.3-dev pipewire-bin
	libjpeg-dev libpng-dev libwebp-dev libvpx-dev liblcms2-dev
	libwebkitgtk-6.0-dev
	python3-cairo python3-gi-cairo lua5.4
)
chroot "$ROOT" apt-get update -qq
chroot "$ROOT" env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "${SYSROOT_DEV[@]}" >/dev/null
chroot "$ROOT" apt-get clean
echo "sysroot: $ROOT"
