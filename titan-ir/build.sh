#!/bin/bash
# Build titan-ir (static aarch64 musl binary) and fetch the Flipper-IRDB
# remote library (CC0). Run on the Mac from the project root:
#   userspace/titan-ir/build.sh
# Outputs: out/titan-ir, out/Flipper-IRDB (used by build-rootfs.sh)
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	. $HOME/.cargo/env
	cd /workspace/userspace/titan-ir
	cargo build --release --target aarch64-unknown-linux-musl
	cp target/aarch64-unknown-linux-musl/release/titan-ir /workspace/out/titan-ir'
if [ ! -d out/Flipper-IRDB ]; then
	git clone --depth 1 https://github.com/Lucaslhm/Flipper-IRDB.git out/Flipper-IRDB
fi
container exec titan_build_ubuntu /workspace/out/titan-ir check /workspace/out/Flipper-IRDB
