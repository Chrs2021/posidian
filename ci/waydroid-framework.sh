#!/bin/bash
# What Waydroid's radio overlay (titan-waydroid/build-rro.sh) is built against, for a build
# machine that has neither (on the Mac both were taken by hand):
#   out/waydroid-rro/framework-res.apk   Android's framework resources, from the system image
#       titan-waydroid installs on the phone (Waydroid's OTA channel, LineageOS 20 VANILLA arm64,
#       checked against the SHA-256 the channel gives, as titan-waydroid checks it)
#   third_party/ref-aosp-telephony/platform.{pk8,x509.pem}   AOSP's public platform test key,
#       which the Waydroid images are signed with, from AOSP's build repository, checked against
#       the copies the phone's overlay was signed with
# Run on the build host:  ci/waydroid-framework.sh
set -euo pipefail
O=/workspace/out/waydroid-rro
K=/workspace/userspace/third_party/ref-aosp-telephony
mkdir -p "$O" "$K"
if [ ! -f "$O/framework-res.apk" ]; then
	j=$(curl -fsSL https://ota.waydro.id/system/lineage/waydroid_arm64/VANILLA.json)
	read -r url sum name < <(python3 -c 'import json,sys; r=json.loads(sys.argv[1])["response"][0]; print(r["url"], r["id"].lower(), r["filename"])' "$j")
	echo "system image: $name"
	T=$(mktemp -d /workspace/out/waydroid-sys.XXXX)
	# about 1 GB: a stalled or dropped transfer resumes where it stopped
	for i in 1 2 3 4 5 6; do
		curl -fsSL --retry 3 --speed-limit 50000 --speed-time 60 -C - -o "$T/system.zip" "$url" && break
		echo "download stopped (try $i), resuming"; sleep 15
	done
	echo "$sum  $T/system.zip" | sha256sum -c --quiet
	(cd "$T" && python3 -c 'import zipfile; zipfile.ZipFile("system.zip").extract("system.img")')
	rm -f "$T/system.zip"
	# an Android sparse image is made raw first; then debugfs reads the file out of the ext4
	if [ "$(head -c 4 "$T/system.img" | od -An -tx1 | tr -d ' ')" = 3aff26ed ]; then
		simg2img "$T/system.img" "$T/raw.img" && mv "$T/raw.img" "$T/system.img"
	fi
	for p in /system/framework/framework-res.apk /framework/framework-res.apk; do
		debugfs -R "dump $p $O/framework-res.apk" "$T/system.img" 2>/dev/null
		[ -s "$O/framework-res.apk" ] && break
	done
	rm -rf "$T"
	[ -s "$O/framework-res.apk" ] || { echo "no framework-res.apk in $name" >&2; exit 1; }
	echo "$name" > "$O/SOURCE"
fi
A=https://android.googlesource.com/platform/build/+/refs/heads/main/target/product/security
for f in platform.pk8:1ad8ef556870edb70f69a9d3c112544c07de5162ba440d84d33f8bb0c5962875 \
	platform.x509.pem:9837de028f460c35cc8d3fa45f14eecce30f6fbfe4b93d399aef1acb80c20d14; do
	n=${f%%:*}
	[ -f "$K/$n" ] || curl -fsSL "$A/$n?format=TEXT" | base64 -d > "$K/$n"
	echo "${f#*:}  $K/$n" | sha256sum -c --quiet
done
ls -la "$O"
