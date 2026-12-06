#!/bin/bash
# Put a system image on the phone for the ramdisk's image mode (docs/mainline.md, "Image mode"),
# from the Mac, over ssh. Nothing here changes what boots until a boot image whose ramdisk knows
# image mode is flashed; the classic root is not touched (only /titan is written).
#   tools/slim/install-image.sh out/slim13/titan-root.erofs NAME
# Then /titan/images/NAME.erofs, /titan/current = NAME, and the state's /etc carries this phone's
# machine ID (systemd reads it before any unit, so titan-migrate can't bring it later). The rest of
# the phone's data comes over at the image's first boot (titan-migrate). Of the past images only
# the KEEP newest (default 2) stay on the phone; the previous one and the one running always do.
set -euo pipefail
IMG=$1 NAME=$2
P=${PHONE:-root@172.16.42.1}
SSH="ssh -o BatchMode=yes $P"
SUM=$(shasum -a 256 "$IMG" | cut -d' ' -f1)
# the partition's /titan: at /sysroot/titan when the phone runs an image, else /titan
T=$($SSH '[ -d /sysroot/titan ] && echo /sysroot/titan || echo /titan')
$SSH "set -e; mkdir -p $T/images $T/state/etc/upper $T/state/etc/work
	df -h $T | tail -1"
scp -q -o BatchMode=yes "$IMG" "$P:$T/images/$NAME.erofs.part"
$SSH "set -e; cd $T/images
	[ \"\$(sha256sum $NAME.erofs.part | cut -d' ' -f1)\" = $SUM ] || { echo 'checksum differs' >&2; exit 1; }
	mv $NAME.erofs.part $NAME.erofs
	[ -s $T/state/etc/upper/machine-id ] || cp /etc/machine-id $T/state/etc/upper/machine-id
	# the image booting now becomes the one to go back to
	cur=\$(cat $T/current 2>/dev/null || true)
	[ -n \"\$cur\" ] && [ \"\$cur\" != $NAME ] && echo \$cur > $T/previous
	echo $NAME > $T/current; rm -f $T/boot-tries
	# past images: the KEEP newest stay (previous always, and never the one running now)
	prev=\$(cat $T/previous 2>/dev/null || true)
	run=\$(losetup -l -n -O BACK-FILE 2>/dev/null | grep '$T/images/' | xargs -r -n1 basename | sed 's/\\.erofs\$//')
	n=0
	for f in \$(ls -t *.erofs); do
		b=\${f%.erofs}
		[ \"\$b\" = $NAME ] && continue
		n=\$((n + 1))
		if [ \$n -gt ${KEEP:-2} ] && [ \"\$b\" != \"\$prev\" ] && ! echo \"\$run\" | grep -qx \"\$b\"; then
			echo \"removing past image \$f\"; rm -f \"\$f\"
		fi
	done
	ls -la $T $T/images; echo current: \$(cat $T/current), previous: \$(cat $T/previous 2>/dev/null)"
