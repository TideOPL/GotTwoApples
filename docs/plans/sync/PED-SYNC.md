# Ped sync

**Goal.** Players near each other see the same people on the street: same model and clothes, in the same
place, doing roughly the same thing (walking, standing on the phone, sitting, fleeing, cowering, dead). Hits
and kills on a ped count once, in the owner's game, and everyone sees the result.

**Depends on:** [00-FOUNDATION.md](00-FOUNDATION.md). Comes after [TRAFFIC-SYNC.md](TRAFFIC-SYNC.md), which
proves ownership and hand-off on cars first. Capability bit `AMBIENT_PEDS` (`1<<10`).

## What exists on `mp-v2`

| Piece | Status |
|---|---|
| `CompactPedState` (19 B: pos i24×3, vel i16×3, heading u16, flags u8, health u8). Flags shared with cars: DEAD, RAGDOLL (overloads LIGHTS), COMBAT (overloads SIREN), FLEEING (overloads EXPLODED) | Defined, unused |
| Ped copy spawn: `spawn_player_copy` (`game/src/ped.rs` ~1172) through `create_ped_direct` `0x3B6A750` and the async `ModelRequestBook`; `CopySpawnOptions { tier: Friend \| Traffic, ai_lock: AiLockOptions, ... }` | Live for players |
| Exact looks: `read_ped_looks` / `apply_ped_outfit` / `plan_dress`, `PedLooks` event (48 items) | Live for players. **Better than sixm**, which only sends model plus a spawn preset. |
| Movement: `apply_copy_movement`, `apply_discrete_state`, `PlayerTrack` Hermite interpolation, `ped/loco.rs` with a per-frame order budget (friend 16, traffic 6) | Live for players |
| Pose streaming: crSkeleton read and `skin_mtx_*` write, 51-bone cross-model palette, `PlayerPose` packet, nearest-24 relay | Live for players. About 968 B per packet, ~31 KB/s per ped. |
| Friendly copy setup: `configure_friendly_copy_ped` (config flags 183/193/464, `rel_group_player`) | Live |
| Task RVAs in `config/rvas.json`: `task_wander_standard_h` `0x05E52770`, `task_hands_up` `0x44E4910`, `task_cower` `0x44EA840`, `task_play_anim` `0x44F2930`, `task_use_nearest_scenario_to_pos` `0x44DCE90`, `task_go_straight_to_coord_h`, `set_ped_ai_flee_flags` | Unused by `mp/` |

## What sixm does, and what we take

sixm shares up to 40 foot peds within 90 m (6 new per 500 ms scan). Followers create copies with `CREATE_PED`,
bind them by diffing pool snapshots, walk them with `TASK_GO_STRAIGHT_TO_COORD` or nav-mesh tasks, and stream a
skeletal pose for the nearest 2 / 6 / 12 peds per receiver (players first). Followers delete a local ped only
when a same-model copy is within 1.8 m. Hits on a copy go to the owner as `Impact` / `Melee`, and the owner
applies `APPLY_DAMAGE_TO_PED` `0x4BD88B0`. On hand-off the new owner calls `TASK_WANDER_STANDARD(ped, 10.0, 10)`.

| Take | sixm source | Our use |
|---|---|---|
| Ambient filter: population type < 7, not mission, not in a vehicle (drivers belong to traffic) | `npcs.rs` `ambient`, `made_by_a_script` | Owner scan (P2) |
| Share caps and pacing: nearest first, 90 m, at most 6 new per scan, total cap | `npcs.rs` constants | Owner scan (P2) |
| Despawn rules: no observer within 450 m; dead for more than 20 s | `npcs.rs` `tick` | Owner scan (P2) |
| Task gate and lock order (Foundation F12) | `ped_task_gate.rs`, `native_task_order.rs` | Every task we issue |
| Hand-off: `TASK_WANDER_STANDARD(10.0, 10)` after unblocking events and ending tasks | `puppets.rs` `take_npc` | P6 |
| Owner applies follower hits with `APPLY_DAMAGE_TO_PED` `0x4BD88B0` | `npcs.rs` `apply` | P4 |
| Copies fight back realistically: `CRIMINAL` relationship group `0xB94FC338`, events unblocked within 8 m, combat tasks cleared at most every 500 ms | `puppets.rs` `fight` | P4 (optional, see Relationships) |
| NPC pose: 400 B, every 100 ms, within 60 m, 10 peds per round; nearest-ranked `[2, 6, 12]` | `pose.rs` `send_npcs`, `feed.rs` `PED_POSE` | P5 |
| Pool-diff binding with `ID_BOX = 0x8000_0004` | `ped_identity.rs`, `world.rs` | Only if `create_ped_direct` fails for some models |

## Design

### What the owner shares

Every 250 ms the owner walks the ped pool incrementally within `ped_share_m` (default 100 m):

- **Keep** peds whose population type is ambient (census FT1) and that are not: a player, a copy
  (`SyncWorld`), a mission entity, in a vehicle (drivers come with their car), an animal (`GET_IS_ANIMAL`
  `0x3C0B060`; animals are a later phase), or a robbery clerk (owned by the robbery plan).
- **Select** with sticky membership (Foundation: 20 m hysteresis, 4 s dwell). Cap `max_peds = 32`, at most
  6 new per scan.
- **Admit** with `EntityAdmitRequest` (kind `PedV2 = 3`), then send `EntityLooks` with the ped's real
  `PedLooks` from `read_ped_looks`. Fall back to model-only when the read fails, and let the follower use
  `set_ped_random_variation`.
- **Stream** `EntityState` at 10 Hz within 60 m of a follower, 5 Hz to 150 m, otherwise 2 Hz. Send immediately
  when the activity changes.
- **Despawn** on death after 20 s, when no follower has been within 450 m, or when the game deletes it.

### What a ped "is doing": the activity byte

Streaming poses for 30 NPCs would cost about 1 MB/s per follower. Instead send **what** the ped is doing and let
the follower's game animate it. `PedV2` is the 19 B compact state plus a tail:

```
PedTail (3 or 7 bytes):
  activity  u8    enum below
  param     u16   activity parameter (e.g. clip or scenario index in a shared table, flee target player id)
  scenario  u32   present only when activity = Scenario: the scenario type hash
```

| Activity | Owner reads | Follower replays |
|---|---|---|
| `Walk` / `Run` / `Sprint` | speed and move blend | go-to toward the interpolated sample with that blend (existing loco path) |
| `Idle` | speed < 0.2 m/s, no scenario | stand at the sample, heading |
| `Scenario(hash)` | `_GET_SCENARIO_POINT_TYPE_PED_IS_USING` `0x445F1E0` (sixm catalog; "db" status, verify) | `task_use_nearest_scenario_to_pos` `0x44DCE90` at the sample position, else `task_play_anim` with a mapped clip |
| `Phone`, `Smoking`, `Sitting` | via the scenario hash where possible | scenario replay |
| `Fleeing(player)` | `IS_PED_FLEEING` `0x4BD05E0` | flee-flagged run toward the sample (motion comes from the stream; the activity only picks the animation set) |
| `Cowering` | `_IS_PED_COWERING` `0x4BCFFC0` | `task_cower` `0x44EA840` |
| `HandsUp` | `_IS_PED_INTIMIDATED` `0x4BD0D20` or a robbery phase | `task_hands_up` `0x44E4910` |
| `Combat(player)` | `IS_PED_RESPONDING_TO_THREAT` `0x4BD16B0` + weapon | aim-at the target player copy; no real combat on the copy |
| `Ragdoll`, `Dead` | existing RAGDOLL / DEAD flags | existing `apply_discrete_state` path |

All new natives come from sixm's catalogue with status "db" (a community name, unchecked). Each one must be
traced against the `1.0.2.1` binary and added to `config/rvas.json` with a comment and a confidence note, the
way `docs/research/*/rvas-proposed.json` does it, before code relies on it.

### Follower side

- **Spawn** with `spawn_player_copy` generalised to `spawn_ped_copy(tier: Traffic)`, under the existing order
  budget (6 traffic orders per frame), with copies as population type 7. Apply `EntityLooks` when it arrives;
  until then show the model's default look (not a random one, which would visibly swap clothes).
- **AI lock:** `block_non_temporary_events`, `keep_task`, `disable_ambient_anims_and_flee`, then
  `configure_friendly_copy_ped` so a copy never jacks or reacts on its own (`docs/research/mp2/passenger-models.md`).
- **Move:** the player-copy `PedTrack` interpolation and loco path. Teleport above `snap_threshold`
  (`max(6, speed × 0.3)`).
- **Activities:** a small state machine per copy. Replay the activity only on change, and only through the task
  gate (never on dead, ragdolled, falling or getting-up peds).
- **Retire local doubles** per the Foundation rules (1.8 m, same model).

### Hits, deaths and fights

- A follower that punches, shoots or runs over a copy sends `EntityHit` (Foundation tag 20). The old co-op's
  rules apply: kills repeated 3 times 150 ms apart, ragdoll hits at most every 1.5 s, the server checks the
  attacker is a follower of that owner within 250 m.
- The owner applies it with `APPLY_DAMAGE_TO_PED` `0x4BD88B0` (to be verified) or our existing health setter,
  attributing the attacker so the owner's game also reacts (fleeing, witnesses).
- The owner's next state carries DEAD or RAGDOLL; every follower plays it from the "changed" edge.
- **Relationships.** Default: copies use the friendly setup and never start fights. Option (later):
  sixm-style `CRIMINAL` group with events unblocked within 8 m, so a punched copy swings back locally while
  damage stays owner-authoritative.

### Pose for a few peds (phase P5)

For the closest NPCs, task replay won't match the owner's animation exactly. Add an `EntityPose` packet
keyed by `net_id` (the `PlayerPose` format with a u32 id), sent only for:

- the nearest 2 ambient peds of each follower within 40 m, at 10 Hz, with the 51-bone palette (about 400 B
  per packet, as sixm measured);
- "hero" peds: a robbery clerk while a robbery runs (ROBBERY-SYNC R3).

On the receiving side the copy uses the existing `PoseModeController` (TaskOnly → PoseDriven with a 150 ms
cross-fade, 250 ms stale timeout). Budget: at most 3 posed NPCs per receiver.

### Hand-off

On `EntityOwnerChange` to us, apply sixm's adoption: unblock events, clear tasks (through the gate), then
`task_wander_standard_h` with `(10.0, 10)`, or resume the scenario. Start reporting the ped as ours.

### Later phases (not in v1)

- **Animals.** A separate lane once `GET_IS_ANIMAL` / `_GET_IS_BIRD` are verified. Never replay human tasks
  on animal rigs.
- **Scenario sites** as stable world points (sixm's docs warn a script handle is not a stable id).
- **Speech** (ambient lines) as a reliable `EntitySpeech` event.

## Work items

| # | Item | Files | Size |
|---|---|---|---|
| P1 | `PedV2` kind with `PedTail`, activity enum, codecs, tests | `mp-proto/src/traffic.rs` | S |
| P2 | Owner scan: filter, sticky selection, admit, looks, stream, despawn | new `mp/src/sync/peds.rs`, `game/src/ped/state.rs` | L |
| P3 | Follower: `spawn_ped_copy` (Traffic tier), AI lock, looks, movement, activity replay through the task gate | `sync/peds.rs`, `game/src/ped.rs`, `game/src/ped/loco.rs` | L |
| P4 | Hits and deaths: `EntityHit`, owner applies damage, dead and ragdoll replay; optional fight-back group | `sync/peds.rs`, `game/src/ped.rs` | M |
| P5 | `EntityPose` for the nearest 2 and hero peds; server relay with pose tiers | `mp-proto/src/pose.rs`, `server.rs`, `sync/players/pose.rs` (generalise) | M |
| P6 | Hand-off adoption (wander or resume scenario) | `sync/peds.rs` | S |
| P7 | Research: verify the reader and task natives above; add RVAs with confidence notes | `config/rvas.json`, `docs/research/peds/NOTES.md` | M |
| P8 | Tests: activity state machine with fakes; e2e owner and 2 followers with 32 peds; load test peds mode (32 peds × 3 followers) | as listed | M |

## In-game checks

| # | Check | Pass |
|---|---|---|
| PT1 | Two players on a busy pavement for 2 minutes. | Same people, same clothes on both screens; no doubles within 30 m. |
| PT2 | Peds sitting, on the phone, smoking. | The follower's copy shows the same activity within 1 s. |
| PT3 | Follower punches, then shoots a ped. | It ragdolls and dies once; the owner's game agrees; nearby peds flee on both. |
| PT4 | Owner leaves. | Peds keep walking under the new owner; no respawn flicker. |
| PT5 | Performance: 32 ped copies on screen. | Frame cost within the P2 budget; no task fault at `0x13B42CF` in an hour of play. |
