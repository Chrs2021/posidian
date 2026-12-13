#!/bin/bash
# Build titan-contacts (the contacts store, call log and titan-contacts-sync) against the phone's
# Debian 12 libraries (the rootfs build tree in the container, as a sysroot); tests run inside
# that tree. LIVE=1 also runs the sync tests against the local Radicale (out/.mail-server.sh,
# test users only). From the project root:  userspace/titan-contacts/build.sh  -> out/titan-contacts-sync
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-contacts-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/debian-rootfs
which pkg-config >/dev/null || DEBIAN_FRONTEND=noninteractive apt-get install -y -qq pkg-config >/dev/null
export PKG_CONFIG_SYSROOT_DIR=$C
export PKG_CONFIG_LIBDIR=$C/usr/lib/aarch64-linux-gnu/pkgconfig:$C/usr/share/pkgconfig:$C/usr/lib/pkgconfig
export PKG_CONFIG_ALLOW_CROSS=1
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=-Wl,-rpath-link,$C/usr/lib/aarch64-linux-gnu:$C/lib/aarch64-linux-gnu"
cd /workspace/userspace/titan-contacts
T=aarch64-unknown-linux-gnu
if [ "${LIVE:-0}" = 1 ]; then
	sh /workspace/out/.mail-server.sh >/tmp/mailtest-start.log 2>&1 || { echo "servers failed"; tail -5 /tmp/mailtest-start.log; }
fi
# every test binary, run in the rootfs tree (the live ones only with LIVE=1)
for BIN in $(cargo test --release --target $T --no-run 2>&1 | tee /dev/stderr | sed -n 's/.*Executable .*(\(.*\))$/\1/p'); do
	N=$C/tmp/$(basename "$BIN")
	cp "$BIN" "$N"
	chroot $C /usr/bin/env TZ=America/New_York TITAN_CONTACTS_LIVE=${LIVE:-0} /tmp/$(basename "$BIN") --test-threads=1 2>&1 | grep -E "test result|FAILED|panicked|failed|assert"
	rm -f "$N"
done
if [ "${LIVE:-0}" = 1 ]; then sh /workspace/out/.mail-server.sh stop; fi
# the static library build titan-call-watch links (no TLS, no accounts)
cargo check --release --no-default-features --target aarch64-unknown-linux-musl 2>&1 | grep -E "^(error|warning)" || true
cargo build --release --target $T 2>&1 | tail -3
cp target/$T/release/titan-contacts-sync /workspace/out/titan-contacts-sync
ls -la /workspace/out/titan-contacts-sync
cp /workspace/out/titan-contacts-sync $C/tmp/tcs-check
chroot $C /bin/sh -c "ldd -r /tmp/tcs-check 2>&1 | grep -E 'not found|undefined symbol' || echo 'titan-contacts-sync: all symbols resolve'"
rm -f $C/tmp/tcs-check
IN
container exec titan_build_ubuntu env LIVE="${LIVE:-0}" bash /workspace/out/.titan-contacts-build.sh
