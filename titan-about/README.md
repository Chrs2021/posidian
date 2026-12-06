# titan-about

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-about](../screenshots/about.png)

About, on the Settings page (titan-ui). Two tabs:
- Phone: pOSidian's wordmark (gen-logo.py's, data/: drawn without its water, the water
  painted on by titan-splash's water.rs, here logo_water; tapped 67 times in a row, the water moves), the
  system (os-release), the device (the device tree's model), the processor, the
  kernel, memory and storage, read where they're kept (/etc, /proc, /sys).
- Licenses: every open source project the phone is built from, searchable; a tap shows its
  license texts. pOSidian's own programs, the kernel and the Rust libraries linked into the
  apps come from licenses.json (gen-licenses.py, at the image's build: beside this program,
  else /usr/local/share/titan/licenses), with each plug-in's own in plugins/NAME.json beside
  it, in the same form (docs/plugins.md); Debian's packages from the phone itself,
  each one's /usr/share/doc/PACKAGE/copyright, for the packages dpkg has installed (or
  debian/PACKAGE beside licenses.json, for an image that dropped them). A license
  named but not shipped as a text comes from /usr/share/common-licenses where Debian has it.

| | |
|---|---|
| Programs | `titan-about` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-about/build.sh   -> out/deb13/titan-about, out/deb13/licenses/licenses.json
(SUITE=bookworm: the app against Debian 12, the headless screenshots' tree -> out/titan-about)
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
