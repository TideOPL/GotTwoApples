"""Static RE helper for the car-input research (read-only on the exe).

Usage (from menyoo-dx12-src; pylib = E:/Gta 6 xbox/re-tools/pylib, which holds pefile/capstone/numpy):
  python -I docs/research/carinput/tools/cre.py dis   name=rva [name=rva ...] [--max N]  whole functions (.pdata bounds)
  python -I docs/research/carinput/tools/cre.py range name=0xA..0xB [...]                 an excerpt A <= addr < B
  python -I docs/research/carinput/tools/cre.py hits  word [word|0xHASH ...]               uses of joaat(word) in code,
                                                                                        decoded and classified
  python -I docs/research/carinput/tools/cre.py xref  rva [rva ...]                        direct calls/jmps/rip-rel refs
  python -I docs/research/carinput/tools/cre.py calls rva [rva ...]                        direct calls made by a function
  python -I docs/research/carinput/tools/cre.py ptr   rva [rva ...]                        8-byte pointers to rva (vtables)
  python -I docs/research/carinput/tools/cre.py fn    rva [rva ...]                        containing .pdata function
  python -I docs/research/carinput/tools/cre.py q     rva count                            qwords at rva
Options: --exe PATH, --pylib DIR (defaults below). The Exe class is imported by check_notes.py.
"""
import bisect
import re
import struct
import sys

DEFAULT_EXE = "G:/GTA 6 Xbox/GTA 6 Xbox dump/game_scarlett_master.exe"
DEFAULT_PYLIB = "E:/Gta 6 xbox/re-tools/pylib"


def joaat(s):
    h = 0
    for c in s.lower().encode():
        h = (h + c) & 0xFFFFFFFF
        h = (h + (h << 10)) & 0xFFFFFFFF
        h ^= h >> 6
    h = (h + (h << 3)) & 0xFFFFFFFF
    h ^= h >> 11
    return (h + (h << 15)) & 0xFFFFFFFF


class Exe:
    def __init__(self, path=DEFAULT_EXE, pylib=DEFAULT_PYLIB):
        if pylib not in sys.path:
            sys.path.insert(0, pylib)
        import capstone  # noqa: E402
        import numpy  # noqa: E402
        import pefile  # noqa: E402
        self.np = numpy
        self.pe = pefile.PE(path, fast_load=True)
        self.path = path
        self.data = open(path, "rb").read()
        self.base = self.pe.OPTIONAL_HEADER.ImageBase
        self.secs = [(s.Name.rstrip(b"\0").decode(), s.VirtualAddress, max(s.Misc_VirtualSize, s.SizeOfRawData),
                      s.PointerToRawData, s.SizeOfRawData, s.Characteristics) for s in self.pe.sections]
        self.md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        self._pdata = None

    # ---- addressing
    def rva2off(self, r):
        for _, va, _vs, ro, rs, _c in self.secs:
            if va <= r < va + rs:
                return r - va + ro
        return None

    def off2rva(self, o):
        for _, va, _vs, ro, rs, _c in self.secs:
            if ro <= o < ro + rs:
                return o - ro + va
        return None

    def sec_of(self, r):
        for n, va, vs, _ro, _rs, _c in self.secs:
            if va <= r < va + vs:
                return n
        return None

    def u32(self, r): return struct.unpack_from("<I", self.data, self.rva2off(r))[0]
    def u64(self, r): return struct.unpack_from("<Q", self.data, self.rva2off(r))[0]
    def f32(self, r): return struct.unpack_from("<f", self.data, self.rva2off(r))[0]

    # ---- functions (.pdata RUNTIME_FUNCTION entries)
    def pdata(self):
        if self._pdata is None:
            sec = [s for s in self.secs if s[0] == ".pdata"][0]
            raw = self.data[sec[3]:sec[3] + sec[4]]
            arr = self.np.frombuffer(raw[:len(raw) // 12 * 12], dtype=self.np.uint32).reshape(-1, 3)
            arr = arr[arr[:, 0] != 0]
            order = arr[:, 0].argsort()
            self._pdata = (arr[order, 0].tolist(), arr[order, 1].tolist())
        return self._pdata

    def func_bounds(self, r):
        b, e = self.pdata()
        i = bisect.bisect_right(b, r) - 1
        if i >= 0 and b[i] <= r < e[i]:
            return b[i], e[i]
        return None

    # ---- disassembly
    def insn(self, rva):
        o = self.rva2off(rva)
        if o is None:
            return None
        return next(self.md.disasm(self.data[o:o + 16], rva), None)

    def insns(self, start, end):
        o = self.rva2off(start)
        return list(self.md.disasm(self.data[o:o + (end - start)], start))

    @staticmethod
    def rip_target(ins):
        m = re.search(r"rip ([+-]) 0x([0-9a-f]+)", ins.op_str)
        if not m:
            return None
        d = int(m.group(2), 16)
        return ins.address + ins.size + (d if m.group(1) == "+" else -d)

    def fmt(self, ins):
        text = f"{ins.address:#010x}: {ins.mnemonic:8} {ins.op_str}".rstrip()
        t = self.rip_target(ins)
        if t is not None:
            text += f"   ; -> rva {t:#x}"
        return text

    def func_insns(self, r, maxn=2000):
        fb = self.func_bounds(r)
        end = fb[1] if fb and fb[0] == r else r + 0x600
        out = []
        for ins in self.insns(r, end):
            if ins.mnemonic == "int3" and not (fb and fb[0] == r):
                break
            out.append(ins)
            if len(out) >= maxn:
                break
        return out, bool(fb and fb[0] == r)

    def dis_func(self, name, r, maxn=600):
        ins, whole = self.func_insns(r, maxn)
        out = [f"==== {name} @ {r:#x}" + ("" if whole else "   (not a .pdata start)")]
        out += [self.fmt(i) for i in ins]
        if len(ins) >= maxn:
            out.append("  ... (truncated)")
        return out

    def dis_range(self, name, a, b):
        out = [f"==== {name} @ {a:#x}..{b:#x}"]
        o = self.rva2off(a)
        for ins in self.md.disasm(self.data[o:o + (b - a) + 16], a):
            if ins.address >= b:
                break
            out.append(self.fmt(ins))
        return out

    def calls_of(self, r):
        ins, _ = self.func_insns(r)
        res = []
        for i in ins:
            if i.mnemonic in ("call", "jmp") and re.fullmatch(r"0x[0-9a-f]+", i.op_str):
                t = int(i.op_str, 16)
                fb = self.func_bounds(r)
                if i.mnemonic == "jmp" and fb and fb[0] <= t < fb[1]:
                    continue
                res.append((i.address, i.mnemonic, t))
        return res

    # ---- constants in code
    def const_hits(self, value):
        """Every place in code sections where the 4 bytes of value occur, decoded: (insn, kind) with kind
        'key64' (movabs imm64 whose high dword is value: a property key), 'imm32' (the value as an immediate)
        or 'raw' (bytes only, no instruction found that holds them)."""
        pat = struct.pack("<I", value)
        res = []
        for n, va, _vs, ro, rs, c in self.secs:
            if not c & 0x20000000:
                continue
            sec = self.data[ro:ro + rs]
            i = sec.find(pat)
            while i != -1:
                field = va + i
                best = None
                for back in range(1, 11):
                    st = field - back
                    ins = self.insn(st)
                    if ins and ins.address == st and st < field and field + 4 <= st + ins.size:
                        if best is None or ins.size > best.size:
                            best = ins
                kind = "raw"
                if best is not None:
                    if best.mnemonic == "movabs" and f"{value:#x}00000000" in best.op_str:
                        kind = "key64"
                    elif f"{value:#x}" in best.op_str:
                        kind = "imm32"
                    else:
                        best = None
                res.append((field, best, kind))
                i = sec.find(pat, i + 1)
        return res

    # ---- references
    def xrefs(self, targets):
        np = self.np
        res = {t: [] for t in targets}
        tarr = np.array(sorted(targets), dtype=np.int64)
        for _n, va, _vs, ro, rs, c in self.secs:
            if not c & 0x20000000:
                continue
            sec = self.data[ro:ro + rs]
            for ph in range(4):
                r = np.frombuffer(sec[ph:ph + (len(sec) - ph) // 4 * 4], dtype=np.int32).astype(np.int64)
                pos = np.arange(len(r), dtype=np.int64) * 4 + ph
                tgt = va + pos + 4 + r
                for p in np.nonzero(np.isin(tgt, tarr))[0]:
                    field = va + int(pos[p])
                    t = int(tgt[p])
                    ins = self.ref_insn(field, t)
                    if ins is not None:
                        res[t].append(ins)
        return res

    def ref_insn(self, field, target):
        best = None
        for back in range(1, 8):
            st = field - back
            ins = self.insn(st)
            if ins and ins.address == st and st < field and field + 4 <= st + ins.size:
                t = self.rip_target(ins)
                if t == target or (ins.mnemonic in ("call", "jmp") and ins.op_str == hex(target)):
                    if best is None or ins.size > best.size:
                        best = ins
        return best

    def ptrs(self, target):
        pat = struct.pack("<Q", self.base + target)
        out = []
        for n, va, _vs, ro, rs, _c in self.secs:
            sec = self.data[ro:ro + rs]
            i = sec.find(pat)
            while i != -1:
                out.append((va + i, n))
                i = sec.find(pat, i + 1)
        return out


def main(argv):
    args = argv[1:]
    exe, pylib, maxn = DEFAULT_EXE, DEFAULT_PYLIB, 600
    for opt in ("--exe", "--pylib", "--max"):
        if opt in args:
            i = args.index(opt)
            val = args[i + 1]
            args = args[:i] + args[i + 2:]
            if opt == "--exe":
                exe = val
            elif opt == "--pylib":
                pylib = val
            else:
                maxn = int(val)
    if not args:
        raise SystemExit(__doc__)
    cmd, args = args[0], args[1:]
    X = Exe(exe, pylib)
    if cmd == "dis":
        for spec in args:
            name, r = spec.split("=") if "=" in spec else ("fn", spec)
            print("\n".join(X.dis_func(name, int(r, 16), maxn)))
            print()
    elif cmd == "range":
        for spec in args:
            name, rng = spec.split("=")
            a, b = (int(v, 16) for v in rng.split(".."))
            print("\n".join(X.dis_range(name, a, b)))
            print()
    elif cmd == "hits":
        for w in args:
            v = int(w, 16) if w.startswith("0x") else joaat(w)
            hits = X.const_hits(v)
            print(f"## {w} = {v:#010x}: {len(hits)} hits")
            for field, ins, kind in hits:
                fb = X.func_bounds(field)
                fn = f"fn {fb[0]:#x}" if fb else "no fn"
                txt = X.fmt(ins) if ins else f"{field:#010x}: (bytes)"
                print(f"  {kind:6} {fn:14} {txt}")
    elif cmd == "xref":
        ts = [int(a, 16) for a in args]
        for t, hits in X.xrefs(ts).items():
            print(f"{t:#x}: {len(hits)} refs")
            for ins in hits:
                fb = X.func_bounds(ins.address)
                print(f"  {X.fmt(ins)}   in fn {fb[0]:#x}" if fb else f"  {X.fmt(ins)}")
    elif cmd == "calls":
        for a in args:
            r = int(a, 16)
            print(f"## {r:#x}")
            for at, m, t in X.calls_of(r):
                print(f"  {at:#x}: {m} {t:#x}")
    elif cmd == "ptr":
        for a in args:
            t = int(a, 16)
            hits = X.ptrs(t)
            print(f"{t:#x}: {len(hits)} ptrs " + " ".join(f"{r:#x}({n})" for r, n in hits[:40]))
    elif cmd == "fn":
        for a in args:
            r = int(a, 16)
            fb = X.func_bounds(r)
            print(f"{r:#x}: " + (f"{fb[0]:#x}..{fb[1]:#x}" if fb else "no .pdata entry"))
    elif cmd == "q":
        r, n = int(args[0], 16), int(args[1])
        for k in range(n):
            q = X.u64(r + 8 * k)
            t = q - X.base
            tag = f"rva {t:#x} ({X.sec_of(t)})" if 0 < t < 0x10000000 else ""
            print(f"{r + 8 * k:#x}: {q:#018x} {tag}")
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    main(sys.argv)
