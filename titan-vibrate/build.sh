#!/bin/bash
# Build titan-vibrate (static aarch64 musl binary). Run on the Mac from
# the project root:  userspace/titan-vibrate/build.sh   -> out/titan-vibrate
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	. $HOME/.cargo/env
	cd /workspace/userspace/titan-vibrate
	cargo build --release --target aarch64-unknown-linux-musl
	cp target/aarch64-unknown-linux-musl/release/titan-vibrate /workspace/out/titan-vibrate'
