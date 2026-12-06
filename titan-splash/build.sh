#!/bin/bash
# Build titan-splash (the boot splash) against the phone's Debian 13 libraries (a rootfs build
# tree in the container, as a sysroot), linked with the toolchain's lld, its tests run inside
# that tree; and render the splash it draws (userspace/debian/branding/render.sh). From the
# project root:
#   userspace/titan-splash/build.sh   -> out/deb13/titan-splash, out/logo/posidian-splash.png
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-splash-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/debian13-rootfs; TD=target13; OUT=/workspace/out/deb13
LLD="-C link-arg=-fuse-ld=lld -C link-arg=-B$(rustc --print sysroot)/lib/rustlib/aarch64-unknown-linux-gnu/bin/gcc-ld"
mkdir -p $OUT
export CARGO_TARGET_DIR=$TD
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu $LLD"
cd /workspace/userspace/titan-splash
T=aarch64-unknown-linux-gnu
for BIN in $(cargo test --release --target $T --no-run 2>&1 | tee /dev/stderr | sed -n 's/.*Executable .*(\(.*\))$/\1/p'); do
	N=$C/tmp/$(basename "$BIN")
	cp "$BIN" "$N"
	chroot $C /usr/bin/env HOME=/tmp /tmp/$(basename "$BIN") 2>&1 | grep -E "test result|FAILED|panicked|failed"
	rm -f "$N"
done
cargo build --release --target $T 2>&1 | tail -20
cp $TD/$T/release/titan-splash $OUT/titan-splash
ls -la $OUT/titan-splash
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-splash-build.sh
"$ROOT/userspace/debian/branding/render.sh"
