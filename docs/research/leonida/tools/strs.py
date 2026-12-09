"""Find printable strings in the ELF's .rodata/.data matching a regex; print vaddr and text.
usage: python -I strs.py <elf> <regex> [minlen]
"""
import sys, re
sys.stdout.reconfigure(encoding='utf-8', errors='replace')  # python -I ignores PYTHONIOENCODING
from elftools.elf.elffile import ELFFile

path, rx = sys.argv[1], re.compile(sys.argv[2].encode())
minlen = int(sys.argv[3]) if len(sys.argv) > 3 else 4
with open(path, 'rb') as f:
    e = ELFFile(f)
    for sname in ('.rodata', '.data', '.data.rel.ro'):
        s = e.get_section_by_name(sname)
        data = s.data()
        base = s['sh_addr']
        for m in re.finditer(rb'[\x20-\x7e\t\n\r\xc2-\xf4\x80-\xbf]{%d,}' % minlen, data):
            t = m.group(0)
            if rx.search(t):
                print(f"{sname:12} {base + m.start():#010x} {t[:300].decode('utf-8', 'replace')!r}")
