#!/usr/bin/env python3
"""Write a README.md for each crate under userspace/ (titan-*), from what the crate already says
about itself: its leading doc comment (src/main.rs, else src/lib.rs, else its first bin), its
programs and license (Cargo.toml), how it builds (build.sh's header) and a screenshot when
userspace/screenshots/ has one (userspace/titan-comp/app-shots.sh). Notes outside this
repository aren't linked. A crate with a README.md not written here (no marker line) is left
alone; plug-ins (a plugin/ directory: each has a repository and a README of its own) are
skipped.

    python3 userspace/gen-readmes.py
"""
import glob
import os
import re

USR = os.path.dirname(os.path.abspath(__file__))
MARK = "<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->"
DEFAULT_LICENSE = "GPL-2.0-or-later"
# screenshot name -> the crate it shows
SHOTS = {"home": "titan-shell", "dialer": "titan-dialer", "messages": "titan-messages",
         "calendar": "titan-calendar", "clock": "titan-clock", "notes": "titan-notes",
         "mail": "titan-mail", "accounts": "titan-accounts", "files": "titan-files",
         "photos": "titan-gallery", "about": "titan-about", "display": "titan-wallpaper",
         "wifi": "titan-wifi", "phone-settings": "titan-phone-settings",
         "power-menu": "titan-power-menu", "maze": "titan-maze", "compass": "titan-compass",
         "nfc": "titan-nfc-gui", "setup": "titan-setup"}


def doc_comment(path):
    lines = []
    for line in open(path, encoding="utf-8"):
        if line.startswith("//!"):
            lines.append(line[3:].removeprefix(" ").rstrip())
        elif lines or line.strip():
            break
    return lines


def unprivate(text):
    # notes kept outside this repository: not linked
    text = re.sub(r"\s*\([^()]*private/[\w./-]+[^()]*\)", "", text)
    text = re.sub(r"[;,]?\s*private/[\w./-]+(\s*\"[^\"]*\")?", "", text)
    return text


def source(crate):
    for p in ("src/main.rs", "src/lib.rs"):
        if os.path.isfile(os.path.join(crate, p)):
            return os.path.join(crate, p)
    bins = sorted(glob.glob(os.path.join(crate, "src", "bin", "*.rs")))
    return bins[0] if bins else None


def cargo(crate):
    t = open(os.path.join(crate, "Cargo.toml"), encoding="utf-8").read()
    pkg = re.search(r'^\[package\][^\[]*?^name\s*=\s*"([^"]+)"', t, re.M | re.S)
    lic = re.search(r'^license\s*=\s*"([^"]+)"', t, re.M)
    bins = re.findall(r'\[\[bin\]\][^\[]*?name\s*=\s*"([^"]+)"', t, re.S)
    lib = "[lib]" in t or os.path.isfile(os.path.join(crate, "src", "lib.rs"))
    if not bins and os.path.isfile(os.path.join(crate, "src", "main.rs")) and pkg:
        bins = [pkg.group(1)]
    return (pkg.group(1) if pkg else os.path.basename(crate)), (lic.group(1) if lic else DEFAULT_LICENSE), bins, lib


def build_lines(crate):
    p = os.path.join(crate, "build.sh")
    if not os.path.isfile(p):
        return []
    out = []
    for line in open(p, encoding="utf-8").read().splitlines()[1:25]:
        if not line.startswith("#"):
            break
        s = line[1:].strip()
        if "build.sh" in s or "->" in s or "out/" in s:
            out.append(s)
    return out


def main():
    shots = {SHOTS[os.path.splitext(f)[0]]: f for f in os.listdir(os.path.join(USR, "screenshots"))
             if os.path.splitext(f)[0] in SHOTS} if os.path.isdir(os.path.join(USR, "screenshots")) else {}
    written = 0
    for crate in sorted(glob.glob(os.path.join(USR, "titan-*"))):
        name = os.path.basename(crate)
        if os.path.isdir(os.path.join(crate, "plugin")) or not os.path.isfile(os.path.join(crate, "Cargo.toml")):
            continue
        readme = os.path.join(crate, "README.md")
        if os.path.isfile(readme) and MARK not in open(readme, encoding="utf-8").read():
            continue
        pkg, lic, bins, lib = cargo(crate)
        src = source(crate)
        doc = doc_comment(src) if src else []
        body = unprivate("\n".join(doc)).strip() or f"{pkg}."
        # the doc's first line usually starts with the program's name: the title says it
        body = re.sub(r"^titan-[\w-]+( \(Rust\))?:\s*", "", body)
        body = body[:1].upper() + body[1:]
        kind = "app or service" if bins else "library"
        rows = [("Programs", ", ".join(f"`{b}`" for b in bins) if bins else "none (a library)"),
                ("Library", "yes, used by other crates" if lib and bins else ("yes" if lib else "no")),
                ("License", lic)]
        build = build_lines(crate)
        out = [f"# {name}", "", MARK, ""]
        if name in shots:
            out += [f"![{name}](../screenshots/{shots[name]})", ""]
        out += [body, ""]
        out += ["| | |", "|---|---|"] + [f"| {k} | {v} |" for k, v in rows] + [""]
        if build:
            out += ["## Building", "", "From the project root (in the `titan_build_ubuntu` container's Debian tree):", ""]
            out += ["```", *build, "```", ""]
        else:
            out += ["## Building", "", f"`cargo build --release` in `{name}/`, or as part of the crates that use it.", ""]
        out += [f"Source: `{os.path.relpath(src, crate) if src else 'src/'}` and the rest of `src/`. "
                f"This README is written from its doc comment by `userspace/gen-readmes.py`.", ""]
        text = "\n".join(out)
        if not os.path.isfile(readme) or open(readme, encoding="utf-8").read() != text:
            open(readme, "w", encoding="utf-8").write(text)
            written += 1
        _ = kind
    print(f"{written} README.md written")


if __name__ == "__main__":
    main()
