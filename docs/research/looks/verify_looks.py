#!/usr/bin/env python3
"""Checks the looks research against game_scarlett_master.exe (GTA VI Xbox Series 1.0.2.1). Read only.

Run (capstone + pefile come from re-tools/pylib; -I keeps the current folder off sys.path):
    python -I verify_looks.py check              # every RVA in rvas-proposed.json found again in the exe,
                                                 # and every RVA in NOTES.md / rvas-proposed.json quoted
                                                 # in a disassembly block of NOTES.md
    python -I verify_looks.py excerpts [--write] # the evidence appendix of NOTES.md (--write: replace it)
    python -I verify_looks.py native 0xHASH ...  # native hash -> handler RVA and the functions it calls
    python -I verify_looks.py sig 0xRVA ...      # a unique byte signature (?? = wildcard) for a function
    python -I verify_looks.py dis 0xRVA [count]  # disassemble

Environment: LOOKS_EXE (default G:/GTA 6 Xbox/GTA 6 Xbox dump/game_scarlett_master.exe),
LOOKS_PYLIB (default E:/Gta 6 xbox/re-tools/pylib).
"""
import bisect
import json
import os
import re
import struct
import sys

PYLIB = os.environ.get("LOOKS_PYLIB", "E:/Gta 6 xbox/re-tools/pylib")
EXE = os.environ.get("LOOKS_EXE", "G:/GTA 6 Xbox/GTA 6 Xbox dump/game_scarlett_master.exe")
RVAS = os.environ.get("LOOKS_RVAS", "G:/GTA 6 Xbox/LarpCity/bin/TidesTrainer/rvas.json")  # read only
sys.path.insert(0, PYLIB)
import capstone  # noqa: E402
import pefile  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
NOTES = os.path.join(HERE, "NOTES.md")
PROPOSED = os.path.join(HERE, "rvas-proposed.json")
BUILD_STAMP = 1794606036
IMAGE_SIZE = 0x0B06D000
LOCK_ACQUIRE, LOCK_RELEASE = 0x00004B40, 0x04D9DAB0  # the recursive lock every native handler takes


class Image:
    def __init__(self, path):
        self.pe = pefile.PE(path, fast_load=True)
        self.data = open(path, "rb").read()
        self.secs = [(s.Name.rstrip(b"\0").decode(), s.VirtualAddress, s.Misc_VirtualSize, s.PointerToRawData,
                      s.SizeOfRawData, s.Characteristics) for s in self.pe.sections]
        self.md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        self.mdd = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        self.mdd.detail = True
        self._pdata = None
        self._text = None

    def stamp_ok(self):
        return self.pe.FILE_HEADER.TimeDateStamp == BUILD_STAMP and self.pe.OPTIONAL_HEADER.SizeOfImage == IMAGE_SIZE

    def off(self, rva):
        for _, va, _, po, ps, _ in self.secs:
            if va <= rva < va + ps:
                return rva - va + po
        return None

    def sec(self, rva):
        for n, va, vs, _, ps, _ in self.secs:
            if va <= rva < va + max(vs, ps):
                return n
        return None

    def text(self):
        if self._text is None:
            n, va, vs, po, ps, ch = next(s for s in self.secs if s[0] == ".text")
            self._text = (va, self.data[po:po + ps])
        return self._text

    def pdata(self):
        if self._pdata is None:
            d = self.pe.OPTIONAL_HEADER.DATA_DIRECTORY[3]
            o = self.off(d.VirtualAddress)
            ents = sorted(struct.unpack_from("<III", self.data, o + 12 * i) for i in range(d.Size // 12))
            self._pdata = ([e[0] for e in ents], ents)
        return self._pdata

    def func(self, rva):
        """(begin, end) of the function holding rva, from .pdata (chained entries followed); None for leaves."""
        begins, ents = self.pdata()
        i = bisect.bisect_right(begins, rva) - 1
        if i < 0:
            return None
        b, e, u = ents[i]
        if not b <= rva < e:
            return None
        for _ in range(8):
            uo = self.off(u & ~1)
            if uo is None or not (self.data[uo] >> 3) & 4:
                break
            co = uo + 4 + ((self.data[uo + 2] + 1) & ~1) * 2
            b, _, u = struct.unpack_from("<III", self.data, co)
        return (b, e)

    def insns(self, start, end=None, count=None, stop_at_int3=True):
        o = self.off(start)
        n = (end - start) if end else 0x1000
        out = []
        for ins in self.md.disasm(self.data[o:o + n], start):
            if stop_at_int3 and ins.mnemonic == "int3":
                break
            out.append(ins)
            if count and len(out) >= count:
                break
        return out

    @staticmethod
    def fmt(ins):
        m = re.search(r"rip ([+-]) 0x([0-9a-f]+)", ins.op_str)
        x = ""
        if m:
            t = ins.address + ins.size + (int(m.group(2), 16) if m.group(1) == "+" else -int(m.group(2), 16))
            x = f"   ; -> 0x{t:08x}"
        return f"0x{ins.address:08x}: {ins.bytes.hex(' '):<30} {ins.mnemonic:8} {ins.op_str}{x}"

    def find_all(self, pat, limit=20):
        va, t = self.text()
        hits, i = [], t.find(pat)
        while i != -1 and len(hits) < limit:
            hits.append(va + i)
            i = t.find(pat, i + 1)
        return hits

    def handler(self, native_hash):
        """The native's handler: the function whose error stub stores its own hash (movabs rcx, hash)."""
        res = []
        for r in self.find_all(struct.pack("<Q", native_hash)):
            if self.data[self.off(r) - 2:self.off(r)] in (b"\x48\xb9", b"\x48\xb8", b"\x48\xba", b"\x49\xb8"):
                f = self.func(r)
                if f:
                    res.append(f[0])
        return sorted(set(res))

    def calls(self, start):
        f = self.func(start)
        if not f:
            return []
        b, e = f
        out = []
        for ins in self.insns(b, e, stop_at_int3=False):
            if ins.mnemonic in ("call", "jmp") and ins.op_str.startswith("0x"):
                t = int(ins.op_str, 16)
                if not b <= t < e:
                    out.append((ins.address, ins.mnemonic, t))
        return out

    def native_inner(self, native_hash):
        hs = self.handler(native_hash)
        if len(hs) != 1:
            return None, None
        inner = [t for _, _, t in self.calls(hs[0]) if t not in (LOCK_ACQUIRE, LOCK_RELEASE)]
        return hs[0], (inner[0] if len(inner) == 1 else None)

    def sig_pattern(self, start, nbytes):
        """Bytes from start with relative branch / rip-relative displacements masked."""
        o = self.off(start)
        raw = bytearray(self.data[o:o + nbytes + 16])
        mask = [True] * len(raw)
        for ins in self.mdd.disasm(bytes(raw), start):
            i = ins.address - start
            if i >= nbytes:
                break
            rel = ins.mnemonic == "call" or ins.mnemonic.startswith("j")
            if "rip" in ins.op_str and ins.disp_size:
                for k in range(ins.disp_offset, ins.disp_offset + ins.disp_size):
                    mask[i + k] = False
            if rel and ins.imm_size == 4:
                for k in range(ins.imm_offset, ins.imm_offset + 4):
                    mask[i + k] = False
        return [(raw[k] if mask[k] else None) for k in range(nbytes)]

    def sig_matches(self, pat, limit=5):
        va, t = self.text()
        rx = re.compile(b"".join(re.escape(bytes([b])) if b is not None else b"." for b in pat), re.S)
        out = []
        for m in rx.finditer(t):
            out.append(va + m.start())
            if len(out) >= limit:
                break
        return out

    def make_sig(self, start, lo=12, hi=96):
        f = self.func(start)
        limit = (f[1] - start) if f else hi
        n = lo
        while n <= min(hi, limit):
            pat = self.sig_pattern(start, n)
            if self.sig_matches(pat, 2) == [start]:
                return pat
            n += 4
        return None


def pat_str(pat):
    return " ".join("??" if b is None else f"{b:02X}" for b in pat)


def parse_sig(s):
    return [None if t == "??" else int(t, 16) for t in s.split()]


# ---------------------------------------------------------------------------------------------------
# Evidence quoted in NOTES.md. Each entry: (title, [(start, end_exclusive_or_None, count_or_None)]).
# ---------------------------------------------------------------------------------------------------
NATIVES = [  # hash, name (VISE / rage.tools naming)
    (0xF8D9720AB9633C40, "VEHICLE::_ADD_MOD_ITEM_TO_VEHICLE"),
    (0xBAF45734DD937C4E, "VEHICLE::_REMOVE_MOD_ITEM_FROM_VEHICLE"),
    (0x5F92584040AFFA8B, "VEHICLE::_GET_CURRENT_MOD_ITEM_IN_SLOT_ON_VEHICLE"),
    (0x6641A3E95C5A9BCF, "VEHICLE::_APPLY_VEHICLE_PRESET_BY_HASH"),
    (0xC16C62D9131B10A7, "VEHICLE::_GET_POSSIBLE_PRESETS_FOR_VEHICLE"),
    (0xA94B764BC661FD57, "VEHICLE::_GET_MOD_ITEMS_ON_VEHICLE"),
    (0xCC9674C536710C5C, "VEHICLE::_GET_PURCHASABLE_PAINT_RGB"),
    (0x3A33F4F946FA55EE, "VEHICLE::SET_VEHICLE_MOD_KIT"),
    (0xF15B520E5BC58EDA, "VEHICLE::_GET_AUTOPILOT_ACTIVE"),
    (0xBA00E44BE991C666, "VEHICLE::_SET_AUTOPILOT_ACTIVE"),
    (0xD91AA37E72B91618, "PED::_REMOVE_OUTFIT_KIT_FROM_PED"),
    (0x74639FCA8E43717C, "PED::RESURRECT_PED"),
    (0x445E49C55E96BD9E, "MISC::_FORCE_APPLY_OUTFIT_FROM_COLLECTION_TO_PED"),
    (0x7CB2C44217AD78A0, "MISC::_FETCH_OUTFIT_COLLECTION_KITS_ASYNC"),
    (0xCB938A84ADA7AA53, "INVENTORY::_ADD_INVENTORY_ITEM_TO_PED"),
]

EXCERPTS = [
    # ---- vehicle -----------------------------------------------------------------------------------
    ("E1. `_ADD_MOD_ITEM_TO_VEHICLE` handler 0x04A7E390: args = 16-byte vehicle handle (cells 0-1) + item (cell 2); "
     "lock 0x0AAD44E0 around the inner call", [(0x04A7E390, 0x04A7E3E6, None)]),
    ("E2. `_APPLY_VEHICLE_PRESET_BY_HASH` handler 0x04A7E950 (same shape: handle + preset)", [(0x04A7E950, 0x04A7E9A6, None)]),
    ("E3. Native lock: acquire 0x00004B40 (recursive, owner thread id) and release 0x04D9DAB0",
     [(0x00004B40, None, 12), (0x04D9DAB0, None, 13)]),
    ("E4. 0x04ABE000 = trainer `veh_add_mod_item_native`: vehicle from handle (0x00D35050), ECS id +0x9C, mod "
     "component 0x04E68150, tail-jump to 0x03D1E490 with NO null check of the component", [(0x04ABE000, 0x04ABE04D, None)]),
    ("E5. 0x04AA5360 = trainer `veh_remove_mod_item_native`: same, tail-jump to 0x03D1E200(comp, item, 0)",
     [(0x04AA5382, 0x04AA53B0, None)]),
    ("E6. 0x04E68150 `get_veh_mod_comp`: ECS column 0x1E of a vehicle id (0 when the car has none)", [(0x04E68150, 0x04E6819B, None)]),
    ("E7. 0x05301D10 `veh_has_mod_comp`: same column, returns a bool (what `_GET_MOD_ITEMS_ON_VEHICLE` checks first)",
     [(0x05301D10, 0x05301D53, None)]),
    ("E8. 0x03D1E490 `apply_veh_mod_item_by_hash`(comp, item): looks the item up in the shop item store 0x0AB83EB8 "
     "(entries at 0x0AB83EC0 + offset, +0x20 hash, +0x19 must be 1), then 0x03D1E560(comp, entry, 0, 1)",
     [(0x03D1E490, 0x03D1E560, None)]),
    ("E9. 0x03D1E560 `veh_mod_comp_apply_item`: first use of the component is [comp+0x304]/[comp+0x308] "
     "(faults on a null component); 0x03D1E9B0 = \"already fitted?\" over that list",
     [(0x03D1E560, 0x03D1E5B9, None), (0x03D1E9B0, 0x03D1E9DE, None)]),
    ("E10. 0x03D1E200 `remove_veh_mod_item_by_hash`(comp, item, 0): same fitted list, same item store",
     [(0x03D1E200, 0x03D1E25D, None)]),
    ("E11. 0x04AB04A0 (`_GET_MOD_ITEMS_ON_VEHICLE` inner): has-component check, then count +0x304, item pointers "
     "+0x308, item hash +0x20", [(0x04AB04DC, 0x04AB04FE, None), (0x04AB056A, 0x04AB058C, None)]),
    ("E12. 0x01244DC0 = trainer `get_veh_mod_by_cat`(out*, ecs, slot): accessor 0x04E681D0 (null-checked), walks "
     "+0x304/+0x308, slot of an item = [[item+0x10]+0x0C], 0x00019DA0 is just `*out = ecx`",
     [(0x01244DC0, 0x01244E3E, None), (0x00019DA0, None, 2)]),
    ("E13. 0x04AB35E0 (`_GET_CURRENT_MOD_ITEM_IN_SLOT_ON_VEHICLE` inner): 0x01244DC0 on the car's ECS id, "
     "0xFFFFFFFF when the handle doesn't resolve", [(0x04AB35E0, 0x04AB3633, None)]),
    ("E14. 0x04ABD8E0 (`_APPLY_VEHICLE_PRESET_BY_HASH` inner): vehicle from handle, then 0x03815BE0(veh, 0, preset, 0)",
     [(0x04ABD8E0, 0x04ABD928, None)]),
    ("E15. 0x03815BE0 preset apply: preset store 0x0A922F18, preset entry +0x28 must equal the car model's 64-bit "
     "hash ([[veh+0x20]+0x60]); component +0x2E4 == preset -> nothing to do; 0x03D452C0 sets the kit, 0x03D45450 "
     "the preset; then every fitted item not in the preset is removed (0x03D1E200) and the preset's parts fitted "
     "(0x03D1E560)",
     [(0x03815BE0, 0x03815C5C, None), (0x03815CA5, 0x03815CCF, None), (0x03815DBD, 0x03815DE0, None), (0x03815EC3, 0x03815F04, None),
      (0x03815E45, 0x03815E5C, None), (0x03815F43, 0x03815F94, None),
      (0x03815FE0, 0x03815FEE, None)]),
    ("E16. 0x03D45450 writes the preset to component +0x2E4 (after finding it in the store); 0x03D452C0 compares "
     "the kit at +0x2E0 and looks the new kit up in the kit store 0x0A922F20 (unknown hash -> return)",
     [(0x03D45504, 0x03D45515, None), (0x03D452C0, 0x03D45331, None)]),
    ("E17. 0x04AAC8C0 (`_GET_POSSIBLE_PRESETS_FOR_VEHICLE` inner) reads its list through 0x03816A40(ecs, out16)",
     [(0x04AAC8FD, 0x04AAC915, None), (0x04AAC988, 0x04AAC991, None), (0x04AAC9E3, 0x04AAC9F1, None)]),
    ("E18. 0x03816A40 `get_veh_kit_preset_items`(ecs, {cap,count,data}*): kit = component +0x2E0, then "
     "0x03816A70 finds the kit in the kit store 0x0A922F20 and appends each preset's hash (+0x20) of the "
     "kit's list (+0x2C count, +0x30 pointers); array grown with 0x04D9C140 (game heap)",
     [(0x03816A40, 0x03816A6C, None), (0x03816A80, 0x03816AAB, None), (0x03816B45, 0x03816B9E, None)]),
    ("E19. Trainer `veh_get_livery_byte` 0x04AB43E0 / `veh_set_livery_byte` 0x04AA3BB0: byte +0xBC of the "
     "object at +0x200 of ECS column 0x11 (0x04E24670), only when bit 24 of +0x130 is set (0x056DCB60)",
     [(0x04AB4409, 0x04AB4445, None), (0x04AA3BDC, 0x04AA3C17, None), (0x04E24670, 0x04E246BB, None),
      (0x056DCB60, 0x056DCB6B, None)]),
    ("E20. 0x04E681D0 (Kerosene's mod-component accessor, used by 0x01244DC0): same component through the "
     "per-archetype column table 0x0ABBF3B0 (works for any entity kind), 0 when absent",
     [(0x04E681D0, 0x04E68235, None)]),
    ("E21. 0x03816DB0 = trainer `veh_get_available_categories`(ecs, {cap,count,data}*): the SLOTS of the car's kit "
     "(component +0x2E0 looked up in the kit store 0x0A922F20), not what is fitted; null-checked",
     [(0x03816DB0, 0x03816E3C, None)]),
    ("E22. Game heap pair: 0x04D9C140(align, size) grows those arrays; trainer `game_heap_free` 0x04D9C130 frees them",
     [(0x04D9C130, None, 1), (0x04D9C140, None, 4)]),
    ("E23. `SET_VEHICLE_MOD_KIT` inner 0x04A9CCF0: takes an index (> 0, or -1), null-checks the component and "
     "writes +0x518 (byte) / +0x51C (float) through 0x03D45FF0 / 0x03D46040 - not the kit hash at +0x2E0",
     [(0x04A9CD1C, 0x04A9CD5C, None), (0x03D45FF0, 0x03D46031, None), (0x03D46040, 0x03D46052, None)]),
    # ---- ped ---------------------------------------------------------------------------------------
    ("P1. 0x019E4E60 = trainer `apply_metaped_item_direct`(ped, &handle12, mode, extra, &delegateA32, &delegateB32): "
     "copies both 32-byte delegates (never pass NULL), calls 0x02778520, and on failure calls delegate B only "
     "if its function pointer is set (zeroed delegates are safe)", [(0x019E4E60, 0x019E4EF7, None)]),
    ("P2. 0x02778520 apply core: preconditions only (ped non-null, queue 0x07895AD8.. not full, [ped+0x28] set, "
     "MetaPed object 0x00FE83B0(ped+0x9C), item record 0x02778940, LOD 0x055B1FC0, record +0x3D8, <= 0x17 "
     "pending); no reference to the local player anywhere in it", [(0x02778520, 0x027785E9, None)]),
    ("P3. 0x01A67930 = trainer `build_metaped_item_handle_12b`(out, item, type, variation): kind nibble 1 = item",
     [(0x01A67930, 0x01A67969, None)]),
    ("P4. 0x019E4DD0 = trainer `is_metaped_handle_loaded`", [(0x019E4DD0, 0x019E4DFC, None)]),
    ("P5. 0x02797AE0 = trainer `stream_and_apply_metaped_outfit`(token*, ped, mode, &outfit12, detail, filter): "
     "pool handle of ANY ped (ped pool 0x0ABB6918), game-owned delegates 0x02797BD0 / 0x02797BE0 / 0x02797CA0 / "
     "0x00AC0700 / 0x00004380, then 0x007A0E80 (stream request) - no script callback needed",
     [(0x02797AE0, 0x02797BCE, None)]),
    ("P6. 0x027AB720 = trainer `metaped_remove_categories` (Kerosene's removal; signature matches): any CPed, "
     "flags 0 -> ped default from 0x04E59150 +0x2A", [(0x027AB720, 0x027AB783, None)]),
    ("P7. The MetaPed object's component list (0x03998880 passes object+0xC8 to 0x027A9AA0): count +0x98 "
     "(object +0x160), blocks of 3 at +0xA0 (object +0x168), entries 0x28 apart, definition +0x54 category, "
     "+0x50 item", [(0x03998880, 0x039988EB, None), (0x027A9AB0, 0x027A9AC0, None), (0x027A9AE2, 0x027A9B1F, None),
                    (0x027A9B5C, 0x027A9B63, None)]),
    ("P8. 0x03E99E20 = trainer `remove_shop_item_by_cat` (`PED::_REMOVE_OUTFIT_KIT_FROM_PED` inner): takes any "
     "ped's 16-byte handle, CPed via 0x0526E340, MetaPed type 0x02799490, item lookup 0x00065FB0",
     [(0x03E99E20, 0x03E99EAB, None)]),
    ("P9. Kerosene's routines, first bytes on our exe (signatures in NOTES): 0x0526E340, 0x00FE83B0, 0x01AD8D40, "
     "0x01AD8A60, 0x02772770, 0x027993D0, 0x0384FD20, 0x01CF4740",
     [(0x0526E340, None, 3), (0x00FE83B0, None, 4), (0x01AD8D40, None, 5), (0x01AD8A60, None, 2),
      (0x02772770, None, 9), (0x027993D0, None, 6), (0x0384FD20, None, 6), (0x01CF4740, None, 9)]),
    ("P10. 0x01CF4740 (Kerosene's \"re-dress\"): called from RESURRECT_PED's chain (0x02963850 at 0x029639D2) and "
     "from `warp_ped_into_vehicle` 0x01628870 (at 0x01628D2C); works on category 0xBCC9A791 (joaat "
     "\"headphones\") via 0x01AD8AB0 and 0x027AB6C0 before filling (0x02772770) and building (0x027993D0)",
     [(0x029639D2, "ctx", 4), (0x01628870, None, 3), (0x01628D2C, "ctx", 4), (0x01CF4806, 0x01CF4862, None)]),
    ("P11. RESURRECT_PED inner 0x04BE41A0 reaches 0x02963850", [(0x04BE4272, "ctx", 4)]),
    ("P12. Script-callback lookup 0x01C17700 (current script thread from TLS gs:[0x58], +0x1478): called by the "
     "inners of `_FETCH_OUTFIT_COLLECTION_KITS_ASYNC` (0x03EB5E50 at 0x03EB5E90) and `_ADD_INVENTORY_ITEM_TO_PED` "
     "(0x03EB9110 at 0x03EB91C5)", [(0x01C17700, 0x01C1774C, None), (0x03EB5E90, "ctx", 3),
                                     (0x03EB91C5, "ctx", 3)]),
    ("P13. 0x027782F0 (Kerosene: puts a built look inventory on the ped) ends in the same 0x019E4E60",
     [(0x027782F0, None, 6), (0x02778381, "ctx", 3)]),
    ("P14. 0x0075E940 = trainer `lookup_metaped_outfit` (first instructions; unchanged key)",
     [(0x0075E940, None, 8)]),
]


LOCAL_PLAYER_PED = 0x0AB56E38  # rvas.json globals.local_player_ped
GATE_ROOTS = [  # functions the recommended paths run; checked for any read of the local-player global
    (0x019E4E60, "apply_metaped_item_direct"), (0x02778520, "MetaPed apply core"),
    (0x02797AE0, "stream_and_apply_metaped_outfit"), (0x027AB720, "metaped_remove_categories"),
    (0x03D1E490, "apply_veh_mod_item_by_hash"), (0x03D1E560, "veh_mod_comp_apply_item"),
    (0x03D1E200, "remove_veh_mod_item_by_hash"), (0x03815BE0, "veh preset apply"),
]


def rip_targets(img, start):
    f = img.func(start)
    body = img.insns(f[0], f[1], stop_at_int3=False) if f else img.insns(start, start + 0x400)  # leaf: up to int3
    out = set()
    for ins in body:
        m = re.search(r"rip ([+-]) 0x([0-9a-f]+)", ins.op_str)
        if m:
            d = int(m.group(2), 16)
            out.add(ins.address + ins.size + (d if m.group(1) == "+" else -d))
    return out


def gate_block(img):
    """Globals read by each root and by every function it calls directly (one level, direct calls only)."""
    lines = [f"; local_player_ped = 0x{LOCAL_PLAYER_PED:08x}; 'hit' would mean the function or a direct callee reads it"]
    for root, name in GATE_ROOTS:
        callees = sorted({t for _, _, t in img.calls(root)})
        own = sorted(t for t in rip_targets(img, root) if img.sec(t) in (".data", ".rdata") and img.sec(t) != ".text")
        hits = [c for c in [root] + callees if LOCAL_PLAYER_PED in rip_targets(img, c)]
        lines.append(f"0x{root:08x} {name}: {len(callees)} direct callees; local_player_ped "
                     + ("HIT in " + ", ".join(f"0x{h:08x}" for h in hits) if hits else "not referenced"))
        lines.append("    globals read by the function itself: " + (", ".join(f"0x{t:08x}" for t in own) or "none"))
    return lines


def native_block(img):
    lines = []
    for h, name in NATIVES:
        hs = img.handler(h)
        if len(hs) != 1:
            lines.append(f"; {name} 0x{h:016X}: handler NOT FOUND ({hs})")
            continue
        hb = hs[0]
        lines.append(f"; {name} 0x{h:016X} -> handler 0x{hb:08X}")
        b, e = img.func(hb)
        for ins in img.insns(b, e, stop_at_int3=False):
            is_inner = ins.mnemonic in ("call", "jmp") and ins.op_str.startswith("0x") and \
                int(ins.op_str, 16) not in (LOCK_ACQUIRE, LOCK_RELEASE) and not b <= int(ins.op_str, 16) < e
            if is_inner or (ins.mnemonic == "movabs" and f"0x{h:x}" in ins.op_str):
                lines.append(Image.fmt(ins))
    return lines


def excerpt_text(img):
    out = ["<!-- evidence:begin (generated by `python -I verify_looks.py excerpts --write`; do not edit by hand) -->",
           "", f"Executable: `{os.path.basename(EXE)}`, PE timestamp {img.pe.FILE_HEADER.TimeDateStamp}, "
           f"SizeOfImage 0x{img.pe.OPTIONAL_HEADER.SizeOfImage:08X} "
           f"({'1.0.2.1 as expected' if img.stamp_ok() else 'NOT the expected build'}).", "",
           "#### N. Native handlers: the inner call and the hash stored in the error stub", "", "```asm"]
    out += native_block(img)
    out += ["```", "", "#### G. Player gate scan: globals touched by the apply functions (direct callees included)",
            "", "```asm"]
    out += gate_block(img)
    out += ["```", ""]
    for title, ranges in EXCERPTS:
        out += [f"#### {title}", "", "```asm"]
        for i, (s, e, c) in enumerate(ranges):
            if i:
                out.append("; ...")
            if e == "ctx":  # the c instructions ending at the one at s, decoded from the function start
                f = img.func(s)
                ins = [x for x in img.insns(f[0], f[1], stop_at_int3=False) if x.address <= s]
                out += [Image.fmt(x) for x in ins[-c:]]
                continue
            out += [Image.fmt(x) for x in img.insns(s, e, c, stop_at_int3=e is None)]
        out += ["```", ""]
    out.append("<!-- evidence:end -->")
    return "\n".join(out)


RVA_TOKEN = re.compile(r"(?<![0-9A-Za-z_])0x([0-9A-Fa-f]{5,8})(?![0-9A-Za-z_])")


def trainer_hex(text, key):
    """Same lookup as the trainer's parse_json_hex (src/trainer.rs): first "key": value in the file."""
    m = re.search(r'"' + re.escape(key) + r'"\s*:\s*"?\s*(0[xX][0-9a-fA-F]+|\d+)', text)
    return int(m.group(1), 0) if m else None


def code_blocks(md_text):
    return re.findall(r"```asm\n(.*?)```", md_text, re.S)  # disassembly only; pseudo-code doesn't count


def rva_like(img, v, ignore):
    return 0x1000 <= v < IMAGE_SIZE and v not in ignore and img.sec(v) in (".text", ".rdata", ".data")


def check(img):
    ok = True
    print(f"exe {EXE}: stamp {img.pe.FILE_HEADER.TimeDateStamp}, size 0x{img.pe.OPTIONAL_HEADER.SizeOfImage:X}",
          "OK" if img.stamp_ok() else "WRONG BUILD")
    ok &= img.stamp_ok()
    prop = json.load(open(PROPOSED, encoding="utf-8"))
    live = open(RVAS, encoding="utf-8").read() if os.path.exists(RVAS) else None
    print(f"rvas.json {RVAS}: {'read' if live else 'not found, existing keys not compared'}")
    for section, entries in prop.items():
        if not isinstance(entries, dict):
            continue
        for key, ent in entries.items():
            if not isinstance(ent, dict) or "rva" not in ent:
                continue
            rva = int(ent["rva"], 16)
            notes = []
            if ent.get("native"):
                h = int(ent["native"], 16)
                hb, inner = img.native_inner(h)
                want = hb if ent.get("via") == "handler" else inner
                good = want == rva
                notes.append(f"native {ent['native']} -> handler {hb and hex(hb)}, inner {inner and hex(inner)}")
                ok &= good
            if ent.get("sig"):
                pat = parse_sig(ent["sig"])
                hits = img.sig_matches(pat, 3)
                good = hits == [rva]
                notes.append(f"sig hits {[hex(x) for x in hits]}")
                ok &= good
            if ent.get("first_bytes"):
                fb = bytes.fromhex(ent["first_bytes"].replace(" ", ""))
                o = img.off(rva)
                good = o is not None and img.data[o:o + len(fb)] == fb
                notes.append("first bytes " + ("match" if good else "DIFFER"))
                ok &= good
            if ent.get("existing"):
                have = trainer_hex(live, ent.get("rvas_key", key)) if live else None
                good = have == rva
                notes.append(f"rvas.json has {hex(have) if have is not None else 'nothing'}"
                             + (" (same)" if good else " (DIFFERENT)"))
                ok &= good or live is None
            if section == "globals":
                good = img.sec(rva) in (".data", ".rdata")
                notes.append(f"in {img.sec(rva)}")
                ok &= good
            if not notes:
                notes.append("no check given")
                ok = False
            print(f"{'ok ' if all('DIFFER' not in n and 'None' not in n and 'NOT' not in n for n in notes) else 'BAD'} "
                  f"{section}.{key} {ent['rva']}: " + "; ".join(notes))
    # coverage: every RVA in NOTES.md and rvas-proposed.json appears in a disassembly block of NOTES.md
    md = open(NOTES, encoding="utf-8").read()
    ignore = {int(x, 16) for x in re.findall(r"not-rvas:([^>]*)-->", md)[0].replace(",", " ").split()} \
        if "not-rvas:" in md else set()
    quoted = set()
    for blk in code_blocks(md):
        quoted |= {int(m, 16) for m in RVA_TOKEN.findall(blk)}
    prose = re.sub(r"```asm\n.*?```", "", md, flags=re.S)
    wanted = {}
    for name, text in (("NOTES.md", prose), ("rvas-proposed.json", open(PROPOSED, encoding="utf-8").read())):
        for m in RVA_TOKEN.findall(text):
            v = int(m, 16)
            if rva_like(img, v, ignore):
                wanted.setdefault(v, set()).add(name)
    missing = sorted(v for v in wanted if v not in quoted)
    print(f"coverage: {len(wanted)} RVAs named, {len(wanted) - len(missing)} quoted in a disassembly block")
    for v in missing:
        print(f"  NOT QUOTED: 0x{v:08X} (in {', '.join(sorted(wanted[v]))})")
    ok &= not missing
    print("RESULT:", "PASS" if ok else "FAIL")
    return ok


def main(argv):
    if len(argv) < 2:
        print(__doc__)
        return 2
    img = Image(EXE)
    cmd = argv[1]
    if cmd == "check":
        return 0 if check(img) else 1
    if cmd == "excerpts":
        text = excerpt_text(img)
        if "--write" in argv:
            md = open(NOTES, encoding="utf-8").read()
            new = re.sub(r"<!-- evidence:begin.*?<!-- evidence:end -->", lambda _: text, md, flags=re.S)
            if new == md and "<!-- evidence:begin" not in md:
                new = md.rstrip() + "\n\n" + text + "\n"
            open(NOTES, "w", encoding="utf-8", newline="\n").write(new)
            print("NOTES.md evidence written")
        else:
            print(text)
        return 0
    if cmd == "native":
        for a in argv[2:]:
            h = int(a, 16)
            hs = img.handler(h)
            print(f"0x{h:016X}: handler {[hex(x) for x in hs]}")
            for hb in hs:
                for at, kind, t in img.calls(hb):
                    tag = " (lock)" if t in (LOCK_ACQUIRE, LOCK_RELEASE) else ""
                    print(f"   {kind} 0x{t:08X} at 0x{at:08X}{tag}")
        return 0
    if cmd == "sig":
        for a in argv[2:]:
            r = int(a, 16)
            pat = img.make_sig(r)
            print(f"0x{r:08X}: {pat_str(pat) if pat else 'no unique signature within the function'}")
        return 0
    if cmd == "dis":
        r = int(argv[2], 16)
        n = int(argv[3]) if len(argv) > 3 else 40
        for ins in img.insns(r, None, n, stop_at_int3=False):
            print(Image.fmt(ins))
        return 0
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
