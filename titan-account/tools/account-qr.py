#!/usr/bin/env python3
"""account-qr: an account for the Titan Pocket's Accounts app as a QR code, as `qrencode -t
ansiutf8 < wg0.conf` hands a WireGuard tunnel to a phone. Scan it in Accounts (Add account, Scan QR
code) or the Camera app (Add account on its chip); the account opens in its form to look over, and
Save signs in first.

    account-qr.py fastmail me@example.com            asks for the app password, shows the code
    account-qr.py icloud me@icloud.com --png code.png
    account-qr.py imap me@example.org --incoming mail.example.org:993:tls \\
        --smtp mail.example.org:587:starttls --dav https://dav.example.org/ --services mail,calendar
    account-qr.py caldav --dav https://cloud.example.com/remote.php/dav --dav-user me
    account-qr.py --text 'titan-account:{...}'       a code you wrote yourself

The code holds the password: show it only to your phone, and clear the screen after (it asks).
No other packages are needed: the QR encoder is below (byte mode, error correction M, after
Project Nayuki's QR Code generator, MIT).

Format (titan-account's qr.rs): "titan-account:" and JSON, {"v":1,"kind":...,"email":...,
"password":...}, with "incoming"/"smtp" {"host","port","security","user"}, "dav" {"url","user"},
"services" [...], "name". Whatever is left out is filled in as Add account would for that kind.
"""
import argparse
import getpass
import json
import struct
import sys
import zlib

# ---- the QR encoder ----

ECC_PER_BLOCK = {  # error correction codewords per block, by version (index 0 unused)
    "L": [-1, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30, 22, 24, 28, 30, 28, 28, 28, 28, 30, 30, 26, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30],
    "M": [-1, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28],
}
NUM_BLOCKS = {
    "L": [-1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4, 6, 6, 6, 6, 7, 8, 8, 9, 9, 10, 12, 12, 12, 13, 14, 15, 16, 17, 18, 19, 19, 20, 21, 22, 24, 25],
    "M": [-1, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21, 23, 25, 26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49],
}
FORMAT_BITS = {"L": 1, "M": 0}


def raw_modules(ver):
    r = (16 * ver + 128) * ver + 64
    if ver >= 2:
        n = ver // 7 + 2
        r -= (25 * n - 10) * n - 55
        if ver >= 7:
            r -= 36
    return r


def data_codewords(ver, ecl):
    return raw_modules(ver) // 8 - ECC_PER_BLOCK[ecl][ver] * NUM_BLOCKS[ecl][ver]


def gf_mul(x, y):
    z = 0
    for i in range(7, -1, -1):
        z = (z << 1) ^ ((z >> 7) * 0x11D)
        z ^= ((y >> i) & 1) * x
    return z & 0xFF


def rs_divisor(degree):
    r = [0] * (degree - 1) + [1]
    root = 1
    for _ in range(degree):
        for j in range(degree):
            r[j] = gf_mul(r[j], root)
            if j + 1 < degree:
                r[j] ^= r[j + 1]
        root = gf_mul(root, 0x02)
    return r


def rs_remainder(data, divisor):
    r = [0] * len(divisor)
    for b in data:
        f = b ^ r.pop(0)
        r.append(0)
        for i, c in enumerate(divisor):
            r[i] ^= gf_mul(c, f)
    return r


def alignment_positions(ver):
    if ver == 1:
        return []
    n = ver // 7 + 2
    step = (ver * 8 + n * 3 + 5) // (n * 4 - 4) * 2
    size = ver * 4 + 17
    pos = [6]
    p = size - 7
    for _ in range(n - 1):
        pos.insert(1, p)
        p -= step
    return pos


def encode(data: bytes, ecl="M"):
    """a list of rows of booleans (True: dark)"""
    for ver in range(1, 41):
        cc_bits = 8 if ver < 10 else 16
        if 4 + cc_bits + len(data) * 8 <= data_codewords(ver, ecl) * 8:
            break
    else:
        raise ValueError("too much for a QR code")
    bits = []

    def put(v, n):
        bits.extend((v >> i) & 1 for i in range(n - 1, -1, -1))

    put(0b0100, 4)
    put(len(data), cc_bits)
    for b in data:
        put(b, 8)
    cap = data_codewords(ver, ecl) * 8
    put(0, min(4, cap - len(bits)))
    put(0, (-len(bits)) % 8)
    pad = 0xEC
    while len(bits) < cap:
        put(pad, 8)
        pad ^= 0xEC ^ 0x11
    words = [int("".join(map(str, bits[i:i + 8])), 2) for i in range(0, len(bits), 8)]

    # blocks and their error correction, interleaved
    nblocks, eccl = NUM_BLOCKS[ecl][ver], ECC_PER_BLOCK[ecl][ver]
    raw = raw_modules(ver) // 8
    nshort = nblocks - raw % nblocks
    short_len = raw // nblocks
    div = rs_divisor(eccl)
    blocks, k = [], 0
    for i in range(nblocks):
        dat = words[k:k + short_len - eccl + (0 if i < nshort else 1)]
        k += len(dat)
        ecc = rs_remainder(dat, div)
        if i < nshort:
            dat = dat + [None]
        blocks.append(dat + ecc)
    final = [b[i] for i in range(len(blocks[0])) for b in blocks if b[i] is not None]

    size = ver * 4 + 17
    mods = [[False] * size for _ in range(size)]
    func = [[False] * size for _ in range(size)]

    def setf(x, y, dark):
        mods[y][x] = dark
        func[y][x] = True

    for i in range(size):  # timing
        setf(6, i, i % 2 == 0)
        setf(i, 6, i % 2 == 0)
    for cx, cy in ((3, 3), (size - 4, 3), (3, size - 4)):  # finders and separators
        for dy in range(-4, 5):
            for dx in range(-4, 5):
                x, y = cx + dx, cy + dy
                if 0 <= x < size and 0 <= y < size:
                    d = max(abs(dx), abs(dy))
                    setf(x, y, d not in (2, 4))
    al = alignment_positions(ver)
    for i, a in enumerate(al):
        for j, b in enumerate(al):
            if (i == 0 and j == 0) or (i == 0 and j == len(al) - 1) or (i == len(al) - 1 and j == 0):
                continue
            for dy in range(-2, 3):
                for dx in range(-2, 3):
                    setf(a + dx, b + dy, max(abs(dx), abs(dy)) != 1)

    def draw_format(mask):
        d = FORMAT_BITS[ecl] << 3 | mask
        r = d
        for _ in range(10):
            r = (r << 1) ^ ((r >> 9) * 0x537)
        b = (d << 10 | r) ^ 0x5412
        bit = lambda i: (b >> i) & 1 == 1
        for i in range(6):
            setf(8, i, bit(i))
        setf(8, 7, bit(6))
        setf(8, 8, bit(7))
        setf(7, 8, bit(8))
        for i in range(9, 15):
            setf(14 - i, 8, bit(i))
        for i in range(8):
            setf(size - 1 - i, 8, bit(i))
        for i in range(8, 15):
            setf(8, size - 15 + i, bit(i))
        setf(8, size - 8, True)

    draw_format(0)  # reserves the format areas
    if ver >= 7:
        r = ver
        for _ in range(12):
            r = (r << 1) ^ ((r >> 11) * 0x1F25)
        b = ver << 12 | r
        for i in range(18):
            dark = (b >> i) & 1 == 1
            a, c = size - 11 + i % 3, i // 3
            setf(a, c, dark)
            setf(c, a, dark)

    # the codewords, zigzag up and down in column pairs from the right
    i = 0
    right = size - 1
    while right >= 1:
        if right == 6:
            right = 5
        for vert in range(size):
            for j in range(2):
                x = right - j
                upward = ((right + 1) & 2) == 0
                y = size - 1 - vert if upward else vert
                if not func[y][x] and i < len(final) * 8:
                    mods[y][x] = (final[i >> 3] >> (7 - (i & 7))) & 1 == 1
                    i += 1
        right -= 2

    masks = [
        lambda x, y: (x + y) % 2 == 0, lambda x, y: y % 2 == 0, lambda x, y: x % 3 == 0, lambda x, y: (x + y) % 3 == 0,
        lambda x, y: (x // 3 + y // 2) % 2 == 0, lambda x, y: x * y % 2 + x * y % 3 == 0,
        lambda x, y: (x * y % 2 + x * y % 3) % 2 == 0, lambda x, y: ((x + y) % 2 + x * y % 3) % 2 == 0,
    ]

    def apply(m):
        for y in range(size):
            for x in range(size):
                if not func[y][x] and masks[m](x, y):
                    mods[y][x] = not mods[y][x]

    def penalty():
        p = 0
        for lines in (mods, list(zip(*mods))):
            for line in lines:
                run, prev = 0, None
                for v in line:
                    run = run + 1 if v == prev else 1
                    prev = v
                    if run == 5:
                        p += 3
                    elif run > 5:
                        p += 1
                s = "".join("1" if v else "0" for v in line)
                p += 40 * (s.count("10111010000") + s.count("00001011101"))
        for y in range(size - 1):
            for x in range(size - 1):
                c = mods[y][x]
                if c == mods[y][x + 1] == mods[y + 1][x] == mods[y + 1][x + 1]:
                    p += 3
        dark = sum(map(sum, mods))
        total = size * size
        k = (abs(dark * 20 - total * 10) + total - 1) // total - 1
        return p + k * 10

    best, best_p = 0, None
    for m in range(8):
        apply(m)
        draw_format(m)
        pen = penalty()
        if best_p is None or pen < best_p:
            best, best_p = m, pen
        apply(m)  # undo
    apply(best)
    draw_format(best)
    return mods


# ---- showing it ----

def terminal(mods, border=4):
    """two rows of modules a line, as half blocks: dark modules black on white"""
    size = len(mods)
    get = lambda x, y: 0 <= x < size and 0 <= y < size and mods[y][x]
    out = []
    for y in range(-border, size + border, 2):
        line = []
        for x in range(-border, size + border):
            top, bottom = get(x, y), get(x, y + 1)
            line.append(f"\x1b[{30 if top else 97};{40 if bottom else 107}m▀")
        out.append("".join(line) + "\x1b[0m")
    return "\n".join(out)


def png(mods, scale=8, border=4):
    size = (len(mods) + 2 * border) * scale
    rows = []
    for y in range(size):
        my = y // scale - border
        row = bytearray([0])
        for x in range(size):
            mx = x // scale - border
            dark = 0 <= my < len(mods) and 0 <= mx < len(mods) and mods[my][mx]
            row.append(0 if dark else 255)
        rows.append(bytes(row))
    chunk = lambda t, b: struct.pack(">I", len(b)) + t + b + struct.pack(">I", zlib.crc32(t + b) & 0xFFFFFFFF)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 0, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))


# ---- the account ----

def server(spec, flag):
    """host[:port[:security]]"""
    parts = spec.split(":")
    s = {"host": parts[0]}
    if len(parts) > 1 and parts[1]:
        s["port"] = int(parts[1])
    if len(parts) > 2 and parts[2]:
        if parts[2].lower() not in ("tls", "starttls", "none"):
            sys.exit(f"{flag}: security is tls, starttls or none")
        s["security"] = parts[2].lower()
    return s


def main():
    ap = argparse.ArgumentParser(description="An account for the Titan Pocket's Accounts app as a QR code.")
    ap.add_argument("kind", nargs="?", choices=["google", "icloud", "fastmail", "imap", "pop", "caldav"])
    ap.add_argument("email", nargs="?", default="")
    ap.add_argument("--name", help="your name, as people see it on mail")
    ap.add_argument("--password", help="(asked for if not given; avoid: it stays in your shell history)")
    ap.add_argument("--no-password", action="store_true", help="leave it out: typed on the phone")
    ap.add_argument("--incoming", metavar="HOST[:PORT[:SEC]]", help="IMAP or POP3 server")
    ap.add_argument("--incoming-user")
    ap.add_argument("--smtp", metavar="HOST[:PORT[:SEC]]")
    ap.add_argument("--smtp-user")
    ap.add_argument("--dav", metavar="URL", help="CalDAV server")
    ap.add_argument("--dav-user")
    ap.add_argument("--services", help="comma-separated: mail, calendar, notes")
    ap.add_argument("--text", help="encode this text as it is")
    ap.add_argument("--png", metavar="FILE", help="write a PNG instead of showing it")
    ap.add_argument("--ecl", choices=["L", "M"], default="M", help="error correction (M: default)")
    a = ap.parse_args()

    if a.text:
        text = a.text
    else:
        if not a.kind:
            ap.error("the kind of account is needed (or --text)")
        if a.kind not in ("google", "caldav") and "@" not in a.email:
            ap.error("an email address is needed")
        acct = {"v": 1, "kind": a.kind}
        if a.email:
            acct["email"] = a.email
        if a.name:
            acct["name"] = a.name
        if a.incoming:
            acct["incoming"] = server(a.incoming, "--incoming")
        if a.incoming_user:
            acct.setdefault("incoming", {})["user"] = a.incoming_user
        if a.smtp:
            acct["smtp"] = server(a.smtp, "--smtp")
        if a.smtp_user:
            acct.setdefault("smtp", {})["user"] = a.smtp_user
        if a.dav or a.dav_user:
            acct["dav"] = {k: v for k, v in (("url", a.dav), ("user", a.dav_user)) if v}
        if a.services:
            acct["services"] = [s.strip() for s in a.services.split(",") if s.strip()]
        if a.kind != "google" and not a.no_password:
            pw = a.password if a.password is not None else getpass.getpass(
                {"icloud": "App-specific password: ", "fastmail": "App password: "}.get(a.kind, "Password: "))
            if pw:
                acct["password"] = pw
        text = "titan-account:" + json.dumps(acct, separators=(",", ":"), ensure_ascii=False)

    mods = encode(text.encode("utf-8"), a.ecl)
    if a.png:
        with open(a.png, "wb") as f:
            f.write(png(mods))
        print(f"{a.png}: version {(len(mods) - 17) // 4}, {len(text.encode())} bytes", file=sys.stderr)
        if "password" in text:
            print("It holds the password: delete it once it's scanned.", file=sys.stderr)
        return
    print(terminal(mods))
    if "password" in text and sys.stdin.isatty():
        try:
            input("Scan it, then press Enter to clear the screen (it holds the password). ")
        except (EOFError, KeyboardInterrupt):
            pass
        print("\x1b[2J\x1b[3J\x1b[H", end="")


if __name__ == "__main__":
    main()
