#!/bin/bash
# Build titan-vcam (the feeder of titan_vcam's camera nodes, Android in Waydroid) against the
# phone's Debian libraries (a rootfs build tree in the container, as a sysroot). Tests run inside
# that tree. From the project root:
#   userspace/titan-vcam/build.sh                -> out/titan-vcam        (Debian 12)
#   SUITE=trixie userspace/titan-vcam/build.sh   -> out/deb13/titan-vcam  (Debian 13, linked with
#      the toolchain's lld, which reads glibc 2.41's RELR sections)
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-vcam-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/debian-rootfs; TD=target; OUT=/workspace/out; FEAT=; LLD=
if [ "${SUITE:-bookworm}" = trixie ]; then
	C=/tmp/debian13-rootfs; TD=target13; OUT=/workspace/out/deb13; FEAT=
	LLD="-C link-arg=-fuse-ld=lld -C link-arg=-B$(rustc --print sysroot)/lib/rustlib/aarch64-unknown-linux-gnu/bin/gcc-ld"
	mkdir -p $OUT
fi
export CARGO_TARGET_DIR=$TD
which pkg-config >/dev/null || DEBIAN_FRONTEND=noninteractive apt-get install -y -qq pkg-config >/dev/null
export PKG_CONFIG_SYSROOT_DIR=$C
export PKG_CONFIG_LIBDIR=$C/usr/lib/aarch64-linux-gnu/pkgconfig:$C/usr/share/pkgconfig:$C/usr/lib/pkgconfig
export PKG_CONFIG_ALLOW_CROSS=1
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu $LLD -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=-Wl,-rpath-link,$C/usr/lib/aarch64-linux-gnu:$C/lib/aarch64-linux-gnu"
cd /workspace/userspace/titan-vcam
T=aarch64-unknown-linux-gnu
cargo test --release --target $T $FEAT --no-run 2>&1 | tee /tmp/titan-vcam-test.out | tail -40
# the test executable cargo names (the newest titan_vcam-* can be the program itself)
BIN=$(grep -o "$TD/[^)]*/deps/titan_vcam-[0-9a-f]*" /tmp/titan-vcam-test.out | tail -1)
cp "$BIN" $C/tmp/titan-vcam-test
chroot $C /tmp/titan-vcam-test 2>&1 | tail -14
cargo build --release --target $T $FEAT 2>&1 | tail -40
cp $TD/$T/release/titan-vcam $OUT/titan-vcam
ls -la $OUT/titan-vcam
# linked in the VM, so let Debian's own loader check that everything resolves
cp $OUT/titan-vcam $C/tmp/titan-vcam-check
chroot $C /bin/sh -c 'ldd -r /tmp/titan-vcam-check 2>&1 | grep -E "not found|undefined symbol" || echo "all symbols resolve"'
chroot $C /bin/sh -c 'cp /dev/null /dev/null' 2>/dev/null || true
IN
container exec titan_build_ubuntu env SUITE="${SUITE:-bookworm}" bash /workspace/out/.titan-vcam-build.sh
