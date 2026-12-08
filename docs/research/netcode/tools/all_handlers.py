"""Enumerate every native handler in the exe by its self-hash store
(`movabs rcx, <hash64>` + `mov qword ptr [rax], rcx`, bytes 48 B9 <8> 48 89 08, reached when argc < 0),
compare with the VISE catalogue, and list the handlers that sit inside a given RVA window
(default: the NETWORK namespace block 0x04C12000..0x04C18200) with their STUB/REAL class.

Usage: python -I all_handlers.py <pylib> <exe> <vise natives.json or natives-net.json> [lo hi]
"""
import json, os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from netre import Exe
from classify_natives import classify


def main():
    pylib, exe, cat = sys.argv[1:4]
    lo, hi = (int(sys.argv[4], 16), int(sys.argv[5], 16)) if len(sys.argv) > 5 else (0x04C12000, 0x04C18200)
    X = Exe(pylib, exe)
    text = [s for s in X.secs if s[0] == ".text"][0]
    sec = X.data[text[3]:text[3] + text[4]]
    found = {}
    for m in re.finditer(rb"\x48\xb9(.{8})\x48\x89\x08", sec, re.S):
        r = text[1] + m.start()
        fb = X.func_bounds(r)
        if not fb:
            continue
        h = int.from_bytes(m.group(1), "little")
        found.setdefault(fb[0], set()).add(h)
    known = {int(n["hash"], 16): n for n in json.load(open(cat))["natives"]}
    hashes = {h for hs in found.values() for h in hs}
    print(f"handler-shaped functions: {len(found)}, distinct self-hashes: {len(hashes)}, in catalogue: {len(hashes & set(known))}")
    print(f"window {lo:#x}..{hi:#x}:")
    win = sorted((f, h) for f, hs in found.items() for h in hs if lo <= f < hi)
    unnamed = 0
    for f, h in win:
        name = known[h]["name"] if h in known else None
        c = classify(X, {"name": name or "?", "rva": hex(f), "hash": hex(h)})
        unnamed += name is None
        calls = ",".join(x if isinstance(x, str) else f"{x:#x}" for x in c["calls"])
        print(f"  {f:#010x} {h:#018x} {name or '(unnamed)':58} {c['class']:6} {calls} ret={';'.join(c['ret'])}")
    print(f"window handlers: {len(win)}, unnamed: {unnamed}")


if __name__ == "__main__":
    main()
