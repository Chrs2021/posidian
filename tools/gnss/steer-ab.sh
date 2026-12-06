#!/bin/sh
# steer-ab.sh [SECS] [ROUNDS] [ARMS]: on the phone, compare titan-gnss-open's
# search steering side by side (docs/gnss-open.md, "Adaptive search windows").
# Each arm is TITAN_GNSS_* settings, NAME:VAR=value,... ("off" alone: the
# daemon's defaults); default ARMS "off adaptive" (adaptive is
# TITAN_GNSS_STEER=adaptive; "f01:TITAN_GNSS_01=libmnl" fills the 01 frame
# as libmnl does; "tune:TITAN_GNSS_TUNE=1" follows the clock (tune.rs; the
# arm's learned aim-*.tsx is kept from run to run in keep-NAME/); for example also
# "all46:TITAN_GNSS_STEER=adaptive,TITAN_GNSS_STEER_ALL=46"). Arms alternate in A B B A order, ROUNDS times,
# SECS (default 150) a session, each from a fresh copy of the live state (the
# same seed, orbits and clock profile for every run), so they share the sky.
# The daemon under test is /root/steer-ab/titan-gnss-open, in a transient
# unit that conflicts with the service: Location switched on during the test
# wins. GPS's driver and the service are left as they were found.
# Results: /root/steer-ab/results.tsv and a summary; the daemon's log lines go
# to /root/steer-ab/run.log and stay on the phone. Nothing here prints a
# position.
SECS=${1:-150}; ROUNDS=${2:-4}; ARMS=${3:-"off adaptive"}
D=/root/steer-ab; LIVE=/var/lib/titan-gnss-open; BIN=$D/titan-gnss-open
[ -x $BIN ] || { echo "no $BIN"; exit 1; }
exec >>$D/run.log 2>&1
svc=$(systemctl is-active titan-gnss-open); drv=$(systemctl is-active titan-gps-driver)
cleanup() {
	systemctl stop gnss-ab 2>/dev/null
	echo steer-ab >/sys/power/wake_unlock 2>/dev/null
	[ "$svc" = active ] && systemctl start titan-gnss-open
	[ "$svc" != active ] && [ "$drv" != active ] && systemctl stop titan-gps-driver
}
trap cleanup EXIT
echo steer-ab >/sys/power/wake_lock
echo "== $(date -u +%FT%T) secs $SECS rounds $ROUNDS arms: $ARMS (service $svc, driver $drv)"
systemctl stop titan-gnss-open
systemctl start titan-gps-driver
# the crystal's thermistor (PMIC AUXADC tsx_temp; needs mt6359-auxadc), logged per run
TSX=$(grep -l '^tsx_temp$' /sys/bus/iio/devices/*/in_temp*_label 2>/dev/null | head -1 | sed 's/_label$/_raw/')
[ -s $D/results.tsv ] || printf 'time\tarm\tround\ttsx\tfirst_lock\tfour\tfirst_fix\tmost\theld\tfixes\tnarrowed\tlost\n' >$D/results.tsv

run() { # NAME SETTINGS ROUND
	S=$D/state; rm -rf $S; mkdir -p $S; cp -a $LIVE/. $S/
	# what an arm learns about the clock (aim-*.tsx) carries over to its next run
	[ -d $D/keep-$1 ] && cp -a $D/keep-$1/. $S/
	tsx=$(cat $TSX 2>/dev/null)
	envs="--setenv=TITAN_GNSS_OPEN_STATE=$S --setenv=TITAN_GNSS_ALWAYS=1"
	for kv in $(echo "$2" | tr ',' ' '); do envs="$envs --setenv=$kv"; done
	since=$(date '+%F %T')
	systemd-run --unit=gnss-ab --collect -p Conflicts=titan-gnss-open.service \
		-p After=titan-gps-driver.service $envs $BIN >/dev/null
	sleep "$SECS"
	ok=1; systemctl -q is-active gnss-ab || { ok=0; echo "unit stopped early (Location switched on?)"; }
	systemctl stop gnss-ab
	mkdir -p $D/keep-$1; for f in $S/aim-*.tsx; do [ -e "$f" ] && cp "$f" $D/keep-$1/; done
	L=$(journalctl -u gnss-ab --since "$since" --no-pager -o cat | sed 's/^titan-gnss-open: //')
	echo "$L" | grep -E "first fix|first GPS lock|four GPS|locks \(steer|steer:|tune:|session ended|nothing tracked" | sed "s/^/  $1 r$3: /"
	ff=$(echo "$L" | sed -n 's/^first fix \([0-9]*\) s.*/\1/p' | head -1)
	fl=$(echo "$L" | sed -n 's/^first GPS lock \([0-9]*\) s.*/\1/p' | head -1)
	fo=$(echo "$L" | sed -n 's/^four GPS satellites locked \([0-9]*\) s.*/\1/p' | head -1)
	last=$(echo "$L" | grep "locks (steer" | tail -1)
	most=$(echo "$last" | sed -n 's/.*most at once \([0-9]*\).*/\1/p')
	held=$(echo "$last" | sed -n 's/.*most at once [0-9]*, now \([0-9]*\).*/\1/p')
	nar=$(echo "$last" | sed -n 's/.*narrowed \([0-9]*\), lost while narrowed \([0-9]*\).*/\1 \2/p')
	fixes=$(echo "$L" | sed -n 's/^session ended (\([0-9]*\) fixes.*/\1/p' | tail -1)
	printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$(date +%T)" "$1" "$3" "${tsx:--}" "${fl:--}" \
		"${fo:--}" "${ff:--}" "${most:--}" "${held:--}" "${fixes:--}" \
		"$(echo "$nar" | cut -d' ' -f1 | sed 's/^$/-/')" "$(echo "$nar" | cut -s -d' ' -f2 | sed 's/^$/-/')" >>$D/results.tsv
	[ $ok = 1 ] || exit 0
	sleep 15
}

for r in $(seq "$ROUNDS"); do
	order="$ARMS"
	[ $((r % 2)) = 0 ] && order=$(echo "$ARMS" | tr ' ' '\n' | tac | tr '\n' ' ')
	for a in $order; do
		name=${a%%:*}; set_=""
		case "$a" in
			*:*) set_=${a#*:} ;;
			adaptive) set_="TITAN_GNSS_STEER=adaptive" ;;
		esac
		echo "-- round $r arm $name ($(date +%T)) ${set_:-defaults}"
		run "$name" "$set_" "$r"
	done
done
python3 - $D/results.tsv <<'EOF'
import csv, statistics, sys
rows = list(csv.DictReader(open(sys.argv[1]), delimiter="\t"))
arms = {}
for r in rows:
    arms.setdefault(r["arm"], []).append(r)
def med(v):
    v = [float(x) for x in v if x not in ("-", "")]
    return f"{statistics.median(v):.0f}" if v else "-"
print("arm      runs  first lock  four locked  first fix  most  held at end  fixes  (medians, s; runs that reached it)")
for a, l in arms.items():
    def m(k): return f"{med([r[k] for r in l])} ({sum(r[k] not in ('-', '') for r in l)})"
    print(f"{a:8} {len(l):4}  {m('first_lock'):10}  {m('four'):11}  {m('first_fix'):9}  {med([r['most'] for r in l]):4}  {med([r['held'] for r in l]):11}  {med([r['fixes'] for r in l])}")
EOF
echo "== end $(date -u +%T)"
