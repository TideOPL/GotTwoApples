"""Classify network-flavoured native handlers as STUB or REAL.

For each native in natives-net.json:
  * identity: the handler must contain `movabs rcx, <its own 64-bit hash>` (written when argc < 0), so the
    VISE name -> rva mapping is re-proven from our copy of the exe;
  * body: every call/jmp out of the handler other than the script lock (0x4b40) and unlock tail (0x4d9dab0);
  * returns: what is stored through ctx->ret (`mov <size> ptr [rax], ...`).
STUB  = no call/jmp out besides lock/unlock (the result is a constant or nothing).
GLOBAL = no calls, but reads a global (rip-relative) besides the lock object.
REAL  = calls into game code.
Usage: python -I classify_natives.py <pylib> <exe> <natives-net.json> [--out file.tsv]
"""
import json, re, sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from netre import Exe

LOCK, UNLOCK, LOCKOBJ = 0x4B40, 0x4D9DAB0, 0xAAD44E0


def classify(X, nat):
    r = int(nat["rva"], 16)
    fb = X.func_bounds(r)
    if not fb or fb[0] != r:
        return {"name": nat["name"], "rva": r, "class": "NOT_A_FUNCTION_START", "calls": [], "ret": [], "globals": [], "hash_ok": False}
    ins = X.insns(fb[0], fb[1])
    h = int(nat["hash"], 16)
    hash_ok = any(i.mnemonic == "movabs" and i.op_str.endswith(hex(h)) for i in ins)
    calls, rets, globs = [], [], []
    for i in ins:
        if i.mnemonic in ("call", "jmp"):
            m = re.fullmatch(r"0x([0-9a-f]+)", i.op_str)
            if m:
                t = int(m.group(1), 16)
                if t in (LOCK, UNLOCK) or fb[0] <= t < fb[1]:
                    continue
                calls.append(t)
            else:
                calls.append(i.op_str)  # indirect
        t = X.rip_target(i)
        if t is not None and t != LOCKOBJ:
            globs.append(t)
        if i.mnemonic == "mov" and re.match(r"(byte|word|dword|qword) ptr \[rax\], ", i.op_str):
            rets.append(i.op_str.split(", ", 1)[1])
    cls = "REAL" if calls else ("GLOBAL" if globs else "STUB")
    return {"name": nat["name"], "rva": r, "class": cls, "calls": calls, "ret": rets, "globals": globs, "hash_ok": hash_ok}


def main():
    pylib, exe, lst = sys.argv[1:4]
    out = sys.argv[sys.argv.index("--out") + 1] if "--out" in sys.argv else None
    X = Exe(pylib, exe)
    nats = json.load(open(lst))["natives"]
    rows = [classify(X, n) for n in nats]
    lines = ["name\trva\tclass\thash_ok\tcalls\tret_writes\tglobals"]
    for c in rows:
        lines.append("\t".join([c["name"], f"{c['rva']:#010x}", c["class"], str(c["hash_ok"]),
                                ",".join(x if isinstance(x, str) else f"{x:#x}" for x in c["calls"]),
                                ";".join(c["ret"]), ",".join(f"{g:#x}" for g in c["globals"])]))
    text = "\n".join(lines)
    if out:
        open(out, "w").write(text + "\n")
    print(text)
    from collections import Counter
    print("summary:", dict(Counter(c["class"] for c in rows)), "hash_ok:", sum(c["hash_ok"] for c in rows), "/", len(rows))


if __name__ == "__main__":
    main()
