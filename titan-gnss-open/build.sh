#!/bin/bash
# Build titan-gnss-open (static aarch64 musl binary) and run its tests. Run
# on the Mac from the project root:
#   userspace/titan-gnss-open/build.sh   -> out/titan-gnss-open
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	. $HOME/.cargo/env
	cd /workspace/userspace/titan-gnss-open
	cargo test --release
	cargo build --release --target aarch64-unknown-linux-musl
	cp target/aarch64-unknown-linux-musl/release/titan-gnss-open /workspace/out/titan-gnss-open'
