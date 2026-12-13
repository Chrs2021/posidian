#!/bin/bash
# Build titan-messages against the phone's Debian 12 libraries (the rootfs build tree in
# the container, as a sysroot), so it links GTK 4.8 and glibc 2.36. Tests run inside that
# tree. From the project root:  userspace/titan-messages/build.sh  -> out/titan-messages
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-messages-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/debian-rootfs
which pkg-config >/dev/null || DEBIAN_FRONTEND=noninteractive apt-get install -y -qq pkg-config >/dev/null
export PKG_CONFIG_SYSROOT_DIR=$C
export PKG_CONFIG_LIBDIR=$C/usr/lib/aarch64-linux-gnu/pkgconfig:$C/usr/share/pkgconfig:$C/usr/lib/pkgconfig
export PKG_CONFIG_ALLOW_CROSS=1
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=-Wl,-rpath-link,$C/usr/lib/aarch64-linux-gnu:$C/lib/aarch64-linux-gnu"
cd /workspace/userspace/titan-messages
T=aarch64-unknown-linux-gnu
cargo test --release --target $T --no-run 2>&1 | tail -40
# newer cargo puts test binaries in build/<crate>/<hash>/out/, older in deps/ (either may match
# nothing: || true, or pipefail ends the script)
BIN=$(ls -t target/$T/release/deps/titan_messages-* target/$T/release/build/*/*/out/titan_messages-* 2>/dev/null | grep -v '\.d$' | sed -n 1p || true)
cp "$BIN" $C/tmp/titan-messages-test
chroot $C /tmp/titan-messages-test 2>&1 | tail -14
cargo build --release --target $T 2>&1 | tail -40
cp target/$T/release/titan-messages /workspace/out/titan-messages
ls -la /workspace/out/titan-messages
# linked in the VM, so let Debian's own loader check that everything resolves
cp /workspace/out/titan-messages $C/tmp/titan-messages-check
chroot $C /bin/sh -c 'ldd -r /tmp/titan-messages-check 2>&1 | grep -E "not found|undefined symbol" || echo "all symbols resolve"'
chroot $C /bin/sh -c 'cp /dev/null /dev/null' 2>/dev/null || true
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-messages-build.sh
