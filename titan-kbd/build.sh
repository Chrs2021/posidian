#!/bin/bash
# Build titan-kbd (static aarch64 musl binary). Run on the Mac from the
# project root:  userspace/titan-kbd/build.sh   -> out/titan-kbd
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	. $HOME/.cargo/env
	cd /workspace/userspace/titan-kbd
	cargo build --release --target aarch64-unknown-linux-musl
	cp target/aarch64-unknown-linux-musl/release/titan-kbd /workspace/out/titan-kbd'
