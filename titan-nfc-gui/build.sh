#!/bin/bash
# Build titan-nfc-gui (the NFC app) against the phone's Debian 13
# libraries (a rootfs build tree in the container, as a sysroot), linked with the toolchain's lld
# (glibc 2.41's RELR sections; docs/debian.md, "Debian 13"). Every test binary runs inside that
# tree. From the project root:
#   userspace/titan-nfc-gui/build.sh   -> out/deb13/titan-nfc-gui (SUITE=bookworm: out/titan-nfc-gui)
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-nfc-gui-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/debian13-rootfs; TD=target13; OUT=/workspace/out/deb13
LLD="-C link-arg=-fuse-ld=lld -C link-arg=-B$(rustc --print sysroot)/lib/rustlib/aarch64-unknown-linux-gnu/bin/gcc-ld"
# SUITE=bookworm: against Debian 12 instead (the headless screenshots' tree), -> out/titan-nfc-gui
if [ "${SUITE:-trixie}" = bookworm ]; then C=/tmp/debian-rootfs; TD=target; OUT=/workspace/out; LLD=; fi
mkdir -p $OUT
export CARGO_TARGET_DIR=$TD
which pkg-config >/dev/null || DEBIAN_FRONTEND=noninteractive apt-get install -y -qq pkg-config >/dev/null
export PKG_CONFIG_SYSROOT_DIR=$C
export PKG_CONFIG_LIBDIR=$C/usr/lib/aarch64-linux-gnu/pkgconfig:$C/usr/share/pkgconfig:$C/usr/lib/pkgconfig
export PKG_CONFIG_ALLOW_CROSS=1
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu $LLD -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=-Wl,-rpath-link,$C/usr/lib/aarch64-linux-gnu:$C/lib/aarch64-linux-gnu"
cd /workspace/userspace/titan-nfc-gui
T=aarch64-unknown-linux-gnu
for BIN in $(cargo test --release --target $T --no-run 2>&1 | tee /dev/stderr | sed -n 's/.*Executable .*(\(.*\))$/\1/p'); do
	N=$C/tmp/$(basename "$BIN")
	cp "$BIN" "$N"
	chroot $C /usr/bin/env HOME=/tmp /tmp/$(basename "$BIN") 2>&1 | grep -E "test result|FAILED|panicked|failed"
	rm -f "$N"
done
cargo build --release --target $T 2>&1 | tail -40
for B in titan-nfc-gui; do
	cp $TD/$T/release/$B $OUT/$B
	ls -la $OUT/$B
	cp $OUT/$B $C/tmp/$B-check
	chroot $C /bin/sh -c "ldd -r /tmp/$B-check 2>&1 | grep -E 'not found|undefined symbol' || echo '$B: all symbols resolve'"
	rm -f $C/tmp/$B-check
done
IN
container exec titan_build_ubuntu env SUITE="${SUITE:-trixie}" bash /workspace/out/.titan-nfc-gui-build.sh
