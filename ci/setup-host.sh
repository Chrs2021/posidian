#!/bin/bash
# Make a fresh arm64 machine (a GitHub runner's job container) into the build host the scripts
# expect, the Mac's titan_build_ubuntu container (ci/README.md): its packages (on Ubuntu 20.04,
# the kernel's job, ci/host-packages.txt, the container's own list; on Debian 13, the programs'
# and the image's, ci/host-packages-trixie.txt), Rust (RUST, the container's version), the
# `container` stand-in on PATH, and /workspace laid out as the working tree:
#   /workspace/userspace            this repository (posidian)
#   /workspace/tools/{slim,...}     its tools/, and the kernel repository's kernel-6.12/tools as
#                                   tools/mainline
#   /workspace/modules              the kernel repository's out-of-tree drivers
#   /workspace/kernel_vol_mnt/mainline/linux-6.12.118   Linux 6.12.118 with the port's patches
#                                   (KERNEL=1)
#   /workspace/out                  the builds
# Run as root:  ci/setup-host.sh POSIDIAN_CHECKOUT KERNEL_REPO_CHECKOUT
set -euo pipefail
CI=$(cd "$(dirname "$0")" && pwd)
U=$(cd "$1" && pwd)
K=$(cd "$2" && pwd)
RUST=${RUST:-1.99.0}
# root's own home (a GitHub job container sets HOME=/github/home, which rustup refuses)
export HOME=/root
export DEBIAN_FRONTEND=noninteractive

apt-get update -qq
. /etc/os-release
if [ "$ID" = debian ]; then
	grep -v '^#' "$CI/host-packages-trixie.txt" | xargs apt-get install -y -qq --no-install-recommends >/dev/null
else
	# (python2 and the arm64 cross libc are on the container's list but no build here needs them)
	grep -vxE 'python2|libc6-dev-arm64-cross' "$CI/host-packages.txt" |
		xargs apt-get install -y -qq --no-install-recommends >/dev/null
fi
# ca-certificates for git and curl over https; wget for rustup's fallback
apt-get install -y -qq --no-install-recommends ca-certificates xz-utils patch rsync >/dev/null

if [ ! -x "$HOME/.cargo/bin/cargo" ]; then
	curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain "$RUST"
fi
. "$HOME/.cargo/env"
rustc --version
# the static programs (titan-brightness, titan-nfc, ...) are musl builds
rustup target add aarch64-unknown-linux-musl

install -m 755 "$CI/container" /usr/local/bin/container

mkdir -p /workspace/out /workspace/tools /workspace/kernel_vol_mnt/mainline
ln -sfn "$U" /workspace/userspace
# out/ beside the checkout too: cargo resolves a crate's "../../out/..." paths (titan-comp's
# patched Smithay) from the checkout's real path, not /workspace/userspace
ln -sfn /workspace/out "$(dirname "$U")/out"
ln -sfn "$U/docs" /workspace/docs
for d in "$U"/tools/*/; do ln -sfn "$d" "/workspace/tools/$(basename "$d")"; done
ln -sfn "$K/kernel-6.12/tools" /workspace/tools/mainline
rm -rf /workspace/modules && cp -a "$K/modules" /workspace/modules

# the kernel: v6.12.118 from kernel.org with the port's patches, committed with the kernel
# repository's own commit date (tools/mainline/build.sh REPRO=1 takes its build stamp from it)
if [ "${KERNEL:-0}" = 1 ]; then
	S=/workspace/kernel_vol_mnt/mainline/linux-6.12.118
	if [ ! -d "$S/.git" ]; then
		# GitHub's mirror of the stable tree first (the same commit as kernel.org's tag; kernel.org
		# timed out from GitHub's runners), kernel.org if that fails
		for url in https://github.com/gregkh/linux \
			https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git; do
			rm -rf "$S"
			git clone -q --depth 1 --branch v6.12.118 "$url" "$S" && break
		done
		[ -d "$S/.git" ] || { echo "no Linux 6.12.118 clone" >&2; exit 1; }
	fi
	d=$(git -C "$K" log -1 --format=%cI)
	git -C "$S" -c user.name=titanpocket -c user.email=titanpocket@localhost \
		-c commit.gpgsign=false am -q --committer-date-is-author-date "$K"/kernel-6.12/patches/*.patch
	# the release named as on the Mac (6.12.118-titanpocket, the image's KV): with git in the tree,
	# CONFIG_LOCALVERSION_AUTO would add the patches' count and commit unless HEAD is at the
	# version's annotated tag, so the local tag moves onto the patched commit (the Mac's tree has
	# no git the container can see, so its kernel gets no suffix either)
	git -C "$S" -c user.name=titanpocket -c user.email=titanpocket@localhost \
		tag -f -a v6.12.118 -m "v6.12.118 with the port's patches" > /dev/null
	git -C "$S" log --oneline -1
	echo "kernel repository at $(git -C "$K" rev-parse --short HEAD) ($d)"
fi
df -h / | tail -1
