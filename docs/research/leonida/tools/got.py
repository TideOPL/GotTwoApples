"""Map the loader's GOT slots to imported symbol names (from .rela.dyn). usage: python -I got.py <loader.elf> [regex]"""
import sys, re
from elftools.elf.elffile import ELFFile
from elftools.elf.relocation import RelocationSection
e = ELFFile(open(sys.argv[1], 'rb'))
rx = re.compile(sys.argv[2]) if len(sys.argv) > 2 else None
dyn = e.get_section_by_name('.dynsym')
for s in e.iter_sections():
    if isinstance(s, RelocationSection):
        for r in s.iter_relocations():
            if r['r_info_sym']:
                n = dyn.get_symbol(r['r_info_sym']).name
                if rx is None or rx.search(n):
                    print(f"{r['r_offset']:#x} {n}")
