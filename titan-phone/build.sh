#!/bin/bash
# Build titan-phone's services (static aarch64 musl binaries). Run on the Mac from
# the project root:  userspace/titan-phone/build.sh   -> out/titan-phone/
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	set -e # a failed build must not copy the last binaries from target/
	. $HOME/.cargo/env
	cd /workspace/userspace/titan-phone
	cargo test --release --target aarch64-unknown-linux-musl
	cargo build --release --target aarch64-unknown-linux-musl
	mkdir -p /workspace/out/titan-phone
	for b in src/bin/*.rs; do
		n=$(basename "$b" .rs)
		cp "target/aarch64-unknown-linux-musl/release/$n" /workspace/out/titan-phone/
	done
	ls -la /workspace/out/titan-phone | tail -n +4'
