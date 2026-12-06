#!/bin/sh
# tools/power/gpspower.sh: what the GPS costs, the phone held awake with the screen off: phases
# with the receiver on (titan-gnss-open running a session) and off, in turn. Run on the phone:
#   R=/root/gpspower/NAME ROUNDS=2 setsid sh gpspower.sh &
# Results in $R/log (one line per phase) and $R/samples.csv; $R/done when finished.
#
# Phases, in turn, ROUNDS times:
#   gps    Location on (titan-location on): the receiver in a session, searching or tracking;
#   nogps  Location off (titan-location off): the receiver closed.
# The screen is off as a short power press does it (titan-powerkey's FIFO: the Wi-Fi and
# Bluetooth functions go off with it, so an ssh over Wi-Fi drops until the end), and a wakelock
# holds the phone awake in both phases, as titan-gnss-open's own does while it runs: the
# difference is the receiver's cost, the CPUs awake are in both. Each phase settles SETTLE_S
# (30) and is measured for PHASE_S (120): current_now every 2 s (mean, min, max) and the
# coulomb counter. The gps phase logs the daemon's state and fix count at its end (from its
# status file: never a position). Ends with Location as it was and the screen on.
R=${R:-/root/gpspower/run}; ROUNDS=${ROUNDS:-2}
SETTLE_S=${SETTLE_S:-30}; PHASE_S=${PHASE_S:-120}; UNPLUG_WAIT=${UNPLUG_WAIT:-300}
mkdir -p $R; : > $R/log; rm -f $R/done
echo "phase,round,t,current_mA" > $R/samples.csv
B=/sys/class/power_supply/oz8806-battery
CHG=/sys/class/power_supply/mt6370-charger/online
CTL=/run/titan-powerkey.ctl
OFF=/run/titan/screen.off
ST=/run/titan-gnss-open.status
log() { echo "$*" >> $R/log; sync; }
plugged() { [ "$(cat $CHG 2>/dev/null)" = 1 ]; }
ctl_check() {
	pid=$(pidof titan-powerkey) && ls -l /proc/$pid/fd 2>/dev/null | grep -q "$CTL\$" && return
	log "titan-powerkey not on $CTL: restarted"
	systemctl restart titan-powerkey; sleep 3
}
screen() {
	[ "$1" = off ] && [ -e $OFF ] && return
	[ "$1" = on ] && [ ! -e $OFF ] && return
	ctl_check
	timeout 3 sh -c "echo $1 > $CTL" || log "screen $1: FIFO write failed"
	i=0; while [ $i -lt 20 ]; do
		{ [ "$1" = off ] && [ -e $OFF ]; } || { [ "$1" = on ] && [ ! -e $OFF ]; } && return
		sleep 0.5; i=$((i + 1))
	done
	log "screen $1: titan-powerkey did not follow"
}
# the daemon's state and fixes, nothing else from its status
gnss_state() {
	python3 -c 'import json,sys
try: s = json.load(open(sys.argv[1]))
except Exception: print("no status"); sys.exit()
print("state", s.get("state"), "fixes", s.get("fixes"), "sats", len(s.get("sats", [])), "used", sum(1 for x in s.get("sats", []) if x.get("used")))' $ST
}
loc0=$(titan-location status 2>/dev/null)
finish() {
	case "$loc0" in *on*) titan-location on ;; *) titan-location off ;; esac
	screen on
	echo gpspower > /sys/power/wake_unlock 2> /dev/null
	log "done: Location back to '$loc0', screen on"
	echo DONE > $R/done
}
trap finish EXIT

echo gpspower > /sys/power/wake_lock
log "kernel $(uname -v | cut -d' ' -f1) x$ROUNDS settle $SETTLE_S s, $PHASE_S s each; Location was '$loc0'"
i=0
while plugged; do
	[ $i -ge $UNPLUG_WAIT ] && { log "still plugged after $UNPLUG_WAIT s: stopped"; exit 1; }
	sleep 1; i=$((i + 1))
done
screen off
r=1
while [ $r -le $ROUNDS ]; do
	for ph in gps nogps; do
		case $ph in
		gps) titan-location on ;;
		nogps) titan-location off ;;
		esac
		sleep $SETTLE_S
		car0=$(cat $B/charge_now); t0=$(date +%s); n=0; sum=0; min=99999; max=0
		while [ $(( $(date +%s) - t0 )) -lt $PHASE_S ]; do
			plugged && { log "plugged in during $ph: stopped"; exit 1; }
			c=$(( $(cat $B/current_now) / 1000 )); c=${c#-}
			echo "$ph,$r,$(( $(date +%s) - t0 )),$c" >> $R/samples.csv
			n=$((n + 1)); sum=$((sum + c))
			[ $c -lt $min ] && min=$c; [ $c -gt $max ] && max=$c
			sleep 2
		done
		car1=$(cat $B/charge_now); dt=$(( $(date +%s) - t0 ))
		extra=; [ $ph = gps ] && extra=" | $(gnss_state)"
		log "$ph round $r: mean $((sum / n)) mA (min $min max $max, $n samples), CAR $(( (car0 - car1) / 1000 )) mAh in $dt s$extra"
	done
	r=$((r + 1))
done
