#!/bin/bash
# Build titan-session against the phone's Debian 12 libraries (the rootfs
# build tree in the container, as a sysroot), so they link glibc 2.36. Tests run inside that
# tree. From the project root:  userspace/titan-session/build.sh  (a library: runs its tests)

set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-session-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/debian-rootfs
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=-Wl,-rpath-link,$C/usr/lib/aarch64-linux-gnu:$C/lib/aarch64-linux-gnu"
cd /workspace/userspace/titan-session
T=aarch64-unknown-linux-gnu
cargo test --release --target $T --no-run 2>&1 | tail -40
BIN=$(ls -t target/$T/release/deps/titan_session-* target/$T/release/build/*/*/out/titan_session-* 2>/dev/null | grep -v '\.d$' | sed -n 1p || true)
cp "$BIN" $C/tmp/titan-session-test
chroot $C /tmp/titan-session-test 2>&1 | tail -14
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-session-build.sh
