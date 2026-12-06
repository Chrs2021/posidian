#!/bin/bash
# Milestone 1 on the phone: titan-comp on the display itself, for SECONDS (default 120), with
# test clients; then Weston comes back by itself. It stops titan-desktop (open apps close) and
# runs titan-comp as a transient unit set up as titan-desktop is (tty1, a logind session through
# PAM: XDG_RUNTIME_DIR=/run/user/0), whose ExecStopPost starts titan-desktop again however it
# ends: the time limit, a crash, or `systemctl stop titan-comp-test`. Nothing is installed: the
# files go to /root/titan-comp as for run-nested.sh. Its socket is titan-comp-0, never wayland-1
# (Weston's: titan-call-watch starts the dialer there); no tty hangup at its end (it killed the
# ExecStopPost's systemctl once, and Weston's first start failed).
#   userspace/titan-comp/run-drm.sh [PHONE]       PHONE: root@172.16.42.1 (USB) by default
# Extra: CLIENTS="..." replaces the default clients ('|' between them); SCRIPT=... is
# TITAN_COMP_SCRIPT (shots land in /root/titan-comp/shots); SOUNDS=1 lets the bubbles pop.
# The log (printed at the end): journalctl SYSLOG_IDENTIFIER=titan-comp (the transient unit is
# collected when it ends, so -u finds nothing).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
P=${1:-root@172.16.42.1}
SECONDS_RUN=${SECONDS_RUN:-120}
T=/root/titan-comp/titan-shell-test
CLIENTS=${CLIENTS:-"$T panel|$T app 'Touch test'|sleep 1; $T water2|sleep 2; $T controls"}
container exec titan_build_ubuntu strip -o /workspace/out/titan-comp.stripped /workspace/out/titan-comp
ssh "$P" 'mkdir -p /root/titan-comp/lib /root/titan-comp/shots'
scp -q "$ROOT/out/titan-comp.stripped" "$P:/root/titan-comp/titan-comp"
scp -q "$HERE/shell/titan-shell-test" "$P:/root/titan-comp/titan-shell-test"
tar -C "$ROOT/out/gtk4-layer-shell/stage/usr/local/lib/aarch64-linux-gnu" --no-mac-metadata \
	-cf - libgtk4-layer-shell.so.0 libgtk4-layer-shell.so.1.3.0 girepository-1.0 |
	ssh "$P" 'tar -C /root/titan-comp/lib -xf - 2>/dev/null && chown -R root:root /root/titan-comp'
args=()
IFS='|' read -ra cs <<< "$CLIENTS"
for c in "${cs[@]}"; do args+=(-c "$c"); done
printf -v cmd '%q ' /root/titan-comp/titan-comp --drm "${args[@]}"
ssh "$P" "set -e
[ -e /run/titan/screen.off ] && { echo 'the screen is off: wake the phone first'; exit 1; }
systemctl reset-failed titan-comp-test 2>/dev/null || true
systemctl stop titan-desktop
systemd-run --unit=titan-comp-test --collect --quiet \
	-p TTYPath=/dev/tty1 -p StandardInput=tty-fail -p StandardOutput=journal -p StandardError=journal \
	-p TTYReset=yes -p PAMName=titan-desktop -p User=root \
	-p RuntimeMaxSec=$SECONDS_RUN -p 'ExecStopPost=/bin/systemctl start --no-block titan-desktop' \
	-p WorkingDirectory=/root/titan-comp \
	-E LD_LIBRARY_PATH=/root/titan-comp/lib -E TITAN_LS_LIB=/root/titan-comp/lib -E NO_COLOR=1 \
	-E TITAN_COMP_SOCKET=titan-comp-0 \
	-E TITAN_COMP_SOUNDS=${SOUNDS:-0} -E 'TITAN_COMP_SCRIPT=${SCRIPT:-}' \
	$cmd
echo 'titan-comp is on the display for $SECONDS_RUN s'
sleep $SECONDS_RUN; sleep 4
systemctl is-active titan-desktop >/dev/null || systemctl start titan-desktop
echo \"desktop: \$(systemctl is-active titan-desktop)\"
journalctl -b --since \"-$((SECONDS_RUN + 30))s\" --no-pager -o cat SYSLOG_IDENTIFIER=titan-comp | grep -v 'Supported GL Extensions\|Supported EGL display' | tail -80"
