#!/bin/bash
# Draw pOSidian's logos (gen-logo.py) and render what's made from them, with gdk-pixbuf's
# librsvg loader in the Debian rootfs build tree (the Mac has no SVG renderer):
#   out/logo/posidian-splash-dry.png    the boot splash without its water, 720x720 (titan-splash)
#   out/logo/posidian-splash.png        the boot splash, its water at t = 0 drawn by titan-splash
#                                       itself (out/deb13/titan-splash, when it's built), so the
#                                       still picture (and the logo partition's) is its first frame
# and copies the wordmark, without its water, and the water's numbers into titan-about/data/
# (About draws it; its water moves as an easter egg). From the project root:
#   userspace/debian/branding/render.sh
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"
python3 "$HERE/gen-logo.py" "$ROOT/out/logo"
cat > "$ROOT/out/.logo-render.sh" <<'IN'
set -e
C=/tmp/debian-rootfs
mkdir -p $C/tmp/logo
cp /workspace/out/logo/posidian-splash.svg /workspace/out/logo/posidian-splash-dry.svg $C/tmp/logo/
chroot $C python3 - <<'PY'
import gi
gi.require_version("GdkPixbuf", "2.0")
from gi.repository import GdkPixbuf
for n in ("posidian-splash", "posidian-splash-dry"):
    p = GdkPixbuf.Pixbuf.new_from_file_at_size("/tmp/logo/%s.svg" % n, 720, 720)
    p.savev("/tmp/logo/%s.png" % n, "png", [], [])
    print(n, p.get_width(), "x", p.get_height())
PY
cp $C/tmp/logo/posidian-splash.png $C/tmp/logo/posidian-splash-dry.png /workspace/out/logo/
rm -rf $C/tmp/logo
# the still splash = the animation at t = 0 (titan-splash, Debian 13: in that tree)
C=/tmp/debian13-rootfs
if [ -f /workspace/out/deb13/titan-splash ]; then
	mkdir -p $C/tmp/logo
	cp /workspace/out/deb13/titan-splash /workspace/out/logo/posidian-splash-dry.png /workspace/out/logo/posidian-splash-water.json $C/tmp/logo/
	chroot $C /tmp/logo/titan-splash --frame 0 --png /tmp/logo/posidian-splash.png \
		--dry /tmp/logo/posidian-splash-dry.png --water /tmp/logo/posidian-splash-water.json
	cp $C/tmp/logo/posidian-splash.png /workspace/out/logo/posidian-splash.png
	rm -rf $C/tmp/logo
	echo "posidian-splash.png: titan-splash at t = 0"
else
	echo "no out/deb13/titan-splash: posidian-splash.png is librsvg's (build titan-splash, then run this again)"
fi
IN
container exec titan_build_ubuntu bash /workspace/out/.logo-render.sh
# About's wordmark (built in: titan-about/data/)
cp "$ROOT/out/logo/posidian-wordmark-dark-dry.svg" "$ROOT/out/logo/posidian-wordmark-water.json" "$ROOT/userspace/titan-about/data/"
rm -f "$ROOT/userspace/titan-about/data/posidian-wordmark-dark.svg"
