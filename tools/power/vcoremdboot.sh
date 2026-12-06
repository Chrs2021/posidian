#!/bin/sh
# vcoremdboot.sh: does the modem boot with dynamic Vcore started? (docs/power-rails.md, "Dynamic
# Vcore"). A: vcorefs=1 and let go (OPP 0 the floor, the modem's request live), the modem restarted
# (titan_modem holds OPP 0 until HS2). A held OPP masks the modem's request, which it must not be
# while it boots. B: vcorefs=0 (parked at OPP 0, the firmware still scaling), the modem restarted.
# Each waits for IMS to register (at most 3 min). Run as root on the phone, on the cable.
P=/sys/module/mt6771_spm/parameters
log() { echo "$(date +%T) $*"; }
restart_modem() {
	T=$(date +%s)
	systemctl restart titan-modem; systemctl start titan-ims
	for i in $(seq 1 90); do
		journalctl -u titan-ims --since "@$T" --no-pager | grep -q REGISTERED && break
		systemctl is-failed -q titan-modem && break
		sleep 2
	done
	log "modem $(systemctl is-active titan-modem), ims registered: $(journalctl -u titan-ims --since "@$T" --no-pager | grep -c REGISTERED), $(( $(date +%s) - T )) s"
	log "vcore_opp: $(cat $P/vcore_opp)"
}
START=$(dmesg | wc -l)
log "== start, $(uname -v | cut -c1-40)"
log "-- A: vcorefs=1, let go"
echo 1 > $P/vcorefs && echo -1 > $P/vcore_opp; log "vcore_opp: $(cat $P/vcore_opp)"
restart_modem
sleep 20
log "-- B: parked"
echo 0 > $P/vcorefs; log "vcore_opp: $(cat $P/vcore_opp)"
restart_modem
dmesg | tail -n +$((START + 1)) | grep -E "mt6771-spm|HS2|modem (assert|exception|stopped|released)" | tail -30
log "== done"
