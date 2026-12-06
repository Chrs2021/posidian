#!/bin/bash
# Build titan-brightness (static aarch64 musl binary). Run on the Mac from
# the project root:  userspace/titan-brightness/build.sh   -> out/titan-brightness
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	. $HOME/.cargo/env
	cd /workspace/userspace/titan-brightness
	cargo build --release --target aarch64-unknown-linux-musl
	cp target/aarch64-unknown-linux-musl/release/titan-brightness /workspace/out/titan-brightness'
