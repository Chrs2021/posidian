#!/bin/sh
# tools/power/param-ab.sh [SECONDS_PER_ARM]: deep-sleep current by mt6771_spm parameters, arm
# against arm on one charge (pll-ab.sh, generalised; power-testing.md). Each arm sets its
# parameters, then runs sleepcost.sh (deep sleep, 5-minute cycles, titan-powerkey driving the
# sleeps, the modem as it is); the parameters' first values are put back at the end.
#   ARMS="NAME:param=value[,param=value...] ..."   e.g.
#   ARMS="A:vs1_sleep_lp=N B:vs1_sleep_lp=Y A2:vs1_sleep_lp=N B2:vs1_sleep_lp=Y"
# A bare name is an mt6771_spm parameter; MODULE.param names another module's
# (panfrost.sram_off, kernel #11 and later: sleep-floor.md).
# Alternate the arms (A B A B) so the battery's drift falls on both. MODEM=off stops the modem
# for all arms (the SoC's own floor), as pll-ab.sh does.
# Run ON THE PHONE, with sleepcost.sh in /root:
#   ARMS="..." nohup setsid sh /root/param-ab.sh 1200 </dev/null >/dev/null 2>&1 &
# then pull the cable; it waits up to two hours for that. Results: /root/param-ab.log (one
# "end:" line per arm). A reset mid-run leaves the parameters at the kernel's defaults.
DUR=${1:-1200}
P=/sys/module/mt6771_spm/parameters
O=/root/param-ab.log; : > $O
say() { echo "$(date +%T) $*" >> $O; sync; }
plugged() {
	for s in /sys/class/power_supply/*; do
		case "$(cat $s/type 2> /dev/null)" in USB|Mains) ;; *) continue ;; esac
		[ "$(cat $s/online 2> /dev/null)" = 1 ] && return 0
	done
	return 1
}
[ -n "$ARMS" ] || { say "ARMS not set"; exit 1; }

# the parameters the arms touch, and their values now
params=$(for a in $ARMS; do echo "${a#*:}" | tr ',' '\n' | cut -d= -f1; done | sort -u)
pp() { case "$1" in *.*) echo /sys/module/${1%%.*}/parameters/${1#*.} ;; *) echo $P/$1 ;; esac; }
for p in $params; do
	[ -w $(pp $p) ] || { say "no writable $(pp $p)"; exit 1; }
done
first=$(for p in $params; do echo "$p=$(cat $(pp $p))"; done)

say "waiting for the cable to come out; $DUR s an arm; arms: $ARMS"
n=0
while plugged; do
	sleep 2; n=$(( n + 2 ))
	[ $n -ge 7200 ] && { say "still plugged after two hours: not run"; exit 1; }
done
st=$(titan-net status)
case "$st" in *'"voice": true'*) voice=on ;; *) voice=off ;; esac
case "$st" in *'"cell": true'*) cell=on ;; *) cell=off ;; esac
say "before: voice $voice, cell $cell, $(uname -r) $(uname -v | cut -d' ' -f1), $(echo $first)"
if [ "${MODEM:-on}" = off ]; then
	titan-net voice off; titan-net cell off
	for i in $(seq 60); do systemctl is-active --quiet titan-ims || break; sleep 2; done
	systemctl stop titan-modem
	for i in $(seq 60); do [ "$(systemctl is-active titan-modem)" = inactive ] && break; sleep 2; done
fi
say "titan-modem $(systemctl is-active titan-modem), titan-ims $(systemctl is-active titan-ims)"

arm() {
	name=${1%%:*}
	for kv in $(echo "${1#*:}" | tr ',' ' '); do echo "${kv#*=}" > $(pp ${kv%%=*}); done
	say "arm $name: $(for p in $params; do printf '%s=%s ' $p "$(cat $(pp $p))"; done)"
	SLEEP=deep CYCLE=300 sh /root/sleepcost.sh $DUR
	grep -E ' (end:|suspends|debug words|woken by)' /root/sleepcost/log | sed "s/^/  $name /" >> $O
	sync
}
for a in $ARMS; do arm "$a"; done
for kv in $first; do echo "${kv#*=}" > $(pp ${kv%%=*}); done
say "parameters back: $(for p in $params; do printf '%s=%s ' $p "$(cat $(pp $p))"; done)"

[ "${MODEM:-on}" = off ] && { titan-net voice $voice; titan-net cell $cell; }
say "done: voice $voice, cell $cell"
