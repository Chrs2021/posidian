#!/usr/bin/env python3
"""Install pOSidian on a Titan Pocket from a computer (docs/install.md).

    tools/install/posidian-install.py BUNDLE [STEP...]

BUNDLE is a release folder (tools/install/make-bundle.sh): boot.img, system.erofs, mkfs.ext4
(static, for the phone), NAME and SHA256SUMS. The steps, in order (all of them when none is
named; each one checks where the phone is and skips what is already done):

  stock      before anything is written: every partition as it is (Android's boot, super, the
             bootloaders, the modem and calibration ones, both preloader areas; all but Android's
             encrypted userdata) to backups/stock/, read in MediaTek's boot ROM mode with
             mtkclient: power the phone off, hold Volume Up and Volume Down, plug it in. Each file
             gets a checksum; boot refuses to write without this backup
  check      the computer's tools, the bundle's checksums, the phone in fastboot and unlocked
  boot       flash boot.img and restart the phone into it; with no Linux partition yet, its
             ramdisk stays in rescue mode, a shell on the USB serial port
  backup     copy this phone's own partitions (IMEI, calibration, keys) and its partition table
             to backups/<date>/ on the computer; never share them
  partition  shrink Android's userdata and add a 64 GiB "linux" partition, ext4, label titanroot
  image      copy system.erofs onto it as the image to boot
  reboot     restart into pOSidian; its first-boot setup takes over on the screen

  uninstall  (only when named) back to Android: the rescue image, the partition table as it
             was before partition (checked against the phone first, read back after), Android's
             own boot from backups/stock/, Android's data erased so it sets itself up again

Needs Python 3 with pyserial, fastboot, and mtkclient (its mtk.py: MTKCLIENT names it, else
`mtk` on the PATH, else mtkclient/mtk.py beside this repository). The phone's rescue shell is the USB serial port
(/dev/cu.usbmodemtitanpocket* on a Mac, /dev/serial/by-id/*Titan_Pocket* on Linux), and files go
over the USB network: the phone is 172.16.42.1 and hands the computer 172.16.42.2.
"""
import datetime
import functools
import glob
import hashlib
import http.server
import os
import re
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
GPT_TOOL = os.path.join(ROOT, "tools", "gpt", "titan_gpt.py")
PHONE, HOST = "172.16.42.1", "172.16.42.2"
PUSH_PORT, PULL_PORT = 8000, 8002
LINUX_GIB = 64
# this phone's own data, kept before anything is written: IMEI and calibration (nvram, nvdata,
# nvcfg, protect1/2), device keys and IDs (persist, proinfo), the lock state (seccfg)
OWN_PARTS = ["nvram", "nvdata", "nvcfg", "protect1", "protect2", "persist", "proinfo", "seccfg"]
STEPS = ["stock", "check", "boot", "backup", "partition", "image", "reboot"]
STOCK = os.path.join(ROOT, "backups", "stock")
# never read: Android's data (encrypted with keys in the phone, and erased by unlocking) and
# pOSidian's own partition, which a phone being installed doesn't have yet
STOCK_SKIP = ["userdata", "linux"]


def die(msg):
    sys.exit(f"posidian-install: {msg}")


# the phone's shell in rescue mode, once it answers: say() shows each step on its screen too
SCREEN = None


def say(msg):
    print(f"== {msg}", flush=True)
    if SCREEN is not None:
        q = msg.replace("'", "")
        SCREEN.sh(f"printf '\\n  pOSidian install: %s\\n' '{q}' > /dev/tty0", check=False)


def confirm(what, word):
    print(what)
    if input(f"Type {word} to go on: ").strip() != word:
        die("stopped")


def run(*cmd, check=True):
    r = subprocess.run(cmd, capture_output=True, text=True)
    if check and r.returncode:
        die(f"{' '.join(cmd)}: {(r.stderr or r.stdout).strip()}")
    return r


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


class Bundle:
    def __init__(self, d):
        self.dir = os.path.abspath(d)
        self.boot = os.path.join(self.dir, "boot.img")
        self.image = os.path.join(self.dir, "system.erofs")
        self.mkfs = os.path.join(self.dir, "mkfs.ext4")
        self.rescue = os.path.join(self.dir, "rescue.img")
        try:
            self.name = open(os.path.join(self.dir, "NAME")).read().strip()
            sums = open(os.path.join(self.dir, "SHA256SUMS")).read()
        except OSError as e:
            die(f"not a release folder: {e}")
        if not re.fullmatch(r"[A-Za-z0-9._-]+", self.name):
            die(f"bad image name {self.name!r}")
        self.sums = {}
        for line in sums.splitlines():
            if line.strip():
                s, f = line.split(None, 1)
                self.sums[f.strip().lstrip("*")] = s

    def verify(self):
        for f in ("boot.img", "rescue.img", "system.erofs", "mkfs.ext4"):
            p = os.path.join(self.dir, f)
            if not os.path.exists(p):
                die(f"{p} missing")
            if self.sums.get(f) != sha256(p):
                die(f"{f}: checksum differs from SHA256SUMS")


class Shell:
    """the phone's shell on its USB serial port (the ramdisk's rescue mode, or Debian's console)"""

    def __init__(self):
        import serial  # pyserial
        self.serial = serial
        self.port = None

    def find(self, wait=0):
        end = time.time() + wait
        while True:
            ports = (glob.glob("/dev/cu.usbmodemtitanpocket*") +
                     glob.glob("/dev/serial/by-id/*Titan_Pocket*"))
            if ports:
                self.port = ports[0]
                return True
            if time.time() >= end:
                return False
            time.sleep(2)

    def ready(self, wait=120):
        """wait until a shell answers on the port: it appears when the ramdisk starts, the
        rescue shell a little later (after the ramdisk's wait for a root and its report)"""
        if getattr(self, "_ready", False):
            return
        end = time.time() + wait
        while True:
            try:
                with self.serial.Serial(self.port, 115200, timeout=0.5) as s:
                    s.reset_input_buffer()
                    s.write(b"echo __RE''ADY__\n")
                    buf, t = b"", time.time() + 3
                    while time.time() < t and b"__READY__" not in buf:
                        buf += s.read(4096)
                if b"__READY__" in buf:
                    self._ready = True
                    return
            except (OSError, self.serial.SerialException):
                pass
            if time.time() >= end:
                die(f"no shell answered on {self.port} in {wait} s")
            time.sleep(2)

    def sh(self, cmd, timeout=10, check=True):
        """run cmd; its output, and its exit status when check is False"""
        if not self.port and not self.find():
            die("no phone on the USB serial port")
        self.ready()
        global SCREEN
        if SCREEN is None and not getattr(self, "_screen_checked", False):
            self._screen_checked = True
            # (only in the ramdisk's rescue mode: a running pOSidian's screen belongs to its desktop)
            if self.sh("[ -d /run/systemd/system ]", check=False)[1] != 0:
                SCREEN = self
        with self.serial.Serial(self.port, 115200, timeout=0.3) as s:
            s.reset_input_buffer()
            # the markers are split by quotes in the echoed line, so only real output matches
            s.write(f"echo __BE''GIN__; {cmd}; echo __RC''=$?__; echo __DO''NE__\n".encode())
            buf, end = b"", time.time() + timeout
            while time.time() < end and b"\n__DONE__" not in buf.replace(b"\r", b""):
                buf += s.read(65536)
        out = buf.replace(b"\r", b"").decode(errors="replace")
        if "\n__DONE__" not in out:
            die(f"the phone didn't finish in {timeout} s: {cmd}")
        body = out.split("__BEGIN__\n", 1)[-1].split("__DONE__")[0]
        m = re.search(r"__RC=(\d+)__\n?$", body)
        rc = int(m.group(1)) if m else -1
        body = body[:m.start()].rstrip() if m else body.rstrip()
        if check:
            if rc:
                die(f"on the phone, {cmd!r} failed ({rc}): {body}")
            return body
        return body, rc


class Served:
    """the computer serves a folder on the USB network while the phone pulls from it"""

    def __init__(self, folder):
        handler = functools.partial(QuietHandler, directory=folder)
        socketserver.TCPServer.allow_reuse_address = True
        self.httpd = socketserver.TCPServer(("", PUSH_PORT), handler)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def __enter__(self):
        return self

    def __exit__(self, *a):
        self.httpd.shutdown()
        self.httpd.server_close()


class QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a):
        pass


def push(shell, local, remote, timeout=60):
    """copy a file to the phone (it pulls it with busybox wget) and compare checksums"""
    with Served(os.path.dirname(local)):
        shell.sh(f"busybox wget -q -O '{remote}.part' http://{HOST}:{PUSH_PORT}/{os.path.basename(local)}",
                 timeout=timeout)
    got = shell.sh(f"sha256sum '{remote}.part'", timeout=timeout).split()[0]
    if got != sha256(local):
        shell.sh(f"rm -f '{remote}.part'")
        die(f"{remote}: checksum differs after the copy")
    shell.sh(f"mv '{remote}.part' '{remote}'")


def pull(shell, remote, local, timeout=120):
    """copy a file from the phone (busybox httpd there) and compare checksums"""
    d, name = os.path.dirname(remote), os.path.basename(remote)
    shell.sh(f"busybox httpd -p {PHONE}:{PULL_PORT} -h '{d}'; sleep 1")
    try:
        with urllib.request.urlopen(f"http://{PHONE}:{PULL_PORT}/{name}", timeout=timeout) as r, \
                open(local, "wb") as f:
            while b := r.read(1 << 20):
                f.write(b)
    finally:
        shell.sh(f"kill $(pidof httpd) 2>/dev/null; true")
    want = shell.sh(f"sha256sum '{remote}'", timeout=timeout).split()[0]
    if want != sha256(local):
        die(f"{remote}: checksum differs after the copy")


def in_rescue(shell):
    """the ramdisk's rescue shell (no systemd), not a running pOSidian"""
    _, rc = shell.sh("[ -d /run/systemd/system ]", check=False)
    return rc != 0


def disk(shell):
    """the UFS unit with the GPT (sdc): (device, size in 4 KiB blocks)"""
    u = shell.sh("grep -l '^PARTNAME=userdata$' /sys/class/block/*/uevent | head -n1")
    dev = shell.sh(f"basename $(dirname $(readlink -f $(dirname {u})))")
    if not re.fullmatch(r"sd[a-z]", dev):
        die(f"userdata isn't on a whole UFS unit ({dev!r})")
    if shell.sh(f"cat /sys/block/{dev}/queue/logical_block_size") != "4096":
        die(f"/dev/{dev} doesn't have 4096-byte sectors")
    return f"/dev/{dev}", int(shell.sh(f"cat /sys/block/{dev}/size")) // 8


def part(shell, name):
    """/dev/sdXN of the partition with this GPT name, or None"""
    out = shell.sh(f"grep -l '^PARTNAME={name}$' /sys/class/block/*/uevent 2>/dev/null | head -n1 | "
                   f"xargs -r sed -n 's|^DEVNAME=|/dev/|p'")
    return out or None


# -- the steps --

def mtk_cmd():
    """how to run mtkclient's mtk.py"""
    env = os.environ.get("MTKCLIENT")
    if env:
        return [sys.executable, env] if env.endswith(".py") else [env]
    which = run("which", "mtk", check=False).stdout.strip()
    if which:
        return [which]
    local = os.path.join(ROOT, "mtkclient", "mtk.py")
    if os.path.isfile(local):
        return [sys.executable, local]
    die("needs mtkclient (https://github.com/bkerler/mtkclient): set MTKCLIENT to its mtk.py")


def stock_complete():
    """the stock backup's files and checksums, when it's whole"""
    marker = os.path.join(STOCK, "COMPLETE")
    if not os.path.isfile(marker):
        return None
    sums = {}
    for line in open(os.path.join(STOCK, "SHA256SUMS")).read().splitlines():
        if line.strip():
            h, f = line.split(None, 1)
            sums[f.strip()] = h
    return sums


def step_stock(b, shell):
    if os.environ.get("POSIDIAN_NO_STOCK_BACKUP") == "1":
        say("stock: skipped (POSIDIAN_NO_STOCK_BACKUP=1)")
        return
    if stock_complete():
        say(f"stock: the phone's partitions are already backed up in {STOCK}; skipped")
        return
    if shell.find():
        die("stock is for a phone not yet written to: it's already running our boot image "
            "(a backup taken now would be of our boot, not Android's)")
    if " " in STOCK:
        die(f"mtkclient splits its commands on spaces: move this folder to a path without one ({STOCK})")
    say(f"backing up every partition as it is, before anything is written, to {STOCK}")
    os.makedirs(STOCK, exist_ok=True)
    print("Power the phone off. Then hold Volume Up and Volume Down together and plug the USB")
    print("cable in, keeping them held until the computer starts reading (boot ROM mode).")
    print("This reads about 6 GB and takes several minutes; leave the cable in.")
    mtk = mtk_cmd()
    skip = ",".join(STOCK_SKIP)
    cmds = (f"gpt {STOCK};rl {STOCK} --skip {skip};"
            f"rf {os.path.join(STOCK, 'lu0.bin')} --parttype lu0;rf {os.path.join(STOCK, 'lu1.bin')} --parttype lu1")
    r = subprocess.run(mtk + ["multi", cmds])
    if r.returncode:
        die("mtkclient stopped; run the stock step again (it starts over)")
    subprocess.run(mtk + ["reset"], capture_output=True)
    names = sorted(f for f in os.listdir(STOCK) if f not in ("SHA256SUMS", "COMPLETE") and not f.startswith("."))
    need = ["boot.bin", "lu0.bin", "lu1.bin", "nvram.bin", "nvdata.bin", "proinfo.bin", "super.bin"]
    missing = [n for n in need if n not in names or os.path.getsize(os.path.join(STOCK, n)) == 0]
    if missing:
        die(f"the stock backup lacks {', '.join(missing)}; run the stock step again")
    if os.path.getsize(os.path.join(STOCK, "boot.bin")) != 32 << 20:
        die("the stock backup's boot.bin isn't the boot partition's 32 MiB")
    with open(os.path.join(STOCK, "SHA256SUMS"), "w") as f:
        for n in names:
            f.write(f"{sha256(os.path.join(STOCK, n))}  {n}\n")
    with open(os.path.join(STOCK, "COMPLETE"), "w") as f:
        f.write(f"{datetime.datetime.now().isoformat(timespec='seconds')}  {len(names)} files\n")
    total = sum(os.path.getsize(os.path.join(STOCK, n)) for n in names)
    print(f"{len(names)} files, {total >> 20} MiB, checksums in {STOCK}/SHA256SUMS.")
    print(f"Keep {STOCK} private: it holds this phone's IMEI, calibration and keys.")
    print("Now put the phone in fastboot (Volume Up + Power from off, then Fastboot).")


def step_check(b, shell):
    say("checking the computer and the bundle")
    for tool in ("fastboot",):
        if not run("which", tool, check=False).stdout.strip():
            die(f"{tool} isn't installed")
    if not os.path.exists(GPT_TOOL):
        die(f"{GPT_TOOL} missing")
    b.verify()
    print(f"bundle: image {b.name}, checksums match")
    if shell.find():
        print("the phone is already running our ramdisk or pOSidian (USB serial port found)")
        return
    out = run("fastboot", "devices", check=False).stdout
    if not out.strip():
        die("no phone in fastboot: from Android, `adb reboot bootloader` (docs/install.md)")
    r = run("fastboot", "getvar", "unlocked", check=False)
    if "unlocked: yes" not in r.stdout + r.stderr:
        die("the bootloader is locked: unlock it first (docs/install.md, \"Unlock\")")
    print("phone in fastboot, unlocked")


def step_boot(b, shell):
    if shell.find():
        say("boot: the phone already runs our boot image; skipped")
        return
    if not stock_complete() and os.environ.get("POSIDIAN_NO_STOCK_BACKUP") != "1":
        die(f"no stock backup in {STOCK}: run the stock step first (it reads the phone before "
            "anything is written; POSIDIAN_NO_STOCK_BACKUP=1 goes without)")
    say("flashing boot.img")
    with open(b.boot, "rb") as f:
        f.seek(-64, 2)
        if f.read(4) != b"AVBf":
            die("boot.img has no AVB footer at its end: the bootloader would loop on it")
    confirm("This replaces Android's boot partition (Android won't start until you flash its own "
            "boot.img back).", "FLASH")
    run("fastboot", "flash", "boot", b.boot)
    run("fastboot", "reboot")
    print("waiting for the phone's USB serial port (up to 90 s)...")
    if not shell.find(wait=90):
        die("the phone didn't come up on USB; see docs/install.md, \"If it doesn't come up\"")
    time.sleep(3)
    print(f"phone up: {shell.port}")


def step_backup(b, shell):
    stamp = datetime.date.today().strftime("%Y%m%d")
    out = os.path.join(ROOT, "backups", f"phone-{stamp}")
    os.makedirs(out, exist_ok=True)
    say(f"backing up this phone's own partitions to {out}")
    dev, blocks = disk(shell)
    shell.sh("mkdir -p /tmp/bk")
    for name in OWN_PARTS:
        p = part(shell, name)
        if not p:
            print(f"  {name}: not on this phone, skipped")
            continue
        dst = os.path.join(out, f"{name}.bin")
        if os.path.exists(dst):
            print(f"  {name}: already backed up")
            continue
        shell.sh(f"dd if={p} of=/tmp/bk/{name}.bin bs=1M 2>/dev/null", timeout=120)
        pull(shell, f"/tmp/bk/{name}.bin", dst)
        shell.sh(f"rm -f /tmp/bk/{name}.bin")
        print(f"  {name}: {os.path.getsize(dst)} bytes")
    for which, args in (("head", "count=6"), ("tail", f"skip={blocks - 16} count=16")):
        dst = os.path.join(out, f"gpt_{which}.bin")
        if not os.path.exists(dst):
            shell.sh(f"dd if={dev} of=/tmp/bk/gpt_{which}.bin bs=4096 {args} 2>/dev/null")
            pull(shell, f"/tmp/bk/gpt_{which}.bin", dst)
    print("  the partition table: gpt_head.bin, gpt_tail.bin")
    print(f"Keep {out} private: it holds this phone's IMEI, calibration and keys.")
    return out


def step_partition(b, shell):
    if part(shell, "linux"):
        say("partition: there's already a linux partition; skipped")
        return
    if not in_rescue(shell):
        die("partition needs the ramdisk's rescue shell (nothing mounted from the UFS)")
    say(f"adding a {LINUX_GIB} GiB linux partition")
    dev, blocks = disk(shell)
    bk = step_backup(b, shell)
    with tempfile.TemporaryDirectory() as t:
        nh, nt = os.path.join(t, "gpt_head.new"), os.path.join(t, "gpt_tail.new")
        r = run(sys.executable, GPT_TOOL, "split", os.path.join(bk, "gpt_head.bin"),
                os.path.join(bk, "gpt_tail.bin"), nh, nt, str(LINUX_GIB))
        print(r.stdout)
        confirm(f"This shrinks Android's userdata by {LINUX_GIB} GiB and adds the linux partition. "
                "Android's data is lost (unlocking erased it already); Android itself stays, and "
                "needs its data formatted before it boots again.", "PARTITION")
        push(shell, nh, "/tmp/gpt_head.new")
        push(shell, nt, "/tmp/gpt_tail.new")
    shell.sh(f"dd if=/tmp/gpt_head.new of={dev} bs=4096 count=6 conv=notrunc,fsync 2>/dev/null")
    shell.sh(f"dd if=/tmp/gpt_tail.new of={dev} bs=4096 seek={blocks - 16} count=16 conv=notrunc,fsync 2>/dev/null")
    # read back what was written
    for which, args in (("head", "count=6"), ("tail", f"skip={blocks - 16} count=16")):
        a = shell.sh(f"sha256sum /tmp/gpt_{which}.new").split()[0]
        c = shell.sh(f"dd if={dev} bs=4096 {args} 2>/dev/null | sha256sum").split()[0]
        if a != c:
            die(f"the {which} of the partition table reads back different; "
                f"restore it from {bk} (docs/install.md, \"Undo\")")
    shell.sh(f"blockdev --rereadpt {dev} || partprobe {dev}; sleep 2")
    p = part(shell, "linux")
    if not p:
        die("the kernel doesn't see the linux partition yet; restart the phone and run partition again")
    push(shell, b.mkfs, "/tmp/mkfs.ext4")
    shell.sh("chmod 755 /tmp/mkfs.ext4")
    # orphan_file and metadata_csum_seed off: the 4.14 kernel couldn't mount it read-write
    shell.sh(f"/tmp/mkfs.ext4 -q -F -t ext4 -L titanroot -O ^orphan_file,^metadata_csum_seed {p}",
             timeout=300)
    print(f"{p}: ext4, label titanroot")


def step_image(b, shell):
    p = part(shell, "linux")
    if not p:
        die("no linux partition: run the partition step first")
    if not in_rescue(shell):
        die("image is for a new phone, from the rescue shell; a running pOSidian updates itself")
    say(f"copying the system image {b.name} ({os.path.getsize(b.image) >> 20} MiB)")
    shell.sh(f"mkdir -p /mnt/root && mount -t ext4 {p} /mnt/root")
    try:
        t = "/mnt/root/titan"
        cur, _ = shell.sh(f"cat {t}/current 2>/dev/null", check=False)
        if cur == b.name and shell.sh(f"[ -f {t}/images/{b.name}.erofs ] && echo y || echo n") == "y":
            print("already there")
            return
        shell.sh(f"mkdir -p {t}/images {t}/state")
        push(shell, b.image, f"{t}/images/{b.name}.erofs", timeout=1800)
        shell.sh(f"echo {b.name} > {t}/current && rm -f {t}/boot-tries && sync")
        print(f"current image: {b.name}")
    finally:
        shell.sh("umount /mnt/root", check=False)


def step_reboot(b, shell):
    if not in_rescue(shell):
        say("reboot: pOSidian is already running; skipped")
        return
    say("restarting into pOSidian")
    shell.sh("sync")
    # sent without waiting for an answer: the reboot ends the shell before it could give one
    with shell.serial.Serial(shell.port, 115200, timeout=0.5) as s:
        s.write(b"(sleep 1; reboot -f) >/dev/null 2>&1 &\n")
    print("The first boot takes about a minute; the setup starts on the screen.")


def gpt_entries(head, tail):
    """titan_gpt.py's table of a partition table: {name: (first, last)}"""
    out = run(sys.executable, GPT_TOOL, "show", head, tail).stdout
    ent = {}
    for line in out.splitlines():
        f = line.split()
        if len(f) >= 4 and f[0].isdigit() and f[2].isdigit() and f[3].isdigit():
            ent[f[1]] = (int(f[2]), int(f[3]))
    return ent


def step_uninstall(b, shell):
    sums = stock_complete()
    if not sums:
        die(f"no stock backup in {STOCK}: Android's boot isn't there to put back")
    boot = os.path.join(STOCK, "boot.bin")
    if sha256(boot) != sums.get("boot.bin"):
        die("the stock backup's boot.bin no longer matches its checksum")
    # the partition table as it was before the partition step (backups/phone-DATE/, the newest
    # with no linux partition)
    tables = sorted(glob.glob(os.path.join(ROOT, "backups", "phone-*", "gpt_head.bin")), reverse=True)
    orig = None
    for h in tables:
        t = os.path.join(os.path.dirname(h), "gpt_tail.bin")
        if os.path.isfile(t) and "linux" not in gpt_entries(h, t):
            orig = (h, t)
            break
    if not orig:
        die("no partition table from before the install in backups/phone-*/")
    confirm("This puts Android back: the partition table as it was (pOSidian's linux partition "
            "and everything on it are gone), Android's own boot, and Android's data erased.", "ANDROID")
    if not shell.find():
        if "fastboot" not in run("fastboot", "devices", check=False).stdout:
            die("put the phone in fastboot first (Volume Up + Power from off, then Fastboot)")
        say("booting the rescue image")
        run("fastboot", "flash", "boot", b.rescue)
        run("fastboot", "reboot")
        if not shell.find(wait=90):
            die("the rescue image didn't come up on USB")
    if not in_rescue(shell):
        die("the phone runs pOSidian: put it in fastboot first (Volume Up + Power from off)")
    say("checking the partition table against the phone's")
    dev, blocks = disk(shell)
    with tempfile.TemporaryDirectory() as t:
        ch, ct = os.path.join(t, "h"), os.path.join(t, "t")
        shell.sh(f"dd if={dev} of=/tmp/cur_h bs=4096 count=6 2>/dev/null; "
                 f"dd if={dev} of=/tmp/cur_t bs=4096 skip={blocks - 16} count=16 2>/dev/null")
        pull(shell, "/tmp/cur_h", ch)
        pull(shell, "/tmp/cur_t", ct)
        cur, old = gpt_entries(ch, ct), gpt_entries(*orig)
    # the same table but for userdata's end and the linux partition after it
    if {k: v for k, v in cur.items() if k not in ("userdata", "linux")} != \
            {k: v for k, v in old.items() if k != "userdata"} or cur.get("userdata", (0,))[0] != old["userdata"][0]:
        die("the phone's partition table isn't the backed-up one plus pOSidian's partition: not writing it")
    say("putting the partition table back")
    push(shell, orig[0], "/tmp/gpt_head.orig")
    push(shell, orig[1], "/tmp/gpt_tail.orig")
    shell.sh(f"dd if=/tmp/gpt_head.orig of={dev} bs=4096 count=6 conv=notrunc,fsync 2>/dev/null")
    shell.sh(f"dd if=/tmp/gpt_tail.orig of={dev} bs=4096 seek={blocks - 16} count=16 conv=notrunc,fsync 2>/dev/null")
    for f, a in (("/tmp/gpt_head.orig", "count=6"), ("/tmp/gpt_tail.orig", f"skip={blocks - 16} count=16")):
        if shell.sh(f"sha256sum {f} | cut -c1-64") != shell.sh(f"dd if={dev} bs=4096 {a} 2>/dev/null | sha256sum | cut -c1-64"):
            die(f"the partition table reads back different: write {orig[0]} and its tail again from the rescue shell")
    say("Android's boot, and its data erased")
    shell.sh("sync")
    with shell.serial.Serial(shell.port, 115200, timeout=0.5) as s:
        s.write(b"(sleep 1; reboot-bootloader) >/dev/null 2>&1 &\n")
    end = time.time() + 90
    while "fastboot" not in run("fastboot", "devices", check=False).stdout:
        if time.time() > end:
            die("the phone didn't come back in fastboot; flash backups/stock/boot.bin by hand")
        time.sleep(2)
    run("fastboot", "flash", "boot", boot)
    for part in ("userdata", "metadata"):
        run("fastboot", "erase", part, check=False)
    run("fastboot", "reboot")
    print("Android starts and sets itself up as new (its first boot takes a few minutes).")


def main():
    args = sys.argv[1:]
    if not args or args[0] in ("-h", "--help"):
        print(__doc__)
        return
    b = Bundle(args[0])
    steps = args[1:] or STEPS
    for s in steps:
        if s not in STEPS + ["uninstall"]:
            die(f"no step {s!r} (steps: {' '.join(STEPS)})")
    try:
        shell = Shell()
    except ImportError:
        die("needs pyserial: python3 -m pip install pyserial")
    for s in STEPS + ["uninstall"]:
        if s in steps:
            globals()[f"step_{s}"](b, shell)
    say("done")


if __name__ == "__main__":
    main()
