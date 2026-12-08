"""Map the game's diagnostic log channels (names are stripped; each channel record is
{u32 name_hash, u32 level, ptr parent, ptr prev}) to the code that logs through them.

Every call to a log function passes the channel in rcx (`lea rcx, [rip + channel]` shortly before
the call), a severity in edx, the source line in r8d and a message hash in r9d. This script finds
those calls, groups them by channel, walks parent links to the top-level channel, and prints, per
top-level channel: its channels, log-call count and the code ranges (1 MiB buckets) they sit in.
That tells how much code each logging subsystem has, without names.

Usage: python -I channels.py <pylib> <exe> <log_fn_rva> [<log_fn_rva> ...] [--root <channel_rva>] [--sites]
"""
import collections, os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from netre import Exe


def channel_of_call(X, call_rva, window=0x60):
    """The last `lea rcx, [rip+X]` (or lea r?? later moved into rcx) before the call, within window bytes."""
    fb = X.func_bounds(call_rva)
    lo = max(call_rva - window, fb[0] if fb else call_rva - window)
    # decode forward from several starts and keep a decoding that lands exactly on the call
    for st in range(lo, call_rva):
        ins = X.insns(st, call_rva + 5)
        if not ins or ins[-1].address != call_rva:
            continue
        regs = {}
        for i in ins[:-1]:
            m = re.fullmatch(r"(r\w+), \[rip [+-] 0x[0-9a-f]+\]", i.op_str)
            if i.mnemonic == "lea" and m:
                regs[m.group(1)] = X.rip_target(i)
            m2 = re.fullmatch(r"(r\w+), (r\w+)", i.op_str)
            if i.mnemonic == "mov" and m2 and m2.group(2) in regs:
                regs[m2.group(1)] = regs[m2.group(2)]
        return regs.get("rcx"), regs.get("r9")
    return None, None


def record(X, r):
    try:
        q0, q1 = X.u64(r), X.u64(r + 8)
    except Exception:
        return None
    return {"hash": q0 & 0xFFFFFFFF, "level": q0 >> 32, "parent": (q1 - X.base) if q1 > X.base else None}


def main():
    a = sys.argv[1:]
    pylib, exe = a[0], a[1]
    root_only = int(a[a.index("--root") + 1], 16) if "--root" in a else None
    sites = "--sites" in a
    fns = [int(x, 16) for x in a[2:] if re.fullmatch(r"0x[0-9a-f]+", x) and (a[a.index(x) - 1] != "--root")]
    X = Exe(pylib, exe)
    calls = []
    for f, hits in X.xrefs(fns).items():
        for field, kind, _ in hits:
            if kind in ("call", "jmp"):
                ins = X.verify_ref(field, f)
                if ins is not None:
                    calls.append((ins.address, f))
    per_chan = collections.defaultdict(list)
    unknown = 0
    for site, f in calls:
        ch, _h = channel_of_call(X, site)
        if ch is None:
            unknown += 1
            continue
        per_chan[ch].append(site)

    def top(ch):
        seen = set()
        while ch is not None and ch not in seen:
            seen.add(ch)
            rec = record(X, ch)
            if rec is None or rec["parent"] is None or X.sec_of(rec["parent"]) != ".data":
                return ch, None
            p = rec["parent"]
            prec = record(X, p)
            if prec is None or prec["parent"] is None:
                return ch, p          # p is the sentinel above the top-level channels
            ch = p
        return ch, None

    groups = collections.defaultdict(lambda: {"chans": set(), "sites": []})
    sentinel = collections.Counter()
    for ch, ss in per_chan.items():
        t, s = top(ch)
        sentinel[s] += 1
        groups[t]["chans"].add(ch)
        groups[t]["sites"] += ss
    print(f"log calls found: {len(calls)}, channel resolved: {len(calls) - unknown}, channels: {len(per_chan)}, top-level: {len(groups)}")
    print("sentinels above top-level channels:", {f"{k:#x}" if k else None: v for k, v in sentinel.items()})
    for t, g in sorted(groups.items(), key=lambda kv: -len(kv[1]["sites"])):
        if root_only is not None and t != root_only:
            continue
        rec = record(X, t) or {"hash": 0}
        buckets = collections.Counter(s >> 20 for s in g["sites"])
        fns_ = {X.func_bounds(s)[0] for s in g["sites"] if X.func_bounds(s)}
        rng = f"{min(g['sites']):#x}..{max(g['sites']):#x}"
        print(f"top {t:#x} hash {rec['hash']:#010x}: {len(g['chans'])} channels, {len(g['sites'])} log calls in {len(fns_)} functions, span {rng}")
        print("   by MiB: " + " ".join(f"{b:#x}x:{n}" for b, n in sorted(buckets.items())))
        if root_only is not None:
            for ch in sorted(g["chans"]):
                ss = per_chan[ch]
                rr = record(X, ch)
                print(f"   chan {ch:#x} hash {rr['hash']:#010x} parent {rr['parent']:#x}: {len(ss)} calls {min(ss):#x}..{max(ss):#x}")
                if sites:
                    print("      " + " ".join(f"{s:#x}" for s in sorted(ss)))


if __name__ == "__main__":
    main()
