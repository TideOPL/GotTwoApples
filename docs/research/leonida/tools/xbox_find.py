"""Find 32-bit constants (e.g. joaat field-name hashes) in our Xbox exe's code, with the function
(.pdata bounds) of each hit. Static read only.
usage: python -I xbox_find.py <pylib> <exe> <hex> [<hex> ...]
"""
import sys, struct, bisect
sys.path.insert(0, sys.argv[1])
sys.stdout.reconfigure(encoding='utf-8', errors='replace')
import pefile

pe = pefile.PE(sys.argv[2], fast_load=True)
pe.parse_data_directories(directories=[pefile.DIRECTORY_ENTRY['IMAGE_DIRECTORY_ENTRY_EXCEPTION']])
funcs = sorted((e.struct.BeginAddress, e.struct.EndAddress) for e in getattr(pe, 'DIRECTORY_ENTRY_EXCEPTION', []))
starts = [f[0] for f in funcs]
img = pe.get_memory_mapped_image()


def func_of(rva):
    k = bisect.bisect_right(starts, rva) - 1
    if k >= 0 and funcs[k][0] <= rva < funcs[k][1]:
        return funcs[k][0]
    return None


for h in sys.argv[3:]:
    v = int(h, 16)
    pat = struct.pack('<I', v)
    hits = []
    for s in pe.sections:
        name = s.Name.rstrip(b'\0').decode()
        a, n = s.VirtualAddress, s.Misc_VirtualSize
        data = img[a:a + n]
        k = data.find(pat)
        while k >= 0:
            rva = a + k
            f = func_of(rva) if name == '.text' else None
            hits.append(f'{name}:{rva:#x}' + (f' fn {f:#x}' if f else ''))
            k = data.find(pat, k + 1)
    print(f'{v:#010x}: {len(hits)} hits: ' + ', '.join(hits[:12]))
