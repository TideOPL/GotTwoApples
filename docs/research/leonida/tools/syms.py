"""List sections and symbols of the LeonidaLoader ELF (static read only).
usage: python -I syms.py <elf> [regex]   -> prints sections, then matching function/object symbols
"""
import sys, re
sys.stdout.reconfigure(encoding='utf-8', errors='replace')  # python -I ignores PYTHONIOENCODING
from elftools.elf.elffile import ELFFile

def main():
    path = sys.argv[1]
    pat = re.compile(sys.argv[2]) if len(sys.argv) > 2 else None
    with open(path, 'rb') as f:
        e = ELFFile(f)
        if pat is None:
            print('machine', e['e_machine'], 'type', e['e_type'], 'entry', hex(e['e_entry']), 'osabi', e['e_ident']['EI_OSABI'])
            for s in e.iter_sections():
                print(f"{s.name:28} {s['sh_type']:16} addr={s['sh_addr']:#010x} off={s['sh_offset']:#09x} size={s['sh_size']:#09x}")
            for seg in e.iter_segments():
                print('SEG', seg['p_type'], hex(seg['p_vaddr']), hex(seg['p_memsz']), seg['p_flags'])
            return
        for sec in e.iter_sections():
            if sec['sh_type'] not in ('SHT_SYMTAB', 'SHT_DYNSYM'):
                continue
            for sym in sec.iter_symbols():
                if sym.name and pat.search(sym.name):
                    print(f"{sec.name:8} {sym['st_value']:#010x} {sym['st_size']:6} {sym['st_info']['type']:8} {sym.name}")

if __name__ == "__main__":
    main()
