import mmap,os,struct
fd=os.open("/dev/mem",os.O_RDONLY|os.O_SYNC); m=mmap.mmap(fd,0x1000,mmap.MAP_SHARED,mmap.PROT_READ,offset=0x11E50000)
r=lambda o: struct.unpack("<I",m[o:o+4])[0]
pwr,c0,c1,c2,c3,c4=(r(o) for o in (0x28,0x2c,0x30,0x34,0x38,0x3c))
post=(c1>>8)&7; txdiv=1<<post
vco=c0*26e6/(1<<24); rate=vco/txdiv
print("PLL_PWR 0x%08x CON0 0x%08x CON1 0x%08x CON2 0x%08x CON3 0x%08x CON4 0x%08x"%(pwr,c0,c1,c2,c3,c4))
print("VCO %.1f MHz, txdiv %d, data rate %.1f Mbps, DSI clock (rate/2) %.1f MHz"%(vco/1e6,txdiv,rate/1e6,rate/2e6))
L1=1575.42
for name,f in (("VCO",vco/1e6),("data rate",rate/1e6),("clock",rate/2e6)):
    for k in range(1,8):
        if abs(k*f-L1)<15: print("  %d x %s %.1f = %.1f MHz (%+.1f from L1)"%(k,name,f,k*f,k*f-L1))
