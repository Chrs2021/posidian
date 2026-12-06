#!/bin/bash
# Build titan-authd and titan-auth against the phone's Debian 12 libraries (the rootfs
# build tree in the container, as a sysroot), so they link glibc 2.36. Tests run inside that
# tree. From the project root:  userspace/titan-auth/build.sh  -> out/titan-authd,
# out/titan-auth
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-auth-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/debian-rootfs
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=-Wl,-rpath-link,$C/usr/lib/aarch64-linux-gnu:$C/lib/aarch64-linux-gnu"
cd /workspace/userspace/titan-auth
T=aarch64-unknown-linux-gnu
cargo test --release --target $T --no-run 2>&1 | tail -40
for BIN in $(cargo test --release --target $T --no-run --message-format=json 2>/dev/null | grep -o '"executable":"[^"]*"' | cut -d'"' -f4); do
	cp "$BIN" $C/tmp/titan-auth-test
	chroot $C /tmp/titan-auth-test 2>&1 | grep -E "^test |test result" | tail -8
done
cargo build --release --target $T 2>&1 | tail -40
cp target/$T/release/titan-authd target/$T/release/titan-auth /workspace/out/
ls -la /workspace/out/titan-authd /workspace/out/titan-auth
# linked in the VM, so let Debian's own loader check that everything resolves
cp /workspace/out/titan-authd $C/tmp/titan-auth-check
chroot $C /bin/sh -c 'ldd -r /tmp/titan-auth-check 2>&1 | grep -E "not found|undefined symbol" || echo "all symbols resolve"'
chroot $C /bin/sh -c 'cp /dev/null /dev/null' 2>/dev/null || true
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-auth-build.sh
