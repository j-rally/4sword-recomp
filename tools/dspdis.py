"""Minimal GameCube DSP disassembler (control flow, loads/stores, immediates) for debugging.
Usage: python dspdis.py iram.bin START END
"""
import struct, sys

REG = ["ar0","ar1","ar2","ar3","ix0","ix1","ix2","ix3","wr0","wr1","wr2","wr3","st0","st1","st2","st3",
       "ac0.h","ac1.h","config","sr","prod.l","prod.m1","prod.h","prod.m2","ax0.l","ax1.l","ax0.h","ax1.h",
       "ac0.l","ac1.l","ac0.m","ac1.m"]
CC = ["ge","l","g","le","nz","z","nc","c","x8","x9","xA","xB","lnz","lz","o",""]

def dis(m, pc):
    o = m[pc]
    nxt = m[(pc+1) & 0xFFF]
    hi = o >> 12
    if o == 0: return 1, "nop"
    if o == 0x21: return 1, "halt"
    if o & 0xFF00 == 0:
        r = o & 0x1F
        if o & 0xFFFC == 0x0004: return 1, f"dar ar{o&3}"
        if o & 0xFFFC == 0x0008: return 1, f"iar ar{o&3}"
        if o & 0xFFF0 == 0x0010: return 1, f"addarn ar{o&3}, ix{(o>>2)&3}"
        if o & 0xFFE0 == 0x0040: return 1, f"loop ${REG[r]}"
        if o & 0xFFE0 == 0x0060: return 2, f"bloop ${REG[r]}, {nxt:04X}"
        if o & 0xFFE0 == 0x0080: return 2, f"lri ${REG[r]}, #{nxt:04X}"
        if o & 0xFFE0 == 0x00C0: return 2, f"lr ${REG[r]}, @{nxt:04X}"
        if o & 0xFFE0 == 0x00E0: return 2, f"sr @{nxt:04X}, ${REG[r]}"
    if o & 0xFF00 == 0x0200:
        x = o & 0xFF
        d = (o >> 8) & 1
        if x & 0xF0 == 0x90: return 2, f"j{CC[x&15]} {nxt:04X}"
        if x & 0xF0 == 0xB0: return 2, f"call{CC[x&15]} {nxt:04X}"
        if x & 0xF0 == 0xD0: return 1, f"ret{CC[x&15]}"
        if x & 0xF0 == 0xF0: return 1, f"rti{CC[x&15]}"
        names = {0x00:"addi",0x20:"xori",0x40:"andi",0x60:"ori",0x80:"cmpi",0xA0:"andf",0xC0:"andcf"}
        if x & 0xEF in names or (x & 0xE0) in names:
            return 2, f"{names[x & 0xE0]} ac{(o>>8)&1}.m, #{nxt:04X}"
    if o & 0xFE00 == 0x0300 or o & 0xFF00 == 0x0300:
        x = o & 0xFF
        if x & 0xF0 == 0x90: return 2, f"j{CC[x&15]} {nxt:04X}"
        if x & 0xF0 == 0xB0: return 2, f"call{CC[x&15]} {nxt:04X}"
        if x & 0xF0 == 0xD0: return 1, f"ret{CC[x&15]}"
        names = {0x00:"addi",0x20:"xori",0x40:"andi",0x60:"ori",0x80:"cmpi",0xA0:"andf",0xC0:"andcf"}
        if (x & 0xE0) in names: return 2, f"{names[x & 0xE0]} ac1.m, #{nxt:04X}"
    if hi == 0:
        if o & 0xF800 == 0x0800: return 1, f"lris ${REG[0x18 + ((o>>8)&7)]}, #{o&0xFF:02X}"
        if o & 0xFE00 == 0x0400: return 1, f"addis ac{(o>>8)&1}, #{o&0xFF:02X}"
        if o & 0xFE00 == 0x0600: return 1, f"cmpis ac{(o>>8)&1}, #{o&0xFF:02X}"
        return 1, f"?{o:04X}"
    if hi == 1:
        b = (o >> 8) & 0xF
        if b == 0: return 1, f"loopi #{o&0xFF}"
        if b == 1: return 2, f"bloopi #{o&0xFF}, {nxt:04X}"
        if b == 2: return 1, f"sbclr #{o&0xFF}"
        if b == 3: return 1, f"sbset #{o&0xFF}"
        if b == 6: return 2, f"si @FF{o&0xFF:02X}, #{nxt:04X}"
        if b == 7:
            r = (o >> 5) & 7
            c = o & 0xF
            if c == 0xF: return 1, f"callr ${REG[r]}"
            return 1, f"jmpr{CC[c]} ${REG[r]}"
        if b in (8, 9, 0xA, 0xB):
            kind = ["lrr","lrrd","lrri","lrrn"][b-8] if not o & 0x80 else ["srr","srrd","srri","srrn"][b-8]
            s = (o >> 5) & 3; d = o & 0x1F
            return 1, f"{kind} ${REG[d]}, @ar{s}" if not o & 0x80 else f"{kind} @ar{(o>>5)&3}, ${REG[d]}"
        if b >= 0xC: return 1, f"mrr ${REG[(o>>5)&0x1F]}, ${REG[o&0x1F]}"
        return 1, f"?{o:04X}"
    if hi == 2:
        if o & 0x0800 == 0: return 1, f"lrs ${REG[0x18+((o>>8)&7)]}, @cr:{o&0xFF:02X}"
        return 1, f"srs @cr:{o&0xFF:02X}, ${'ac'}{(o>>8)&3}"
    return 1, f"(arith {o:04X})"

def main():
    m = list(struct.unpack(">4096H", open(sys.argv[1], "rb").read()))
    a = int(sys.argv[2], 16); e = int(sys.argv[3], 16)
    while a < e:
        n, t = dis(m, a)
        words = " ".join(f"{m[(a+k)&0xFFF]:04X}" for k in range(n))
        print(f"{a:04X}: {words:<10} {t}")
        a += n

main()
