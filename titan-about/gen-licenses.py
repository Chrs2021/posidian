#!/usr/bin/env python3
"""Collect the licenses of what pOSidian builds from source, for the About app (titan-about).

Debian's packages carry their own (/usr/share/doc/*/copyright): titan-about reads those on the
phone. This collects the rest, into OUT/licenses.json:
  - pOSidian's own apps and services (the userspace/titan-* crates), grouped by their licenses;
  - the Rust libraries linked into them: each crate's dependencies as Cargo resolves them for
    the phone (normal dependencies only, not build or dev ones), with the license files the
    library ships (LICENSE*, COPYING*, NOTICE*...);
  - the kernel;
  - what isn't open source (device firmware, Android's system image), said plainly.
An entry that belongs to an optional program says so ("when": its programs; a Rust library's
"users" with theirs), and About shows it only when one of them is installed. A plug-in brings
its own list in the same form (docs/plugins.md), which About reads beside this one.
Run inside the build container (it needs cargo and the crates' sources in its registry):
  python3 userspace/titan-about/gen-licenses.py OUT
KERNEL_TREE overrides where the kernel is found.
"""
import hashlib
import json
import os
import re
import subprocess
import sys
import time

WS = "/workspace"
USERSPACE = os.path.join(WS, "userspace")
TARGET = "aarch64-unknown-linux-gnu"
KERNEL = os.environ.get("KERNEL_TREE", os.path.join(WS, "kernel_vol_mnt/mainline/linux-6.12.118"))
LICENSE_FILE = re.compile(r"^(licen[cs]e|copying|copyright|notice|unlicense|authors?)([-_.].*)?$", re.I)
MAX_TEXT = 256 * 1024

texts = {}  # sha1 -> text: identical texts (most MIT and Apache files) are kept once


def add_text(t):
    t = t.replace("\r\n", "\n").strip("\n")
    if len(t) > MAX_TEXT:
        t = t[:MAX_TEXT] + "\n\n[…shortened]"
    h = hashlib.sha1(t.encode()).hexdigest()[:16]
    texts[h] = t
    return h


def read(path):
    with open(path, "rb") as f:
        return f.read().decode("utf-8", "replace")


def license_files(d):
    """the license files at the top of a source tree, as (name, text id)"""
    out = []
    try:
        names = sorted(os.listdir(d))
    except OSError:
        return out
    for n in names:
        p = os.path.join(d, n)
        if LICENSE_FILE.match(n) and os.path.isfile(p) and not n.endswith((".rs", ".py", ".sh", ".toml")):
            if n.lower().startswith("author") and len(out) > 0:
                continue
            out.append({"file": n, "text": add_text(read(p))})
    return out


def our_crates():
    return sorted(
        os.path.join(USERSPACE, d)
        for d in os.listdir(USERSPACE)
        if d.startswith("titan-") and os.path.isfile(os.path.join(USERSPACE, d, "Cargo.toml"))
    )


def is_ours(manifest):
    return os.path.realpath(manifest).startswith(os.path.realpath(USERSPACE) + "/titan-")


def metadata(crate):
    """Cargo's view of a crate; one whose lock file is behind its manifest is resolved offline as
    its next build would be (main puts the lock file back)"""
    cmd = ["cargo", "metadata", "--format-version", "1", "--offline", "--filter-platform", TARGET,
           "--manifest-path", os.path.join(crate, "Cargo.toml")]
    r = subprocess.run(cmd + ["--locked"], capture_output=True, text=True)
    if r.returncode != 0:
        r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0:
        err = r.stderr.strip().splitlines()
        print(f"skipped {os.path.basename(crate)}: {err[-1] if err else 'cargo metadata failed'}", file=sys.stderr)
        return None
    return json.loads(r.stdout)


def keep_lock(crate):
    """the crate's lock file as it is, and a function that puts it back so"""
    lock = os.path.join(crate, "Cargo.lock")
    saved = open(lock, "rb").read() if os.path.exists(lock) else None

    def restore():
        if saved is None:
            if os.path.exists(lock):
                os.remove(lock)
        elif open(lock, "rb").read() != saved:
            with open(lock, "wb") as f:
                f.write(saved)
    return restore


def shipped_deps(crate, md):
    """the packages a crate's own code links on the phone: Cargo's tree for the phone's target,
    normal dependencies only (metadata's resolve keeps other platforms' and build-time ones)"""
    r = subprocess.run(
        ["cargo", "tree", "--offline", "--target", TARGET, "-e", "normal", "--prefix", "none", "-f", "{p}",
         "--manifest-path", os.path.join(crate, "Cargo.toml")],
        capture_output=True, text=True,
    )
    want = set()
    for line in r.stdout.splitlines():
        m = re.match(r"^(\S+) v(\S+)", line)
        if m:
            want.add((m.group(1), m.group(2)))
    return [p["id"] for p in md["packages"] if (p["name"], p["version"]) in want]


def crate_bins(crate):
    """the programs a crate builds: its [[bin]] names, else its package name when it has a
    main.rs; none for a library (whose users are always counted as there)"""
    t = read(os.path.join(crate, "Cargo.toml"))
    bins = re.findall(r'\[\[bin\]\][^\[]*?name\s*=\s*"([^"]+)"', t, re.S)
    if not bins and os.path.isfile(os.path.join(crate, "src", "main.rs")):
        m = re.search(r'^name\s*=\s*"([^"]+)"', t, re.M)
        bins = [m.group(1)] if m else []
    return bins


def crate_license(manifest):
    m = re.search(r'^license\s*=\s*"([^"]+)"', read(manifest), re.M)
    return m.group(1) if m else ""


def main():
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    rust = {}  # (name, version) -> item
    ours = {}  # license -> [crate names]
    # the crates without a license line are the shared ones (titan-ui, titan-comp...): the project's
    default = "GPL-2.0-or-later"
    bins_of = {}  # crate -> its programs (About shows an entry only when one of them is installed)
    for crate in our_crates():
        name = os.path.basename(crate)
        bins_of[name] = crate_bins(crate)
        lic = crate_license(os.path.join(crate, "Cargo.toml")) or default
        ours.setdefault(lic, []).append(name)
        restore = keep_lock(crate)
        try:
            md = metadata(crate)
            deps = shipped_deps(crate, md) if md else []
        finally:
            restore()
        if not md:
            continue
        pkgs = {p["id"]: p for p in md["packages"]}
        for pid in deps:
            p = pkgs[pid]
            if is_ours(p["manifest_path"]):
                continue
            key = (p["name"], p["version"])
            it = rust.get(key)
            if not it:
                d = os.path.dirname(p["manifest_path"])
                files = license_files(d)
                if p.get("license_file"):
                    lf = os.path.join(d, p["license_file"])
                    if os.path.isfile(lf) and not any(f["file"] == p["license_file"] for f in files):
                        files.append({"file": p["license_file"], "text": add_text(read(lf))})
                it = {
                    "name": p["name"],
                    "version": p["version"],
                    "license": p.get("license") or ("see its license file" if files else "not stated"),
                    "url": p.get("repository") or p.get("homepage") or "",
                    "files": files,
                    "used_by": [],
                }
                rust[key] = it
            if name not in it["used_by"]:
                it["used_by"].append(name)

    groups = []
    own = []
    gpl = {"GPL-2.0-or-later": ["GPL-2"], "GPL-2.0-only": ["GPL-2"], "GPL-3.0-or-later": ["GPL-3"], "GPL-3.0-only": ["GPL-3"]}
    for lic, names in sorted(ours.items(), key=lambda kv: -len(kv[1])):
        own.append({
            "name": "pOSidian's apps and services" if lic == default else "pOSidian: " + ", ".join(names),
            "version": "",
            "license": lic,
            "note": "Its apps, services, compositor and shell: the titan programs." if lic == default else
                    "These carry the GPL 3 of the projects they were ported from.",
            "common": gpl.get(lic, []),
            "files": [],
        })
    groups.append({"name": "pOSidian", "items": own})

    built = []
    if os.path.isfile(os.path.join(KERNEL, "COPYING")):
        files = [{"file": "COPYING", "text": add_text(read(os.path.join(KERNEL, "COPYING")))}]
        for rel in ("LICENSES/exceptions/Linux-syscall-note", "LICENSES/preferred/GPL-2.0"):
            p = os.path.join(KERNEL, rel)
            if os.path.isfile(p):
                files.append({"file": rel, "text": add_text(read(p))})
        m = re.search(r"linux-([0-9.]+)", KERNEL)
        built.append({"name": "Linux", "version": m.group(1) if m else "", "license": "GPL-2.0 WITH Linux-syscall-note",
                      "note": "The kernel, with MediaTek's and pOSidian's drivers for the Titan Pocket.", "files": files})
    if built:
        groups.append({"name": "Built from source", "items": built})

    groups.append({"name": "Not open source", "items": [
        {"name": "Device firmware", "version": "", "license": "MediaTek's",
         "note": "The Wi-Fi, Bluetooth, FM and GPS chip's firmware, and the modem's, are MediaTek's, as they came on the phone. They aren't open source.", "files": []},
        {"name": "Android", "version": "", "license": "Apache-2.0 and others", "when": ["titan-waydroid"],
         "note": "Android's system (LineageOS for Waydroid) is downloaded on the phone, not part of pOSidian. Its notices are inside Android: Settings, About phone, Legal information.", "files": []},
    ]})

    items = sorted(rust.values(), key=lambda i: (i["name"].lower(), i["version"]))
    for i in items:
        i["note"] = "In " + ", ".join(sorted(i["used_by"])) + "."
        # its users and their programs: About lists the library, and names the users, only as far
        # as they're installed (an optional app's libraries don't show on a phone without it)
        i["users"] = [{"name": u, "bins": bins_of.get(u, [])} for u in sorted(i["used_by"])]
    groups.append({"name": "Rust libraries", "items": items})

    doc = {"generated": time.strftime("%Y-%m-%d"), "groups": groups, "texts": texts}
    with open(os.path.join(out, "licenses.json"), "w") as f:
        json.dump(doc, f, ensure_ascii=False, separators=(",", ":"))
    n = sum(len(g["items"]) for g in groups)
    size = os.path.getsize(os.path.join(out, "licenses.json"))
    print(f"{n} entries ({len(items)} Rust libraries, {len(texts)} distinct texts), {size // 1024} KB -> {out}/licenses.json")


if __name__ == "__main__":
    main()
