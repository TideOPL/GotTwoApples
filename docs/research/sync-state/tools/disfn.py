# Disassemble whole functions (until the first int3 padding after a ret) for a list of name=rva pairs.
import sys, re
sys.path.insert(0, sys.argv[1])
import pefile, capstone
exe = sys.argv[2]
pe = pefile.PE(exe, fast_load=True); data = open(exe, "rb").read()
def rva2off(r):
    for s in pe.sections:
        if s.VirtualAddress <= r < s.VirtualAddress + s.SizeOfRawData: return r - s.VirtualAddress + s.PointerToRawData
md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
maxn = int(sys.argv[3])
for spec in sys.argv[4:]:
    name, r = spec.split("="); r = int(r, 16)
    print(f"==== {name} @ {r:#x}")
    o = rva2off(r); n = 0
    for ins in md.disasm(data[o:o + 0x1000], r):
        extra = ""
        m = re.search(r"rip ([+-]) 0x([0-9a-f]+)", ins.op_str)
        if m:
            t = ins.address + ins.size + (int(m.group(2),16) if m.group(1)=="+" else -int(m.group(2),16))
            extra = f"   ; -> rva {t:#x}"
        if ins.mnemonic == "int3": break
        print(f"{ins.address:#010x}: {ins.mnemonic:8} {ins.op_str}{extra}")
        n += 1
        if n >= maxn: print("  ... (truncated)"); break
