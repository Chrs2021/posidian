#!/bin/sh
# tools/power/sleepcost-net.sh [SECONDS]: sleepcost.sh's run (deep sleep) with titan-net's voice
# (VoLTE: modem, IMS PDN, titan-ims) and cell (the data fallback when Wi-Fi has no route) set by
# VOICE=on|off and CELL=on|off for the run, put back after. Run ON THE PHONE, e.g.
#   VOICE=on CELL=off nohup setsid sh /root/sleepcost-net.sh 1200 </dev/null >/dev/null 2>&1 &
# A reset mid-run leaves them as set: titan-net voice on; titan-net cell on.
R=/root/sleepcost; mkdir -p $R; : > $R/wrap
st=$(titan-net status)
case "$st" in *'"voice": true'*) voice=on ;; *) voice=off ;; esac
case "$st" in *'"cell": true'*) cell=on ;; *) cell=off ;; esac
echo "$(date +%T) before: voice $voice, cell $cell; run: voice ${VOICE:-$voice}, cell ${CELL:-$cell}" >> $R/wrap
titan-net voice ${VOICE:-$voice}; titan-net cell ${CELL:-$cell}
if [ "${VOICE:-$voice}" = on ]; then
	# VoLTE up before the run: titan-ims registered since it last started
	for i in $(seq 60); do
		journalctl -u titan-ims --since "-10min" -o cat --no-pager | grep -q REGISTERED && systemctl is-active --quiet titan-ims && break
		sleep 2
	done
fi
echo "$(date +%T) titan-modem $(systemctl is-active titan-modem), titan-ims $(systemctl is-active titan-ims), $(titan-net status | grep -oE '"(cell_up|volte|modem)": [a-z"]*' | tr '\n' ' ')" >> $R/wrap
sync
SLEEP=deep sh /root/sleepcost.sh "${1:-1200}"
titan-net voice $voice; titan-net cell $cell
echo "$(date +%T) after: voice $voice, cell $cell restored" >> $R/wrap
sync
