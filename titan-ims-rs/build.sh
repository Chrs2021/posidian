#!/bin/bash
# Build titan-ims (a glibc dynamic binary: it dlopens the AMR codec libraries and libsqlite3
# on the phone, so it is not static like the titan-phone services). Run on the Mac from the
# project root:  userspace/titan-ims-rs/build.sh
#   -> out/titan-ims/titan-ims            with the voice changer (src/voicefx.rs, personal) when
#                                         it's in the tree
#   -> out/titan-ims/titan-ims-community  without it (the community image's)
set -euo pipefail
container exec titan_build_ubuntu bash -c '
	set -e
	. $HOME/.cargo/env
	cd /workspace/userspace/titan-ims-rs
	export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
	T=aarch64-unknown-linux-gnu
	mkdir -p /workspace/out/titan-ims
	cargo test --release --target $T
	cargo build --release --target $T
	cp target/$T/release/titan-ims /workspace/out/titan-ims/titan-ims-community
	if [ -f src/voicefx.rs ]; then
		cargo test --release --target $T --features voicefx
		cargo build --release --target $T --features voicefx
	fi
	cp target/$T/release/titan-ims /workspace/out/titan-ims/titan-ims
	ls -la /workspace/out/titan-ims | tail -n +2'
