#!/bin/sh
# vcoremdoff.sh: does the modem's own request hold 6.12 off OPP 2? (docs/power-rails.md, "Dynamic
# Vcore"). The modem stopped (titan-modem closes /dev/titan-modem, which powers MD1 off; titan-ims
# goes with it), then dynamic Vcore on and OPP 2, then OPP 3, held, with a memory test at each.
# vcorefs, then the modem and IMS, put back on exit, whatever happens. Run as root on the phone.
P=/sys/module/mt6771_spm/parameters
log() { echo "$(date +%T) $*"; }
reg() { python3 - <<'EOF' | sed "s/^/$(date +%T) /"
import mmap, os, struct
fd = os.open("/dev/mem", os.O_RDONLY | os.O_SYNC)
d = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ, offset=0x10012000)
s = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ, offset=0x10006000)
r = lambda m, o: struct.unpack("<I", m[o:o+4])[0]
print("level %08x SW_REQ %x DVS_LEVEL %08x MD_REQ %x VCORE_REQ %08x EMI_REQ %08x RSRV_0 %x" % (
    r(d, 0xdc), r(d, 0x4), r(s, 0x6b4), r(d, 0x80), r(d, 0x48), r(d, 0xc), r(d, 0x600)))
EOF
}
memtest() { python3 - <<'EOF'
import time
t = time.time(); n = 256 << 20; ok = True
for p in (0x00, 0xff, 0x55, 0xaa, 0x0f, 0xf0):
    b = bytearray([p]) * n
    if b.count(p) != n: ok = False
print("memtest 256 MiB x6 patterns: %s (%.1f s)" % ("OK" if ok else "FAILED", time.time() - t))
EOF
}
vcore_uv() { for r in /sys/class/regulator/*; do [ "$(cat $r/name 2>/dev/null)" = vcore ] && cat $r/microvolts; done; }
restore() {
	log "-- restore"
	echo -1 > $P/vcore_opp 2>/dev/null; sleep 1
	echo 0 > $P/vcorefs && log "vcorefs=0: ok" || log "vcorefs=0: FAILED ($(cat $P/vcore_opp))"
	reg
	systemctl start titan-modem && log "titan-modem started" || log "titan-modem start FAILED"
	systemctl start titan-ims
	for i in $(seq 1 60); do
		journalctl -u titan-ims --since "@$T0" --no-pager | grep -q REGISTERED && break; sleep 2
	done
	log "modem $(systemctl is-active titan-modem), ims $(systemctl is-active titan-ims), registered: $(journalctl -u titan-ims --since "@$T0" --no-pager | grep -c REGISTERED)"
	dmesg | tail -n +$((START + 1)) | grep -iE "spm|vcore|dvfs|modem|ccif|cldma" | tail -25
	log "== done"
}
START=$(dmesg | wc -l); T0=$(date +%s)
log "== start, $(uname -v | cut -c1-40)"
log "modem on:"; reg
trap restore EXIT
trap 'exit 1' INT TERM HUP
systemctl stop titan-modem; sleep 3
log "modem stopped ($(systemctl is-active titan-modem), ims $(systemctl is-active titan-ims)):"; reg
echo 1 > $P/vcorefs || { log "vcorefs=1 failed"; exit 1; }
for opp in 1 2 3; do
	echo $opp > $P/vcore_opp 2>/dev/null; sleep 1
	log "-- OPP $opp: $(cat $P/vcore_opp); vcore regulator $(vcore_uv) uV"; reg
	memtest
done
sleep 10
log "OPP 3 after 10 s: $(cat $P/vcore_opp)"; reg; memtest
