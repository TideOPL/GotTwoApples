## Summary
Describe what this pull request changes and why.

## Checklist
- [ ] Built cleanly with `cargo +stable-x86_64-pc-windows-msvc build --release --workspace`
- [ ] Workspace tests pass: `cargo +stable-x86_64-pc-windows-msvc test --release --workspace -- --test-threads=1`
- [ ] Public hygiene check passes: `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check-public.ps1`
- [ ] House rules followed (no per-frame `VirtualQuery`, `safe_read` for game memory, `destroy_entity_checked` for entity removal, missing/zero RVAs degrade cleanly, logs rate-limited)
- [ ] If new RVA keys were added, both `config/rvas.json` and `config/rvas.example.json` are updated
- [ ] No copyrighted game files, raw disassembly dumps, or personal data included
- [ ] Contribution is offered under `GPL-3.0-or-later`

## Testing done
Describe unit tests and any in-game testing (single-player and/or 2-player co-op).
