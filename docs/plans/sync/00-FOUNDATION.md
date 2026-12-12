# Foundation: shared entity sync for peds and traffic

Ped sync and traffic sync both stand on the same entity layer. On `mp-v2` most of that layer exists on paper
(`crates/gottwoapples-mp-proto/src/traffic.rs`, `mp-server/src/registry.rs`) but no client uses it, and the
server side has bugs that only show up once a client does. This plan fixes and finishes that layer. Do it
before either feature.

## Starting point (verified on `mp-v2` @ `bf68ff1`)

| Piece | State |
|---|---|
| Wire | `EntityAdmitRequest` / `EntityAdmitted` / `EntityState` / `EntityOwnerChange` / `EntityDespawn` / `EntityListDigest` (packet types 12–17). `CompactCarState` 24 B, `CompactPedState` 19 B. Max 40 states or 1200 B per packet. Roundtrip tests exist. |
| Server | `on_entity_admit_request` (`server.rs` ~1578) admits through `EntityRegistry` (256 entities) and broadcasts `EntityAdmitted`. `on_entity_state_with` (~1617) checks the sender owns each id, then relays to **all** clients. `remove_client` hands entities to the nearest remaining player or despawns them. |
| Client | `send_entity_state`, `send_entity_admit_request` and the inbound decode exist in `mp/src/net/mod.rs`. **No `SyncModule` calls them.** |
| World | Empty World (on by default) forces densities to 0 and deletes population types 1–5 within 150 m, sparing only `SyncWorld` copies and recent local cars. |
| Game crate | Traffic pieces nothing uses yet: `SpawnPurpose::Traffic`, `PedOrderTier::Traffic` (6 orders per frame), `WorkPriority::TrafficSpawn`, `vehicle/ai.rs` `plan_ai_handoff` / `copy_to_live_ai`, `MpSection::Cars` / `Peds`. |

## Bugs to fix first

| # | Bug | Where | Fix |
|---|---|---|---|
| F-B1 | `EntityAdmitted`, `EntityOwnerChange` and `EntityDespawn` get a reliable header (`reliable.build_header`) but are never put in a resend queue. One lost packet means a requester never learns its `net_id`, or a client keeps a ghost forever. | `server.rs` ~1607, `remove_client` ~1682 | Carry all three as **reliable events** (new tags; see Wire). Keep the packet types only for old test fixtures, then remove them. |
| F-B2 | Intake coalesces state packets by `(SocketAddr, packet_type)` (`intake.rs:94,142,174`). An owner sending 3 `EntityState` packets in one burst (more than 40 entities) has only the last one survive. **The same bug already hits a client that owns more than one `VehicleState`.** | `mp-server/src/intake.rs` | Coalesce `EntityState` per `(addr, first net_id of the packet)`, or exempt type 14 and rely on the per-entity seq in the registry. For `VehicleState`, key on `(addr, net_id)`. Add a test that sends 3 split packets in one burst. |
| F-B3 | `EntityState` goes to every client: no distance tier, no `RelayFilter`, no capability check. | `server.rs` `on_entity_state_with` | Per-recipient interest (below), and skip clients without the feature bit. |
| F-B4 | `EntityListDigest` is never sent, so nobody can repair a missed spawn or despawn. | `server.rs` `tick` | Send each client a digest of the ids in its interest every 2 s, split by `EntityListDigest::split`. |
| F-B5 | Ownership only moves when a player leaves. An owner that drives 2 km away keeps simulating cars nobody near it can see. | `registry.rs` | Owner re-election by proximity (below). |
| F-B6 | Three ID spaces: registry `u32` (server-allocated), player vehicles `(player_id << 16) \| counter` (client-allocated), `pools.rs` `bind_net_id(u16)`. | proto, `vehicles.rs`, `pools.rs` | Reserve a range: registry ids start at `0x8000_0000`, so they can never collide with `(player_id << 16) \| counter` (player ids are below 64). Widen `bind_net_id` to `u32`. |

## Design

### Authority: population groups (server-elected)

The old co-op, sixm and our research agree: the game only populates around its own player, so authority
follows players, not a fixed grid.

- **Server** keeps a population group per cluster of players, re-elected every 500 ms in `Server::tick`:
  - join a group when within `group_join_m` (default **150 m**) of any member; leave past `group_leave_m`
    (default **220 m**). The hysteresis stops flapping at the edge;
  - the **owner** is the member who has been in the group longest (ties: lowest player id). An owner keeps the
    role until it leaves the group or goes silent for `owner_silence_ms` (default 1500 ms);
  - send each player a reliable event `PopulationRole { group_id, role: Solo | Owner | Follower, owner_id }`
    on change, and again on join.
- **Owner** runs the real game population (density 1.0) and admits ambient entities within
  `owner_admit_m` (default 250 m).
- **Follower** suppresses its own population and shows the owner's copies.
- **Solo** (alone) keeps normal single-player population. This is what old co-op called "keep full vanilla
  ambient simulation outside shared areas", and it fixes Empty World's empty city for a lone player.

Starting values come from the old co-op (`docs/research/traffic/NOTES.md`: join 80 / leave 120 m, report
320 m) and sixm (join 400 / leave 500 m, but it only suppresses within 85 m of the leader, which leaves
doubles at the edges). 150 / 220 is a middle start; all values are config keys.

**Entity ownership vs group ownership.** An entity keeps its `net_id` for its whole life. When a group's owner
changes, the server moves every entity owned by the old owner inside the group to the new owner with one
`EntityOwnerChange` each, and bumps `generation`. The new owner turns its copies into live AI (see the ped
and traffic plans). Entities never re-spawn because ownership moved.

### Follower suppression (taken from sixm, made safer)

A follower must not run its own traffic, or two cities overlap. Steps:

1. On becoming a follower, keep the local population **running** until copies cover the area. Coverage
   check per lane (foot, moving, parked), adapted from sixm `npcs.rs` `lane_covered`: covered when
   `ready >= 2` and `ready >= expected - expected / 4`, where `expected` is the owner's admitted entities of
   that lane within 60 m of us and `ready` is the copies we have bound. Hold for 2 s before suppressing.
2. Suppress by lane through `crates/gottwoapples-game/src/population.rs` (it already writes all the densities
   and caps that Empty World uses): peds `ped_density_mult_*` and `max_ambient_ped_density`; vehicles
   `veh_density_random_frame` / `on_roads_frame` / `parked_frame` and `veh_cap_random` / `veh_cap_parked`.
3. Retire leftover local entities, but only positively matched doubles (sixm rule): a same-model copy within
   **1.8 m (ped)** or **3.5 m (car)**, population type ambient, not a mission entity, no passengers, at most
   8 per tick. Use Empty World's existing checked delete (`veh_delete_record` / `ped_delete_record` guards).
   Unmatched locals fade out (old co-op `FadeBook`: alpha steps of 50 ms) only once they are off-screen or
   more than 60 m away.
4. On leaving follower mode, destroy all copies (occupants first) and restore densities to 1.0.

**Empty World becomes a mode.** Add `[world] mode = empty | shared | solo` (default `empty` until Shared World
passes its in-game tests, then `shared`). In `shared`, `EmptyWorldModule` does nothing for Solo and Owner, and
runs only the step-3 sweep for Followers. Today's `empty` behaviour stays available for people who want
empty streets.

### Wire additions

New reliable event tags in `events.rs`. The server stamps the sender and filters by capability.

| Tag | Event | Fields | Direction |
|---|---|---|---|
| 16 | `PopulationRole` | `group_id u16, role u8, owner_id u16` | server → client |
| 17 | `EntityAdmitted` | as the packet today: `local_token u32, net_id u32, owner_id u16, kind u8, model u64, generation u32` | server → all in interest |
| 18 | `EntityOwnerChange` | `net_id u32, new_owner u16, generation u32` | server → all |
| 19 | `EntityDespawn` | `net_id u32, reason u8, generation u32` | server → all, and owner → server |
| 20 | `EntityHit` | `net_id u32, kind u8 (damaged / killed / ragdoll / exploded / driver_killed), amount u8, attacker u16, at i24x3` | follower → server → owner |
| 21 | `EntityLooks` | `net_id u32` + an existing `PedLooks` or `VehicleLooks` body | owner → server (cached) → clients |

`EntityAdmitRequest` and `EntityState` stay as packets (unreliable, high rate). The server caches the last
`EntityLooks` per `net_id`, as it already does for player looks (`MAX_CACHED_VEHICLE_LOOKS`), and replays
it on interest entry and to late joiners.

Old clients without the feature bits never receive any of this. Unknown-tag events only survive as the last
event in a batch (`EventPayload::Unknown`), so do not rely on that; gate on caps.

### Interest management (server)

Per recipient and per entity, re-ranked every 250 ms (sixm `feed.rs` and our own `StateRelayTiers`):

| Distance to recipient | Cars | Peds |
|---|---|---|
| ≤ 60 m | every state (owner sends 20 Hz) | every state (owner sends 10 Hz) |
| ≤ 150 m | 10 Hz | 5 Hz |
| ≤ 300 m | 4 Hz | 2 Hz |
| > 300 m | not sent | not sent |

- An entity with a "changed" bit set (died, door, siren, fleeing) skips its tier once.
- A per-recipient byte budget, starting at 48 KB/s (the old co-op's `traffic_kbps`), drops the farthest first.
- Interest entry sends `EntityAdmitted` plus the cached `EntityLooks` before the first state; exit sends
  nothing (the client times copies out after 4 s without a state, with ID grace, see below).

### Membership stability (from `docs/research/popin/NOTES.md`)

These were the six pop-in causes in the old co-op. Build them in from day one:

- The owner selects entities with **sticky membership**: keep within 140 m, evict an incumbent only for a
  newcomer at least 35 m (cars) / 20 m (peds) closer, after a dwell of 6 s / 4 s.
- **ID grace**: an entity missing from an owner's sets keeps its `net_id` for 4 s before the server despawns it.
- Never apply the cap before keeping existing members.
- Copies are spawned as population type 7 (mission), as `mp-v2` already does for player copies, so the game's
  culling never removes them silently.

### Game-layer safety (from sixm)

Port these into `crates/gottwoapples-game` before spawning hundreds of copies:

- **Task lock order.** Every task call takes the native lock (`0xAAD44E0`: enter `+0x4B40`, exit
  `0x4D9DAB0`) before anything takes the task registry (`0x7612D90`). Port `native_task_order.rs`.
- **Task gate.** Never issue a task to a ped that is dead, ragdolled, falling or getting up (fault at
  `0x13B42CF`). Port `ped_task_gate.rs::can_take_task`.
- **Known crash sites**: `GET_PED_NEARBY_PEDS` (`0x558F1EA`: never call it); double delete (`0x24A5EEE`:
  keep a delete ledger, retry no sooner than 10 s); `CREATE_PED` with `ID_BOX = 0` (`0x558F29B`).
  Cross-check sixm `native_guards.rs` / `crashfix.rs` patch sites against our hookhub guards.
- **Leftovers.** Write the copies we own to `mods/GotTwoApplesMP/released.txt` with the PID; on the next load,
  retire up to 4 every 500 ms (sixm `leftovers.rs`). This covers a crash or unload mid-session.

### Client module layout

- `mp/src/sync/population.rs`: role handling, the coverage gate, suppression and the double sweep. Calls
  `game::population`.
- `mp/src/sync/entities.rs`: the shared entity book: `net_id ↔ local entity`, admit tokens, generation checks,
  interpolation tracks, grace, digest repair.
- Registered in `sync/mod.rs` `modules()` **after Vehicles/Players and before ProtectCopies**, so new copies
  reach the protect table in the same tick.
- `SyncWorld` gains `entity_copies: HashMap<u32, EntityCopy { entity, kind, owner_id, model }>`, and
  `is_copy` checks it. `protect.rs` and `mission_lock.rs` pick it up from there.

## Work items

| # | Item | Files | Size |
|---|---|---|---|
| F1 | Reliable-event tags 16–21 with codecs, size limits and roundtrip tests | `mp-proto/src/events.rs`, `tests.rs` | M |
| F2 | Capability bits `AMBIENT_TRAFFIC` `1<<9`, `AMBIENT_PEDS` `1<<10`, `ROBBERY` `1<<11` | `mp-proto/src/lib.rs` | S |
| F3 | Fix F-B1 (reliable admit, owner change, despawn) | `mp-server/src/server.rs` | S |
| F4 | Fix F-B2 coalescing for `EntityState` **and** multi-vehicle `VehicleState`, with a burst test | `mp-server/src/intake.rs` | S |
| F5 | Population groups, owner election and `PopulationRole` | `mp-server/src/server.rs`, new `mp-server/src/population.rs` | M |
| F6 | Per-recipient interest, tiers, byte budget, capability filter | `mp-server/src/server.rs` | M |
| F7 | Digest every 2 s, ID grace 4 s, owner re-election hand-off with generation bump | `registry.rs`, `server.rs` | M |
| F8 | Registry id range `0x8000_0000+`; widen `pools.rs` `bind_net_id` to u32 | `registry.rs`, `game/src/pools.rs` | S |
| F9 | Config: `[population]` server keys (`group_join_m`, `group_leave_m`, `owner_admit_m`, `max_entities`, `kbps_per_client`); `[world] mode` on the client | `mp-server/src/config.rs`, `mp/src/config.rs` | S |
| F10 | `sync/entities.rs` entity book and `SyncWorld.entity_copies`; protect and mission-lock exemptions | `mp/src/sync/*` | M |
| F11 | `sync/population.rs`: coverage gate, lane suppression, double sweep, World mode | `mp/src/sync/*`, `game/src/population.rs` | M |
| F12 | Port the task lock order, task gate, crash-site guards and leftovers file from sixm, with attribution | `game/src/ped.rs`, `hookhub`, new `mp/src/sync/leftovers.rs`, `NOTICE.md` | M |
| F13 | Tests: registry unit tests for re-election, grace and digest; e2e "owner leaves, entity survives, new owner streams"; load test bots that admit 48 cars and 24 peds each | `registry.rs`, `mp/src/e2e_tests.rs`, `mp-server/examples/loadtest.rs` | M |
| F14 | Recorded-route replay test for interpolation error (sixm `traffic-qa.md`): replay a CSV drive at 100 / 225 ms delay, 0 / 20 / 60 ms jitter, 1-in-20 drops; report mean and worst metres | `mp/src/sync/vehicles` tests, a `testdata/` CSV | S |

## In-game checks (two PCs)

| # | Check | Pass |
|---|---|---|
| FT1 | **Population-type census.** Stand on a busy street, log population type for every ped and car within 100 m, plus whether the ped is a mission entity. Also log a store clerk, a cop and a parked car. | Tells us which types are ambient. sixm treats 4 and 6 as ambient and ≥ 7 as script or player; Empty World deletes 1–5. Settle this before F11 goes live. |
| FT2 | Copies of type 7 survive 5 minutes of standing and driving without the game removing them. | 0 unexplained vanishings in the log. |
| FT3 | Follower suppression: the follower stands 30 m from the owner for 2 minutes. | No local car or ped spawns inside 100 m after the coverage hold; densities return to 1.0 on leave. |
| FT4 | Owner hand-off: the owner quits while the follower watches a car. | The same `net_id` keeps moving within 1 s, now under live AI. |
| FT5 | Burst: owner with 48 cars on screen. | Server log shows all split packets accepted (no F-B2 losses). |
