#!/bin/bash
# Build titan-dnd (static aarch64 musl binary) and run its tests. Run on the Mac from the
# project root:  userspace/titan-dnd/build.sh   -> out/titan-dnd
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	. $HOME/.cargo/env
	cd /workspace/userspace/titan-dnd
	cargo test --release --target aarch64-unknown-linux-musl 2>&1 | grep -E "test result|FAILED|panicked|error" || true
	cargo build --release --target aarch64-unknown-linux-musl
	cp target/aarch64-unknown-linux-musl/release/titan-dnd /workspace/out/titan-dnd
	ls -la /workspace/out/titan-dnd'
