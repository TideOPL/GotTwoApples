"""List DWARF compile units (name, producer, low_pc) and optionally the subprograms of one CU.
usage: python -I dwarf_cus.py <elf> [cu-name-regex]
"""
import sys, re
from elftools.elf.elffile import ELFFile

path = sys.argv[1]
pat = re.compile(sys.argv[2]) if len(sys.argv) > 2 else None
with open(path, 'rb') as f:
    e = ELFFile(f)
    d = e.get_dwarf_info()
    for cu in d.iter_CUs():
        top = cu.get_top_DIE()
        name = top.attributes.get('DW_AT_name')
        name = name.value.decode(errors='replace') if name else '?'
        prod = top.attributes.get('DW_AT_producer')
        prod = prod.value.decode(errors='replace') if prod else ''
        low = top.attributes.get('DW_AT_low_pc')
        print(f"CU {name}  low={low.value if low else None}  {prod[:60]}")
        if pat and pat.search(name):
            for die in top.iter_children():
                if die.tag in ('DW_TAG_subprogram', 'DW_TAG_variable', 'DW_TAG_structure_type', 'DW_TAG_typedef', 'DW_TAG_enumeration_type'):
                    n = die.attributes.get('DW_AT_name')
                    lp = die.attributes.get('DW_AT_low_pc')
                    ln = die.attributes.get('DW_AT_decl_line')
                    print('   ', die.tag[7:], n.value.decode() if n else '-', hex(lp.value) if lp and isinstance(lp.value, int) else '', ln.value if ln else '')
