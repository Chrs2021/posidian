#!/bin/bash
# Install the modem service on the phone over SSH (run on the Mac from the
# project root; build the driver first: modules/modem/build612.sh):
#   tools/modem/install.sh [user@host]
# titan_modem.ko goes to the module tree's updates/ with the WWAN core
# (wwan.ko); the DT node loads it at boot, and the modem starts when titan-mdd
# opens /dev/titan-modem. It needs a kernel with the MD1 power domain
# (mt6771-power-controller, 2026-11-10). titan-mdd, titan-radioinit and titan-ltedata
# (Rust) to /usr/local/bin, mdd.py and nvcopy.sh to /usr/local/lib/titan-modem, the unit to /etc/systemd/system (not enabled).
set -euo pipefail
cd "$(dirname "$0")/../.."
HOST=${1:-root@172.16.42.1}
O=${SSH_OPTS:-}
L=/usr/local/lib/titan-modem
K=$(ssh $O "$HOST" uname -r)
ssh $O "$HOST" "mkdir -p $L /lib/modules/$K/updates /lib/modules/$K/kernel/drivers/net/wwan"
scp -q $O tools/modem/mdd.py tools/modem/nvcopy.sh tools/modem/radioinit.py tools/modem/ltedata.py "$HOST:$L/"
scp -q $O userspace/debian/overlay/etc/udev/rules.d/81-titan-modem.rules \
	userspace/debian/overlay/etc/udev/rules.d/82-titan-modem-core.rules "$HOST:/etc/udev/rules.d/"
scp -q $O tools/modem/save-core.sh "$HOST:$L/"
scp -q $O modules/modem/out612/titan_modem.ko "$HOST:/lib/modules/$K/updates/"
scp -q $O modules/modem/out612/wwan.ko "$HOST:/lib/modules/$K/kernel/drivers/net/wwan/"
# the service's daemons in Rust (userspace/titan-phone/build.sh)
for b in titan-mdd titan-radioinit titan-ltedata; do
	scp -q $O out/titan-phone/$b "$HOST:/usr/local/bin/$b"
done
scp -q $O tools/modem/titan-modem.service "$HOST:/etc/systemd/system/"
ssh $O "$HOST" "rm -f /etc/modprobe.d/titan-modem.conf && \
	depmod -a $K && udevadm control --reload && systemctl daemon-reload"
echo installed
