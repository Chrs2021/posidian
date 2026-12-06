#!/bin/bash
# Build a pOSidian community release from source, in stages (ci/README.md): on a GitHub runner
# (.github/workflows/release.yml) after ci/setup-host.sh, or on the Mac's build container's host
# side. Each stage leaves its builds in /workspace/out (and the C tools in userspace/build/bin):
#   kernel   Linux 6.12.118 with the port (REPRO=1: its build stamp from the kernel repository's
#            commit), its modules, and the out-of-tree drivers the image carries
#   apps     the Debian 13 tree (ci/sysroot.sh), the outside sources (ci/fetch-sources.sh), the
#            static C tools, the Debian 13 libraries, and every program in the community image
#   image    the system image (build-slim.sh COMMUNITY=1 SUITE=trixie IMAGE=1), the quiet boot
#            image and the rescue image (tools/mainline/mkboot.sh), and the release folder
#            (tools/install/make-bundle.sh) as out/release/NAME and NAME.tar.xz
#   ci/build-release.sh kernel|apps|image [NAME]
set -euo pipefail
CI=$(cd "$(dirname "$0")" && pwd)
U=/workspace/userspace
cd /workspace
export SUITE=trixie
# root's own home (a GitHub job container sets HOME=/github/home, which rustup refuses)
export HOME=/root
. "$HOME/.cargo/env"
group() { echo "::group::$*"; }
end() { echo "::endgroup::"; }
step() { # name, command...  (the command's status, also where set -e is off: try's ||)
	local t=$SECONDS rc=0
	group "$1"
	shift
	"$@" || rc=$?
	end
	echo "[$(( SECONDS - t )) s] $*"
	return $rc
}

FAILED=()
try() { # like step, but a failure is noted and the stage goes on
	local name=$1
	step "$@" || { echo "::error::$name failed"; FAILED+=("$name"); }
}

stage_kernel() {
	step "kernel" env REPRO=1 bash /workspace/tools/mainline/build.sh all
	for d in connectivity camera venc nfc vcam modem; do
		step "module $d" bash /workspace/modules/$d/build612.sh
	done
}

# The programs, each by its own build.sh, all against the Debian 13 tree (SUITE=trixie: into
# out/deb13 where the script has a Debian 13 build; the others name the Debian 12 tree, which is a
# link to the Debian 13 one here). The IR remote and its IR database stay out of the community
# image, so they aren't built.
APPS=(
	titan-comp titan-shell titan-splash titan-ime titan-dialer titan-messages titan-contacts
	titan-calendar titan-clock titan-accounts titan-mail titan-notes titan-files titan-gallery
	titan-camera titan-maps titan-location titan-compass titan-maze titan-music titan-radio
	titan-recorder titan-mixer titan-bluetooth titan-wifi titan-wallpaper titan-phone-settings
	titan-power-menu titan-storage titan-battery titan-timezone titan-input titan-touchpad
	titan-share titan-airdrop titan-auth titan-setup titan-nfc titan-nfc-gui titan-web titan-webkit
	titan-phone titan-ims-rs titan-hfp titan-sensord titan-brightness titan-charge titan-dnd
	titan-gnss-open titan-gps titan-kbd titan-vibrate titan-wakelog titan-vendor titan-vcam
	titan-waydroid titan-systems titan-about
)

stage_apps() {
	step "Debian 13 tree" bash "$CI/sysroot.sh"
	step "sources" bash "$CI/fetch-sources.sh"
	step "C tools" bash $U/build.sh
	step "Debian 13 libraries" bash $U/debian/build-libs13.sh
	# one target directory for each of the two ways the crates link (target/: the system's
	# linker, target13/: Rust's lld), shared by all of them, so their dependencies (GTK's
	# bindings above all) build once
	# Waydroid's libraries first: titan-waydroid builds against its libgbinder
	try "Waydroid" bash $U/debian/build-waydroid.sh
	mkdir -p /workspace/cargo-target/12 /workspace/cargo-target/13
	for a in "${APPS[@]}"; do
		[ -f "$U/$a/build.sh" ] || { echo "no $a/build.sh" >&2; exit 1; }
		for d in target:12 target13:13; do
			[ -e "$U/$a/${d%:*}" ] || ln -s "/workspace/cargo-target/${d#*:}" "$U/$a/${d%:*}"
		done
		try "$a" bash "$U/$a/build.sh"
		df -h / | tail -1
	done
	try "Android framework for the overlay" bash "$CI/waydroid-framework.sh"
	try "Waydroid radio overlay" bash $U/titan-waydroid/build-rro.sh
	try "branding" bash $U/debian/branding/render.sh
	# every build is tried, so one run shows all that fail
	if [ ${#FAILED[@]} -gt 0 ]; then
		echo "::error::failed: ${FAILED[*]}"
		exit 1
	fi
}

stage_image() {
	local name=${1:?name}
	# the programs are the apps job's, built from this same commit; this job's fresh checkout dates
	# every source after them, so build-slim.sh's staleness check (by file times) is skipped
	step "system image" env COMMUNITY=1 SUITE=trixie IMAGE=1 STALE_OK=1 \
		bash $U/debian/build-slim.sh
	step "boot image" env DEBIAN=1 QUIET=1 IGNORE_UNUSED="clk regulator" bash /workspace/tools/mainline/mkboot.sh
	cp out/mainline/boot-6.12.img out/mainline/boot-release.img
	step "rescue image" env QUIET=1 IGNORE_UNUSED="clk regulator" bash /workspace/tools/mainline/mkboot.sh
	cp out/mainline/boot-6.12.img out/mainline/rescue-release.img
	step "bundle" bash /workspace/tools/install/make-bundle.sh out/mainline/boot-release.img \
		out/mainline/rescue-release.img out/slim/titan-root.erofs "$name"
	# the installer beside the images, so the archive is all a user needs
	cp -a /workspace/tools/install/posidian-install.py "out/release/$name/"
	cp -a $U/docs/install.md $U/docs/release-notes.md "out/release/$name/"
	group "archive"
	tar -C out/release -cf - "$name" | xz -T0 -6 > "out/release/$name.tar.xz"
	(cd out/release && sha256sum "$name.tar.xz" > "$name.tar.xz.sha256")
	end
	ls -la out/release
}

case "${1:-}" in
kernel) stage_kernel ;;
apps) stage_apps ;;
image) stage_image "${2:-}" ;;
*) sed -n 2,13p "$0" >&2; exit 1 ;;
esac
