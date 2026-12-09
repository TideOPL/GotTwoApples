"""List the game-function call sites of the in-game payload.

The payload calls game code through one invoker (payload 0x5b9cf): it builds a native context
{args, ret, argc} and calls (0x400000 + handler offset). Callers load the handler offset as an
immediate into edi (directly or through small wrappers), so a call site is: `mov edi, imm32` within
a few instructions before a call. Other immediates moved into edi are filtered by range.
usage: python -I natcalls.py <loader.elf> [fn_start_hex ...]   (no fn: whole payload summary)
"""
import sys, re, collections, os
sys.stdout.reconfigure(encoding='utf-8', errors='replace')  # python -I ignores PYTHONIOENCODING
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from inner import Inner

LO, HI = 0x00100000, 0x09000000


def sites(X, insns):
    out = []
    for k, i in enumerate(insns):
        if i.mnemonic != 'call':
            continue
        imm = argc = None
        for j in range(k - 1, max(k - 12, -1), -1):
            p = insns[j]
            if p.mnemonic == 'call':
                break
            if imm is None and p.mnemonic == 'mov' and p.op_str.startswith('edi, 0x'):
                v = int(p.op_str.split(', ')[1], 16)
                if LO <= v < HI:
                    imm = v
            if argc is None and p.mnemonic == 'mov' and re.match(r'edx, 0x[0-9a-f]+$|edx, \d+$', p.op_str):
                argc = int(p.op_str.split(', ')[1], 0)
            if argc is None and p.mnemonic == 'push' and re.match(r'^\d+$|^0x[0-9a-f]+$', p.op_str) and j + 1 < len(insns) and insns[j + 1].op_str == 'rdx' and insns[j + 1].mnemonic == 'pop':
                argc = int(p.op_str, 0)
            if argc is None and p.mnemonic == 'xor' and p.op_str == 'edx, edx':
                argc = 0
        if imm is not None:
            # nearest string reference after the call (log line) within 40 insns, for context
            ctx = ''
            for q in insns[k + 1:k + 40]:
                t = X.rip_target(q)
                if t is not None:
                    s = X.cstr(t, 100)
                    if len(s) > 6 and s.isprintable():
                        ctx = s
                        break
            out.append((i.address, imm, i.op_str, argc, ctx))
    return out


def main():
    X = Inner(sys.argv[1])
    if len(sys.argv) == 2:
        allc = sites(X, X.all_insns())
        c = collections.Counter(s[1] for s in allc)
        print(len(allc), 'call sites,', len(c), 'distinct game functions')
        for k, v in c.most_common(60):
            print(f'{k:#x} {v}')
        return
    for a in sys.argv[2:]:
        fi = X.func_insns(int(a, 16))
        b = X.func_of(int(a, 16))
        print(f'==== fn {b[0]:#x}..{b[1]:#x}')
        for addr, imm, callee, argc, ctx in sites(X, fi):
            print(f'{addr:#08x} game+{imm:#09x} via {callee:9} argc={argc}  {ctx[:70]!r}')


if __name__ == "__main__":
    main()
