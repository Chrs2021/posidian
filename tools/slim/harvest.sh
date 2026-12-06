#!/bin/sh
# tools/slim/harvest.sh: run ON THE PHONE (as root). Snapshot what the slim image takes from the
# working system until every piece has a build in the repo (docs/slim-system.md):
#   /root/slim/system.tgz   our programs, libraries and data under /usr/local (no old copies, no
#                           headers or man pages), our units and drop-ins, the 6.12 kernel modules,
#                           the firmware, our config files
#   /root/slim/private.tgz  per-phone secrets, never in the repo: the VPN config, Wi-Fi networks,
#                           SSH authorized keys
#   /root/slim/packages.txt Debian packages our programs link against (ldd -> dpkg -S)
#   /root/slim/enabled.txt  the units enabled now
#   /root/slim/harvested.txt every file taken, for the "no build in the repo yet" list
# Read only, apart from /root/slim.
set -e
O=/root/slim; rm -rf $O; mkdir -p $O
KV=$(uname -r)
OLD='\.(prev[0-9]*|bak[A-Za-z0-9_-]*|before-[A-Za-z0-9_-]+|pre-[A-Za-z0-9_-]+|working[0-9]*|earpiece|volume-db|prev-[A-Za-z0-9_-]+)$'
DROP='/\._|__pycache__|^/usr/local/include/|^/usr/local/share/man/|^/usr/local/man|musegadget|titan-mnld|titan-longsleep|titan-sleeplog\.service|/(kmscube|drm-smoke|gpu-smoke|panfrost-steps|wifi-test\.sh)$'
{
	find /usr/local -xdev \( -type f -o -type l \)
	find /etc/systemd/system /etc/systemd/user -maxdepth 2 \( -name 'titan-*' -o -path '*titan-*.d*' \) 2>/dev/null
	find /etc/systemd/system -path '*titan-*.service.d/*' 2>/dev/null
	ls /etc/titan-*.conf 2>/dev/null || true
	find /lib/modules/$KV -xdev \( -type f -o -type l \)
	find /lib/firmware /usr/lib/firmware -xdev \( -type f -o -type l \) 2>/dev/null
} | sort -u | grep -v -E "$OLD" | grep -v -E "$DROP" > $O/harvested.txt
tar --numeric-owner -czf $O/system.tgz -T $O/harvested.txt 2>/dev/null
# secrets: kept apart, the image build copies them only when asked
for f in /etc/wireguard /etc/wpa_supplicant /root/.ssh/authorized_keys /etc/systemd/network; do
	[ -e $f ] && echo $f
done > $O/private-list.txt
tar --numeric-owner -czf $O/private.tgz -T $O/private-list.txt 2>/dev/null
# packages our programs need: every ELF under /usr/local and the modules' helpers
grep -E '^/usr/local/' $O/harvested.txt | while read f; do
	[ -f "$f" ] && head -c 4 "$f" 2>/dev/null | grep -q ELF && ldd "$f" 2>/dev/null
done | awk '/=> \// {print $3}' | sort -u | while read l; do
	dpkg -S "$(readlink -f "$l")" 2>/dev/null || dpkg -S "$l" 2>/dev/null
done | cut -d: -f1 | sort -u > $O/packages.txt
# programs whose library has no package (ours, from /usr/local) are fine; list missing ones
grep -E '^/usr/local/' $O/harvested.txt | while read f; do
	if [ -f "$f" ] && head -c 4 "$f" 2>/dev/null | grep -q ELF && ldd "$f" 2>/dev/null | grep -q "not found"; then echo "$f"; fi
done > $O/broken-links.txt
systemctl list-unit-files --state=enabled --no-legend | awk '{print $1}' > $O/enabled.txt
# modules loaded now and those listed to load at boot
{ lsmod | awk 'NR > 1 {print $1}'; cat /etc/modules-load.d/*.conf /usr/lib/modules-load.d/*.conf 2>/dev/null | grep -v -E '^\s*(#|$)'; } | sort -u > $O/modules-used.txt
ls -la $O
