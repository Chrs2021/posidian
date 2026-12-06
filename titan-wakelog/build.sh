#!/bin/bash
# Build titan-wakelog (static aarch64 musl binary). Run on the Mac from
# the project root:  userspace/titan-wakelog/build.sh   -> out/titan-wakelog
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	. $HOME/.cargo/env
	cd /workspace/userspace/titan-wakelog
	cargo build --release --target aarch64-unknown-linux-musl
	cp target/aarch64-unknown-linux-musl/release/titan-wakelog /workspace/out/titan-wakelog'
