"""Self-check for docs/research/netcode: re-verifies what NOTES.md cites against the exe (and larp.exe).

Checks
  1. exe identity: the SHA-256 quoted in NOTES.md equals the exe's.
  2. every instruction quoted in a ``` block (`0xRVA: mnemonic operands ; comment`) decodes to exactly that
     at that RVA in the exe, and appears in one of disasm/*.txt;
     every `==== name @ 0xRVA` header in a ``` block is a function dumped in disasm/*.txt.
  3. table `| Native | Hash | Handler | Class | Returns / impl |`: the handler embeds its own hash, has that
     STUB/REAL class (tools/classify_natives.py), and returns that constant (STUB) or calls that impl (REAL).
  4. table `| Native | Handler | Impl | Impl arguments |`: the handler calls that impl.
  5. table `| String RVA | Section | String |`: the NUL-terminated string at that RVA, in that section.
  6. table `| Import | IAT slot | Call sites |`: the import thunk at that slot has that name, and every call site
     is `call/jmp qword ptr [rip + X]` with X = the slot.
  7. table `| GUID RVA | GUID | Meaning |`: the 16 bytes at that RVA are that GUID.
  8. table `| Top channel | Hash | Channels | Log calls | Functions |`: recomputed with tools/channels.py logic.
  9. table `| larp.exe string |`: each string occurs in larp.exe (path: --larp, default below).
 10. natives-net.json / natives-motion.json: every entry's handler embeds its hash (same as tools/classify_natives.py).
Usage: python -I docs/research/netcode/tools/check_notes.py [<pylib> <exe>] [--larp <larp.exe>]
       (defaults: the paths below; any working directory)
"""
import hashlib, json, os, re, sys, collections
HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)
from netre import Exe
from classify_natives import classify
import channels as CH

DEFAULT_PYLIB = r"E:/Gta 6 xbox/re-tools/pylib"
DEFAULT_EXE = r"G:/GTA 6 Xbox/GTA 6 Xbox dump/game_scarlett_master.exe"
DEFAULT_LARP = r"G:/GTA 6 Xbox/LarpCity/bin/larp.exe"
ins_re = re.compile(r"^(0x[0-9a-f]{8}):\s+(\S+)\s*(.*?)\s*(?:;.*)?$")


def norm(line):
    m = ins_re.match(line.strip())
    if not m:
        return None
    return (int(m.group(1), 16), m.group(2), re.sub(r"\s+", " ", m.group(3)).strip())


def tables(md, first_header):
    """Rows (list of cells) of every markdown table whose header row starts with first_header."""
    out, lines = [], md.splitlines()
    for i, l in enumerate(lines):
        if l.replace(" ", "").startswith(first_header.replace(" ", "")):
            j = i + 2
            while j < len(lines) and lines[j].startswith("|"):
                out.append([c.strip().strip("`") for c in lines[j].strip().strip("|").split("|")])
                j += 1
    return out


def main():
    a = sys.argv[1:]
    larp = a[a.index("--larp") + 1] if "--larp" in a else DEFAULT_LARP
    if "--larp" in a:
        i = a.index("--larp"); a = a[:i] + a[i + 2:]
    pylib, exe = (a[0], a[1]) if len(a) >= 2 else (DEFAULT_PYLIB, DEFAULT_EXE)
    X = Exe(pylib, exe)
    md = open(os.path.join(ROOT, "NOTES.md"), encoding="utf-8").read()
    bad = collections.Counter()

    def fail(kind, msg):
        bad[kind] += 1
        print(f"  FAIL [{kind}] {msg}")

    # 1. identity
    sha = hashlib.sha256(X.data).hexdigest()
    m = re.search(r"SHA-256 `([0-9a-f]{64})`", md)
    if not m or m.group(1) != sha:
        fail("sha", f"exe sha256 {sha} vs notes {m.group(1) if m else None}")
    print(f"1. exe sha256 {sha[:16]}...: {'ok' if not bad['sha'] else 'MISMATCH'}")

    # 2. quoted instructions
    dumped, headers = set(), set()
    for f in sorted(os.listdir(os.path.join(ROOT, "disasm"))):
        if not f.endswith(".txt"):
            continue
        for line in open(os.path.join(ROOT, "disasm", f), encoding="utf-8").read().splitlines():
            h = re.match(r"^==== .* @ (0x[0-9a-f]+)", line)
            if h:
                headers.add(int(h.group(1), 16))
                continue
            n = norm(line)
            if n:
                dumped.add(n)
    blocks = re.findall(r"```[a-z]*\n(.*?)```", md, re.S)
    quoted = [norm(l) for b in blocks for l in b.splitlines() if norm(l)]
    for q in quoted:
        o = X.rva2off(q[0])
        ins = next(iter(X.md.disasm(X.data[o:o + 16], q[0])), None)
        got = (ins.address, ins.mnemonic, re.sub(r"\s+", " ", ins.op_str).strip()) if ins else None
        if got != q:
            fail("insn", f"{q[0]:#x} quoted '{q[1]} {q[2]}' but exe has '{got[1] + ' ' + got[2] if got else None}'")
        elif q not in dumped:
            fail("insn", f"{q[0]:#x} '{q[1]} {q[2]}' not in disasm/*.txt")
    qheaders = {int(x, 16) for b in blocks for x in re.findall(r"^==== .* @ (0x[0-9a-f]+)", b, re.M)}
    for h in qheaders - headers:
        fail("insn", f"header @ {h:#x} not dumped in disasm/")
    print(f"2. quoted instructions: {len(quoted)}, headers: {len(qheaders)}, failures: {bad['insn']}")

    # 3. native table
    rows = tables(md, "| Native | Hash | Handler | Class | Returns / impl |")
    for name, h, handler, cls, ret in (r[:5] for r in rows):
        c = classify(X, {"name": name, "rva": handler, "hash": h})
        consts = [x for x in c["ret"] if x != "rcx"]
        if not c["hash_ok"]:
            fail("native", f"{name}: handler {handler} does not embed {h}")
        if c["class"] != cls:
            fail("native", f"{name}: class {c['class']} != {cls}")
        if cls == "STUB":
            want = [] if ret in ("-", "—", "nothing") else [ret]
            if consts != want:
                fail("native", f"{name}: returns {consts} != {want}")
        else:
            m2 = re.search(r"impl `?(0x[0-9a-f]+)", ret)
            if not m2 or int(m2.group(1), 16) not in [x for x in c["calls"] if not isinstance(x, str)]:
                fail("native", f"{name}: '{ret}' not among calls {c['calls']}")
    print(f"3. native rows: {len(rows)}, failures: {bad['native']}")

    # 4. impl table
    rows = tables(md, "| Native | Handler | Impl | Impl arguments |")
    for name, handler, impl, _args in (r[:4] for r in rows):
        c = classify(X, {"name": name, "rva": handler, "hash": "0x0"})
        if int(impl, 16) not in [x for x in c["calls"] if not isinstance(x, str)]:
            fail("impl", f"{name}: handler {handler} does not call {impl} (calls {c['calls']})")
    print(f"4. impl rows: {len(rows)}, failures: {bad['impl']}")

    # 5. strings
    rows = tables(md, "| String RVA | Section | String |")
    for r, sec, s in (x[:3] for x in rows):
        got = X.cstr(int(r, 16), 400)
        if got != s or X.sec_of(int(r, 16)) != sec:
            fail("string", f"{r}: exe has {got!r} in {X.sec_of(int(r, 16))}, notes say {s!r} in {sec}")
    print(f"5. strings: {len(rows)}, failures: {bad['string']}")

    # 6. imports
    import pefile
    X.pe.parse_data_directories(directories=[pefile.DIRECTORY_ENTRY["IMAGE_DIRECTORY_ENTRY_IMPORT"]])
    iat = {}
    for e in X.pe.DIRECTORY_ENTRY_IMPORT:
        for imp in e.imports:
            if imp.name:
                iat[imp.address - X.base] = f"{e.dll.decode()}!{imp.name.decode()}"
    rows = tables(md, "| Import | IAT slot | Call sites |")
    nsites = 0
    for name, slot, sites in (x[:3] for x in rows):
        if iat.get(int(slot, 16), "").lower() != name.lower():
            fail("import", f"{slot}: is {iat.get(int(slot, 16))}, notes say {name}")
        for s in re.findall(r"0x[0-9a-f]+", sites):
            nsites += 1
            r = int(s, 16); o = X.rva2off(r)
            ins = next(iter(X.md.disasm(X.data[o:o + 16], r)), None)
            if not ins or ins.mnemonic not in ("call", "jmp") or X.rip_target(ins) != int(slot, 16):
                fail("import", f"{s}: not a call/jmp through {slot}")
    print(f"6. imports: {len(rows)}, call sites: {nsites}, failures: {bad['import']}")

    # 7. GUIDs
    rows = tables(md, "| GUID RVA | GUID | Meaning |")
    for r, g, _m in (x[:3] for x in rows):
        o = X.rva2off(int(r, 16)); b = X.data[o:o + 16]
        d1, d2, d3 = int.from_bytes(b[0:4], "little"), int.from_bytes(b[4:6], "little"), int.from_bytes(b[6:8], "little")
        got = f"{{{d1:08x}-{d2:04x}-{d3:04x}-{b[8:10].hex()}-{b[10:16].hex()}}}"
        if got != g.lower():
            fail("guid", f"{r}: {got} != {g}")
    print(f"7. GUIDs: {len(rows)}, failures: {bad['guid']}")

    # 8. log channels
    rows = tables(md, "| Top channel | Hash | Channels | Log calls | Functions |")
    if rows:
        calls = []
        fns = [0x2675A0, 0x57D1EC0]
        for f, hits in X.xrefs(fns).items():
            for field, kind, _ in hits:
                if kind in ("call", "jmp"):
                    ins = X.verify_ref(field, f)
                    if ins is not None:
                        calls.append(ins.address)
        per = collections.defaultdict(list)
        for s in calls:
            ch, _ = CH.channel_of_call(X, s)
            if ch is not None:
                per[ch].append(s)

        def top(ch):
            seen = set()
            while ch not in seen:
                seen.add(ch)
                rec = CH.record(X, ch)
                if rec is None or rec["parent"] is None or X.sec_of(rec["parent"]) != ".data":
                    return ch
                prec = CH.record(X, rec["parent"])
                if prec is None or prec["parent"] is None:
                    return ch
                ch = rec["parent"]
            return ch
        groups = collections.defaultdict(lambda: [set(), []])
        for ch, ss in per.items():
            t = top(ch); groups[t][0].add(ch); groups[t][1] += ss
        for r in rows:
            if r[0] == "all":   # all log calls: channels resolved, calls found, functions holding them
                got = (len(per), len(calls), len({X.func_bounds(s)[0] for s in calls if X.func_bounds(s)}))
                want = (int(r[2]), int(r[3].replace(",", "")), int(r[4]))
                if got != want:
                    fail("channel", f"all: recomputed {got} != notes {want}")
                continue
            t = int(r[0], 16)
            g = groups.get(t)
            got = (f"{CH.record(X, t)['hash']:#010x}", len(g[0]), len(g[1]),
                   len({X.func_bounds(s)[0] for s in g[1] if X.func_bounds(s)})) if g else None
            want = (r[1].lower(), int(r[2]), int(r[3].replace(",", "")), int(r[4]))
            if got != want:
                fail("channel", f"{r[0]}: recomputed {got} != notes {want}")
    print(f"8. channel rows: {len(rows)}, failures: {bad['channel']}")

    # 9. larp.exe strings
    rows = tables(md, "| larp.exe string |")
    if rows:
        if not os.path.exists(larp):
            fail("larp", f"{larp} not found (pass --larp <path>)")
        else:
            blob = open(larp, "rb").read()
            for (s, *_rest) in rows:
                if s.encode() not in blob:
                    fail("larp", f"{s!r} not in {larp}")
    print(f"9. larp.exe strings: {len(rows)}, failures: {bad['larp']}")

    # 10. native lists
    n = 0
    for lst in ("natives-net.json", "natives-motion.json"):
        for nat in json.load(open(os.path.join(ROOT, lst)))["natives"]:
            n += 1
            if not classify(X, nat)["hash_ok"]:
                fail("list", f"{lst}: {nat['name']} {nat['rva']} does not embed {nat['hash']}")
    print(f"10. listed natives: {n}, failures: {bad['list']}")

    total = sum(bad.values())
    print("RESULT:", "PASS" if total == 0 else f"FAIL ({total})")
    sys.exit(1 if total else 0)


if __name__ == "__main__":
    main()
