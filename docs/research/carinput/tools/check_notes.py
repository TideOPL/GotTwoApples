"""Re-verify docs/research/carinput against game_scarlett_master.exe 1.0.2.1 (and the PS5 payload when present).

Run from menyoo-dx12-src (no arguments needed):

    python -I docs/research/carinput/tools/check_notes.py [--exe PATH] [--pylib DIR] [--payload PATH] [--no-sha]

Checks, each straight from the exe (never from the dumps):
  1. the exe's SHA-256 equals rvas-proposed.json "exe.sha256" (skip with --no-sha);
  2. every instruction line "0x...: mnemonic operands" inside ```asm blocks of NOTES.md and in disasm/*.txt decodes
     to exactly that instruction at that address (comments after ';' ignored);
  3. every "functions" and "trainer_keys_checked" entry is a function start (a .pdata start, int3/ret padding
     before it, or the target of a direct call/jmp), has a "==== name @ 0x..." dump in disasm/, and its address
     appears in NOTES.md; every "functions" entry also has a "function_signatures" line;
  4. every "natives" entry: the handler holds `movabs rcx, <hash>` and calls or jumps to the listed impl; the
     native's name and its handler address appear in NOTES.md;
  5. every "offsets" / "constants" entry appears as a number in the operands of each evidence instruction, and
     every constant appears in NOTES.md;
  6. "data_f32" match the exe's bytes and the "joaat" names hash to the listed values;
  7. with the PS5 LeonidaLoader file present (rvas-proposed.json "payload.file" or --payload): every line in
     ```payload blocks of NOTES.md decodes to that instruction in the payload, and the payload's u32 data,
     strings and floats match. Without the file these are skipped and said so (not a failure).
It also says (as information, not a failure) whether config/rvas.json holds the trainer keys it checked.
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
sys.path.insert(0, HERE)
from cre import DEFAULT_EXE, DEFAULT_PYLIB, joaat  # noqa: E402

INSN_RE = re.compile(r"^\s*(0x[0-9a-fA-F]+):\s+(\S+)(.*)$")
HEADER_RE = re.compile(r"^==== (\S+) @ (0x[0-9a-fA-F]+)(?:\.\.(0x[0-9a-fA-F]+))?(\s+\(not a \.pdata start\))?\s*$")
HEX_RE = re.compile(r"0x[0-9a-fA-F]+")
NUM_RE = re.compile(r"0x[0-9a-fA-F]+|(?<![\w.])\d+(?![\w.])")


def norm(text):
    return re.sub(r"\s+", " ", text.split(";")[0]).strip().lower()


def numbers(op_str):
    return {int(x, 16) if x.lower().startswith("0x") else int(x) for x in NUM_RE.findall(op_str)}


class Payload:
    """The PS5 payload: an ELF64 inside LeonidaLoader at a fixed file offset (read-only, no pyelftools needed)."""

    def __init__(self, path, inner_off, capstone):
        raw = open(path, "rb").read()[inner_off:]
        if raw[:4] != b"\x7fELF":
            raise ValueError(f"no ELF at {inner_off:#x}")
        shoff, = struct.unpack_from("<Q", raw, 0x28)
        shentsize, shnum = struct.unpack_from("<HH", raw, 0x3A)
        self.secs = []
        for k in range(shnum):
            o = shoff + k * shentsize
            _name, typ, flags, addr, off, size = struct.unpack_from("<IIQQQQ", raw, o)
            if typ != 8 and size and flags & 2:  # SHF_ALLOC with file bytes (.text sits at address 0)
                self.secs.append((addr, size, off))
        self.raw = raw
        self.md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)

    def read(self, va, n):
        for addr, size, off in self.secs:
            if addr <= va < addr + size:
                return self.raw[off + va - addr: off + va - addr + n]
        return None

    def insn(self, va):
        b = self.read(va, 16)
        return next(self.md.disasm(b, va), None) if b else None


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--exe", default=DEFAULT_EXE)
    ap.add_argument("--pylib", default=DEFAULT_PYLIB)
    ap.add_argument("--payload", default=None)
    ap.add_argument("--no-sha", action="store_true")
    args = ap.parse_args()
    from cre import Exe
    X = Exe(args.exe, args.pylib)
    import capstone

    fails, counts, info = [], {}, []

    def bump(key):
        counts[key] = counts.get(key, 0) + 1

    def fail(msg):
        fails.append(msg)

    notes = open(os.path.join(FOLDER, "NOTES.md"), encoding="utf-8").read()
    prop = json.load(open(os.path.join(FOLDER, "rvas-proposed.json"), encoding="utf-8"))
    notes_numbers = {int(h, 16) for h in HEX_RE.findall(notes)}

    # 1. sha256
    if not args.no_sha:
        digest = hashlib.sha256(X.data).hexdigest()
        if digest != prop["exe"]["sha256"]:
            fail(f"sha256 {digest} != {prop['exe']['sha256']} (different exe?)")
        bump("sha256")

    # 2. quoted instructions: NOTES.md ```asm blocks and the dumps
    def check_line(where, line, decode, key):
        m = INSN_RE.match(line)
        if not m:
            return
        rva = int(m.group(1), 16)
        want = norm(m.group(2) + " " + m.group(3))
        ins = decode(rva)
        got = norm(f"{ins.mnemonic} {ins.op_str}") if ins else "<no instruction>"
        if got != want:
            fail(f"{where}: {m.group(1)} quoted '{want}', {key} has '{got}'")
        bump(key + " instructions")

    payload_lines = []
    block = None
    for n, line in enumerate(notes.splitlines(), 1):
        if line.startswith("```"):
            block = None if block else (line.strip()[3:] or "text")
            continue
        if block == "asm":
            check_line(f"NOTES.md:{n}", line, X.insn, "exe")
        elif block == "payload":
            payload_lines.append((f"NOTES.md:{n}", line))

    dumped = {}
    for path in sorted(glob.glob(os.path.join(FOLDER, "disasm", "*.txt"))):
        name = os.path.basename(path)
        for n, line in enumerate(open(path, encoding="utf-8").read().splitlines(), 1):
            h = HEADER_RE.match(line)
            if h:
                dumped.setdefault(int(h.group(2), 16), []).append(f"{name}:{n}")
                continue
            check_line(f"{name}:{n}", line, X.insn, "exe")
    if not dumped:
        fail("no dumps found in disasm/ (run tools/make_dumps.py)")

    # 3. functions and the trainer keys this research re-checked
    targets = None

    def is_function_start(rva):
        nonlocal targets
        fb = X.func_bounds(rva)
        if fb and fb[0] == rva:
            return True
        o = X.rva2off(rva)
        if o is None:
            return False
        if X.data[o - 1] in (0xCC, 0xC3):
            return True
        if targets is None:
            targets = direct_targets(X)
        return rva in targets

    sigs = prop.get("function_signatures", {})
    for section in ("functions", "trainer_keys_checked"):
        for key, val in prop.get(section, {}).items():
            rva = int(val, 16)
            if not is_function_start(rva):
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
        body = list(X.insns(handler, handler + 0x200))
        cut = next((k for k, i in enumerate(body) if i.mnemonic == "int3"), len(body))
        body = body[:cut]
        has_hash = any(i.mnemonic == "movabs" and i.op_str.startswith("rcx, ")
                       and int(i.op_str.split(", ")[1], 16) == want_hash for i in body)
        reaches = any(i.mnemonic in ("call", "jmp") and i.op_str.startswith("0x") and int(i.op_str, 16) == impl
                      for i in body)
        if not has_hash:
            fail(f"natives.{key}: handler {nat['handler']} has no 'movabs rcx, {nat['hash']}'")
        if not reaches:
            fail(f"natives.{key}: handler {nat['handler']} does not call/jmp impl {nat['impl']}")
        short = nat["native"].split("::")[1].lstrip("_")
        if short not in notes:
            fail(f"natives.{key}: {nat['native']} not named in NOTES.md")
        if handler not in notes_numbers:
            fail(f"natives.{key}: handler {nat['handler']} not in NOTES.md")
        bump("natives")

    # 5. offsets and constants
    for section, ev_section in (("offsets", "offset_evidence"), ("constants", "constant_evidence")):
        evidence = prop.get(ev_section, {})
        for key, val in prop.get(section, {}).items():
            want = int(val, 16)
            if not evidence.get(key):
                fail(f"{section}.{key}: no {ev_section} entry")
                continue
            for at in evidence[key]:
                ins = X.insn(int(at, 16))
                if ins is None or want not in numbers(ins.op_str):
                    shown = f"{ins.mnemonic} {ins.op_str}" if ins else "?"
                    fail(f"{section}.{key} {val}: not in operands of {at} ({shown})")
            if section == "constants" and want not in notes_numbers:
                fail(f"constants.{key} {val}: not in NOTES.md")
            bump(section)

    # 6. data and joaat names
    for at, want in prop.get("data_f32", {}).items():
        got = X.f32(int(at, 16))
        if got != want:
            fail(f"data_f32 {at}: exe has {got}, expected {want}")
        bump("data")
    for name, want_hash in prop.get("joaat", {}).items():
        if joaat(name) != int(want_hash, 16):
            fail(f"joaat({name!r}) = {joaat(name):#x} != {want_hash}")
        if int(want_hash, 16) not in notes_numbers:
            fail(f"joaat({name!r}) {want_hash} not in NOTES.md")
        bump("data")

    # 7. the PS5 payload (optional)
    pay = prop.get("payload", {})
    path = args.payload or pay.get("file")
    if path and os.path.exists(path):
        P = Payload(path, int(pay["inner_elf_offset"], 16), capstone)
        for where, line in payload_lines:
            check_line(where, line, P.insn, "payload")
        for at, values in pay.get("u32", {}).items():
            b = P.read(int(at, 16), 4 * len(values))
            got = list(struct.unpack(f"<{len(values)}I", b)) if b else None
            if got != values:
                fail(f"payload u32 {at}: has {got}, expected {values}")
            bump("payload data")
        for at, want in pay.get("strings", {}).items():
            b = P.read(int(at, 16), len(want) + 1) or b""
            if b != want.encode() + b"\0":
                fail(f"payload string {at}: has {b!r}, expected {want!r}")
            bump("payload data")
        for at, want in pay.get("f32", {}).items():
            b = P.read(int(at, 16), 4)
            got = struct.unpack("<f", b)[0] if b else None
            if got != want:
                fail(f"payload f32 {at}: has {got}, expected {want}")
            bump("payload data")
        if not payload_lines:
            fail("no ```payload lines in NOTES.md")
    else:
        info.append(f"payload file not found ({path}): {len(payload_lines)} payload lines and payload data not checked")

    # information only: does config/rvas.json still hold the trainer keys checked here?
    try:
        config = open(CONFIG, encoding="utf-8").read()
        for key, val in prop.get("trainer_keys_checked", {}).items():
            m = re.search(r'"' + re.escape(key) + r'"\s*:\s*"(0x[0-9a-fA-F]+)"', config)
            if not m:
                info.append(f"config/rvas.json has no key {key}")
            elif int(m.group(1), 16) != int(val, 16):
                info.append(f"config/rvas.json {key} = {m.group(1)}, this research checked {val}")
        for key in prop.get("functions", {}):
            if re.search(r'"' + re.escape(key) + r'"\s*:', config):
                info.append(f"config/rvas.json already has proposed key {key}")
    except OSError as e:
        info.append(f"could not read {CONFIG}: {e}")

    for key in ("sha256", "exe instructions", "payload instructions", "functions", "natives", "offsets",
                "constants", "data", "payload data"):
        print(f"  {key:21} {counts.get(key, 0)} checked")
    for line in info:
        print("  info: " + line)
    if fails:
        print(f"FAIL: {len(fails)} problem(s)")
        for f in fails:
            print("  - " + f)
        return 1
    print("OK: every cited RVA, instruction, native, offset, constant, data value and payload fact matches")
    return 0


def direct_targets(X):
    """RVAs reached by a direct E8/E9 rel32 anywhere in executable sections."""
    import numpy as np
    out = set()
    for s in X.pe.sections:
        if not s.Characteristics & 0x20000000:
            continue
        va, raw, size = s.VirtualAddress, s.PointerToRawData, s.SizeOfRawData
        arr = np.frombuffer(X.data[raw:raw + size], dtype=np.uint8)
        for op in (0xE8, 0xE9):
            idx = np.nonzero(arr[:-5] == op)[0]
            rel = (arr[idx + 1].astype(np.int64) | (arr[idx + 2].astype(np.int64) << 8)
                   | (arr[idx + 3].astype(np.int64) << 16) | (arr[idx + 4].astype(np.int64) << 24))
            rel = np.where(rel >= 2 ** 31, rel - 2 ** 32, rel)
            out.update((va + idx + 5 + rel).tolist())
    return out


if __name__ == "__main__":
    sys.exit(main())
