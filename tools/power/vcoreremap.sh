#!/bin/sh
# vcoreremap.sh: does the modem's Vcore remap hold 6.12 off OPP 2? (docs/power-rails.md, "Dynamic
# Vcore"). Dynamic Vcore on, OPP 2 held (it times out at OPP 1 while something holds Vcore), then
# bit 31 of DVFSRC_MD_VMD_REMAP (+0x8c) and DVFSRC_MD_VSRAM_REMAP (+0x90) cleared and the request
# changed so the DVFSRC decides again. Memory test, IMS and the modem checked; the remaps, OPP and
# vcorefs put back on exit, whatever happens. Run as root on the phone, on the cable.
P=/sys/module/mt6771_spm/parameters
log() { echo "$(date +%T) $*"; }
reg() { python3 - "$@" <<'EOF'
import mmap, os, struct, sys
fd = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
d = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE, offset=0x10012000)
s = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ, offset=0x10006000)
r = lambda m, o: struct.unpack("<I", m[o:o+4])[0]
if sys.argv[1:2] == ["set"]:
    for o in (0x8c, 0x90):
        d[o:o+4] = struct.pack("<I", int(sys.argv[2], 16))
print("level %08x SW_REQ %x RSV_5 %08x DVS_LEVEL %08x VMD_REMAP %08x VSRAM_REMAP %08x MD_REQ %x" % (
    r(d, 0xdc), r(d, 0x4), r(s, 0x608), r(s, 0x6b4), r(d, 0x8c), r(d, 0x90), r(d, 0x80)))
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
ims() { python3 - <<'EOF'
import socket, json
try:
    s = socket.socket(socket.AF_UNIX); s.settimeout(3); s.connect("/run/titan-ims.sock")
    s.sendall(b'{"cmd":"status"}\n'); line = s.makefile().readline()
    print("ims registered", json.loads(line).get("registered"))
except Exception as e:
    print("ims: no answer (%s)" % e)
EOF
}
restore() {
	log "-- restore"
	reg set 80000000 | sed "s/^/$(date +%T) /"
	echo -1 > $P/vcore_opp; sleep 1
	echo 0 > $P/vcorefs && log "vcorefs=0: ok" || log "vcorefs=0: FAILED"
	reg | sed "s/^/$(date +%T) /"
	log "modem $(systemctl is-active titan-modem), ims $(systemctl is-active titan-ims)"; ims
	dmesg | tail -n +$((START + 1)) | grep -v "^$" | tail -20
	log "== done"
}
START=$(dmesg | wc -l)
log "== start, $(uname -v | cut -c1-40)"
echo 1 > $P/vcorefs || { log "vcorefs=1 failed"; exit 1; }
trap restore EXIT
trap 'exit 1' INT TERM HUP
echo 2 > $P/vcore_opp; sleep 1
log "OPP 2 asked, remaps as the modem set them:"; reg | sed "s/^/$(date +%T) /"
log "-- remap bit 31 cleared"
reg set 0 | sed "s/^/$(date +%T) /"
echo 1 > $P/vcore_opp; sleep 0.5; echo 2 > $P/vcore_opp
for i in 1 2 3 4 5 6; do sleep 0.5; reg | sed "s/^/$(date +%T) /"; done
log "vcore_opp: $(cat $P/vcore_opp)"
memtest; ims; log "modem $(systemctl is-active titan-modem)"
sleep 20
log "after 20 s:"; reg | sed "s/^/$(date +%T) /"
memtest; ims; log "modem $(systemctl is-active titan-modem)"
journalctl -u titan-modem --since "-40s" --no-pager | grep -iE "assert|reset|exception|fail" | tail -5
