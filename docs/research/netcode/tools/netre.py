"""Static RE helper for the netcode research (read-only on the exe).

Usage (always python -I, pylib = E:/Gta 6 xbox/re-tools/pylib):
  python -I netre.py <pylib> <exe> dis  name=rva [name=rva ...] [--max N]   whole functions (bounds from .pdata)
  python -I netre.py <pylib> <exe> xref rva [rva ...]                       code that references rva (rip-rel / call / jmp)
  python -I netre.py <pylib> <exe> ptr  rva [rva ...]                       8-byte absolute pointers to rva (vtables, tables)
  python -I netre.py <pylib> <exe> fn   rva [rva ...]                       containing function (from .pdata)
  python -I netre.py <pylib> <exe> str  regex [regex ...]                   ASCII strings (>=5 chars) with RVA
  python -I netre.py <pylib> <exe> q    rva count                           qwords at rva (as rva when inside the image)
The module is also imported by the other scripts in this folder (Exe class).
"""
import bisect, re, struct, sys


class Exe:
    def __init__(self, pylib, path):
        sys.path.insert(0, pylib)
        import capstone, numpy, pefile  # noqa: F401  (pylib copies)
        self.np = numpy
        self.pe = pefile.PE(path, fast_load=True)
        self.data = open(path, "rb").read()
        self.base = self.pe.OPTIONAL_HEADER.ImageBase
        self.secs = [(s.Name.rstrip(b"\0").decode(), s.VirtualAddress, max(s.Misc_VirtualSize, s.SizeOfRawData),
                      s.PointerToRawData, s.SizeOfRawData, s.Characteristics) for s in self.pe.sections]
        self.md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        self._pdata = None

    # ---- addressing
    def rva2off(self, r):
        for _, va, vs, ro, rs, _c in self.secs:
            if va <= r < va + rs:
                return r - va + ro
        return None

    def off2rva(self, o):
        for _, va, vs, ro, rs, _c in self.secs:
            if ro <= o < ro + rs:
                return o - ro + va
        return None

    def sec_of(self, r):
        for n, va, vs, ro, rs, _c in self.secs:
            if va <= r < va + vs:
                return n
        return None

    def u32(self, r): return struct.unpack_from("<I", self.data, self.rva2off(r))[0]
    def u64(self, r): return struct.unpack_from("<Q", self.data, self.rva2off(r))[0]
    def f32(self, r): return struct.unpack_from("<f", self.data, self.rva2off(r))[0]

    def cstr(self, r, n=200):
        o = self.rva2off(r)
        if o is None:
            return None
        e = self.data.find(b"\0", o, o + n)
        return self.data[o:e if e != -1 else o + n].decode("latin1")

    # ---- functions from .pdata (RUNTIME_FUNCTION: begin, end, unwind)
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
        """(begin, end) of the .pdata chunk holding r (a chunk may be a split-off part of a function)."""
        b, e = self.pdata()
        i = bisect.bisect_right(b, r) - 1
        if i >= 0 and b[i] <= r < e[i]:
            return b[i], e[i]
        return None

    def is_func_start(self, r):
        b, _ = self.pdata()
        i = bisect.bisect_left(b, r)
        return i < len(b) and b[i] == r

    # ---- disassembly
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

    def dis_func(self, name, r, maxn=400, names=None):
        names = names or {}
        fb = self.func_bounds(r)
        end = fb[1] if fb and fb[0] == r else r + 0x400
        out = [f"==== {name} @ {r:#x}" + ("" if fb and fb[0] == r else "   (not a .pdata start)")]
        n = 0
        for ins in self.insns(r, end):
            if ins.mnemonic == "int3" and not (fb and fb[0] == r):
                break
            extra = ""
            t = self.rip_target(ins)
            if t is not None:
                extra = f"   ; -> rva {t:#x}"
                if t in names:
                    extra += f" {names[t]}"
            elif ins.mnemonic in ("call", "jmp") or ins.mnemonic.startswith("j"):
                m = re.fullmatch(r"0x([0-9a-f]+)", ins.op_str)
                if m and int(m.group(1), 16) in names:
                    extra = f"   ; {names[int(m.group(1), 16)]}"
            out.append(f"{ins.address:#010x}: {ins.mnemonic:8} {ins.op_str}{extra}")
            n += 1
            if n >= maxn:
                out.append("  ... (truncated)")
                break
        return out

    # ---- references
    def code_secs(self):
        return [s for s in self.secs if s[5] & 0x20000000]

    def xrefs(self, targets):
        """All rel32 fields in code whose (field_end + value) hits a target, classified by the bytes before."""
        np = self.np
        res = {t: [] for t in targets}
        tarr = np.array(sorted(targets), dtype=np.int64)
        for _n, va, _vs, ro, rs, _c in self.code_secs():
            sec = self.data[ro:ro + rs]
            for ph in range(4):
                r = np.frombuffer(sec[ph:ph + (len(sec) - ph) // 4 * 4], dtype=np.int32).astype(np.int64)
                pos = np.arange(len(r), dtype=np.int64) * 4 + ph
                tgt = va + pos + 4 + r
                hit = np.isin(tgt, tarr)
                for p in np.nonzero(hit)[0]:
                    i = int(pos[p]); t = int(tgt[p])
                    pre = sec[max(0, i - 3):i]
                    kind = "call" if pre[-1:] == b"\xe8" else "jmp" if pre[-1:] == b"\xe9" else "riprel"
                    res[t].append((va + i, kind, pre.hex()))
        # rip-relative operands with a trailing immediate (e.g. cmp byte [rip+x], imm8) end after the field:
        # those are found by decoding around each candidate below, so callers should verify with dis.
        return res

    def verify_ref(self, field_rva, target):
        """Decode instructions that may contain the rel32 at field_rva; return the instruction that hits target.
        Prefers the longest decoding (keeps REX/size prefixes), but only up to 4 prefix/opcode/modrm bytes
        before the field so garbage decodings starting far back are not chosen."""
        best = None
        for back in range(1, 8):
            st = field_rva - back
            o = self.rva2off(st)
            for ins in self.md.disasm(self.data[o:o + 16], st):
                if ins.address == st and st < field_rva < st + ins.size and field_rva + 4 <= st + ins.size:
                    t = self.rip_target(ins)
                    if t == target or (ins.mnemonic in ("call", "jmp") and ins.op_str == hex(target)):
                        if best is None or ins.size > best.size:
                            best = ins
                break
        return best

    def ptrs(self, targets):
        res = {t: [] for t in targets}
        for t in targets:
            pat = struct.pack("<Q", self.base + t)
            for n, va, _vs, ro, rs, _c in self.secs:
                sec = self.data[ro:ro + rs]
                i = sec.find(pat)
                while i != -1:
                    res[t].append((va + i, n))
                    i = sec.find(pat, i + 1)
        return res

    def strings(self, regexes, minlen=5):
        rx = re.compile(rb"[\x20-\x7e]{%d,}" % minlen)
        crx = [(p, re.compile(p.encode(), re.I)) for p in regexes]
        res = {p: [] for p, _ in crx}
        for m in rx.finditer(self.data):
            s = m.group()
            for p, c in crx:
                if c.search(s):
                    res[p].append((self.off2rva(m.start()), s.decode()))
        return res


def main(argv):
    pylib, exe, cmd, args = argv[1], argv[2], argv[3], argv[4:]
    maxn = 400
    if "--max" in args:
        i = args.index("--max"); maxn = int(args[i + 1]); args = args[:i] + args[i + 2:]
    X = Exe(pylib, exe)
    if cmd == "dis":
        for spec in args:
            name, r = spec.split("=") if "=" in spec else ("fn", spec)
            print("\n".join(X.dis_func(name, int(r, 16), maxn)))
    elif cmd == "xref":
        ts = [int(a, 16) for a in args]
        for t, hits in X.xrefs(ts).items():
            good = []
            for f, kind, pre in hits:
                ins = X.verify_ref(f, t)
                if ins is not None:
                    fb = X.func_bounds(ins.address)
                    good.append(f"{ins.address:#x} [{ins.mnemonic} {ins.op_str}] in fn {fb[0]:#x}" if fb else f"{ins.address:#x} [{ins.mnemonic} {ins.op_str}]")
            print(f"{t:#x}: {len(good)} refs")
            for g in good[:200]:
                print("  " + g)
    elif cmd == "ptr":
        for t, hits in X.ptrs([int(a, 16) for a in args]).items():
            print(f"{t:#x}: {len(hits)} ptrs " + " ".join(f"{r:#x}({n})" for r, n in hits[:40]))
    elif cmd == "fn":
        for a in args:
            r = int(a, 16); fb = X.func_bounds(r)
            print(f"{r:#x}: " + (f"chunk {fb[0]:#x}..{fb[1]:#x}" if fb else "no .pdata entry"))
    elif cmd == "str":
        for p, hits in X.strings(args).items():
            print(f"## {p}: {len(hits)}")
            for r, s in hits[:200]:
                print(f"  {r:#x} [{X.sec_of(r)}] {s[:160]}")
    elif cmd == "q":
        r, n = int(args[0], 16), int(args[1])
        for k in range(n):
            q = X.u64(r + 8 * k); t = q - X.base
            tag = f"rva {t:#x} ({X.sec_of(t)})" if 0 < t < 0x10000000 else ""
            print(f"{r + 8 * k:#x}: {q:#018x} {tag}")
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main(sys.argv)
