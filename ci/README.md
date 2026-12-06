# Release builds

A pOSidian community release is built from source on GitHub's arm64 runners by
`.github/workflows/release.yml` (Actions → release → Run workflow, or
`gh workflow run release.yml -f tag=r1`). It ends in a draft GitHub release holding
`deb13-community-TAG.tar.xz`: the folder `tools/install/posidian-install.py` installs from (the
boot image, the rescue image, the system image, `mkfs.ext4`, `NAME`, `SHA256SUMS`), with the
installer, `install.md` and the release notes. A draft is seen only by the repository's
collaborators until someone publishes it.

Nothing from a phone goes into a release. The vendor files (Wi-Fi, Bluetooth, FM and GPS
firmware, the speaker preset, the camera's and encoder's tables) are copied from each phone's own
vendor partition at first boot (`titan-vendor`). The boot image is packed from scratch
(`tools/mainline/bootimg.py`), not repacked from a phone's.

## How it builds

A release is all Debian 13: the programs are built and tested against Debian 13's libraries, and
the system image is made from its packages. The kernel's job runs in an Ubuntu 20.04 container,
the system of the Mac's `titan_build_ubuntu` build container, so the kernel and its drivers are
built by the compiler they are on the Mac; the programs' and the image's jobs run in a Debian 13
container. The build scripts run as they do on the Mac:

| Piece | What it does |
|---|---|
| `ci/setup-host.sh` | the container's packages (`host-packages.txt` on Ubuntu, `host-packages-trixie.txt` on Debian 13), Rust, the `container` stand-in, and `/workspace` laid out as the working tree, with the kernel repository's tools and drivers |
| `ci/container` | stands in for Apple's `container exec titan_build_ubuntu …`: the job is that container, so the command runs directly |
| `ci/sysroot.sh` | the Debian 13 tree the programs link against and test in, with the packages of both of the Mac's trees under Debian 13's names (`sysroot-trixie.txt`); the Debian 12 tree the older build scripts name is a link to it |
| `ci/fetch-sources.sh` | upstream sources the repository doesn't carry (e2fsprogs, Waydroid's, libcamera 0.7.2, gtk4-layer-shell 1.3.0), checksummed or at pinned tags; gtk4-layer-shell built in the tree |
| `ci/waydroid-framework.sh` | Android's framework resources and AOSP's public test key, for Waydroid's radio overlay |
| `ci/build-release.sh` | the stages: `kernel`, `apps`, `image NAME` |

The workflow's jobs: `kernel` (Linux 6.12.118 with the kernel repository's patches, `REPRO=1`,
and the out-of-tree drivers) and `apps` (the tree, the libraries and every program, one Cargo
target directory for each way the crates link) run side by side; `image` takes both, builds the system
image (`build-slim.sh COMMUNITY=1 SUITE=trixie IMAGE=1`), the quiet boot image and the rescue
image (`mkboot.sh`) and the release folder (`make-bundle.sh`); `release` makes the draft.

The kernel comes from `KERNEL_REPO` at `KERNEL_REF` (the workflow's `env`). When a build on the Mac
needs a new package in its trees, add it to `sysroot-trixie.txt` under its Debian 13 name; a new
host package goes in both host lists. `apt-mark showmanual` in the Mac's container and its trees
lists what they have.
