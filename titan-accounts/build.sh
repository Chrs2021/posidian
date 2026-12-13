#!/bin/bash
# Build titan-accounts (the Accounts app: accounts for Mail, Calendar and Notes) against the
# phone's Debian 12 libraries (the rootfs build tree in the container, as a sysroot), so it links
# GTK 4.8 and glibc 2.36. Tests run inside that tree, the shared titan-account crate's too.
# From the project root:  userspace/titan-accounts/build.sh  -> out/titan-accounts
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cat > "$ROOT/out/.titan-accounts-build.sh" <<'IN'
set -euo pipefail
. $HOME/.cargo/env
C=/tmp/debian-rootfs
which pkg-config >/dev/null || DEBIAN_FRONTEND=noninteractive apt-get install -y -qq pkg-config >/dev/null
export PKG_CONFIG_SYSROOT_DIR=$C
export PKG_CONFIG_LIBDIR=$C/usr/lib/aarch64-linux-gnu/pkgconfig:$C/usr/share/pkgconfig:$C/usr/lib/pkgconfig
export PKG_CONFIG_ALLOW_CROSS=1
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$C -C link-arg=-B$C/usr/lib/aarch64-linux-gnu/ -C link-arg=-L$C/usr/lib/aarch64-linux-gnu -C link-arg=-L$C/lib/aarch64-linux-gnu -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=-Wl,-rpath-link,$C/usr/lib/aarch64-linux-gnu:$C/lib/aarch64-linux-gnu"
cd /workspace/userspace/titan-accounts
T=aarch64-unknown-linux-gnu
# the shared crate's tests too
(cd ../titan-account && for BIN in $(cargo test --release --target $T --no-run 2>&1 | sed -n 's/.*Executable .*(\(.*\))$/\1/p'); do cp "$BIN" $C/tmp/acct-t; chroot $C /tmp/acct-t 2>&1 | grep -E "test result|FAILED|panicked"; done)
# every test binary (the library's and each program's), run in the rootfs tree
for BIN in $(cargo test --release --target $T --no-run 2>&1 | tee /dev/stderr | sed -n 's/.*Executable .*(\(.*\))$/\1/p'); do
	N=$C/tmp/$(basename "$BIN")
	cp "$BIN" "$N"
	chroot $C /usr/bin/env TZ=America/New_York /tmp/$(basename "$BIN") 2>&1 | grep -E "test result|FAILED|panicked|failed"
	rm -f "$N"
done
cargo build --release --target $T 2>&1 | tail -40
for B in titan-accounts; do
	cp target/$T/release/$B /workspace/out/$B
	ls -la /workspace/out/$B
	# linked in the VM, so let Debian's own loader check that everything resolves
	cp /workspace/out/$B $C/tmp/$B-check
	chroot $C /bin/sh -c "ldd -r /tmp/$B-check 2>&1 | grep -E 'not found|undefined symbol' || echo '$B: all symbols resolve'"
done
IN
container exec titan_build_ubuntu bash /workspace/out/.titan-accounts-build.sh
