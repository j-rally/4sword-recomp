"""Disassemble a GBA multiboot image (loaded at 0x02000000) with Capstone.

Usage:
  python tools/gbadis.py IMAGE arm|thumb START [COUNT]   disassemble COUNT instructions from START
  python tools/gbadis.py IMAGE refs VALUE [VALUE...]      list literal-pool words equal to VALUE
  python tools/gbadis.py IMAGE xref ADDR                  list Thumb/ARM BL and B calls to ADDR
Addresses and values are hex. GBA_BASE=hex sets the load address (default 02000000). Literal loads (ldr rX, [pc, #n]) are annotated with the loaded word.
"""
import struct, sys
from capstone import Cs, CS_ARCH_ARM, CS_MODE_ARM, CS_MODE_THUMB

BASE = int(__import__("os").environ.get("GBA_BASE", "02000000"), 16)
data = open(sys.argv[1], "rb").read()
op = sys.argv[2]


def word(a):
    o = a - BASE
    return struct.unpack_from("<I", data, o)[0] if 0 <= o <= len(data) - 4 else None


def dis(mode, start, count):
    md = Cs(CS_ARCH_ARM, CS_MODE_THUMB if mode == "thumb" else CS_MODE_ARM)
    md.detail = True
    off = start - BASE
    n = 0
    while n < count and off < len(data):
        got = False
        for ins in md.disasm(data[off:], BASE + off):
            note = ""
            if ins.mnemonic.startswith("ldr") and "[pc, #" in ins.op_str:
                imm = int(ins.op_str.split("#")[1].rstrip("]"), 0)
                pc = (ins.address + (4 if mode == "thumb" else 8)) & ~3
                w = word(pc + imm)
                if w is not None:
                    note = f"    ; ={w:08X}"
            print(f"{ins.address:08X}: {ins.bytes.hex():<9} {ins.mnemonic:<8} {ins.op_str}{note}")
            off = ins.address + ins.size - BASE
            n += 1
            got = True
            if n >= count:
                break
        if not got:
            step = 2 if mode == "thumb" else 4
            print(f"{BASE + off:08X}: .word {data[off:off + step].hex()}")
            off += step
            n += 1


if op in ("arm", "thumb"):
    dis(op, int(sys.argv[3], 16), int(sys.argv[4]) if len(sys.argv) > 4 else 40)
elif op == "refs":
    vals = {int(v, 16) for v in sys.argv[3:]}
    for o in range(0, len(data) - 3, 4):
        w = struct.unpack_from("<I", data, o)[0]
        if w in vals:
            print(f"{BASE + o:08X}: {w:08X}")
elif op == "xref":
    target = int(sys.argv[3], 16)
    for o in range(0, len(data) - 3, 2):
        hi, lo = struct.unpack_from("<HH", data, o)
        if hi >> 11 == 0b11110 and lo >> 11 in (0b11111, 0b11101):
            off = ((hi & 0x7FF) << 12) | ((lo & 0x7FF) << 1)
            if off & 0x400000:
                off -= 0x800000
            if BASE + o + 4 + off == target:
                print(f"{BASE + o:08X}: thumb bl")
        if o % 4 == 0:
            w = struct.unpack_from("<I", data, o)[0]
            if (w >> 25) & 7 == 0b101:
                off = (w & 0xFFFFFF) << 2
                if off & 0x2000000:
                    off -= 0x4000000
                if BASE + o + 8 + off == target:
                    print(f"{BASE + o:08X}: arm b{'l' if w & 0x1000000 else ''}")


def lz77(src):
    """GBA BIOS LZ77UnComp (type 0x10)."""
    assert src[0] == 0x10, hex(src[0])
    size = src[1] | src[2] << 8 | src[3] << 16
    out = bytearray()
    i = 4
    while len(out) < size:
        flags = src[i]; i += 1
        for b in range(8):
            if len(out) >= size:
                break
            if flags & (0x80 >> b):
                n = (src[i] >> 4) + 3
                disp = ((src[i] & 0xF) << 8 | src[i + 1]) + 1
                i += 2
                for _ in range(n):
                    out.append(out[-disp])
            else:
                out.append(src[i]); i += 1
    return bytes(out)


if op == "unpack":
    # unpack IMAGE unpack SRC_ADDR OUT
    out = lz77(data[int(sys.argv[3], 16) - BASE:])
    open(sys.argv[4], "wb").write(out)
    print(f"{len(out)} bytes")
