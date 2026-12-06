#!/bin/bash
# Milestone 0 on the phone: titan-comp as a window in the running Weston (nothing is stopped
# or replaced), with the test panel and app as its clients. Copies a stripped titan-comp,
# gtk4-layer-shell (out/gtk4-layer-shell/stage, built for GTK 4.8) and titan-shell-test to
# /root/titan-comp, then runs for SECONDS (default 60) and prints the compositor's log.
#   userspace/titan-comp/run-nested.sh [PHONE]      PHONE: root@172.16.42.1 (USB) by default
# Extra: FINISH=1 measures the composite with a glFinish (GPU time); CLIENTS="..." replaces
# the default clients (one -c each, separated by ';'); DEMO=switcher opens the switcher after 4 s;
# SOUNDS=0 keeps the bubble's pop quiet. The gesture's band is 48 px here: Weston's own Home
# strip takes the bottom 16 px of the screen, over this window.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
P=${1:-root@172.16.42.1}
SECONDS_RUN=${SECONDS_RUN:-60}
CLIENTS=${CLIENTS:-"/root/titan-comp/titan-shell-test panel;/root/titan-comp/titan-shell-test app"}
container exec titan_build_ubuntu strip -o /workspace/out/titan-comp.stripped /workspace/out/titan-comp
ssh "$P" 'mkdir -p /root/titan-comp/lib'
scp -q "$ROOT/out/titan-comp.stripped" "$P:/root/titan-comp/titan-comp"
scp -q "$HERE/shell/titan-shell-test" "$P:/root/titan-comp/titan-shell-test"
tar -C "$ROOT/out/gtk4-layer-shell/stage/usr/local/lib/aarch64-linux-gnu" --no-mac-metadata \
	-cf - libgtk4-layer-shell.so.0 libgtk4-layer-shell.so.1.3.0 girepository-1.0 |
	ssh "$P" 'tar -C /root/titan-comp/lib -xf - && chown -R root:root /root/titan-comp'
args=""
IFS=';' read -ra cs <<< "$CLIENTS"
for c in "${cs[@]}"; do args="$args -c '$c'"; done
ssh "$P" "cd /root/titan-comp && export XDG_RUNTIME_DIR=/run/user/0 WAYLAND_DISPLAY=wayland-1 \
	TITAN_COMP_FINISH=${FINISH:-0} TITAN_COMP_DEMO=${DEMO:-} TITAN_COMP_SOUNDS=${SOUNDS:-1} TITAN_COMP_EDGE=48 TITAN_COMP_SOCKET=titan-comp-0 LD_LIBRARY_PATH=/root/titan-comp/lib; \
	timeout $SECONDS_RUN ./titan-comp $args > log 2>&1; echo \"exit \$?\" >> log; cat log"
