# Third-Party Notices and Attribution

**GotTwoApples**
Copyright (c) 2026 GotTwoApples contributors.

This project is free software licensed under the **GNU General Public License v3.0 or later** (`GPL-3.0-or-later`). See [LICENSE](LICENSE) for the full licence text.

**Credit required.** The GPL-3.0 additional terms in [LICENSE-ATTRIBUTION.md](LICENSE-ATTRIBUTION.md) (section 7(b)/(c)) require anyone who conveys this work, or a work based on it, to keep the credit *"Based on GotTwoApples by TideOPL and contributors: https://github.com/TideOPL/GotTwoApples"* and to mark modified versions as modified.

---

## Upstream & Third-Party Material

### menyoo-dx12
GotTwoApples is based on **menyoo-dx12** by **joeplenty**, licensed under the MIT License.
- Copyright (c) 2026 joeplenty
- Upstream project: <https://github.com/joeplenty/menyoo-dx12>
- Full MIT licence notice: [LICENSES/MIT-menyoo-dx12.txt](LICENSES/MIT-menyoo-dx12.txt)

### VISE
Natives catalogue research and filtered native reference lists in `docs/research/` (`docs/research/netcode/natives-motion.json`, `docs/research/netcode/natives-net.json`, and `docs/research/vise/leonida-natives-refresh-proposal.tsv`) drew on **VISE** by **letilav0**, licensed under the MIT License.
- Copyright (c) 2026 letilav0
- Upstream project: <https://github.com/letilav0/VISE>
- Full MIT licence notice: [LICENSES/MIT-VISE.txt](LICENSES/MIT-VISE.txt)
- VISE's native catalogue and ABI metadata build on community research including `ragetools/vi-natives`, `reditec/SparkIV` (MIT), and `reditec/openrage` (MIT).

### sixm
Shared-world safety guards, task lock ordering, task readiness gating, coverage-gated suppression, double-retire rules, and reload leftover cleanup contain portions ported from **sixm** (`1be8424`), licensed under the GNU General Public License v3.0 or later (`GPL-3.0-or-later`).
- Copyright sixm contributors
- Upstream project: <https://github.com/traidy2222/sixm>
- Licence: `GPL-3.0-or-later` (same as GotTwoApples; see [LICENSE](LICENSE))
- GotTwoApples files containing ported portions:
  - `crates/gottwoapples-game/src/ped/task_order.rs` (from `mods/sixm/src/native_task_order.rs`)
  - `crates/gottwoapples-game/src/ped/task_gate.rs` (from `mods/sixm/src/ped_task_gate.rs`)
  - `crates/gottwoapples-game/src/crash_guards.rs` (from `mods/sixm/src/native_guards.rs`, `mods/sixm/src/crashfix.rs`, `mods/sixm/src/code_patch.rs`)
  - `crates/gottwoapples-game/src/population.rs` (duplicate matching rule from `mods/sixm/src/npcs.rs`)
  - `mp/src/sync/population.rs` (coverage gate from `mods/sixm/src/npcs.rs`)
  - `mp/src/sync/leftovers.rs` (from `mods/sixm/src/leftovers.rs` and `mods/sixm/src/unload_release.rs`)

### cloudflared (Cloudflare Tunnel client)
Release packages bundle the unmodified official `cloudflared` executable by **Cloudflare, Inc.** under the Apache License 2.0 so co-op hosts can share a `trycloudflare.com` link without revealing their public IP address.
- Copyright Cloudflare, Inc.
- Upstream project: <https://github.com/cloudflare/cloudflared>
- Full Apache-2.0 licence notice: [LICENSES/Apache-2.0-cloudflared.txt](LICENSES/Apache-2.0-cloudflared.txt)

---

## Disclaimer

GotTwoApples is an independent, unofficial fan project. It is not affiliated with, endorsed by, or associated with Rockstar Games or Take-Two Interactive. This repository contains no copyrighted game assets, game executables, or disassembly dumps.
