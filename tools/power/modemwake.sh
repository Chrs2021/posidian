#!/bin/sh
# tools/power/modemwake.sh [SECONDS]: what wakes the phone from standby with the modem on, wake
# by wake. Everyday standby (screen off, titan-powerkey driving deep sleeps, modem registered,
# VoLTE and data up) with no wake of our own: sleepcost.sh without CYCLE, so the only wakes are
# the modem's, the network's and the services'. Alongside it tcpdump records the first 96 bytes
# of every packet on any interface to /run (tmpfs), and at the end each wake is listed with its
# SPM wake reason and the packets in the 15 s after it: interface, direction, protocol and
# ports. A wake with no packet came from the modem itself (an AT report or a modem message).
# No addresses or identities are printed; the capture is deleted at the end.
# Run ON THE PHONE, with sleepcost.sh in /root:
#   nohup setsid sh /root/modemwake.sh 1800 </dev/null >/dev/null 2>&1 &
# then pull the cable. Results: /root/modemwake.log (and /root/sleepcost/log for the current).
DUR=${1:-1800}
O=/root/modemwake.log; : > $O
P=/run/modemwake.pcap
tcpdump -i any -s 96 -U -w $P 2> /dev/null &
td=$!
sh /root/sleepcost.sh $DUR
sleep 2; kill $td; wait $td 2> /dev/null
cat /root/sleepcost/log >> $O
python3 - $P /root/sleepcost/log >> $O <<'EOF'
import re, subprocess, sys, collections, time
pcap, log = sys.argv[1], sys.argv[2]
day = time.strftime("%Y-%m-%d ")
wakes = []
for l in open(log):
    m = re.match(r"(\d\d:\d\d:\d\d) wake \d+: .*r12 (0x[0-9a-f]+)", l)
    if m:
        wakes.append((time.mktime(time.strptime(day + m.group(1), "%Y-%m-%d %H:%M:%S")), m.group(2)))
out = subprocess.run(["tcpdump", "-r", pcap, "-nn", "-tt", "-q"], capture_output=True, text=True).stdout
pk = []
for l in out.splitlines():
    m = re.match(r"([0-9.]+) (\S+)\s+(In|Out|M|P|B)\s+(IP6?|ARP)\s+(.*)", l)
    if not m:
        continue
    t, ifc, d, fam, rest = float(m.group(1)), m.group(2), m.group(3), m.group(4), m.group(5)
    proto = "?"
    ports = ""
    mm = re.match(r"(\S+) > (\S+): (\w+)", rest)
    if mm:
        a, b, proto = mm.groups()
        pa = a.rsplit(".", 1)[-1] if fam != "ARP" else ""
        pb = b.rsplit(".", 1)[-1].rstrip(":") if fam != "ARP" else ""
        ports = "%s>%s" % (pa if pa.isdigit() else "", pb if pb.isdigit() else "")
    if "ICMP6" in rest:
        mi = re.search(r"ICMP6, ([a-z ]+)", rest)
        proto, ports = "icmp6", (mi.group(1).strip() if mi else "")
    pk.append((t, ifc, d, fam, proto.lower(), ports))
print("\npackets by kind over the whole run (interface, direction, family, protocol, ports):")
for k, n in collections.Counter(p[1:] for p in pk).most_common(25):
    print("  %4d  %s" % (n, " ".join(k)))
print("\neach wake: reason, and the packets in the 15 s after it")
for i, (t, r12) in enumerate(wakes):
    near = [p for p in pk if t - 6 <= p[0] <= t + 15]
    kinds = collections.Counter(p[1:] for p in near)
    print("  %s r12 %-6s %s" % (time.strftime("%H:%M:%S", time.localtime(t)), r12,
          "; ".join("%dx %s" % (n, " ".join(k)) for k, n in kinds.most_common(6)) or "no packets"))
EOF
rm -f $P
echo "$(date +%T) done" >> $O
