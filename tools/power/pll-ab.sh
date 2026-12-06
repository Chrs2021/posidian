#!/bin/sh
# tools/power/pll-ab.sh [SECONDS_PER_ARM]: deep-sleep current by mt6771_spm.pll_sleep (kernel
# #132 and later; power-rails.md). Arms of sleepcost.sh (deep sleep, 5-minute cycles), back to
# back on one charge. The modem stays as it is (registered, VoLTE up: everyday standby, the
# user's choice, 2026-11-15); MODEM=off stops it for all arms, for the SoC's own floor.
# ARMS picks them, NAME:LEVEL each; the default is C:2 alone, the kernel's default level (the
# user's choice, 2026-11-15). The levels:
#   2  the vendor's boot set under the SPM's sleep control, and the CPU PLLs across a sleep
#   1  the boot set only
#   0  none (AP_PLL_CON3 0x07ffffff, as 6.12 booted before #132)
# The full comparison is ARMS="C:2 B:1 A:0 C2:2" (C2 against drift). Level 0 goes third: it
# still resets (1 in 45 two-minute sleeps on #132), a reset ends the run, and every cycle's
# charge is logged as it goes, so what ran is kept.
# Run ON THE PHONE, with sleepcost.sh in /root:
#   nohup setsid sh /root/pll-ab.sh 1200 </dev/null >/dev/null 2>&1 &
# then pull the cable; it waits up to two hours for that. SECONDS an arm unplugged, screen off;
# the screen comes back on at the end. Results: /root/pll-ab.log (one "end:" line per arm).
# A reset mid-run leaves pll_sleep at the kernel's default, and with MODEM=off voice and cell
# off (titan-net voice on; cell on).
DUR=${1:-1200}
O=/root/pll-ab.log; : > $O
say() { echo "$(date +%T) $*" >> $O; sync; }
plugged() {
	for s in /sys/class/power_supply/*; do
		case "$(cat $s/type 2> /dev/null)" in USB|Mains) ;; *) continue ;; esac
		[ "$(cat $s/online 2> /dev/null)" = 1 ] && return 0
	done
	return 1
}
say "waiting for the cable to come out; $DUR s an arm"
n=0
while plugged; do
	sleep 2; n=$(( n + 2 ))
	[ $n -ge 7200 ] && { say "still plugged after two hours: not run"; exit 1; }
done
st=$(titan-net status)
case "$st" in *'"voice": true'*) voice=on ;; *) voice=off ;; esac
case "$st" in *'"cell": true'*) cell=on ;; *) cell=off ;; esac
say "before: voice $voice, cell $cell, $(uname -v | cut -d' ' -f1)"
if [ "${MODEM:-on}" = off ]; then
	titan-net voice off; titan-net cell off
	for i in $(seq 60); do systemctl is-active --quiet titan-ims || break; sleep 2; done
	systemctl stop titan-modem
	for i in $(seq 60); do [ "$(systemctl is-active titan-modem)" = inactive ] && break; sleep 2; done
fi
say "titan-modem $(systemctl is-active titan-modem), titan-ims $(systemctl is-active titan-ims)"

PLL=/sys/module/mt6771_spm/parameters/pll_sleep
pll0=$(cat $PLL)
arm() {
	name=$1
	echo $2 > $PLL
	say "arm $name: pll_sleep $(cat $PLL)"
	SLEEP=deep CYCLE=300 sh /root/sleepcost.sh $DUR
	grep -E ' (end:|suspends|debug words|woken by)' /root/sleepcost/log | sed "s/^/  $name /" >> $O
	sync
}
for a in ${ARMS:-C:2}; do arm ${a%%:*} ${a#*:}; done
echo $pll0 > $PLL

[ "${MODEM:-on}" = off ] && { titan-net voice $voice; titan-net cell $cell; }
say "done: voice $voice, cell $cell"
