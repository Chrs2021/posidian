#!/bin/bash
# Build titan-nfc (static aarch64 musl binary). Run on the Mac from the
# project root:  userspace/titan-nfc/build.sh
# Output: out/titan-nfc (installed by build-rootfs.sh)
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	. $HOME/.cargo/env
	cd /workspace/userspace/titan-nfc
	cargo test --release --target aarch64-unknown-linux-musl 2>&1 | grep -E "test result|FAILED|panicked|^error|^warning"
	cargo build --release --target aarch64-unknown-linux-musl
	cp target/aarch64-unknown-linux-musl/release/titan-nfc /workspace/out/titan-nfc'
ls -l out/titan-nfc
