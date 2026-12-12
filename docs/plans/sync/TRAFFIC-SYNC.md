# Traffic sync

**Goal.** Players near each other see the same moving and parked cars, with the same model, colours,
driver, position, lights, siren and damage. A player can steal any of those cars, and everyone sees the
same car leave. No doubles, no pop-in inside 150 m while standing still.

**Depends on:** [00-FOUNDATION.md](00-FOUNDATION.md) (F1–F11). Capability bit `AMBIENT_TRAFFIC` (`1<<9`).

## What exists on `mp-v2`

| Piece | Status |
|---|---|
| `CompactCarState` (24 B: pos i24×3, quat48, vel i16×3, steer i8, flags u8, health u8) and `tflag` bits PARKED, HAS_DRIVER, DEAD, LIGHTS, SIREN, LAW, ON_FIRE, EXPLODED | Defined and tested, unused |
| Player-vehicle copies: spawn, interpolation, inputs, lights, indicators, doors, horn, siren, radio, looks | Live in `mp/src/sync/vehicles.rs` (6.7k lines) and `game/src/vehicle/apply.rs` (`apply_vehicle`, `write_driver_inputs`, door, light and indicator steppers) |
| Async traffic spawn | `game/src/vehicle/spawn.rs` `SpawnPurpose::Traffic`: `submit_vehicle_create` only, at most 3 in flight, 10 s timeout, aborts on pool rejection |
| Copy → live AI handoff | `game/src/vehicle/ai.rs` `plan_ai_handoff`, `resolve_driver_seat_idx`, `copy_to_live_ai` (drive-wander `0x044DA6E0`, style 786603, 10–22 m/s). Never tested in game (s4 tests C1–C3). |
| Vehicle looks | `VehicleLooks` event (64 parts), server cache of 128 |

## What sixm does, and what we take

sixm sends a moving car as its **driver ped** (`ObjectKind::Ped` with the car model in `PlayerState.vehicle`),
so a car has no identity of its own and passengers are never shared. Parked cars are separate vehicle objects.
We keep our real car entity. From sixm we take:

| Take | sixm source | Our use |
|---|---|---|
| Ambient filter: population type < 7 and not a mission entity; driver taken from seat −1 | `npcs.rs` `made_by_a_script`, `traffic_driver` | Owner scan (T2) |
| Empty-car rule for parked: speed < 0.35 m/s, every seat confirmed empty | `parked.rs` `empty_car` | Parked lane (T5) |
| Never share boats: their spots respawn them (~100 shares in 3 minutes) | `parked.rs` | Owner scan filter |
| Model prewarm: at most 2 models per 250 ms, only for fresh living drivers within 400 m | `puppets.rs` `traffic_warm_model` | Follower spawn (T3) |
| Steering a copy: `SET_ENTITY_VELOCITY` + angular velocity + steer bias + handbrake bit; engine on above 1 m/s | `puppets.rs` `steer_vehicle` | Compare with our `apply_vehicle`; keep ours if C-tests pass |
| Recovery: forward nudge (3–28 m ahead, ≤ 2 m lateral, 4–18 m/s); wake a stuck copy (gap ≥ 3 m, owner ≥ 5 m/s, local < 1 m/s for 300 ms); burst cap 1.5 s / 10 tries 120 ms apart; hard snap above 35 m still for 1 s | `puppets.rs` ~2981–3050 | Follower drive (T4) |
| `keep_whole`: copies cannot break or catch engine fire; damage only mirrors the owner's | `puppets.rs`, `damage.rs` | Follower drive (T4) |
| Boat and heli anchor release every 500 ms | `puppets.rs` | Later phase, if aircraft or boats join traffic |
| Unclaimed spawns retired after 20 s | `direct_car.rs` | Spawn ledger |

## Design

### Owner side: what gets shared

Each 100 ms (`traffic_scan_ms`) the owner walks the vehicle pool incrementally (`PoolIndex::scan_slice`,
48 slots per tick), within `owner_admit_m` (250 m):

- **Keep** cars whose population type is ambient (from census FT1) and that are not: a mission entity, a
  player's or copy's car (`SyncWorld`), a boat, or a car the local player sat in during the last 60 s.
- **Lane** by state: *moving* (has a driver, or speed > 0.35 m/s) or *parked* (sixm `empty_car`).
- **Select** with sticky membership (Foundation). Caps: `max_moving = 48`, `max_parked = 32` (config).
  Parked cars get the old co-op's 25 m bonus so they don't churn.
- **New car:** send `EntityAdmitRequest { local_token, model, state: Car }`. The admit payload grows a tail
  (new kind byte `CarV2 = 2`), see Wire. When `EntityAdmitted` comes back, bind `net_id`, then send
  `EntityLooks` (the `VehicleLooks` body from `game/src/vehicle/read.rs`) once, and again on change.
- **Stream:** `EntityState` at 20 Hz for cars within 60 m of any follower, 10 Hz otherwise, 1 Hz for parked
  (keepalive, so parked cars don't time out like player cars do today after `REMOTE_VEHICLE_TIMEOUT` 10 s).
- **Gone:** despawn when destroyed, out of range for 4 s (grace), or deleted by the game.

### Wire

`CompactCarState` stays 24 B. Admit carries more, once:

```
CarAdmitTail (new, after the CompactCarState in EntityAdmitRequest when kind = CarV2):
  driver_model    u32   (0 = no driver)
  passengers      u8    (count; models follow)
  passenger_model u32 × passengers (max 3)
  class           u8    (car / bike / truck / police / ...)
  flags2          u8    bit0 = police kit present, bit1 = taxi, bit2 = emergency
```

Streamed extras ride in two spare places:

- `tflag` already has LIGHTS, SIREN, LAW, ON_FIRE, EXPLODED;
- a 1-byte `CarExtra` tail after the 24 B when the kind is `CarV2`: indicators (2 bits), horn (1), brake (1),
  door-open mask (4). That makes 25 B per car.

Hits from followers go back as `EntityHit` (Foundation tag 20).

**Bandwidth estimate** per follower: 48 moving cars at an average of 10 Hz × (25 B + 4 B id) = 13.9 KB/s;
32 parked at 1 Hz = 0.9 KB/s; plus packet headers (18 B per ≤ 40 entries) ≈ 0.5 KB/s. About **15 KB/s**,
well under the 48 KB/s budget, and a fraction of one pose stream (31 KB/s).

### Follower side: showing copies

- **Spawn** through `SpawnPurpose::Traffic` (async; 3 in flight). Prewarm models as sixm does, and from the
  owner's model ring (the old co-op's announced 24-model ring). Place the new copy at the interpolated sample
  (`Track::peek`), not the latest one, so it appears where the stream will be.
- **Driver and passengers:** spawn a ped of `driver_model` as `PedOrderTier::Traffic`, seat it at −1, lock its
  AI (`AiLockOptions { mission_entity, block_non_temporary_events, keep_task }`) and set the friendly
  relationship from `configure_friendly_copy_ped`, so the driver never jacks or flees. Passengers the same way.
  If the ped sync feature (`AMBIENT_PEDS`) is negotiated, the driver gets its `EntityLooks` too.
- **Drive** with the existing player-copy pipeline: `apply_vehicle` + interpolation, plus sixm's recovery
  heuristics where our three-tier pull (velocity, slide, teleport) fails. Write the steer, brake and
  indicator values from `CompactCarState` and `CarExtra` through `write_driver_inputs` and the existing
  steppers, so wheels turn and lights match.
- **Looks:** apply `EntityLooks` with the same code as player car looks. Police cars must get kit and preset,
  or they show the default variant (`docs/research/police/NOTES.md` Q1).
- **Damage:** mirror the owner's health byte and DEAD / ON_FIRE / EXPLODED flags (explosion played once from
  a "changed" edge). Copies never break or burn on their own (`keep_whole`).
- **Collisions with a follower:** a follower ramming or shooting a copy sends `EntityHit`; the owner applies
  damage to the real car. Port the old co-op's `observe` / `HEALTH_STEP 4 %` / `PART_STEP 3 %` / kill repeat
  logic.

### Stealing a traffic car (promotion)

1. A follower enters a traffic copy as driver (the existing seat logic in `players/seat.rs` sees the copy).
2. It sends a new reliable event `EntityClaim { net_id }` (tag 28; tags 16–21 are Foundation's, 22–27 the
   robbery plan's). The server checks the claimer is within 15 m and
   no player is driving it (sixm `Take` rules), then despawns the entity with reason `PromotedToVehicle` and
   tells the claimer its new player-vehicle `net_id`.
3. The claimer's copy becomes its own player vehicle (already spawned, same handle, so no flicker). The old
   owner deletes its native car. Every other client swaps the traffic copy for the player-vehicle copy at the
   same position, keeping the same handle where possible.

The same path works for the owner: when the owner itself gets into one of its traffic cars, it just converts
the entity to a player vehicle.

### Owner hand-off

On `EntityOwnerChange` to us, call `copy_to_live_ai` (Recipe 1): unlock the driver's AI, give it
`TASK_VEHICLE_DRIVE_WANDER(car, 12.0, 786603, 0)` (sixm uses these values), raise the copy to the owner's
admit lane, and start reporting it. Until the s4 C-tests pass, fall back to deleting the copy and letting the
new owner's own traffic fill in.

### Police cars

Police cars are just traffic with `LAW` set, plus kit and siren. Dispatched units chasing a wanted player are
a separate question: they belong to the wanted player, not the traffic owner (old co-op design). That is
covered by the wanted-level work in [ROBBERY-SYNC.md](ROBBERY-SYNC.md) (R5), which ports the dispatch-table
read from `main`.

## Work items

| # | Item | Files | Size |
|---|---|---|---|
| T1 | `CarV2` kind: admit tail and `CarExtra` byte, codecs, size tests | `mp-proto/src/traffic.rs` | S |
| T2 | Owner scan: pool walk, ambient filter, lanes, sticky selection, admit, stream, despawn | new `mp/src/sync/traffic.rs`, `game/src/vehicle/read.rs` | L |
| T3 | Follower spawn: async queue, model prewarm, place at interpolated sample, driver and passenger peds | `sync/traffic.rs`, `game/src/vehicle/spawn.rs`, `game/src/ped.rs` | L |
| T4 | Follower drive: reuse `apply_vehicle` and interpolation; port sixm recovery heuristics and `keep_whole`; looks; damage mirror | `sync/traffic.rs`, `game/src/vehicle/apply.rs` | M |
| T5 | Parked lane: empty-car rule, 1 Hz keepalive, no boats | `sync/traffic.rs` | S |
| T6 | Hits both ways (`EntityHit`), owner applies damage | `sync/traffic.rs`, `game/src/vehicle/apply.rs` | M |
| T7 | Promotion (`EntityClaim`, `PromotedToVehicle`) | `mp-proto/src/events.rs`, `server.rs`, `sync/vehicles.rs`, `sync/traffic.rs` | M |
| T8 | Owner hand-off via `copy_to_live_ai`, with delete fallback | `sync/traffic.rs`, `game/src/vehicle/ai.rs` | S |
| T9 | Frame budget: schedule spawns under `WorkPriority::TrafficSpawn`, profile under `MpSection::Cars` | `sync/traffic.rs`, `game/src/budget.rs` | S |
| T10 | Tests: proto roundtrip; registry and e2e "owner streams 48 cars to 3 followers, owner leaves, cars continue"; load test traffic mode; recorded-route replay error | as listed | M |
| T11 | Menu: Settings → "Shared traffic" on/off, density caps; HUD line with copies / expected per lane | `mp/src/menu.rs` | S |

## In-game checks

| # | Check | Pass |
|---|---|---|
| TT1 | Two players stand at a junction for 2 minutes. | Same cars with the same colours on both screens; no doubles; no car appears or vanishes within 150 m. |
| TT2 | Follower drives behind the owner at 30, 60 and 100 km/h for 400 m. | Copy error under 1.5 m on average; no snaps within 60 m. |
| TT3 | Follower rams and shoots a traffic car. | The owner's car takes the damage; both see the same wreck and explosion once. |
| TT4 | Follower steals a moving traffic car, drives away, parks, leaves it. | One car throughout, on every screen. |
| TT5 | Police car with siren passes both players. | Correct livery and siren on the copy. |
| TT6 | Owner quits mid-traffic. | Cars keep driving under the new owner's AI within 1 s. |
| TT7 | Parked street: both players walk the same 200 m of parked cars. | Same parked cars; none vanish after 10 s. |
| TT8 | Performance: 48 copies on screen. | Frame cost under the P2 budget (800 µs) in `profile.log`. |
