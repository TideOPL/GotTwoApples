# Robbery sync (store hold-ups)

**Goal.** A player (or a crew) holds up a store, and everyone nearby sees the same thing: the clerk with
hands up, the till being emptied, the alarm, the cops arriving. The server makes sure a store is robbed once
at a time, pays the crew once, and puts the store on cooldown. Wanted levels follow the crew.

**Nobody has this.** sixm has no robbery code and forces the wanted level to 0 while connected; our old co-op
had none either. This is a feature we can ship first.

**Depends on:** for the clerk, ped sync P3 (spawn and activity replay) and optionally P5 (pose). For police,
traffic sync and R5 below. The research phase R0 depends on nothing and should start now.
Capability bit `ROBBERY` (`1<<11`).

## What exists

On `mp-v2`: **no robbery, wanted or police code.** The building blocks are RVAs in `config/rvas.json` that
`mp/` does not use yet:

| Area | Keys |
|---|---|
| Cash | `currency_cash_hash` `0x7C407083`, `cash_wallet_slot`, `cash_bank_slot`, `cash_pocket_slot` |
| Wanted | `set_wanted_level` `0x2367480`, `wanted_level_off` `0x5F2C`, `max_wanted_level` `0x0A0206CC`, `set_max_wanted_level`, `wanted_points_for_level`, `wanted_level_for_points` |
| Police | `dispatch_unit_table` `0x09999C80` (110 slots), `dispatch_unit_count`, `set_dispatch_cops_for_player`, `set_police_ignore_player_h`, `rel_group_cop` |
| Clerk behaviour | `task_hands_up` `0x44E4910` (and the `hands_up_*` clip hashes), `task_cower` `0x44EA840`, `task_play_anim` `0x44F2930`, `set_ped_ai_flee_flags` |
| Interaction prompts | `player_interaction_mgr` `0x92E0468`, `activate_protag_interactions`, `refresh_protag_interactions` |
| Scripts | `g_script_store*`, `get_active_mission_hash` |

On `main` (old trainer, portable logic):

- `apply_add_story_cash` (`main:src/hook.rs` ~18164): adds cash to `CURRENCY_CASH`, stored in whole dollars at
  `[CInventoryCurrencyItem + 0x18]`;
- `refresh_cash_balances` (~18133) reads wallet, bank and pocket;
- `issue_task_hands_up` / `step_pending_hands_up` (~18702–18760) handle the hands-up task with its clip dictionary;
- `apply_fix_world_prompts` (~19835) recovers store, safe and cashier prompts;
- stats counters including `HOLDUPS` and `ROBBED: SAFES` (`read_stat_live_values` ~27122): a robbery-completed signal;
- `main:src/coop/police.rs`: wanted copy within 200 m, the stand-in witness and dispatch-unit sharing.

Natives worth verifying (sixm catalogue, status "db", unverified):

| Native | RVA | Use |
|---|---|---|
| `_IS_PED_INTIMIDATED` | `0x4BD0D20` | clerk is being held up |
| `_IS_PED_COWERING` | `0x4BCFFC0` | clerk phase |
| `_TASK_INTIMIDATED_2` | `0x44C6CE0` | make a clerk react to a remote robber |
| `UPDATE_TASK_HANDS_UP_DURATION` | `0x44CBDF0` | hold hands up for the whole robbery |
| `_REPORT_CRIME` | `0x3E8F370` | report the crime properly instead of `set_wanted_level` |
| `SUPPRESS_CRIME_THIS_FRAME` | `0x3E926E0` | stop a bystander's game reporting a robbery it only watched |
| `ARE_WITNESSES_ACTIVE` | `0x3E82BD0` | alarm, witness phase |
| `_CREATE_LAW_DISPATCH_RESPONSE_FOR_COORDS` | `0x3E83980` | send cops to the store for the crew |
| `GET_INTERIOR_FROM_ENTITY` / `GET_INTERIOR_AT_COORDS` | `0x3E85E00` / `0x3E85D40` | store identity |
| `GET_PED_MONEY` / `SET_PED_MONEY` | `0x4BCD440` / `0x4BDA140` | clerk till amount, if the game uses it |

## Known hazards (from our own notes)

1. **`set_wanted_level` wipes robbery state.** A comment in `main:src/hook.rs` (`apply_never_wanted_step`)
   records that calling `set_wanted_level` resets world-object, keypad and safe prompts and **wipes robbery-zone
   state**. So copying wanted stars onto a crew member who is mid-robbery can break their robbery. Apply stars
   only outside an active robbery, or use `_REPORT_CRIME`.
2. **Mission lock may block robberies.** `mission_lock.rs` calls `_SET_SUPPRESS_AMBIENT_EVENTS` (`0x03C23730`)
   every tick by default (`suppress_ambient_events = true`). The old trainer notes that an active mission
   blocks ambient store robberies. Script-area disabling kills shops (s3 test T5), so it must stay off.
3. **Empty World deletes cops.** Police cars are population type 5, so Empty World removes them. Robberies need
   Shared World (Foundation) or a police exemption.
4. **Clerk ownership.** If a clerk is an ambient ped, ped sync would show it to followers as an inert copy,
   which they cannot rob. The robbery plan owns clerks, and ped sync must exclude them.

## Phase R0: research, in game (start now)

Answer these before writing robbery code. Write the answers to `docs/research/robbery/NOTES.md`, in the
style of the existing research notes (confidence words; every RVA statically checked against `1.0.2.1`).

| # | Question | How |
|---|---|---|
| R0.1 | How does a store hold-up start? An interaction prompt, aiming at the clerk, a scenario, or a script that runs in the store? | Rob a store in single player with logging: the interaction manager's active prompt, scripts in `g_script_store` and the thread list before and during, and `get_active_mission_hash`. |
| R0.2 | Which script runs it, and what are its phases? | Diff the thread list; dump the script hash; log `_IS_PED_INTIMIDATED` and `_IS_PED_COWERING` on the clerk every 100 ms. |
| R0.3 | What is the clerk? | Population type, mission-entity flag, model, scenario. Feeds the Foundation census FT1. |
| R0.4 | How is the cash paid? A pickup, a direct inventory add, a duffel bag? | Watch the cash balance and inventory every 100 ms; watch the `HOLDUPS` stat. |
| R0.5 | How does the wanted level arrive? Immediately, on alarm, or by a witness call? | Log the wanted level and dispatch-table count over time. |
| R0.6 | Does MP's mission lock block it? | Repeat R0.1 in an MP session with `suppress_ambient_events` on and off, and with `block_activity_types` 0. |
| R0.7 | Can the script be started or stopped by us, and what happens when two games run it in the same store? | Two PCs in the same store, both try. |
| R0.8 | Store list: where are the robbable stores? | Walk the map; record interior hash, store-door position and clerk spot for each. Output `config/stores.json`. |

R0's outcome picks the client mode below. The server and the protocol are the same either way.

## Design

### Two client modes (picked by R0)

- **Mode N, native robbery (preferred).** The robber's game runs the game's own hold-up. Our mod detects the
  phases (from R0's script and clerk signals), reports them, and the other games replay them on the clerk
  copy. Other players' games must not run their own hold-up of the same store while the server holds the lock:
  hide or disable the store's prompt for them, using the interaction-manager path.
- **Mode M, MP-authored robbery (fallback).** Used if R0 shows the native script cannot be observed or
  controlled safely. Our mod runs a small robbery of its own:
  - **trigger:** the player aims a weapon at the clerk inside the store volume for 1.5 s;
  - **clerk:** hands up (`task_hands_up` plus `UPDATE_TASK_HANDS_UP_DURATION`), then a till animation
    (`task_play_anim`);
  - **loot:** a progress bar while the crew stays inside, with the amount rolled by the server;
  - **escape:** alarm and wanted level.
  This fully works in MP, but feels less native.

### Server: store registry and robbery state machine

New `mp-server/src/robbery.rs`. Stores are loaded from `config/stores.json` (R0.8): `store_id u16`,
interior hash, centre, radius, clerk spot, base payout range.

```
Idle ──Start(request, granted)──▶ HoldUp ──Loot──▶ Looting ──Exit──▶ Escape ──▶ Cooldown ──timer──▶ Idle
                                     │                │                │
                                     └──── Abort (robber dead / left / clerk dead / 120 s timeout) ──▶ Cooldown
```

- **Grant rules:** the store is Idle; the requester is within `radius + 5 m` (checked against the server's last
  PlayerState); the requester has no other robbery running.
- **Crew:** every player inside the store volume during `HoldUp` joins automatically. Crew members get the same
  stars and an equal share of the cut.
- **Clerk:** owned by the robbery lead (an entity in the Foundation registry, kind `PedV2`, activity `HandsUp`
  / `Cowering`). If the lead leaves, ownership passes to another crew member, else the robbery aborts.
- **Payout:** the server rolls the amount within the store's range when `Looting` completes, splits it, and
  sends each crew member a `RobberyLoot`. Each game adds the cash locally. The server is the only source of the
  amount: no client can claim cash, so there is no duplication.
- **Cooldown:** default 15 minutes per store (`[robbery] store_cooldown_s`), plus 3 minutes per player.
- **Persistence:** cooldowns survive a restart in a small JSON next to the server config.

### Wire: reliable events (tags 22–27)

| Tag | Event | Fields | Direction |
|---|---|---|---|
| 22 | `RobberyRequest` | `store_id u16` | client → server |
| 23 | `RobberyState` | `store_id u16, phase u8, lead u16, crew [u16; ≤4], clerk_net_id u32, phase_ends_ms u32` | server → clients within 300 m, and the crew |
| 24 | `RobberyProgress` | `store_id u16, progress u8 (0–255)` | lead → server → nearby (at most 4 Hz) |
| 25 | `RobberyLoot` | `store_id u16, amount u32` | server → each crew member |
| 26 | `RobberyEnd` | `store_id u16, outcome u8 (success / aborted / clerk_killed / busted), cooldown_s u16` | server → clients |
| 27 | `WantedState` | `stars u8, flags u8 (crime reported, in robbery)` | client → server → nearby; server-set for crews |

Late joiners and players entering the area get the current `RobberyState` from the server's cache, like world
and looks today.

### Client: `mp/src/sync/robbery.rs`

- **Detection (Mode N):** the R0 signals become a `RobberyProbe` behind a backend trait (fakeable). On "hold-up
  started" in a known store, send `RobberyRequest`. If the server refuses (cooldown, or someone else is
  robbing it), cancel the local hold-up: clear the clerk's intimidation and recover prompts with the
  `apply_fix_world_prompts` logic from `main`.
- **Bystanders:** show the clerk copy with the phase's activity; play the alarm sound on `Escape`; show a HUD
  line ("Store robbery in progress – Alice, Bob") and a blip through `game/src/blips.rs`.
- **Crew cash:** on `RobberyLoot`, add the cash with the `apply_add_story_cash` logic ported from `main` into
  `game/src/inventory.rs` (new module, with read-back verification), and show "+$N".
- **Clerk animation:** activity replay as in ped sync. While a robbery runs, the clerk is a hero ped and gets
  `EntityPose` (PED-SYNC P5) for players within 40 m, so the hands-up and till animations match exactly.

### Wanted level and police (R5)

Robberies make little sense without cops, and `mp-v2` has no wanted sync yet.

- **Wanted sync:** each player reports their stars with `WantedState` on change (read `wanted_level_off`
  `0x5F2C` on the wanted component every 250 ms). The crew's stars are set by the server at `Escape`
  (default 2 stars, `[robbery] stars`).
- **Applying stars:** prefer `_REPORT_CRIME` (verify first) so the game reacts as for a real crime. Fall back
  to `set_wanted_level`, but **never during HoldUp or Looting** on that client (hazard 1).
- **Bystanders' games:** a bystander that watched the robbery must not get stars from it: call
  `SUPPRESS_CRIME_THIS_FRAME` for the robbery's crime type while the bystander is within the store volume
  (verify the arguments in R0).
- **Police units:** port the old co-op dispatch sharing (`main:src/coop/police.rs`, `scan_own_dispatch`):
  the wanted player owns their dispatched units and shares them as `CarV2` / `PedV2` entities with the
  `LAW` flag, kit looks and siren (TRAFFIC-SYNC). Exempt them from Empty World.
- **Do not copy sixm** here: it sets the maximum wanted level to 0 while connected.

### Interplay with mission lock

- Keep `suppress_ambient_events` default on only if R0.6 shows robberies still work with it; otherwise turn it
  off when `ROBBERY` is negotiated, or pause it while the local player is inside a store volume.
- Never use script-area disabling (it kills shops).

## Work items

| # | Item | Files | Size |
|---|---|---|---|
| R0 | Research R0.1–R0.8; `docs/research/robbery/NOTES.md`; `config/stores.json`; verified RVAs | research | L |
| R1 | Protocol: events 22–27, `ROBBERY` cap, codecs, tests | `mp-proto/src/events.rs`, `lib.rs`, `tests.rs` | S |
| R2 | Server: store registry, state machine, grant rules, crew, payout, cooldown persistence, late-join cache, config `[robbery]` | new `mp-server/src/robbery.rs`, `server.rs`, `config.rs` | M |
| R3 | Client: `sync/robbery.rs` with a `RobberyProbe` backend (Mode N), refusal handling, bystander HUD and blip, clerk as a hero ped | `mp/src/sync/robbery.rs`, `game/src/ped.rs` | L |
| R4 | Cash: port `apply_add_story_cash` and `refresh_cash_balances` into `game/src/inventory.rs`, with read-back | `game/src/inventory.rs` | S |
| R5 | Wanted and police: `WantedState`, star application rules, crime suppression for bystanders, dispatch sharing ported from `main` | `sync/wanted.rs`, `sync/police.rs`, `game/src/wanted.rs` | L |
| R6 | Mode M fallback (only if R0 says so): trigger, clerk tasks, progress, alarm | `sync/robbery.rs` | M |
| R7 | Tests: server state machine unit tests (double request, cooldown, abort, lead leaves, payout split); e2e 3 clients (lead, crew, bystander); bots robbery scenario in the load test | as listed | M |

## In-game checks

| # | Check | Pass |
|---|---|---|
| RT1 | A robs a store; B watches from inside. | B sees the clerk's hands up and the till animation; B gets no stars; A gets the cash once. |
| RT2 | A and B rob together. | One robbery, both in the crew, the cash split once, both wanted. |
| RT3 | B tries to rob the same store during A's robbery, then again 5 minutes later. | Both refused with a message; allowed after the cooldown. |
| RT4 | A dies mid-robbery. | Aborted for everyone; the clerk recovers; the store goes on cooldown. |
| RT5 | Cops arrive. | Both players see the same police cars with sirens. |
| RT6 | A robs a store, then B joins the server late and walks in. | B sees the store on cooldown, not mid-robbery. |
