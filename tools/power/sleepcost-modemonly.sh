#!/bin/sh
# tools/power/sleepcost-modemonly.sh [SECONDS]: sleepcost.sh's run with the modem running, no VoLTE
# and no data PDN (titan-net voice and cell off, the modem started by hand; titan-net leaves it
# alone then), deep sleep. RADIO=on also enables it in ModemManager (registered on LTE); without,
# the modem runs with its radio off (ModemManager "disabled"). Run ON THE PHONE:
#   nohup setsid sh /root/sleepcost-modemonly.sh 1200 </dev/null >/dev/null 2>&1 &
# A reset mid-run leaves voice and cell off: titan-net voice on; titan-net cell on.
R=/root/sleepcost; mkdir -p $R; : > $R/wrap
st=$(titan-net status)
case "$st" in *'"voice": true'*) voice=on ;; *) voice=off ;; esac
case "$st" in *'"cell": true'*) cell=on ;; *) cell=off ;; esac
echo "$(date +%T) before: voice $voice, cell $cell" >> $R/wrap
titan-net voice off; titan-net cell off
for i in $(seq 60); do systemctl is-active --quiet titan-ims || break; sleep 2; done
systemctl is-active --quiet titan-modem || systemctl start titan-modem
[ "${RADIO:-off}" = on ] && { sleep 5; mmcli -m any -e > /dev/null 2>&1; }
m=; want=disabled; [ "${RADIO:-off}" = on ] && want=registered
for i in $(seq 45); do m=$(titan-net status | sed -nE 's/.*"modem": "([a-z]+)".*/\1/p'); [ "$m" = "$want" ] && break; sleep 2; done
echo "$(date +%T) titan-modem $(systemctl is-active titan-modem), titan-ims $(systemctl is-active titan-ims), modem $m, data $(titan-net status | grep -o '"cell_up": [a-z]*')" >> $R/wrap
sync
SLEEP=deep sh /root/sleepcost.sh "${1:-1200}"
titan-net voice $voice; titan-net cell $cell
echo "$(date +%T) after: voice $voice, cell $cell restored" >> $R/wrap
sync
