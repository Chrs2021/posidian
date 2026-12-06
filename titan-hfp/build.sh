#!/bin/bash
# Build titan-hfp (the HFP Audio Gateway: Bluetooth headsets for calls). A glibc binary with
# no libraries beyond it. Run on the Mac from the project root:
#   userspace/titan-hfp/build.sh   -> out/titan-hfp/titan-hfp
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	. $HOME/.cargo/env
	cd /workspace/userspace/titan-hfp
	export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
	cargo test --release --target aarch64-unknown-linux-gnu
	cargo build --release --target aarch64-unknown-linux-gnu
	mkdir -p /workspace/out/titan-hfp
	cp target/aarch64-unknown-linux-gnu/release/titan-hfp /workspace/out/titan-hfp/
	ls -la /workspace/out/titan-hfp | tail -n +2'
