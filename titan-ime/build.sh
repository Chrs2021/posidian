#!/bin/bash
# Build titan-ime (the input method) against the phone's Debian 12 libraries (the rootfs build
# tree in the container, as a sysroot): GTK 4.8, glibc 2.36, gtk4-layer-shell 1.3
# (out/gtk4-layer-shell/stage). Also makes its word lists (dict/make-dict.py, from Debian's
# wamerican-small/wamerican/wamerican-large and libpresage-data, downloaded once into
# out/dict-src) -> out/titan-ime-dict. Tests run inside the tree.
# From the project root:  userspace/titan-ime/build.sh  -> out/titan-ime, out/titan-ime-dict/
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-ime-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/debian-rootfs
D=/workspace/out/dict-src
if [ ! -e $D/x/usr/share/presage/database_en.db ]; then
	mkdir -p $D
	chroot $C bash -c "cd /tmp && apt-get download libpresage-data wamerican-small wamerican wamerican-large" >/dev/null
	mv $C/tmp/libpresage-data_*.deb $C/tmp/wamerican*.deb $D/
	for d in $D/*.deb; do dpkg-deb -x $d $D/x; done
fi
python3 -I /workspace/userspace/titan-ime/dict/make-dict.py $D/x /workspace/out/titan-ime-dict
which pkg-config >/dev/null || DEBIAN_FRONTEND=noninteractive apt-get install -y -qq pkg-config >/dev/null
export PKG_CONFIG_SYSROOT_DIR=$C
export PKG_CONFIG_LIBDIR=$C/usr/lib/aarch64-linux-gnu/pkgconfig:$C/usr/share/pkgconfig:$C/usr/lib/pkgconfig
export PKG_CONFIG_ALLOW_CROSS=1
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=-Wl,-rpath-link,$C/usr/lib/aarch64-linux-gnu:$C/lib/aarch64-linux-gnu"
cd /workspace/userspace/titan-ime
T=aarch64-unknown-linux-gnu
cargo test --release --target $T --no-run 2>&1 | tee /tmp/titan-ime-test.out | { grep -E '^(error|warning)' -A10 || true; } | tail -60
BIN=$(grep -o 'target/[^)]*/deps/titan_ime-[0-9a-f]*' /tmp/titan-ime-test.out | tail -1)
cp "$BIN" $C/tmp/titan-ime-test-bin
mkdir -p $C/tmp/tc/lib && cp -a /workspace/out/gtk4-layer-shell/stage/usr/local/lib/aarch64-linux-gnu/. $C/tmp/tc/lib/
# the test that reads the real word lists finds them through the source tree's path
mkdir -p $C/workspace/out && rm -rf $C/workspace/out/titan-ime-dict && cp -a /workspace/out/titan-ime-dict $C/workspace/out/
mkdir -p $C/workspace/userspace/titan-ime
chroot $C /usr/bin/env LD_LIBRARY_PATH=/tmp/tc/lib /tmp/titan-ime-test-bin 2>&1 | tail -14
rm -rf $C/workspace
cargo build --release --target $T 2>&1 | { grep -E '^(error|warning)' -A10 || true; } | tail -40
cp target/$T/release/titan-ime /workspace/out/titan-ime
ls -la /workspace/out/titan-ime
cp /workspace/out/titan-ime $C/tmp/titan-ime-check
chroot $C /bin/sh -c 'LD_LIBRARY_PATH=/tmp/tc/lib ldd -r /tmp/titan-ime-check 2>&1 | grep -E "not found|undefined symbol" || echo "all symbols resolve"'
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-ime-build.sh
