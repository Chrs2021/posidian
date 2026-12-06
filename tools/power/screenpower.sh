#!/bin/sh
# tools/power/screenpower.sh: the current with the screen on and idle, with and without SODI, and
# with the screen off through titan-powerkey, the phone held awake. Run on the phone:
#   R=/root/screenpower/NAME PHASES="off on sodi" ROUNDS=2 setsid sh screenpower.sh &
# Results in $R/log (one line per phase) and $R/samples.csv; $R/done when finished.
#
# Phases, in turn, ROUNDS times:
#   off   the screen off as a short power press does it (titan-powerkey's control FIFO: lock,
#         panel and backlight off, the radios' functions off), no suspend: a wakelock is held;
#   on    the screen on (the FIFO's "on", as for an incoming call), nothing drawing, SODI off;
#   sodi  the same with mt6771_spm.sodi=1 (skipped on a kernel without it);
#   offsodi  the screen off with SODI on;
#   offsodi3 the screen off with SODI3 and SODI on (SODI3 needs UNIVPLL off: the cable out).
# A phase may end in -auto or -park: dynamic Vcore running (mt6771_spm.vcorefs=1) or parked at
# OPP 0 (vcorefs=0), e.g. PHASES="sodi-auto sodi-park offsodi-auto offsodi-park"; it is left on.
# The screen off locks the session, and the lock screen animates (the GPU never idles): start
# unlocked on a still screen (Home) and put the screen-on phases first, e.g.
# PHASES="on sodi on sodi off offsodi offsodi3" ROUNDS=1.
# Each phase settles SETTLE_S (15) and is then measured for PHASE_S (120): current_now every 2 s
# (mean, min, max) and the OZ8806 coulomb counter (0.5 mAh a count: over 120 s one count is
# 15 mA, so the mean of current_now is the finer number). Logged with it: the DISP and MFG power
# domains halfway through, the SODI and deep idle counters' change, CPU 0's idle states.
# It waits up to UNPLUG_WAIT (300) s for the cable to come out and stops if it goes back in
# (DRY=1: runs plugged, to check the script; its numbers mean nothing).
# The backlight keeps its level; keep the phone still (the lock screen leans with the tilt).
# The screen timeout (weston.ini's [core] idle-time, which titan-comp reads every second) is set
# to 0 for the run and the file put back at the end: otherwise the screen goes off a minute
# into each screen-on phase (seen 2026-11-17).
# Ends with the screen on and SODI as it was.
R=${R:-/root/screenpower/run}; PHASES=${PHASES:-off on sodi}; ROUNDS=${ROUNDS:-2}
SETTLE_S=${SETTLE_S:-15}; PHASE_S=${PHASE_S:-120}; UNPLUG_WAIT=${UNPLUG_WAIT:-300}
mkdir -p $R; : > $R/log; rm -f $R/done
echo "phase,round,t,current_mA" > $R/samples.csv
B=/sys/class/power_supply/oz8806-battery
CHG=/sys/class/power_supply/mt6370-charger/online
CTL=/run/titan-powerkey.ctl
OFF=/run/titan/screen.off
P=/sys/module/mt6771_spm/parameters
GENPD=/sys/kernel/debug/pm_genpd/pm_genpd_summary
GPU=/sys/devices/platform/soc/13040000.gpu/power/runtime_active_time
log() { echo "$*" >> $R/log; sync; }
plugged() { [ -z "${DRY:-}" ] && [ "$(cat $CHG 2>/dev/null)" = 1 ]; }
# the counters as "name value" lines, one per line
counters() {
	[ -r $P/sodi_stats ] && sed 's/^/sodi_/; s/ /_/; s/_\([0-9]*\)$/ \1/' $P/sodi_stats
	[ -r $P/sodi3_stats ] && sed 's/^/sodi3_/; s/ /_/; s/_\([0-9]*\)$/ \1/' $P/sodi3_stats
	[ -r $P/dpidle_stats ] && sed 's/^/dp_/' $P/dpidle_stats
}
# a domain's status word (on / off-0)
dom() { awk -v d="$1" '$1 == d {print $2; exit}' $GENPD 2>/dev/null; }
idle0() { for s in /sys/devices/system/cpu/cpu0/cpuidle/state*; do printf '%s:%s ' "$(cat $s/name)" "$(cat $s/time)"; done; }
# titan-powerkey must be reading the FIFO at its path (seen 2026-11-16: its fd on a deleted FIFO,
# the path a new one, so a write blocked): restarted if not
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
sodi_set() {
	[ -w $P/sodi ] || return
	[ -w $P/sodi3 ] && echo "${2:-0}" > $P/sodi3
	echo "$1" > $P/sodi
}
INI=/etc/xdg/weston/weston.ini
finish() {
	[ -f $R/weston.ini ] && cp $R/weston.ini $INI
	screen on
	[ -w $P/sodi ] && echo ${sodi0:-0} > $P/sodi
	[ -w $P/sodi3 ] && echo 0 > $P/sodi3
	[ -w $P/vcorefs ] && echo 1 > $P/vcorefs
	echo screenpower > /sys/power/wake_unlock 2> /dev/null
	log "done: screen on, sodi ${sodi0:-n/a}"
	echo DONE > $R/done
}
trap finish EXIT

echo screenpower > /sys/power/wake_lock
if [ -f $INI ]; then
	cp $INI $R/weston.ini
	sed -i 's/^idle-time=.*/idle-time=0/' $INI
fi
sodi0=$(cat $P/sodi 2>/dev/null)
log "kernel $(uname -v | cut -d' ' -f1) phases '$PHASES' x$ROUNDS settle $SETTLE_S s, $PHASE_S s each; backlight $(cat /sys/class/backlight/backlight/brightness)"
i=0
while plugged; do
	[ $i -ge $UNPLUG_WAIT ] && { log "still plugged after $UNPLUG_WAIT s: stopped"; exit 1; }
	sleep 1; i=$((i + 1))
done
log "unplugged"

r=1
while [ $r -le $ROUNDS ]; do
	for ph in $PHASES; do
		vc=; case $ph in *-auto) vc=1 ;; *-park) vc=0 ;; esac
		base=${ph%-auto}; base=${base%-park}
		if [ -n "$vc" ]; then
			[ -w $P/vcorefs ] || continue
			echo $vc > $P/vcorefs
		fi
		case $base in *sodi) [ -w $P/sodi ] || continue ;; esac
		case $base in
		off)  screen off; sodi_set 0 ;;
		on)   screen on; sodi_set 0 ;;
		sodi) screen on; sodi_set 1 ;;
		offsodi) screen off; sodi_set 1 ;;
		offsodi3) screen off; sodi_set 1 1 ;;
		esac
		sleep $SETTLE_S
		counters > $R/c0; i0=$(idle0); g0=$(cat $GPU)
		car0=$(cat $B/charge_now); t0=$(date +%s); n=0; sum=0; min=99999; max=0; half=
		while [ $(( $(date +%s) - t0 )) -lt $PHASE_S ]; do
			plugged && { log "plugged in during $ph: stopped"; exit 1; }
			c=$(( $(cat $B/current_now) / 1000 )); c=${c#-}
			echo "$ph,$r,$(( $(date +%s) - t0 )),$c" >> $R/samples.csv
			n=$((n + 1)); sum=$((sum + c))
			[ $c -lt $min ] && min=$c; [ $c -gt $max ] && max=$c
			if [ -z "$half" ] && [ $(( $(date +%s) - t0 )) -ge $((PHASE_S / 2)) ]; then
				half="vcore $(cat $P/vcore_opp 2>/dev/null | cut -d, -f1-3); disp $(dom disp) mfg_async $(dom mfg_async) mfg $(dom mfg) univpll $(( $(busybox devmem 0x1000C230 32) & 1 )) usb $(cat /sys/devices/platform/soc/11201000.usb/power/runtime_status)"
			fi
			sleep 2
		done
		car1=$(cat $B/charge_now); dt=$(( $(date +%s) - t0 ))
		counters > $R/c1
		# the counters that changed over the phase
		delta=$(awk 'NR == FNR {a[$1] = $2; next} ($2 ~ /^[0-9]+$/) && $2 != a[$1] {printf "%s+%d ", $1, $2 - a[$1]}' $R/c0 $R/c1)
		log "$ph round $r: mean $((sum / n)) mA (n $n, $min..$max), CAR $(( (car0 - car1) * 36 / 10 / dt )) mA over $dt s; GPU active $(( $(cat $GPU) - g0 )) ms; $half; $delta; cpu0 idle before: $i0"
	done
	r=$((r + 1))
done
