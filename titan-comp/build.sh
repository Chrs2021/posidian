#!/bin/bash
# Build titan-comp against the phone's Debian 12 libraries (the rootfs build tree in the
# container, as a sysroot: glibc 2.36, Mesa 22.3 EGL/GLES, xkbcommon, wayland), as
# titan-messages does. From the project root:  userspace/titan-comp/build.sh  -> out/titan-comp
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-comp-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/debian-rootfs
which pkg-config >/dev/null || DEBIAN_FRONTEND=noninteractive apt-get install -y -qq pkg-config >/dev/null
export PKG_CONFIG_SYSROOT_DIR=$C
export PKG_CONFIG_LIBDIR=$C/usr/lib/aarch64-linux-gnu/pkgconfig:$C/usr/share/pkgconfig:$C/usr/lib/pkgconfig
export PKG_CONFIG_ALLOW_CROSS=1
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=-Wl,-rpath-link,$C/usr/lib/aarch64-linux-gnu:$C/lib/aarch64-linux-gnu"
cd /workspace/userspace/titan-comp
T=aarch64-unknown-linux-gnu
# Smithay at the pinned revision with our patches (patches/smithay-*.patch), in out/smithay-titan
# (Cargo.toml's [patch]): copied from cargo's checkout, or cloned, and patched again when the
# patches change
S=/workspace/out/smithay-titan
REV=4d80d1c53b2303a3672de41a0a0f9bcbc572fdce
STAMP=$(cat patches/smithay-*.patch | sha256sum | cut -c1-16)
if [ "$(cat $S/.titan-patches 2>/dev/null)" != "$STAMP" ]; then
	rm -rf $S
	SRC=$(ls -d $HOME/.cargo/git/checkouts/smithay-*/${REV:0:7} 2>/dev/null | head -1 || true)
	if [ -n "$SRC" ]; then
		mkdir -p $S && tar -C "$SRC" --exclude=.git -cf - . | tar -C $S --no-same-owner --no-same-permissions -xf -
	else
		git clone -q https://github.com/Smithay/smithay.git $S && git -C $S checkout -q $REV
	fi
	for p in patches/smithay-*.patch; do patch -s -d $S -p1 < $p; done
	echo $STAMP > $S/.titan-patches
fi
# the unit tests (the membrane) run inside the Debian tree, against its libraries
cargo test --release --target $T --no-run 2>&1 | tee /tmp/titan-comp-test.out | { grep -E '^(error|warning)' -A8 || true; } | tail -40
# the test executable cargo names (the newest titan_comp-* can be the program itself)
BIN=$(grep -o 'target/[^)]*/deps/titan_comp-[0-9a-f]*' /tmp/titan-comp-test.out | tail -1)
cp "$BIN" $C/tmp/titan-comp-test
chroot $C /tmp/titan-comp-test 2>&1 | tail -6
cargo build --release --target $T 2>&1 | grep -v -E '^\s+(Compiling|Downloaded|Downloading|Updating|Locking|Adding|Fetching|Checking)\b' | tail -80 || true
cp target/$T/release/titan-comp /workspace/out/titan-comp
ls -la /workspace/out/titan-comp
# linked in the VM, so let Debian's own loader check that everything resolves
cp /workspace/out/titan-comp $C/tmp/titan-comp-check
chroot $C /bin/sh -c 'ldd -r /tmp/titan-comp-check 2>&1 | grep -E "not found|undefined symbol" || echo "all symbols resolve"'
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-comp-build.sh
