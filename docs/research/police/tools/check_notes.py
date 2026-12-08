"""Re-verify docs/research/police against game_scarlett_master.exe 1.0.2.1.

Run from menyoo-dx12-src (no arguments needed):

    python -I docs/research/police/tools/check_notes.py [--exe PATH] [--pylib DIR] [--no-sha]

Checks, each straight from the exe (never from the dumps):
  1. the exe's SHA-256 equals rvas-proposed.json "exe.sha256" (skip with --no-sha);
  2. every instruction line "0x...: mnemonic operands" inside ```asm blocks of NOTES.md and in disasm/*.txt decodes
     to exactly that instruction at that address (comments after ';' ignored);
  3. every "functions" and "trainer_keys_checked" entry is a function start (int3/ret padding before it, or the
     target of a direct call/jmp), has a "==== name @ 0x..." dump in disasm/, and its address appears in NOTES.md;
     every "functions" entry also has a "function_signatures" line;
  4. every "natives" entry: the handler holds `movabs rcx, <hash>` and calls or jumps to the listed impl; the native's
     short name and its handler address appear in NOTES.md;
  5. every "globals" entry is referenced rip-relatively by each function listed in "global_refs";
  6. every "offsets" / "constants" entry appears as a number in the operands of each evidence instruction;
  7. "data_u32", the "poptype_parenum" table and the "joaat" names match the exe / the hash function.
It also says (as information, not a failure) whether config/rvas.json still holds the trainer keys it checked.
Exit code 0 when everything holds, 1 otherwise.
"""
import argparse
import glob
import hashlib
import json
import os
import re
import struct
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
FOLDER = os.path.dirname(HERE)
CONFIG = os.path.normpath(os.path.join(FOLDER, "..", "..", "..", "config", "rvas.json"))
DEFAULT_EXE = "G:/GTA 6 Xbox/GTA 6 Xbox dump/game_scarlett_master.exe"
DEFAULT_PYLIB = "E:/Gta 6 xbox/re-tools/pylib"
INSN_RE = re.compile(r"^\s*(0x[0-9a-fA-F]+):\s+(\S+)(.*)$")
HEADER_RE = re.compile(r"^==== (\S+) @ (0x[0-9a-fA-F]+)(?:\.\.(0x[0-9a-fA-F]+))?\s*$")
HEX_RE = re.compile(r"0x[0-9a-fA-F]+")


def joaat(s):
    h = 0
    for c in s.encode():
        h = (h + c) & 0xFFFFFFFF
        h = (h + (h << 10)) & 0xFFFFFFFF
        h ^= h >> 6
    h = (h + (h << 3)) & 0xFFFFFFFF
    h ^= h >> 11
    return (h + (h << 15)) & 0xFFFFFFFF


def norm(text):
    return re.sub(r"\s+", " ", text.split(";")[0]).strip().lower()


class Exe:
    def __init__(self, path, capstone, pefile):
        self.pe = pefile.PE(path, fast_load=True)
        self.data = open(path, "rb").read()
        self.secs = [(s.VirtualAddress, s.SizeOfRawData, s.PointerToRawData, s.Characteristics) for s in self.pe.sections]
        self.md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        self._targets = None

    def off(self, rva):
        for va, size, raw, _ in self.secs:
            if va <= rva < va + size:
                return rva - va + raw
        return None

    def insn(self, rva):
        o = self.off(rva)
        if o is None:
            return None
        return next(self.md.disasm(self.data[o:o + 16], rva), None)

    def body(self, rva, maxbytes=0x6000):
        o = self.off(rva)
        out = []
        for ins in self.md.disasm(self.data[o:o + maxbytes], rva):
            if ins.mnemonic == "int3":
                break
            out.append(ins)
        return out

    @staticmethod
    def rip_target(ins):
        m = re.search(r"rip ([+-]) 0x([0-9a-f]+)", ins.op_str)
        if not m:
            return None
        d = int(m.group(2), 16)
        return ins.address + ins.size + (d if m.group(1) == "+" else -d)

    def direct_targets(self):
        """RVAs reached by a direct E8/E9 rel32 anywhere in executable sections (computed once)."""
        if self._targets is None:
            targets = set()
            try:
                import numpy as np
            except ImportError:
                np = None
            for va, size, raw, ch in self.secs:
                if not ch & 0x20000000:
                    continue
                sec = self.data[raw:raw + size]
                if np is not None:
                    arr = np.frombuffer(sec, dtype=np.uint8)
                    for op in (0xE8, 0xE9):
                        idx = np.nonzero(arr[:-5] == op)[0]
                        rel = (arr[idx + 1].astype(np.int64) | (arr[idx + 2].astype(np.int64) << 8)
                               | (arr[idx + 3].astype(np.int64) << 16) | (arr[idx + 4].astype(np.int64) << 24))
                        rel = np.where(rel >= 2 ** 31, rel - 2 ** 32, rel)
                        targets.update((va + idx + 5 + rel).tolist())
                else:
                    for i in range(len(sec) - 5):
                        if sec[i] in (0xE8, 0xE9):
                            targets.add(va + i + 5 + struct.unpack_from("<i", sec, i + 1)[0])
            self._targets = targets
        return self._targets

    def is_function_start(self, rva):
        o = self.off(rva)
        if o is None:
            return False
        if self.data[o - 1] in (0xCC, 0xC3):
            return True
        return rva in self.direct_targets()


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--exe", default=DEFAULT_EXE)
    ap.add_argument("--pylib", default=DEFAULT_PYLIB)
    ap.add_argument("--no-sha", action="store_true")
    args = ap.parse_args()
    sys.path.insert(0, args.pylib)
    import capstone
    import pefile

    fails = []
    counts = {}

    def bump(key):
        counts[key] = counts.get(key, 0) + 1

    def fail(msg):
        fails.append(msg)

    notes = open(os.path.join(FOLDER, "NOTES.md"), encoding="utf-8").read()
    prop = json.load(open(os.path.join(FOLDER, "rvas-proposed.json"), encoding="utf-8"))
    notes_numbers = {int(h, 16) for h in HEX_RE.findall(notes)}
    exe = Exe(args.exe, capstone, pefile)

    # 1. sha256
    if not args.no_sha:
        digest = hashlib.sha256(exe.data).hexdigest()
        if digest != prop["exe"]["sha256"]:
            fail(f"sha256 {digest} != {prop['exe']['sha256']} (different exe?)")
        bump("sha256")

    # 2. quoted instructions: NOTES.md asm blocks and the dumps
    def check_line(where, line):
        m = INSN_RE.match(line)
        if not m:
            return
        rva = int(m.group(1), 16)
        want = norm(m.group(2) + " " + m.group(3))
        ins = exe.insn(rva)
        got = norm(f"{ins.mnemonic} {ins.op_str}") if ins else "<no instruction>"
        if got != want:
            fail(f"{where}: {m.group(1)} quoted '{want}', exe has '{got}'")
        bump("instructions")

    in_asm = False
    for n, line in enumerate(notes.splitlines(), 1):
        if line.startswith("```"):
            in_asm = line.strip() == "```asm"
            continue
        if in_asm:
            check_line(f"NOTES.md:{n}", line)

    dumped = {}
    for path in sorted(glob.glob(os.path.join(FOLDER, "disasm", "*.txt"))):
        name = os.path.basename(path)
        for n, line in enumerate(open(path, encoding="utf-8").read().splitlines(), 1):
            h = HEADER_RE.match(line)
            if h:
                dumped.setdefault(int(h.group(2), 16), []).append(f"{name}:{n}")
                continue
            check_line(f"{name}:{n}", line)
    if not dumped:
        fail("no dumps found in disasm/")

    # 3. functions and the trainer keys this research re-checked
    sigs = prop.get("function_signatures", {})
    for section in ("functions", "trainer_keys_checked"):
        for key, val in prop.get(section, {}).items():
            rva = int(val, 16)
            if not exe.is_function_start(rva):
                fail(f"{section}.{key} {val}: not a function start")
            if rva not in dumped:
                fail(f"{section}.{key} {val}: no '==== ... @ {rva:#x}' dump in disasm/")
            if rva not in notes_numbers:
                fail(f"{section}.{key} {val}: not named in NOTES.md")
            if section == "functions" and key not in sigs:
                fail(f"functions.{key}: no function_signatures entry")
            bump("functions")

    # 4. natives
    for key, nat in prop.get("natives", {}).items():
        handler, impl, want_hash = int(nat["handler"], 16), int(nat["impl"], 16), int(nat["hash"], 16)
        body = exe.body(handler, 0x800)
        has_hash = any(i.mnemonic == "movabs" and i.op_str.startswith("rcx, ")
                       and int(i.op_str.split(", ")[1], 16) == want_hash for i in body)
        reaches = any(i.mnemonic in ("call", "jmp") and i.op_str.startswith("0x") and int(i.op_str, 16) == impl
                      for i in body)
        if not has_hash:
            fail(f"natives.{key}: handler {nat['handler']} has no 'movabs rcx, {nat['hash']}'")
        if not reaches:
            fail(f"natives.{key}: handler {nat['handler']} does not call/jmp impl {nat['impl']}")
        short = nat["native"].split("::")[1].lstrip("_")
        if short not in notes and nat["native"] not in notes:
            fail(f"natives.{key}: {nat['native']} not named in NOTES.md")
        if handler not in notes_numbers:
            fail(f"natives.{key}: handler {nat['handler']} not in NOTES.md")
        bump("natives")

    # 5. globals
    refs = prop.get("global_refs", {})
    for key, val in prop.get("globals", {}).items():
        g = int(val, 16)
        if key not in refs or not refs[key]:
            fail(f"globals.{key}: no global_refs entry")
            continue
        for fn in refs[key]:
            if not any(Exe.rip_target(i) == g for i in exe.body(int(fn, 16))):
                fail(f"globals.{key} {val}: not referenced by {fn}")
        if g not in notes_numbers:
            fail(f"globals.{key} {val}: not in NOTES.md")
        bump("globals")

    # 6. offsets and constants
    for section, ev_section in (("offsets", "offset_evidence"), ("constants", "constant_evidence")):
        evidence = prop.get(ev_section, {})
        for key, val in prop.get(section, {}).items():
            want = int(val, 16)
            if key not in evidence or not evidence[key]:
                fail(f"{section}.{key}: no {ev_section} entry")
                continue
            for at in evidence[key]:
                ins = exe.insn(int(at, 16))
                nums = {int(x, 16) for x in HEX_RE.findall(ins.op_str)} if ins else set()
                if want not in nums:
                    shown = ins.mnemonic + " " + ins.op_str if ins else "?"
                    fail(f"{section}.{key} {val}: not in operands of {at} ({shown})")
            if section == "constants" and want not in notes_numbers:
                fail(f"constants.{key} {val}: not in NOTES.md")
            bump(section)

    # 7. data, the poptype table and joaat names
    for at, values in prop.get("data_u32", {}).items():
        o = exe.off(int(at, 16))
        got = list(struct.unpack_from(f"<{len(values)}I", exe.data, o))
        if got != values:
            fail(f"data_u32 {at}: exe has {[hex(x) for x in got]}, expected {[hex(x) for x in values]}")
        bump("data")
    pe = prop.get("poptype_parenum")
    if pe:
        base = exe.off(int(pe["rva"], 16))
        for i, (name, want_hash, want_val) in enumerate(pe["entries"]):
            h, v = struct.unpack_from("<II", exe.data, base + i * pe["entry_size"])
            if h != int(want_hash, 16) or v != want_val:
                fail(f"poptype_parenum[{i}]: exe has hash {h:#x} value {v}, expected {want_hash} {want_val}")
            if name is not None and joaat(name) != int(want_hash, 16):
                fail(f"poptype_parenum[{i}]: joaat({name}) = {joaat(name):#x} != {want_hash}")
            bump("data")
    for name, want_hash in prop.get("joaat", {}).items():
        if joaat(name) != int(want_hash, 16):
            fail(f"joaat({name!r}) = {joaat(name):#x} != {want_hash}")
        bump("data")

    # information only: does config/rvas.json still hold the trainer keys checked here?
    info = []
    try:
        config = open(CONFIG, encoding="utf-8").read()
        # The trainer renamed the two misnamed keys (Q3); older rvas.json files keep the old names.
        renamed = {"set_police_ignore_player": "set_wanted_alert_suppression_blocked", "set_everyone_ignore_player": "set_dispatch_cops_for_player"}
        for key, val in prop.get("trainer_keys_checked", {}).items():
            m = re.search(r'"' + re.escape(key) + r'"\s*:\s*"(0x[0-9a-fA-F]+)"', config)
            if not m and key in renamed:
                m = re.search(r'"' + re.escape(renamed[key]) + r'"\s*:\s*"(0x[0-9a-fA-F]+)"', config)
                if m:
                    info.append(f"config/rvas.json holds {key} under its real name {renamed[key]}")
            if not m:
                info.append(f"config/rvas.json has no key {key}")
            elif int(m.group(1), 16) != int(val, 16):
                info.append(f"config/rvas.json {key} = {m.group(1)}, this research checked {val}")
    except OSError as e:
        info.append(f"could not read {CONFIG}: {e}")

    for key in ("sha256", "instructions", "functions", "natives", "globals", "offsets", "constants", "data"):
        print(f"  {key:13} {counts.get(key, 0)} checked")
    for line in info:
        print("  info: " + line)
    if fails:
        print(f"FAIL: {len(fails)} problem(s)")
        for f in fails:
            print("  - " + f)
        return 1
    print("OK: every cited RVA, instruction, native signature, global, offset, constant and data value matches the exe")
    return 0


if __name__ == "__main__":
    sys.exit(main())
