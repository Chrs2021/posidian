#!/bin/sh
# offline-test.sh [COLLECT_S] [OFFLINE_S]: on the phone, test titan-gnss-open
# with no network (docs/gnss-open.md, "Offline: the almanac").
#  1. the normal service runs COLLECT_S (default 900; 0 skips this) so the
#     chip sends the almanac (subframes 4-5: all of it in 12.5 min of
#     tracking); ends early if nothing is heard in the first 300 s (no sky);
#  2. the daemon runs OFFLINE_S (default 900) on a state directory holding
#     only position, clock, iono, almanac.rnx and almanac-gnss.json (BeiDou
#     and GLONASS, since 2026-11-23; no orbit file, no chip
#     ephemeris), its download blocked (a curl that fails, and no IP but
#     localhost): orbits come only from the almanac, fixes only from what the
#     chip decodes.
# Logs the status file (never a position) to /root/offline-test/; the
# offline fix is compared with the online one by distance only. Location
# switched on during the test wins (the offline unit conflicts with the
# service); afterwards Location is left as it was found.
# Since the daemon runs sessions on demand (2026-11-20) the collect phase holds
# a session with the hold file (removed after, unless it was there before) and
# the offline unit runs with TITAN_GNSS_ALWAYS=1. The script holds a wakelock
# of its own throughout, so the phone doesn't sleep between the phases.
C=${1:-900}; O=${2:-900}
D=/root/offline-test; S=$D/state; B=$D/bin; LIVE=/var/lib/titan-gnss-open
mkdir -p $D $B; rm -rf $S; mkdir -p $S
exec >$D/run.log 2>&1
st() { cat /run/titan-gnss-open.status 2>/dev/null || echo '{}'; }

HOLD=/run/titan-gnss-open.hold
was=$(systemctl is-active titan-gnss-open)
held=; [ -e $HOLD ] && held=1
unhold() { [ -z "$held" ] && rm -f $HOLD; }
echo offline-test > /sys/power/wake_lock
trap 'systemctl stop gnss-offline 2>/dev/null; unhold; [ "$was" = active ] && systemctl start titan-gnss-open; echo offline-test > /sys/power/wake_unlock' EXIT
echo "collect: start $(date -u +%T) (Location was $was)"
systemctl stop titan-gnss-open
[ "$C" -gt 0 ] && { touch $HOLD; systemctl start titan-gps-driver titan-gnss-open; }
heard=0
for i in $(seq $((C / 30))); do
	sleep 30
	s=$(st); echo "$((i * 30)) $s"
	echo "$s" | grep -q '"heard": *[1-9]' && heard=1
	[ $i -eq 10 ] && [ $heard -eq 0 ] && { echo "nothing heard in 300 s: no sky, stopping"; break; }
done
[ "$C" -gt 0 ] && journalctl -u titan-gnss-open --since "-$((C + 60))s" --no-pager | grep -E "almanac from the chip|ephemeris from the chip|session:" | sed 's/^.*titan-gnss-open: //' | tail -40
systemctl stop titan-gnss-open
unhold
echo "almanac on file: $(grep -c '^G' $LIVE/almanac.rnx 2>/dev/null) GPS, $(grep -o '"sys": "C"' $LIVE/almanac-gnss.json 2>/dev/null | wc -l) BeiDou, $(grep -o '"sys": "R"' $LIVE/almanac-gnss.json 2>/dev/null | wc -l) GLONASS satellites"
[ -s $LIVE/almanac.rnx ] || { echo "no almanac: not testing offline"; exit 0; }

cp $LIVE/position $LIVE/almanac.rnx $S/
for f in clock iono almanac-gnss.json; do [ -e $LIVE/$f ] && cp $LIVE/$f $S/; done
printf '#!/bin/sh\necho "offline test: no network" >&2\nexit 7\n' > $B/curl; chmod 755 $B/curl
sleep 15
echo "offline: start $(date -u +%T), state: $(ls $S | tr '\n' ' ')"
systemctl start titan-gps-driver
systemd-run --unit=gnss-offline --collect -p IPAddressDeny=any -p IPAddressAllow=localhost \
	-p Conflicts=titan-gnss-open.service -p After=titan-gps-driver.service \
	--setenv=TITAN_GNSS_OPEN_STATE=$S --setenv=TITAN_GNSS_ALWAYS=1 --setenv=PATH=$B:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
	/usr/local/bin/titan-gnss-open
t0=$(date +%s)
first=""
for i in $(seq $((O / 10))); do
	sleep 10
	systemctl -q is-active gnss-offline || { echo "offline unit stopped (Location switched on?)"; break; }
	s=$(st); echo "$((i * 10)) $s"
	[ -z "$first" ] && echo "$s" | grep -q '"fixes": *[1-9]' && first=$(( $(date +%s) - t0 )) && echo "first offline fix after ${first} s"
done
journalctl -u gnss-offline --no-pager | sed 's/^.*titan-gnss-open\[[0-9]*\]: titan-gnss-open: //' | grep -v "^--" | tail -60
systemctl stop gnss-offline
echo "offline files: $(ls $S | tr '\n' ' ')"
python3 - $LIVE/position $S/position <<'EOF'
import math, sys
try:
    a = [float(x) for x in open(sys.argv[1]).read().split()]
    b = [float(x) for x in open(sys.argv[2]).read().split()]
except Exception as e:
    print("no comparison:", type(e).__name__); sys.exit()
la, lo = math.radians(a[0]), math.radians(a[1]); lb, lob = math.radians(b[0]), math.radians(b[1])
d = 2 * 6371e3 * math.asin(math.sqrt(math.sin((lb - la) / 2) ** 2 + math.cos(la) * math.cos(lb) * math.sin((lob - lo) / 2) ** 2))
print(f"offline position vs the last online one: {d:.0f} m apart" + (" (same file: no offline fix)" if a == b else ""))
EOF
echo "end $(date -u +%T)"
