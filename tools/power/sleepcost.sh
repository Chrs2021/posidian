#!/bin/sh
# tools/power/sleepcost.sh [SECONDS]: what standby costs as used every day: screen off,
# titan-powerkey driving the sleeps (deep), the modem registered, VoLTE up. Run ON THE PHONE:
#   nohup setsid sh /root/sleepcost.sh 1200 </dev/null >/dev/null 2>&1 &   -> /root/sleepcost/log
# Waits for the cable to come out, asks titan-powerkey for screen off, and ends after SECONDS of
# wall time (default 1200), which a plain sleep can't do (it stops counting in suspend): the end
# goes into titan-powerkey's wake alarm (/run/titan-wake-at, which titan-ims also writes: the
# earlier time wins, re-checked after every wake, titan-ims's value put back at the end). Then:
# the average current from the OZ8806's coulomb counter (CAR, 0.5 mAh a count), the time asleep
# from the SPM's own counts, the suspends, what woke each (R12), the SPM's debug words, modem
# asserts and IMS status lines. No identities: counts and SPM fields only. docs/power-testing.md.
# SLEEP=deep|s2idle sets /sys/power/mem_sleep for the run and puts the old one back after.
# CYCLE=SECONDS wakes the phone every SECONDS (the alarm at t0 + k * CYCLE) instead of one long
# sleep; each wake's SPM line and CAR go into the log at once (synced), so a run that ends in a
# reset still shows how many cycles completed and what they cost.
DUR=${1:-1200}
R=/root/sleepcost; mkdir -p $R; L=$R/log; : > $L; rm -f $R/done
B=/sys/class/power_supply/oz8806-battery
WAKE_AT=/run/titan-wake-at; CTL=/run/titan-powerkey.ctl
GB=$(ls -d /sys/bus/i2c/devices/*-002f | head -1 | sed 's|.*/\([0-9]*\)-002f|\1|')

log() { echo "$(date +%T) $*" >> $L; sync; }
# retried: right after a resume the first read can fail
car() {
	for t in 1 2 3 4 5; do
		r=$(i2cget -f -y $GB 0x2f 0x14 w 2> /dev/null) && break
		sleep 1
	done
	v=$(( r )); [ $v -ge 32768 ] && v=$(( v - 65536 )); echo $v
}
plugged() {
	for s in /sys/class/power_supply/*; do
		case "$(cat $s/type 2> /dev/null)" in USB|Mains) ;; *) continue ;; esac
		[ "$(cat $s/online 2> /dev/null)" = 1 ] && return 0
	done
	return 1
}
# the earlier of titan-ims's renewal and our end. titan-ims rewrites the file when its times
# change and deletes it when it stops: a missing file, or a time already past, gets ours again
hold_alarm() {
	now=$(date +%s); a=$(cat $WAKE_AT 2> /dev/null)
	ours=$end
	[ -n "${CYCLE:-}" ] && ours=$(( t0 + ((now - t0) / CYCLE + 1) * CYCLE )) && [ $ours -gt $end ] && ours=$end
	[ -n "$a" ] && [ "$a" != "$ours" ] && [ "$a" != "$prev_ours" ] && ims_at=$a
	if [ -z "$a" ] || [ "$a" -le "$now" ] || [ "$a" -gt "$ours" ]; then
		[ "$a" = "$ours" ] || { echo $ours > $WAKE_AT.new && mv $WAKE_AT.new $WAKE_AT; }
	fi
	prev_ours=$ours
}

# held from here to the start: with the screen already off, titan-powerkey would otherwise
# suspend the phone as soon as the cable comes out, inside the settle below (2026-11-15: a
# 15 s settle that lasted 21 minutes, the run starting only when the cable went back in)
echo sleepcost > /sys/power/wake_lock
log "waiting for the cable to come out ($DUR s run)"
n=0
while plugged; do
	sleep 2; n=$(( n + 2 ))
	[ $n -ge 3600 ] && { log "still plugged after an hour: not run"; echo sleepcost > /sys/power/wake_unlock; touch $R/done; exit 1; }
done
log "unplugged; settling 15 s"
sleep 15

log "mem_sleep: $(cat /sys/power/mem_sleep); wake_mask $(printf %x $(cat /sys/module/mt6771_spm/parameters/wake_mask)); wakelocks besides ours [$(cat /sys/power/wake_lock | sed 's/sleepcost//')]"
log "titan-modem $(systemctl is-active titan-modem), titan-ims $(systemctl is-active titan-ims): $(journalctl -u titan-ims -b -o cat --no-pager | grep -E 'REGISTERED|failed' | tail -1 | cut -c1-20)"
[ -e /var/lib/titan-modem/allow-sleep ] || log "WARNING: no /var/lib/titan-modem/allow-sleep: the modem's wake lock keeps the phone awake"

old_sleep=$(sed -E 's/.*\[([a-z0-9]+)\].*/\1/' /sys/power/mem_sleep)
[ -n "${SLEEP:-}" ] && echo $SLEEP > /sys/power/mem_sleep && log "mem_sleep for the run: $(cat /sys/power/mem_sleep)"

t0=$(date +%s); c0=$(car); q0=$(cat $B/charge_now 2> /dev/null)
s0=$(cat /sys/power/suspend_stats/success); f0=$(cat /sys/power/suspend_stats/fail)
end=$(( t0 + DUR ))
echo "sleepcost: start $t0" > /dev/kmsg
hold_alarm
log "start: CAR $c0, charge_now $q0, suspends $s0 (failed $f0), titan-ims alarm in $(( ${ims_at:-$t0} - t0 )) s, ours in $(( $(cat $WAKE_AT) - t0 )) s, end in $DUR s"
echo off > $CTL
echo sleepcost > /sys/power/wake_unlock

# frozen while asleep; after each wake, a look at the clock and the alarm
last=$t0; cyc=0
while [ $(date +%s) -lt $end ]; do
	sleep 1
	now=$(date +%s)
	if [ $(( now - last )) -gt 5 ]; then	# we were asleep
		cyc=$(( cyc + 1 ))
		log "wake $cyc: CAR $(car); $(dmesg | grep 'mt6771-spm: suspend' | tail -1 | sed -E 's/.*(suspend [0-9]+: )/\1/; s/r13 0x[0-9a-f]+/r13 -/' | cut -c1-90)"
	fi
	last=$now
	hold_alarm
done
echo sleepcost > /sys/power/wake_lock      # titan-powerkey looks at wakelocks before each suspend

t1=$(date +%s); c1=$(car); q1=$(cat $B/charge_now 2> /dev/null)
s1=$(cat /sys/power/suspend_stats/success); f1=$(cat /sys/power/suspend_stats/fail)
echo "sleepcost: end $t0" > /dev/kmsg
# titan-ims's alarm back, unless it has written a new one since
[ "$(cat $WAKE_AT 2> /dev/null)" = "$end" ] && [ -n "$ims_at" ] && [ "$ims_at" -gt "$t1" ] &&
	{ echo $ims_at > $WAKE_AT.new && mv $WAKE_AT.new $WAKE_AT; }

wall=$(( t1 - t0 ))
dmesg | sed -n "/sleepcost: start $t0/,/sleepcost: end $t0/p" > $R/kernel
grep "mt6771-spm: suspend" $R/kernel | sed -E 's/r13 0x[0-9a-f]+/r13 -/' > $R/spm
nspm=$(wc -l < $R/spm)
slept_ms=$(sed -nE 's/.*slept ([0-9]+) ms.*/\1/p' $R/spm | awk '{s += $1} END {print s + 0}')
zero=$(grep -c "slept 0 ms" $R/spm)
mA_x10=$(( (c0 - c1) * 18000 / wall ))          # 0.5 mAh a count: mA = counts * 1800 / s
log "end: wall $wall s, CAR $c0 -> $c1 ($(( c0 - c1 )) counts): average $(( mA_x10 / 10 )).$(( mA_x10 % 10 )) mA, one count = $(( 18000 / wall / 10 )).$(( 18000 / wall % 10 )) mA"
log "charge_now $q0 -> $q1"
log "suspends $(( s1 - s0 )) (failed $(( f1 - f0 ))); SPM records $nspm, $zero of them 'slept 0 ms'; asleep $(( slept_ms / 1000 )) s of $wall ($(( slept_ms / 10 / wall ))%)"
log "woken by (r12): $(sed -nE 's/.*r12 (0x[0-9a-f]+).*/\1/p' $R/spm | sort | uniq -c | sort -rn | tr '\n' ' ')"
log "debug words: $(sed -nE 's/.*debug (0x[0-9a-f]+).*/\1/p' $R/spm | sort | uniq -c | sort -rn | tr '\n' ' ')"
log "SPM fail non-zero: $(grep -vc 'fail 0x0,' $R/spm); CLDMA restores: $(grep -c 'CLDMA set up again' $R/kernel)"
log "modem asserts/exceptions: $(grep -cE 'modem (assert|fatal|exception)' $R/kernel)"
log "titan-ims since start: $(journalctl -u titan-ims --since @$t0 -o cat --no-pager | grep -E 'REGISTERED|failed|closed' | sed -E 's/[;:].*//' | sort | uniq -c | tr '\n' ' ')"
log "titan-powerkey since start: $(journalctl -u titan-powerkey --since @$t0 -o cat --no-pager | sed -E 's/slept [0-9.]+ s/slept/' | sort | uniq -c | sort -rn | head -6 | tr '\n' ' ')"

[ -n "${SLEEP:-}" ] && echo $old_sleep > /sys/power/mem_sleep
echo sleepcost > /sys/power/wake_unlock
echo on > $CTL
log "screen on asked; done"
touch $R/done
