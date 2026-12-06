"""dsirate.py PCW|show: set the display PHY PLL's frequency word live (as the
vendor's mipi_clk_change: CON0, then toggle CON1 bit 0, SDM_PCW_CHG)."""
import mmap, os, struct, sys
fd = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
m = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE, offset=0x11E50000)
rd = lambda o: struct.unpack("<I", m[o:o + 4])[0]
def wr(o, v): m[o:o + 4] = struct.pack("<I", v)
def rate():
    c0, c1 = rd(0x2c), rd(0x30); return c0 * 26.0 / (1 << 24) / (1 << ((c1 >> 8) & 7))
if sys.argv[1] != "show":
    wr(0x2c, int(sys.argv[1], 16))
    wr(0x30, rd(0x30) ^ 1)
print("CON0 0x%08x CON1 0x%08x data rate %.1f Mbps" % (rd(0x2c), rd(0x30), rate()))
