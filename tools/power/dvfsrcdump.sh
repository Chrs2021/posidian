#!/bin/sh
# dvfsrcdump.sh OUT: the DVFSRC block, the SPM's DVFS words and the DRAM's shuffle, the same way on
# 4.14 and 6.12 (docs/power-rails.md, "Dynamic Vcore"), to compare what stock sets up. Run as root
# on the phone; prints nothing private.
OUT=${1:-/root/dvfsrc-$(uname -r).txt}
{
echo "# $(uname -r) $(uname -v) $(date -u +%FT%TZ)"
python3 - <<'EOF'
import mmap, os, struct
fd = os.open("/dev/mem", os.O_RDONLY | os.O_SYNC)
def block(name, base, size, step=4):
    m = mmap.mmap(fd, (size + 0xfff) & ~0xfff, mmap.MAP_SHARED, mmap.PROT_READ, offset=base)
    for o in range(0, size, step):
        print("%s +%03x %08x" % (name, o, struct.unpack("<I", m[o:o+4])[0]))
block("dvfsrc", 0x10012000, 0x700)
spm = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ, offset=0x10006000)
for o in (0x1c8, 0x400, 0x600, 0x608, 0x61c, 0x6a4, 0x6b0, 0x6b4, 0x6b8, 0x6c4, 0x710, 0x714, 0x718):
    print("spm +%03x %08x" % (o, struct.unpack("<I", spm[o:o+4])[0]))
d = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ, offset=0x1022a000)
print("dramc shuffle %d" % ((struct.unpack("<I", d[0xe4:0xe8])[0] >> 1) & 3))
EOF
for r in /sys/class/regulator/*; do [ "$(cat $r/name 2>/dev/null)" = vcore ] && echo "vcore regulator $(cat $r/microvolts) uV"; done
for f in /sys/class/devfreq/*/cur_freq /sys/class/devfreq/*/governor /proc/vcorefs/* /sys/power/vcorefs/* /sys/kernel/helio-dvfsrc/* /sys/devices/platform/10012000.dvfsrc_top/helio-dvfsrc/*; do
	[ -f "$f" ] && { echo "== $f"; head -c 4000 "$f" 2>/dev/null; echo; }
done
} > "$OUT" 2>&1
echo "wrote $OUT ($(wc -l < "$OUT") lines)"
