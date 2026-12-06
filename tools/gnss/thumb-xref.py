"""xref2.py LIB VADDR...: Thumb PIC references (16/32-bit ldr pc-literal ... add rX, pc) to
virtual addresses; prints the referencing address"""
import struct, sys
d = open(sys.argv[1], "rb").read()
targets = {int(t, 16) for t in sys.argv[2:]}
shoff = struct.unpack_from("<I", d, 0x20)[0]; shentsize, shnum, shstrndx = struct.unpack_from("<HHH", d, 0x2e)
secs = [struct.unpack_from("<IIIIIIIIII", d, shoff + i * shentsize) for i in range(shnum)]
st = secs[shstrndx]; nm = lambda s: d[st[4] + s[0]:d.index(b"\0", st[4] + s[0])].decode()
text = [s for s in secs if nm(s) == ".text"][0]; va0, off0, size = text[3], text[4], text[5]
r16 = lambda va: struct.unpack_from("<H", d, off0 + va - va0)[0]
def r32(va):
    for s in secs:
        if s[3] and s[3] <= va < s[3] + s[5] and s[1] != 8: return struct.unpack_from("<I", d, s[4] + va - s[3])[0]
lastlit = {}; a = va0
while a < va0 + size - 4:
    h = r16(a)
    if (h & 0xf800) == 0x4800:
        lastlit[(h >> 8) & 7] = (a, r32(((a + 4) & ~3) + (h & 0xff) * 4)); a += 2; continue
    if h == 0xf8df:
        h2 = r16(a + 2); lastlit[h2 >> 12] = (a, r32(((a + 4) & ~3) + (h2 & 0xfff))); a += 4; continue
    if (h & 0xff00) == 0x4400 and ((h >> 3) & 0xf) == 15:
        rdn = (h & 7) | ((h >> 4) & 8)
        if rdn in lastlit and lastlit[rdn][1] is not None and a - lastlit[rdn][0] < 400:
            t = (lastlit[rdn][1] + a + 4) & 0xffffffff
            if t in targets: print("ref to 0x%x at 0x%x" % (t, a))
        a += 2; continue
    a += 4 if (h >> 11) in (0x1d, 0x1e, 0x1f) else 2
