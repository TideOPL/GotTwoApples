"""Self-check for this folder: every quoted instruction in NOTES.md must match a line in disasm/*.txt
(address, mnemonic, operands; trailing '; comments' ignored), and every function RVA in
rvas-proposed.json must be the start of a dumped function ('==== name @ 0x...') and be quoted in NOTES.md.
Usage: python -I tools/check_notes.py <this folder>"""
import json, pathlib, re, sys
root = pathlib.Path(sys.argv[1])
ins_re = re.compile(r"^(0x[0-9a-f]{8}):\s+(\S+)\s*(.*?)\s*(?:;.*)?$")
def norm(line):
    m = ins_re.match(line.strip())
    if not m: return None
    return (int(m.group(1), 16), m.group(2), re.sub(r"\s+", " ", m.group(3)).strip())
dumped, starts = set(), set()
for f in sorted((root / "disasm").glob("*.txt")):
    for line in f.read_text().splitlines():
        h = re.match(r"^==== .* @ (0x[0-9a-f]+)$", line)
        if h: starts.add(int(h.group(1), 16)); continue
        n = norm(line)
        if n: dumped.add(n)
notes = (root / "NOTES.md").read_text(encoding="utf-8")
blocks = re.findall(r"```\n(.*?)```", notes, re.S)
quoted = [norm(l) for b in blocks for l in b.splitlines() if norm(l)]
bad = [q for q in quoted if q not in dumped]
print(f"quoted instructions: {len(quoted)}, not found in dumps: {len(bad)}")
for b in bad: print("  MISSING", hex(b[0]), b[1], b[2])
headers = {int(x, 16) for b in blocks for x in re.findall(r"@ (0x[0-9a-f]+)", b)}
prop = json.loads((root / "rvas-proposed.json").read_text())
miss = 0
for k, v in prop["functions"].items():
    r = int(v, 16)
    ok_dump, ok_note = r in starts, r in headers
    if not (ok_dump and ok_note):
        miss += 1; print(f"  RVA {k} {v}: dumped={ok_dump} quoted_in_notes={ok_note}")
print(f"proposed functions: {len(prop['functions'])}, without dump+quote: {miss}")
sys.exit(1 if bad or miss else 0)
