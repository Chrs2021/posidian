#!/bin/bash
# Build titan-waydroid against Debian 13 (the phone's system since 2026-11-28) with libgbinder:
# the tree userspace/debian/build-waydroid.sh made (/tmp/waydroid-build, which has the binder
# libraries' -dev packages) as the sysroot, linked with the toolchain's lld (glibc 2.41's RELR;
# docs/debian.md, "Debian 13"). Tests run inside that tree. From the project root:
#   userspace/titan-waydroid/build.sh   -> out/deb13/titan-waydroid
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-waydroid-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/waydroid-build OUT=/workspace/out/deb13
[ -f $C/usr/include/gbinder/gbinder.h ] || { echo "no libgbinder in $C: run userspace/debian/build-waydroid.sh" >&2; exit 1; }
mkdir -p $OUT
LLD="-C link-arg=-fuse-ld=lld -C link-arg=-B$(rustc --print sysroot)/lib/rustlib/aarch64-unknown-linux-gnu/bin/gcc-ld"
export CARGO_TARGET_DIR=target13
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu $LLD -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=-Wl,-rpath-link,$C/usr/lib/aarch64-linux-gnu:$C/lib/aarch64-linux-gnu"
cd /workspace/userspace/titan-waydroid
T=aarch64-unknown-linux-gnu
cargo test --release --target $T --no-run 2>&1 | tee /tmp/titan-waydroid-test.out | tail -40
BIN=$(grep -o "target13/[^)]*/deps/titan_waydroid-[0-9a-f]*" /tmp/titan-waydroid-test.out | tail -1)
cp "$BIN" $C/tmp/titan-waydroid-test
chroot $C /tmp/titan-waydroid-test 2>&1 | tail -24
cargo build --release --target $T 2>&1 | tail -40
cp target13/$T/release/titan-waydroid $OUT/titan-waydroid
ls -la $OUT/titan-waydroid
cp $OUT/titan-waydroid $C/tmp/titan-waydroid-check
chroot $C /bin/sh -c 'ldd -r /tmp/titan-waydroid-check 2>&1 | grep -E "not found|undefined symbol" || echo "all symbols resolve"'
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-waydroid-build.sh
