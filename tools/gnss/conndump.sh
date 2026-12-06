#!/bin/sh
# conndump.sh OUTDIR (new): one GPS session; from 32 s in, the RF chip's (MT6631) top and GPS
# registers twice, its other register sets, and the CONNSYS pages known to be safe to read
# (connreg.py; not 0x80050000: reading it reboots the phone). Run as root on the phone, with
# sess-hold.py and connreg.py beside it. The same on 4.14 and 6.12, to compare.
O=$1
[ -n "$O" ] && [ ! -e "$O" ] || { echo "OUTDIR must be new"; exit 1; }
mkdir -p "$O"; cd /root
uname -r > "$O/uname"
(python3 sess-hold.py 240 hold > "$O/session.txt" 2>&1 &)
sleep 32
for n in 1 2; do
  python3 connreg.py --spi 5 --step 4 "$O/top-$n.txt" 000-ffc
  python3 connreg.py --spi 4 "$O/gps-$n.txt" 000-fff
done
for i in 0 1 2 3 6 7; do python3 connreg.py --spi $i --step 4 "$O/id$i.txt" 000-ffc; done
for p in 80000 80021 80024 80026 80030 81020 81021 81024 81026; do python3 connreg.py "$O/$p.txt" ${p}000-${p}ffc; done
date +%s > "$O/done"
