#!/bin/sh
# Keep a modem core dump (82-titan-modem-core.rules): $1 is the devcoredump entry
# (devcdN). Only titan_modem's; the newest 10 are kept; writing to data frees it.
# Read one with tools/modem/mdcore.py.
D=/sys/class/devcoredump/$1
[ "$(basename "$(readlink -f "$D/failing_device/driver")")" = titan-modem ] || exit 0
C=/var/lib/titan-modem/crash
mkdir -p "$C" && chmod 700 "$C"
F=$C/$(date +%Y%m%d-%H%M%S).core
umask 077
cat "$D/data" > "$F" && echo 1 > "$D/data"
ls -1t "$C"/*.core | tail -n +11 | xargs -r rm -f
logger -t titan-modem "core dump saved: $F"
