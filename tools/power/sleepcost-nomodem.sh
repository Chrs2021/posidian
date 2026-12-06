#!/bin/sh
# tools/power/sleepcost-nomodem.sh [SECONDS]: sleepcost.sh's run with the modem stopped (titan-net
# voice and cell off, put back after), deep sleep: does this image hold a long deep sleep without
# the modem? Run ON THE PHONE: nohup setsid sh /root/sleepcost-nomodem.sh 1200 </dev/null >/dev/null 2>&1 &
# PRE and POST: shell commands run just before and after the measured run (a variant to compare
# against the plain run), e.g. PRE='rmmod titan_camera' POST='modprobe titan_camera'.
# A reset mid-run leaves voice and cell off: titan-net voice on; titan-net cell on.
R=/root/sleepcost; mkdir -p $R; : > $R/wrap
st=$(titan-net status)
case "$st" in *'"voice": true'*) voice=on ;; *) voice=off ;; esac
case "$st" in *'"cell": true'*) cell=on ;; *) cell=off ;; esac
echo "$(date +%T) before: voice $voice, cell $cell" >> $R/wrap
titan-net voice off; titan-net cell off
# titan-net stops the modem only on some paths, and a restart in progress shows "activating":
# stop it here and wait until it is down
for i in $(seq 60); do systemctl is-active --quiet titan-ims || break; sleep 2; done
systemctl stop titan-modem
for i in $(seq 60); do [ "$(systemctl is-active titan-modem)" = inactive ] && break; sleep 2; done
echo "$(date +%T) titan-modem $(systemctl is-active titan-modem), titan-ims $(systemctl is-active titan-ims)" >> $R/wrap
if [ -n "${PRE:-}" ]; then
	sh -c "$PRE" >> $R/wrap 2>&1
	echo "$(date +%T) PRE: $PRE (rc $?)" >> $R/wrap
fi
sync
SLEEP=deep sh /root/sleepcost.sh "${1:-1200}"
if [ -n "${POST:-}" ]; then
	sh -c "$POST" >> $R/wrap 2>&1
	echo "$(date +%T) POST: $POST (rc $?)" >> $R/wrap
fi
titan-net voice $voice; titan-net cell $cell
echo "$(date +%T) after: voice $voice, cell $cell restored" >> $R/wrap
sync
