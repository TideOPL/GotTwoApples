"""Dump functions or address ranges of the game exe as text, for docs/research/police/disasm/ (copied from docs/research/traffic/tools).

Usage (from menyoo-dx12-src, with capstone + pefile on the path given first):

    python -I docs/research/police/tools/disfn.py <pylib> <exe> <max_insns> name=0xRVA [name=0xA..0xB] ...

  name=0xRVA        disassemble from RVA until int3 or <max_insns> instructions
  name=0xA..0xB     disassemble the excerpt A <= address < B (A must be an instruction start)

Each block starts with "==== name @ 0xRVA" (function) or "==== name @ 0xA..0xB" (excerpt).
RIP-relative operands get a "; -> rva 0x..." comment. Output goes to stdout.
"""
import re
import sys


def main():
    if len(sys.argv) < 5:
        print(__doc__)
        return 2
    sys.path.insert(0, sys.argv[1])
    import capstone
    import pefile

    exe, maxn = sys.argv[2], int(sys.argv[3], 0)
    pe = pefile.PE(exe, fast_load=True)
    data = open(exe, "rb").read()
    secs = [(s.VirtualAddress, s.SizeOfRawData, s.PointerToRawData) for s in pe.sections]
    md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)

    def off(rva):
        for va, size, raw in secs:
            if va <= rva < va + size:
                return rva - va + raw
        raise SystemExit(f"rva {rva:#x} is outside the file")

    def line(ins):
        text = f"{ins.address:#010x}: {ins.mnemonic:8} {ins.op_str}".rstrip()
        m = re.search(r"rip ([+-]) 0x([0-9a-f]+)", ins.op_str)
        if m:
            d = int(m.group(2), 16)
            t = ins.address + ins.size + (d if m.group(1) == "+" else -d)
            text += f"   ; -> rva {t:#x}"
        return text

    for spec in sys.argv[4:]:
        name, _, where = spec.partition("=")
        if ".." in where:
            a, b = (int(x, 16) for x in where.split(".."))
            print(f"==== {name} @ {a:#x}..{b:#x}")
            o = off(a)
            for ins in md.disasm(data[o:o + (b - a) + 16], a):
                if ins.address >= b:
                    break
                print(line(ins))
        else:
            a = int(where, 16)
            print(f"==== {name} @ {a:#x}")
            o = off(a)
            n = 0
            for ins in md.disasm(data[o:o + 0x8000], a):
                if ins.mnemonic == "int3" or n >= maxn:
                    break
                print(line(ins))
                n += 1
        print()
    return 0


if __name__ == "__main__":
    sys.exit(main())
