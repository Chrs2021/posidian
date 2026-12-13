#!/bin/bash
# Build titan-sensord and titan-sensors-cat against the phone's Debian 12 libraries (the rootfs
# build tree in the container, as a sysroot), so they link glibc 2.36. Tests run inside that
# tree. From the project root:  userspace/titan-sensord/build.sh  -> out/titan-sensord,
# out/titan-sensors-cat
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-sensord-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/debian-rootfs
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=-Wl,-rpath-link,$C/usr/lib/aarch64-linux-gnu:$C/lib/aarch64-linux-gnu"
cd /workspace/userspace/titan-sensord
T=aarch64-unknown-linux-gnu
cargo test --release --target $T --no-run 2>&1 | tail -40
BIN=$(ls -t target/$T/release/deps/titan_sensors-* target/$T/release/build/*/*/out/titan_sensors-* 2>/dev/null | grep -v '\.d$' | sed -n 1p || true)
cp "$BIN" $C/tmp/titan-sensord-test
chroot $C /tmp/titan-sensord-test 2>&1 | tail -14
cargo build --release --target $T 2>&1 | tail -40
cp target/$T/release/titan-sensord target/$T/release/titan-sensors-cat /workspace/out/
ls -la /workspace/out/titan-sensord
# linked in the VM, so let Debian's own loader check that everything resolves
cp /workspace/out/titan-sensord $C/tmp/titan-sensord-check
chroot $C /bin/sh -c 'ldd -r /tmp/titan-sensord-check 2>&1 | grep -E "not found|undefined symbol" || echo "all symbols resolve"'
chroot $C /bin/sh -c 'cp /dev/null /dev/null' 2>/dev/null || true
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-sensord-build.sh
