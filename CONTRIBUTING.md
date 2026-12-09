# Contributing to GotTwoApples

Contributions are welcome — bug fixes, co-op improvements, RVA verifications, translations, and documentation. Please read the rules below before opening a pull request.

## Legal & Content Rules

- **No copyrighted game files or disassembly:** never commit game executables, game assets, raw disassembly dumps (`disasm/` folders), or scripts whose sole purpose is dumping/disassembling the game binary.
- **No personal data:** never commit local user profile paths, personal IP addresses, e-mail addresses, or unredacted session logs.
- **No piracy:** do not include links or instructions for obtaining game files or console dumps.

---

## Building & Checking Locally

GotTwoApples requires Rust `1.88+` with the **MSVC** target toolchain (`stable-x86_64-pc-windows-msvc`).

```powershell
# 1. Build the workspace in release mode
cargo +stable-x86_64-pc-windows-msvc build --release --workspace

# 2. Run the full workspace test suite (single-threaded: tests share global state)
cargo +stable-x86_64-pc-windows-msvc test --release --workspace -- --test-threads=1

# 3. Run the public-hygiene check script
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check-public.ps1
```

Both the workspace tests and `scripts/check-public.ps1` must pass before opening a pull request.

---

## Verifying and Documenting RVAs (`config/rvas.json`)

Every game address in `config/rvas.json` targets **GTA VI Xbox `1.0.2.1`** (`game_scarlett_master.exe`).

1. **Verify directly against the binary** (function start / `.pdata`, native handler 64-bit hash, exact x64 calling convention, and 16-byte vector/struct alignment requirements where SSE/AVX instructions are used).
2. **Keep `config/rvas.json` and `config/rvas.example.json` in sync:** any new key added to `RvaTable` must appear in `config/rvas.example.json` (set to `0`) and in `config/rvas.json` (with its verified hex RVA).
3. **Document findings cleanly:** write prose summaries, RVAs, struct offsets, and calling conventions in `docs/research/` (or inline comments). Do **not** paste large blocks of raw disassembly (keep any short illustrative excerpt under ~10 lines, or summarize in prose + RVAs).
4. **Add unit tests** in `src/trainer.rs` (or the relevant module) verifying parsing and graceful fallback when the new key is missing or `0`.

---

## Codebase House Rules

These rules protect game stability, frame pacing, and debuggability inside the DX12 / main-tick hook:

1. **No per-frame `VirtualQuery`:** never call `VirtualQuery` in hot per-frame loops. Cache or validate memory safely without per-frame OS memory-map queries.
2. **Use `safe_read` for game memory:** read game structures through the codebase's `safe_read` helpers (never bare unchecked pointer dereferences into unverified game memory).
3. **Entity removal via `destroy_entity_checked`:** always delete spawned/synced game entities through `destroy_entity_checked` so handle validity, pool state, and ownership checks are respected.
4. **Missing or zero RVA keys degrade cleanly:** a missing or `0` key in `rvas.json` must disable **only** the specific feature that needs it — never crash, panic, or break unrelated features.
5. **Rate-limit all log lines:** never emit unbounded per-frame log lines to `GotTwoApples.log`. Log state transitions, once-per-session warnings, or periodic summaries (e.g., every 1–5 s).

---

## Pull Request Checklist

- Keep PRs focused and well-scoped.
- Update docs (`README.md`, `docs/`) if user-visible behaviour, config keys, or hotkeys change.
- Confirm `cargo +stable-x86_64-pc-windows-msvc test --release --workspace -- --test-threads=1` and `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check-public.ps1` both pass.
- Note any in-game testing performed (single-player and/or 2-player co-op).

---

## Licence & Sign-Off

By submitting a contribution to GotTwoApples, you agree that your contribution is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**, matching [LICENSE](LICENSE).

A DCO-style `Signed-off-by: Name <handle-or-email>` trailer on commits is welcome and appreciated, though optional.
