"""Disassembler for the LeonidaLoader ELF itself (not stripped: .symtab names). Static only.
usage: python -I loader.py <loader.elf> fn <name|0xaddr>      whole function, calls named, strings shown
       python -I loader.py <loader.elf> callers <name>         direct callers
       python -I loader.py <loader.elf> strx <regex>            strings with code xrefs (function names)
"""
import re, sys, bisect, collections
sys.stdout.reconfigure(encoding='utf-8', errors='replace')  # python -I ignores PYTHONIOENCODING
from elftools.elf.elffile import ELFFile
import capstone


class Loader:
    def __init__(self, path):
        self.f = open(path, 'rb')
        self.e = ELFFile(self.f)
        self.secs = {s.name: s for s in self.e.iter_sections()}
        t = self.secs['.text']
        self.ta, self.text = t['sh_addr'], t.data()
        self.ro = self.secs['.rodata']
        self.roa, self.rodata = self.ro['sh_addr'], self.ro.data()
        self.sym = {}
        self.byname = {}
        for s in self.secs['.symtab'].iter_symbols():
            if s['st_info']['type'] == 'STT_FUNC' and s['st_value'] and s.name:
                self.sym[s['st_value']] = (s.name, s['st_size'])
                self.byname.setdefault(s.name, []).append((s['st_value'], s['st_size']))
        self.starts = sorted(self.sym)
        self.md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        from elftools.elf.relocation import RelocationSection
        dyn = self.secs['.dynsym']
        self.got = {}
        for sec in self.e.iter_sections():
            if isinstance(sec, RelocationSection):
                for r in sec.iter_relocations():
                    if r['r_info_sym']:
                        self.got[r['r_offset']] = dyn.get_symbol(r['r_info_sym']).name

    def name_at(self, a):
        k = bisect.bisect_right(self.starts, a) - 1
        if k < 0:
            return None
        s = self.starts[k]
        n, sz = self.sym[s]
        return f'{n}+{a - s:#x}' if a != s else n

    def cstr(self, va):
        if self.roa <= va < self.roa + len(self.rodata):
            b = self.rodata[va - self.roa: va - self.roa + 200].split(b'\0', 1)[0]
            try:
                t = b.decode('utf-8')
                if len(t) >= 3 and t.isprintable():
                    return t
            except UnicodeDecodeError:
                pass
        return None

    @staticmethod
    def rip_target(i):
        m = re.search(r'\[rip ([+-]) 0x([0-9a-f]+)\]', i.op_str)
        if not m:
            return None
        d = int(m.group(2), 16)
        return i.address + i.size + (d if m.group(1) == '+' else -d)

    def insns(self, a, z):
        return list(self.md.disasm(self.text[a - self.ta: z - self.ta], a))

    def resolve(self, x):
        if x.startswith('0x'):
            a = int(x, 16)
            k = bisect.bisect_right(self.starts, a) - 1
            s = self.starts[k]
            return s, s + self.sym[s][1]
        a, sz = self.byname[x][0]
        return a, a + sz

    def show(self, i):
        note = ''
        t = self.rip_target(i)
        if t is not None:
            s = self.cstr(t)
            if t in self.got:
                note = f'  ; [{self.got[t]}]'
            else:
                note = f'  ; "{s}"' if s else f'  ; {t:#x}'
        if i.mnemonic in ('call', 'jmp') and i.op_str.startswith('0x'):
            note = '  ; ' + (self.name_at(int(i.op_str, 16)) or '')
        return f'{i.address:#08x}: {i.mnemonic:8} {i.op_str}{note}'


def main():
    L = Loader(sys.argv[1])
    cmd, arg = sys.argv[2], sys.argv[3]
    if cmd == 'fn':
        a, z = L.resolve(arg)
        print(f'==== {L.name_at(a)} {a:#x}..{z:#x}')
        for i in L.insns(a, z):
            print(L.show(i))
    elif cmd == 'callers':
        a, _ = L.resolve(arg)
        for i in L.md.disasm(L.text, L.ta):
            if i.mnemonic in ('call', 'jmp') and i.op_str == hex(a):
                print(f'{i.address:#x} {L.name_at(i.address)}')
    elif cmd == 'strx':
        rx = re.compile(arg.encode())
        hits = {}
        for m in re.finditer(rb'[\x20-\x7e\n\t]{3,}', L.rodata):
            if rx.search(m.group(0)):
                hits[L.roa + m.start()] = m.group(0).decode()
        refs = collections.defaultdict(set)
        for i in L.md.disasm(L.text[:0x50000], L.ta):
            t = L.rip_target(i)
            if t in hits:
                refs[t].add(L.name_at(i.address).split('+')[0])
        for h in sorted(hits):
            print(f'{h:#x} {hits[h][:150]!r} <- {sorted(refs.get(h, []))}')


if __name__ == "__main__":
    main()
