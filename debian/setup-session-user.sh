#!/bin/sh
# The session's user, in a root file system (run in it, as root, by build-rootfs.sh and
# build-slim.sh, or on a phone to move its desktop off root): docs/desktop.md, "The session user".
#
#   setup-session-user.sh DEVICE.conf     (devices/titan-pocket.conf: SESSION_USER=pocket)
#
# - the titan group: the services' sockets, /run/titan, the shared state, the backlight, LEDs
#   and the radios' devices (udev), the phone's services and power keys (polkit), the few
#   programs it may run as root without a password (sudoers.d/titan);
# - the user, in titan and the device groups (input, video, render, audio, bluetooth, netdev,
#   plugdev, dialout, pipewire) and sudo: sudo asks for its password, which is locked until the owner
#   sets one (as root: passwd USER);
# - /etc/default/titan-session (TITAN_USER), which the services read (titan_session), and
#   titan-comp.service's drop-in that runs the desktop as the user.
# Idempotent.
set -e
[ -f "$1" ] || { echo "usage: $0 DEVICE.conf" >&2; exit 1; }
case $1 in */*) ;; *) set -- "./$1" ;; esac # "." searches PATH for a bare name
. "$1"
: "${SESSION_USER:?SESSION_USER missing in $1}"
U=$SESSION_USER

getent group titan >/dev/null || groupadd --system titan
if ! id -u "$U" >/dev/null 2>&1; then
	useradd --create-home --user-group --shell /bin/bash --comment "${SESSION_NAME:-$U}" "$U"
	passwd -l "$U" >/dev/null
fi
for g in titan input video render audio bluetooth netdev plugdev dialout pipewire sudo; do
	getent group "$g" >/dev/null && usermod -aG "$g" "$U"
done
home=$(getent passwd "$U" | cut -d: -f6)
# the owner's ssh key works for the user too
if [ -f /root/.ssh/authorized_keys ] && [ ! -e "$home/.ssh/authorized_keys" ]; then
	install -d -m 700 -o "$U" -g "$U" "$home/.ssh"
	install -m 600 -o "$U" -g "$U" /root/.ssh/authorized_keys "$home/.ssh/authorized_keys"
fi
# (the SD card's folders are mounted over these once titan-usb-storage runs)
for d in Pictures Documents; do
	[ -d "$home/$d" ] || install -d -m 755 -o "$U" -g "$U" "$home/$d"
done

cat > /etc/default/titan-session <<EOT
# The session's user: the desktop and its apps run as it; the services find it here
# (written by setup-session-user.sh from the device's file; docs/desktop.md, "The session user")
TITAN_USER=$U
EOT
install -d /etc/systemd/system/titan-comp.service.d
cat > /etc/systemd/system/titan-comp.service.d/session-user.conf <<EOT
# written by setup-session-user.sh: the desktop runs as the session's user
[Service]
User=$U
EOT

# PipeWire in the user's manager may run at realtime priority, as it did as root (calls, the
# speaker's small buffers); the limits of 95-pipewire.conf, for this user's manager
uid=$(id -u "$U")
install -d "/etc/systemd/system/user@$uid.service.d"
cat > "/etc/systemd/system/user@$uid.service.d/titan-realtime.conf" <<EOT
# written by setup-session-user.sh: PipeWire's realtime limits for the session's user
[Service]
LimitRTPRIO=95
LimitNICE=-19
LimitMEMLOCK=4194304
EOT

# what the session writes for the services, and the state they share (tmpfiles makes them at
# boot; existing files become the group's and writable by it)
systemd-tmpfiles --create /usr/lib/tmpfiles.d/titan-session.conf 2>/dev/null || true
for d in titan-audio titan-charge titan-clock titan-contacts titan-display titan-dnd titan-ims titan-input; do
	[ -d "/var/lib/$d" ] || continue
	chgrp -R titan "/var/lib/$d"
	chmod -R g+rwX "/var/lib/$d"
	find "/var/lib/$d" -type d -exec chmod g+s {} +
done
# the compositor's settings (Input, Display write them)
if [ -d /etc/xdg/weston ]; then
	chgrp -R titan /etc/xdg/weston
	chmod -R g+w /etc/xdg/weston
fi
chmod 0440 /etc/sudoers.d/titan
