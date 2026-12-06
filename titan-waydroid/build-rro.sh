#!/bin/bash
# Build the radio's resource overlay (rro/: Android's voice, SMS and data switched on, ril.rs)
# in the build container, from the project root:
#   userspace/titan-waydroid/build-rro.sh   -> out/deb13/titan-radio-overlay.apk
# Needs Android's framework-res.apk to link against (out/waydroid-rro/framework-res.apk, from
# the system image's /system/framework) and aapt and apksigner (Ubuntu's: its aapt2 is too old to
# know <overlay>).
# Signed with AOSP's public platform test key (userspace/third_party/ref-aosp-telephony): the
# Waydroid images are built with it (test-keys; the framework's certificate is AOSP's
# platform.x509.pem), so the overlay may change resources the framework doesn't declare
# overlayable.
set -euo pipefail
if [ ! -d /workspace ]; then
	exec container exec titan_build_ubuntu bash /workspace/userspace/titan-waydroid/build-rro.sh
fi
SRC=/workspace/userspace/titan-waydroid/rro
KEY=/workspace/userspace/third_party/ref-aosp-telephony
FW=/workspace/out/waydroid-rro/framework-res.apk
OUT=/workspace/out/deb13/titan-radio-overlay.apk
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
aapt package -f -M "$SRC/AndroidManifest.xml" -S "$SRC/res" -I "$FW" \
	--min-sdk-version 33 --target-sdk-version 33 -F "$T/unsigned.apk"
java -jar /usr/lib/android-sdk/build-tools/debian/apksigner.jar sign --key "$KEY/platform.pk8" --cert "$KEY/platform.x509.pem" \
	--min-sdk-version 33 --out "$OUT" "$T/unsigned.apk"
java -jar /usr/lib/android-sdk/build-tools/debian/apksigner.jar verify "$OUT"
aapt dump resources "$OUT" | grep -E "capable"
aapt dump xmltree "$OUT" AndroidManifest.xml | grep -A4 overlay
ls -l "$OUT"
