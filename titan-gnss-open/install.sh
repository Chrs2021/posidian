#!/bin/bash
# Install titan-gnss-open on the phone over SSH (run on the Mac from the
# project root; build first: userspace/titan-gps/build.sh for the probe,
# userspace/titan-gnss-open/build.sh for the daemon):
#   userspace/titan-gnss-open/install.sh [user@host]
# (over Wi-Fi: SSH_OPTS="-o HostKeyAlias=172.16.42.1" ... root@<address>)
# The daemon and the probe go to /usr/local/bin, the unit to
# /etc/systemd/system (not enabled: titan-location starts it). The Python
# daemon it was ported from, with its modules, goes to
# /usr/local/lib/titan-gnss-open (PYTHON=1 also; it is not run unless a
# drop-in says so). The DSP firmware patch is extracted once from the
# phone's own libmnl.so into /lib/firmware/titan/ (never into the
# repository); after that no part of libmnl is needed. Its state,
# /var/lib/titan-gnss-open, is made on the phone; before the first fix it
# needs `position`: "lat lon" within some tens of km. It says where the
# phone is: never in the repository.
set -euo pipefail
cd "$(dirname "$0")/../.."
HOST=${1:-root@172.16.42.1}
O=${SSH_OPTS:-}
L=/usr/local/lib/titan-gnss-open
ssh $O "$HOST" "mkdir -p /var/lib/titan-gnss-open"
if [ "${PYTHON:-0}" != 0 ]; then
	ssh $O "$HOST" "mkdir -p $L"
	scp -q $O userspace/titan-gnss-open/titan-gnss-open tools/gnss/gpseph.py tools/gnss/snapfix.py \
		tools/gnss/own02.py tools/gnss/meas-match.py tools/gnss/stpgps-decode.py tools/gnss/navsub.py \
		tools/gnss/session.py "$HOST:$L/"
	ssh $O "$HOST" "chmod 755 $L/titan-gnss-open"
fi
scp -q $O out/titan-gnss-open "$HOST:/usr/local/bin/titan-gnss-open.new"
scp -q $O out/titan-gps-probe "$HOST:/usr/local/bin/titan-gps-probe.new"
scp -q $O userspace/titan-gnss-open/titan-gnss-open.service "$HOST:/etc/systemd/system/"
ssh $O "$HOST" "cd /usr/local/bin && chmod 755 titan-gnss-open.new titan-gps-probe.new && \
	mv titan-gnss-open.new titan-gnss-open && mv titan-gps-probe.new titan-gps-probe && systemctl daemon-reload && \
	{ test -s /lib/firmware/titan/mt6631-gnss-patch.bin || /usr/local/bin/titan-gps-probe --extract-patch /lib/firmware/titan/mt6631-gnss-patch.bin; }"
echo "installed; state in /var/lib/titan-gnss-open: $(ssh $O "$HOST" 'ls /var/lib/titan-gnss-open | tr "\n" " "')"
