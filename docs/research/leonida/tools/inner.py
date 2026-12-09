"""Static helpers for the in-game payload embedded in LeonidaLoader (an x86-64 ELF at file offset 0x4fe5d0
of the loader; stripped). Nothing is executed. The payload is read straight from the loader file.

usage: python -I inner.py <loader.elf> <command> [args]
  info                         sections
  strx <regex>                 strings matching regex, with every code xref (rip-relative lea/mov)
  dis <addr> [n]               disassemble n instructions from addr
  fn <addr>                    disassemble the whole function containing addr (prologue-scan bounds)
  calls <addr>                 direct call targets of the function containing addr
  callers <addr>               functions that call addr directly
  imm64 [min_count]            64-bit immediates (movabs) with counts
  immx <hex>                   where a given 64-bit immediate is used
"""
import io, re, sys, bisect, collections
sys.stdout.reconfigure(encoding='utf-8', errors='replace')  # python -I ignores PYTHONIOENCODING
from elftools.elf.elffile import ELFFile
import capstone

INNER_OFF = 0x4fe5d0


class Inner:
    def __init__(self, loader_path):
        data = open(loader_path, 'rb').read()
        self.raw = data[INNER_OFF:]
        self.e = ELFFile(io.BytesIO(self.raw))
        self.secs = {s.name: s for s in self.e.iter_sections()}
        t = self.secs['.text']
        self.text_addr, self.text = t['sh_addr'], t.data()
        self.md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        self.md.detail = False
        self._insns = None
        self._starts = None

    # memory read by vaddr (file-backed sections only)
    def read(self, va, n):
        for s in self.secs.values():
            a, sz = s['sh_addr'], s['sh_size']
            if s['sh_type'] in ('SHT_PROGBITS', 'SHT_DYNAMIC') and a and a <= va < a + sz:
                return s.data()[va - a: va - a + n]
        if self.text_addr <= va < self.text_addr + len(self.text):
            return self.text[va - self.text_addr: va - self.text_addr + n]
        return None

    def cstr(self, va, maxlen=300):
        b = self.read(va, maxlen) or b''
        return b.split(b'\0', 1)[0].decode('utf-8', 'replace')

    def all_insns(self):
        """Linear sweep of .text (clang output, no data in text expected); cached."""
        if self._insns is None:
            out = []
            off = 0
            code = self.text
            while off < len(code):
                got = False
                for i in self.md.disasm(code[off:], self.text_addr + off):
                    out.append(i)
                    off = i.address + i.size - self.text_addr
                    got = True
                if not got or off < len(code):
                    off += 1  # skip undecodable byte
            self._insns = out
            self._addrs = [i.address for i in out]
        return self._insns

    def idx(self, addr):
        self.all_insns()
        return bisect.bisect_left(self._addrs, addr)

    @staticmethod
    def rip_target(i):
        m = re.search(r'\[rip ([+-]) 0x([0-9a-f]+)\]', i.op_str)
        if not m:
            return None
        d = int(m.group(2), 16)
        return i.address + i.size + (d if m.group(1) == '+' else -d)

    @staticmethod
    def direct_target(i):
        if i.mnemonic in ('call', 'jmp') or i.mnemonic.startswith('j'):
            m = re.fullmatch(r'0x([0-9a-f]+)', i.op_str)
            if m:
                return int(m.group(1), 16)
        return None

    def func_starts(self):
        """Function starts: targets of direct calls plus `push rbp; mov rbp, rsp` prologues after padding."""
        if self._starts is None:
            ins = self.all_insns()
            s = set()
            for k, i in enumerate(ins):
                if i.mnemonic == 'call':
                    t = self.direct_target(i)
                    if t is not None and self.text_addr <= t < self.text_addr + len(self.text):
                        s.add(t)
                if i.mnemonic == 'push' and i.op_str == 'rbp' and k + 1 < len(ins) and ins[k + 1].mnemonic == 'mov' and ins[k + 1].op_str == 'rbp, rsp':
                    prev = ins[k - 1] if k else None
                    if prev is None or prev.mnemonic in ('int3', 'ret', 'jmp', 'nop', 'ud2') or (prev.address + prev.size) % 16 == 0 and i.address % 16 == 0:
                        s.add(i.address)
            self._starts = sorted(s)
        return self._starts

    def func_of(self, addr):
        st = self.func_starts()
        k = bisect.bisect_right(st, addr) - 1
        if k < 0:
            return None
        start = st[k]
        end = st[k + 1] if k + 1 < len(st) else self.text_addr + len(self.text)
        return start, end

    def func_insns(self, addr):
        b = self.func_of(addr)
        if not b:
            return []
        ins = self.all_insns()
        a, z = self.idx(b[0]), self.idx(b[1])
        return ins[a:z]

    def annotate(self, i):
        t = self.rip_target(i)
        note = ''
        if t is not None:
            s = self.cstr(t, 120)
            if len(s) >= 3 and all(32 <= ord(c) < 127 or ord(c) > 127 for c in s):
                note = f'  ; {t:#x} "{s}"'
            else:
                note = f'  ; {t:#x}'
        return f'{i.address:#08x}: {i.mnemonic:8} {i.op_str}{note}'

    def str_xrefs(self, rx):
        ro = self.secs['.rodata']
        a0, data = ro['sh_addr'], ro.data()
        hits = {}
        for m in re.finditer(rb'[\x20-\x7e\n\t\xc2-\xf4\x80-\xbf]{3,}', data):
            if rx.search(m.group(0)):
                hits[a0 + m.start()] = m.group(0).decode('utf-8', 'replace')
        refs = collections.defaultdict(list)
        if hits:
            for i in self.all_insns():
                t = self.rip_target(i)
                if t is not None:
                    # a string may be referenced at its start or (merged strings) inside
                    for h in (t,):
                        if h in hits:
                            refs[h].append(i.address)
        return hits, refs


def main():
    X = Inner(sys.argv[1])
    cmd = sys.argv[2]
    a = sys.argv[3:]
    if cmd == 'info':
        for s in X.secs.values():
            print(s.name, hex(s['sh_addr']), hex(s['sh_size']))
    elif cmd == 'strx':
        hits, refs = X.str_xrefs(re.compile(a[0].encode()))
        for h in sorted(hits):
            fs = sorted({X.func_of(r)[0] for r in refs.get(h, [])})
            print(f'{h:#08x} {hits[h][:160]!r}')
            for r in refs.get(h, []):
                print(f'      xref {r:#08x} in fn {X.func_of(r)[0]:#08x}')
    elif cmd == 'dis':
        n = int(a[1]) if len(a) > 1 else 40
        ins = X.all_insns()
        k = X.idx(int(a[0], 16))
        for i in ins[k:k + n]:
            print(X.annotate(i))
    elif cmd == 'fn':
        b = X.func_of(int(a[0], 16))
        print(f'==== fn {b[0]:#x}..{b[1]:#x}')
        for i in X.func_insns(int(a[0], 16)):
            print(X.annotate(i))
    elif cmd == 'calls':
        seen = []
        for i in X.func_insns(int(a[0], 16)):
            if i.mnemonic == 'call':
                seen.append(f'{i.address:#x} -> {i.op_str}')
        print('\n'.join(seen))
    elif cmd == 'callers':
        t = int(a[0], 16)
        for i in X.all_insns():
            if i.mnemonic in ('call', 'jmp') and X.direct_target(i) == t:
                print(f'{i.address:#08x} in fn {X.func_of(i.address)[0]:#08x} ({i.mnemonic})')
    elif cmd == 'imm64':
        c = collections.Counter()
        for i in X.all_insns():
            if i.mnemonic == 'movabs':
                m = re.search(r', (0x[0-9a-f]{9,})$', i.op_str)
                if m:
                    c[m.group(1)] += 1
        mn = int(a[0]) if a else 1
        print(len(c), 'distinct')
        for k, v in c.most_common():
            if v >= mn:
                print(k, v)
    elif cmd == 'immx':
        h = a[0].lower()
        for i in X.all_insns():
            if i.mnemonic == 'movabs' and i.op_str.endswith(h):
                print(f'{i.address:#08x} in fn {X.func_of(i.address)[0]:#08x}: {i.op_str}')


if __name__ == '__main__':
    main()
