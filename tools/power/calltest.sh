#!/bin/sh
# tools/power/calltest.sh: records a test of a call (or text) to a sleeping phone, run ON THE PHONE:
#   nohup setsid /root/calltest.sh </dev/null >/dev/null 2>&1 &   -> /root/calltest.log, 20 min
# Kernel suspend/SPM/modem lines and the call, screen and suspend events of titan-ims,
# titan-call-watch and titan-powerkey, stamped with wall time; digits, SIP/tel URIs and addresses masked.
OUT=/root/calltest.log
mask() { sed -u -E "s/\+?[0-9]{7,}/<num>/g; s/(sip|tel):[^ >;\"]*/\1:<masked>/g; s/([0-9]{1,3}\.){3}[0-9]{1,3}/<ip>/g; s/([0-9a-fA-F]{1,4}:){3,}[0-9a-fA-F:]*/<addr>/g"; }
stamp() { while IFS= read -r l; do echo "$(date +%H:%M:%S.%N | cut -c1-12) $l"; done; }
: > $OUT
echo "$(date +%H:%M:%S) recorder up; suspends so far $(cat /sys/power/suspend_stats/success)" >> $OUT
dmesg -w --since now 2>/dev/null | grep --line-buffered -E "PM: suspend entry|PM: suspend exit|mt6771-spm: suspend|CLDMA set up again|modem assert|modem fatal|modem exception|Wakeup source|wakeup IRQ" | mask | stamp >> $OUT &
journalctl -f -n0 -o cat -u titan-ims -u titan-call-watch -u titan-powerkey | grep --line-buffered -E "call [0-9]+:|audio (started|stopped)|incoming call|screen o|slept|woken|suspend|REGISTERED|failed" | mask | stamp >> $OUT &
sleep 1200
kill $(jobs -p) 2>/dev/null
echo "$(date +%H:%M:%S) recorder done; suspends $(cat /sys/power/suspend_stats/success)" >> $OUT
