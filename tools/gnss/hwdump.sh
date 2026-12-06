#!/bin/bash
# hwdump.sh OUTDIR: the hardware state that could touch the GPS path, the same
# way on 4.14 and 6.12 (run it while a GPS session runs). Prints nothing private.
O=$1; mkdir -p $O
uname -a > $O/uname.txt
cat /sys/kernel/debug/regmap/1000d000.pwrap/registers > $O/pmic.txt 2>/dev/null
cat /sys/kernel/debug/clk/clk_summary > $O/clk_summary.txt 2>/dev/null
cat /sys/kernel/debug/regulator/regulator_summary > $O/regulators.txt 2>/dev/null
for p in /sys/devices/system/cpu/cpufreq/policy*; do echo "$p $(cat $p/scaling_cur_freq) $(cat $p/scaling_governor)"; done > $O/cpufreq.txt
for d in /sys/class/devfreq/*; do echo "$d $(cat $d/cur_freq 2>/dev/null) $(cat $d/governor 2>/dev/null)"; done > $O/devfreq.txt
cat /proc/cmdline > $O/cmdline.txt
python3 - $O <<'PY'
import mmap, os, sys, struct
out = sys.argv[1]
blocks = {"topckgen": (0x10000000, 0x1000), "infracfg": (0x10001000, 0x1000),
          "gpio": (0x10005000, 0x1000), "spm": (0x10006000, 0x1000),
          "apmixedsys": (0x1000C000, 0x1000)}
fd = os.open("/dev/mem", os.O_RDONLY | os.O_SYNC)
for name, (base, size) in blocks.items():
    try:
        m = mmap.mmap(fd, size, mmap.MAP_SHARED, mmap.PROT_READ, offset=base)
        with open(os.path.join(out, name + ".txt"), "w") as f:
            for o in range(0, size, 4):
                f.write("%08x: %08x\n" % (base + o, struct.unpack("<I", m[o:o + 4])[0]))
        m.close()
        print(name, "ok")
    except OSError as e:
        print(name, "failed:", e)
os.close(fd)
PY
ls $O | tr '\n' ' '; echo
