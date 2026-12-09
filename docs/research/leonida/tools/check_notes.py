"""Re-verify the key facts cited in ../NOTES.md against the files (static read only; runs nothing).

usage (from menyoo-dx12-src):
  "E:/Gta 6 xbox/re-tools/venv-elf/Scripts/python.exe" -I docs/research/leonida/tools/check_notes.py
      [--loader <LeonidaLoader_v0.6.elf>] [--exe <game_scarlett_master.exe>] [--pylib <re-tools/pylib>]
Needs pyelftools + capstone (the venv) and pefile (re-tools/pylib, for the Xbox part).
Prints one line per check and exits 1 if any fails.
"""
import os, re, sys, struct, bisect, collections

sys.stdout.reconfigure(encoding='utf-8', errors='replace')
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)


def arg(name, default):
    return sys.argv[sys.argv.index(name) + 1] if name in sys.argv else default


LOADER = arg('--loader', 'E:/Gta 6 xbox/re-third-party/LeonidaMenu_v0.6/LeonidaMenu_v0.6/LeonidaLoader_v0.6.elf')
EXE = arg('--exe', 'G:/GTA 6 Xbox/GTA 6 Xbox dump/game_scarlett_master.exe')
PYLIB = arg('--pylib', 'E:/Gta 6 xbox/re-tools/pylib')

from inner import Inner, INNER_OFF  # noqa: E402
import capstone  # noqa: E402

fails = 0


def check(ok, what):
    global fails
    print(('ok   ' if ok else 'FAIL ') + what)
    if not ok:
        fails += 1


# ---------------------------------------------------------------- loader
raw = open(LOADER, 'rb').read()
check(raw[INNER_OFF:INNER_OFF + 4] == b'\x7fELF', f'embedded game-side ELF at loader file offset {INNER_OFF:#x}')

from loader import Loader  # noqa: E402  (loader.py's main() only runs as a script)

L = Loader(LOADER)
for name in ('ol_tick', 'ol_psend', 'ol_ssend', 'ol_roster', 'ol_relay_answer', 'ol_x25519', 'ol_chacha_xor',
             'ol_aead_tag', 'ol_seal', 'ol_open', 'ol_prx', 'kio', 'hb_install'):
    check(name in L.byname, f'loader symbol {name}')


def lins(addr):
    return next(L.md.disasm(L.text[addr - L.ta: addr - L.ta + 16], addr))


def lstr(addr, text):
    s = L.cstr(addr) or ''
    check(s.startswith(text), f'loader string {addr:#x} {text!r}')


LOADER_INSNS = [
    (0x10f30, r'mov edx, 0x5dc'),                 # recvfrom buffer 1500 B
    (0x10f92, r'cmp r13d, 0x40'),                 # kind < 0x40 = server, else peer
    (0x334db, r'mov word ptr \[rbp - 0x510\], 0x11a'),  # relay envelope kind 0x1a, version 1
    (0x12b93, r'mov edx, 0x42'),                  # keep-alive
    (0x12c2a, r'mov edx, 0x40'),                  # hello / punch
    (0x13cd1, r'mov edx, 0x178'),                 # 376-byte player record
    (0x13cf0, r'mov edx, 0x44'),                  # state frame
    (0x1394e, r'mov edx, 0x45'),                  # bulk chunk
    (0x1409c, r'mov edx, 0x46'),                  # blob offer
    (0x1413c, r'mov edx, 0x47'),                  # blob chunk
    (0x34f92, r'cmp edx, 0x499'),                 # max body 1177 B
    (0xaa8f, r'cmp r13d, 0x10'),                  # pump wait at most 16 ms
    (0xaa42, r'call 0x10ec0'),                    # main -> ol_tick
]
for a, rx in LOADER_INSNS:
    i = lins(a)
    t = f'{i.mnemonic} {i.op_str}'
    check(re.fullmatch(rx, re.sub(r'\s+', ' ', t)) is not None, f'loader {a:#x}: {t}')

lstr(0x49a590, ': too slow, the bulk channel (Sync area) is not carried')
lstr(0x4a2393, 'online: DNS failed (%d), using the pinned address')
lstr(0x49a54f, 'online: server lost (no heartbeat answer for 15 s)')
lstr(0x4a35ea, 'online: roster v%u: %d members, host m%u epoch %u')
lstr(0x497ea2, 'online: peer m%u punching (%s)')
lstr(0x49fc81, 'online: no server key (OL_SRV_PK is zero)')
lstr(0x4a7042, 'online: peer m%u linked via %s, rtt %d ms')

# ---------------------------------------------------------------- payload
X = Inner(LOADER)
X.all_insns()


def pins(addr):
    k = X.idx(addr)
    i = X._insns[k]
    return i if i.address == addr else None


def pstr(addr, text):
    check(X.cstr(addr, 200).startswith(text), f'payload string {addr:#x} {text!r}')


PAYLOAD_INSNS = [
    (0x5ba2d, r'add rax, 0x400000'),              # invoker: PS5 game base
    (0x5ba3a, r'call rax'),
    (0x61da9, r'mov edx, 0x190'),                 # task pool needs 400 free slots
    (0x75f6f, r'mov ecx, 0x2f0'),                 # two 0x178 remote records copied
    (0x8ed5f, r'vmovss xmm1, dword ptr \[rip \+ 0xd6779\]'),  # speed->blend map reads walk speed
    (0x8ee2a, r'mov edi, 0x6d308a0'),             # go-straight-to-point task
    (0x8ee1b, r'mov dword ptr \[rax \+ 0x2c\], 0x3e800000'),  # 0.25
    (0x7ec9b, r'call 0x8ecc4'),                   # heading task (1500 ms)
    (0x7ea28, r'vmaxss xmm0, xmm1, xmm0'),        # blend >= 1.0 when renewed
    (0x7e9f6, r'cmp eax, dword ptr \[rip \+ 0x9ad58\]'),  # >= cfg[0x119754] frames since last order
    (0x7d00c, r'vcvtsi2ss xmm0, xmm15, dword ptr \[rip \+ 0x9c72c\]'),  # snap distance cfg[0x119740]
    (0x941c9, r'cmp ecx, 0x60'),                  # 96 candidates
    (0x77e05, r'vucomiss xmm0, dword ptr \[rip \+ 0x5bb83\]'),  # shared distance^2 (40000)
    (0x68f29, r'mov edi, 0x6bbbb20'),             # our wanted level read
    (0x889e2, r'mov esi, 0x74d5e091'),            # steering
    (0x889f5, r'mov esi, 0xea0151dc'),            # throttle
    (0x88a0b, r'mov esi, 0xe83633c'),             # brake
    (0x88a1e, r'mov esi, 0x281e61a5'),            # handbrake
    (0x8d1a4, r'mov eax, 0x401050'),              # lock
    (0x8d1ba, r'mov eax, 0xa48cd0'),              # hash-keyed parameter set
    (0x88ce2, r'vmovd xmm1, dword ptr \[rsi \+ 0x7c\]'),  # packed position cells
    (0x88ce7, r'vmovsd xmm0, qword ptr \[rsi \+ 0x70\]'),  # packed position floats
]
for a, rx in PAYLOAD_INSNS:
    i = pins(a)
    t = f'{i.mnemonic} {i.op_str}' if i else '(not an instruction start)'
    check(i is not None and re.fullmatch(rx, re.sub(r'\s+', ' ', t)) is not None, f'payload {a:#x}: {t}')

for a, want in ((0x119740, 600), (0x119754, 8), (0x11975c, 250)):
    v = struct.unpack('<i', X.read(a, 4))[0]
    check(v == want, f'payload tuning {a:#x} = {v} (want {want})')
for a, want in ((0xd3a74, 32.0), (0xd3858, 0.01), (0xd3990, 40000.0), (0xd3650, 1.0), (0xd37bc, 2.0)):
    v = struct.unpack('<f', X.read(a, 4))[0]
    check(abs(v - want) < 1e-6 * max(1, want), f'payload float {a:#x} = {v} (want {want})')

PAYLOAD_STRINGS = [
    (0xdd766, 'mp loco: err %d max %d dz %d cm, v %d cm/s, mode %d, tasks %d', 0x75d31),
    (0xe5c5f, 'mp loco: snap (err %d cm, dz %d cm)', 0x75d31),
    (0xe1dcd, 'mp loco: standing turn did not follow, step %d', 0x75d31),
    (0xe399a, 'mpvi: steer %d/%d thr %d/%d brk %d/%d hb %d/%d', 0x85694),
    (0xe732a, 'mpv: drive err %d cm', None),
    (0xd6c29, 'popctl: host picks %d peds %d vehicles', 0x7ee34),
    (0xdc232, 'mpp: peds %d alive %d streaming, cars %d alive', 0x8f95e),
    (0xd75d4, 'mp life: peer now %d stars -> ours %d -> %d', 0x75d31),
    (0xe88b2, ', relayed (Sync area off)', None),
    (0xea06c, 'Shared world up to (m)', None),
    (0xe5268, 'Host the world', None),
    (0xde239, 'Sync area (peds + traffic)', None),
    (0xe68e5, 'mpa: host: mirrored bullets visual only', None),
    (0xe689f, 'popctl: quiet, removed %d (%d faded)', None),
]
want_fn = {a: f for a, _, f in PAYLOAD_STRINGS if f}
refs = collections.defaultdict(set)
for i in X._insns:
    t = X.rip_target(i)
    if t in want_fn:
        refs[t].add(X.func_of(i.address)[0])
for a, text, fn in PAYLOAD_STRINGS:
    pstr(a, text)
    if fn:
        check(fn in refs[a], f'payload string {a:#x} used in fn {fn:#x} (found {sorted(hex(f) for f in refs[a])})')


# ---------------------------------------------------------------- joaat names and our exe
def joaat(s):
    h = 0
    for c in s.encode():
        h = (h + c) & 0xffffffff
        h = (h + (h << 10)) & 0xffffffff
        h ^= h >> 6
    h = (h + (h << 3)) & 0xffffffff
    h ^= h >> 11
    return (h + (h << 15)) & 0xffffffff


NAMES = {'steering': 0x74d5e091, 'throttle': 0xea0151dc, 'brake': 0x0e83633c, 'handbrake': 0x281e61a5}
for n, h in NAMES.items():
    check(joaat(n) == h, f'joaat({n!r}) = {h:#010x}')

if os.path.exists(EXE):
    sys.path.insert(0, PYLIB)
    import pefile
    pe = pefile.PE(EXE, fast_load=True)
    pe.parse_data_directories(directories=[pefile.DIRECTORY_ENTRY['IMAGE_DIRECTORY_ENTRY_EXCEPTION']])
    funcs = sorted((e.struct.BeginAddress, e.struct.EndAddress) for e in pe.DIRECTORY_ENTRY_EXCEPTION)
    starts = [f[0] for f in funcs]
    text = [s for s in pe.sections if s.Name.startswith(b'.text')][0]
    data, base = text.get_data(), text.VirtualAddress
    per = collections.defaultdict(set)
    for n, h in NAMES.items():
        p = struct.pack('<I', h)
        k = data.find(p)
        while k >= 0:
            j = bisect.bisect_right(starts, base + k) - 1
            if j >= 0 and funcs[j][0] <= base + k < funcs[j][1]:
                per[funcs[j][0]].add(n)
            k = data.find(p, k + 1)
    all4 = sorted(f for f, s in per.items() if len(s) == 4)
    want = [0x565560, 0x1284c80, 0x185dac0, 0x21336b0, 0x3822890, 0x3d1ee50, 0x49fd260]
    check(all4 == want, 'our exe: functions with all four car-input names: ' + ', '.join(hex(f) for f in all4))
else:
    print(f'skip our exe checks ({EXE} not found)')

print(f'{fails} failed')
sys.exit(1 if fails else 0)
