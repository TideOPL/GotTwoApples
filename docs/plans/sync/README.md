# Sync roadmap: peds, traffic, robberies

Target branch: `mp-v2` (GotTwoApples MP, protocol v3). Game build `1.0.2.1`.
Written 2026-12-12. These are plans: nothing here has been built or run in the game.

| Doc | What it plans |
|---|---|
| [00-FOUNDATION.md](00-FOUNDATION.md) | Shared work that peds and traffic both need first: the entity registry fixes, a Shared World mode next to Empty World, ownership, interest management, crash guards. |
| [PED-SYNC.md](PED-SYNC.md) | Ambient pedestrians: one owner simulates, everyone else sees the same people, looks, activities, deaths. |
| [TRAFFIC-SYNC.md](TRAFFIC-SYNC.md) | Ambient traffic: moving and parked cars with drivers, looks, damage, stealing a traffic car, police cars. |
| [ROBBERY-SYNC.md](ROBBERY-SYNC.md) | Store hold-ups: one robbery per store, crew, clerk behaviour, cash payout, wanted level, cooldown. |

Order: **Foundation → Traffic → Peds → Robberies**. Traffic goes first because it reuses the most existing
code (vehicle copies, `vehicle/ai.rs`, `SpawnPurpose::Traffic`). Peds reuse traffic's ownership and the
driver-ped path. Robberies need a clerk ped (ped sync), police cars (traffic) and a wanted-level path; the
robbery research phase (R0) can start straight away in parallel, because it is in-game investigation, not code.

---

## Where we stand against sixm

sixm is <https://github.com/traidy2222/sixm>, a LarpCity mod, read at commit `1be8424` ("Build 177", 2026-12-12).
Its README says traffic and pedestrians are "not shared yet", but that line is out of date: the code shares both.

| Feature | sixm (build 177) | GotTwoApples `mp-v2` today | GotTwoApples old co-op (`main`) |
|---|---|---|---|
| Ambient peds | Live. Leader shares up to 40 foot peds; followers spawn copies, delete local doubles, and suppress density once coverage is good. Skeletal pose for the nearest 2/6/12 peds per receiver. Model plus spawn preset (not exact looks). | **None.** Empty World deletes them. The protocol has `CompactPedState` but no client uses it. | Inert copies, model only, random variation, go-straight walking. |
| Ambient traffic | Live. A moving car is sent *as its driver ped*: no car identity and no passengers. Up to 40 drivers and 80 parked cars. Velocity steering plus recovery nudges. | **None.** Empty World deletes it. The server registry for `Entity*` packets exists but has no client. | Live: 48 cars and 24 peds per owner, sticky membership, hits both ways, looks, adoption. |
| Police / wanted | **Disabled on purpose** (`SET_MAX_WANTED_LEVEL 0` while connected). | None. | Dispatch-unit sharing, wanted copy within 200 m, stand-in witness. |
| Robberies | None. | None. | None. |

So: **on `mp-v2` sixm is currently ahead on ambient peds and traffic**, because `mp-v2` ships Empty World
instead. Our protocol design is already better (server-issued IDs, a real car entity, an owner-change message),
but nothing drives it. Nobody has robberies; that is a feature we can ship first.

### What we take from sixm

Both projects are GPL-3.0-or-later, so code can be ported. Rules:

1. Any file that contains ported code gets a header comment: `Portions ported from sixm (https://github.com/traidy2222/sixm, <path> @ 1be8424), GPL-3.0-or-later, sixm contributors.`
2. Add a **sixm** section to `NOTICE.md` (project URL, licence, which of our files contain ported parts).
3. Ported code is rewritten against our game crate. sixm calls natives through `larp-mod-api` (`m.call(n::NAME, args)`), while we call RVAs straight from `config/rvas.json`. The **addresses are the same build**: for example the native lock `0xAAD44E0`, the pool table `0xABBE7C0`, ped density `0x6DD5880` and the population-type native `0x3C0A5A0` all match.
4. sixm's own docs already credit GotTwoApples' public notes (direct car queue, delete ledger); keep that two-way credit honest.

What we take, by plan:

| Technique (sixm file) | Used in |
|---|---|
| Population-type filter via `GET_ENTITY_POPULATION_TYPE` `0x3C0A5A0` (`npcs.rs` `made_by_a_script`) | Foundation, Ped, Traffic |
| Coverage-gated suppression: hold local density only once replicas actually cover the area (`npcs.rs` `lane_covered`, `leader_coverage`) | Foundation |
| Retire a local double only when a same-model copy is close: 1.8 m for peds, 3.5 m for cars, never with passengers (`npcs.rs` `can_retire_duplicate`) | Foundation |
| Native-lock-before-task-registry ordering (`native_task_order.rs`) and the `can_take_task` gate (`ped_task_gate.rs`): avoids the `0x13B42CF` task fault | Foundation, Ped |
| Crash-site list: `GET_PED_NEARBY_PEDS` `0x558F1EA`, `ID_BOX = 0` `0x558F29B`, double delete `0x24A5EEE`, unsettled task `0x13B42CF`; `native_guards.rs` patch sites | Foundation |
| Leftover file across reloads (`leftovers.rs`, `unload_release.rs`) | Foundation |
| Per-receiver rate bands of 60 m / 150 m with immediate send on change, and pose ranking `[2, 6, 12]` (`larp-net/src/feed.rs`) | Foundation, Ped |
| Handover adoption: `TASK_WANDER_STANDARD(10.0, 10)` and `TASK_VEHICLE_DRIVE_WANDER(12.0, 786603, 0)` (`puppets.rs` `take_npc`) | Ped, Traffic |
| Recovery heuristics `traffic_forward_nudge`, `npc_wake_due`, 1.5 s / 10-try burst cap; boat and heli anchor release; never share boats (`puppets.rs`, `parked.rs`) | Traffic |
| `keep_whole` (no breaking, no engine fires on copies) and owner-mirrored damage (`damage.rs`) | Traffic |
| Pool-snapshot spawn binding plus `ID_BOX = 0x80000004` for `CREATE_PED` (`ped_identity.rs`, `world.rs`) | Ped (only if `create_ped_direct` is ever unavailable) |
| NPC pose stream, 400 B / 100 ms / 60 m / 10 per round (`pose.rs` `send_npcs`) | Ped phase P5, Robbery clerk |
| Recorded-route replay test with delay, jitter and drops (`docs/traffic-qa.md`) | Foundation tests |

What we do **not** take:

- a driver ped standing in for a car: we keep a real car entity with seats;
- frame-global density gated on a small 55 m overlap: we use the owner-group model, see Foundation;
- the unused `ambient_registry.rs` lease design, because our server registry already does this job;
- wanted level forced to 0.

### What we reuse from our own old co-op (`main` branch)

The old co-op solved many of the same problems; its research is in `docs/research/{traffic,popin,police}/NOTES.md`
(present on `mp-v2` too). Port logic, not structure:

- sticky membership with hysteresis and ID grace (`main:src/coop/traffic.rs` `StickySettings`, `sticky_select`; server `server/src/traffic.rs` dormant grace). Pop-in fixes M1–M6 in `popin/NOTES.md` are the reason;
- hits both ways (`TrafficHit`, `observe`, `apply_traffic_hit`), fade-out before delete (`FadeBook`);
- police looks, siren state and the dispatch-unit table read (`main:src/coop/police.rs`, `hook.rs` `scan_own_dispatch`);
- cash add (`main:src/hook.rs` `apply_add_story_cash`), hands-up and cower tasks, prompt recovery (`apply_fix_world_prompts`).

---

## Shared conventions for all three plans

- **One capability bit per feature**, starting at the next free bit `1 << 9`: `AMBIENT_TRAFFIC` (`1<<9`),
  `AMBIENT_PEDS` (`1<<10`), `ROBBERY` (`1<<11`). The existing `TRAFFIC_REGISTRY` (`1<<1`) stays as the
  "understands `Entity*` packets" bit. The server never sends a feature's packets to a client without its bit.
- **Discrete things are reliable events** (new tags from 16 up in `events.rs`). Streams are unreliable
  `EntityState`. Never put a one-off (spawn, death, robbery phase, cash) on the unreliable path.
- **Game access stays behind a backend trait** with a fake for tests, as `empty_world.rs` (`FakePopBackend`)
  and `missions/backend.rs` already do. Each plan lists its traits.
- **Every copy we make is registered in `SyncWorld`** (`mp/src/sync/world.rs`), so Empty World, `protect.rs`
  and `mission_lock.rs` leave it alone.
- **Config keys** go under new `mp.ini` sections (`[traffic]`, `[peds]`, `[robbery]`) and new server keys in
  `mp-server/src/config.rs`. Ship features default-off until their in-game test list passes.
- **Definition of done** for each phase: unit tests with fakes, one `mp/src/e2e_tests.rs` scenario through the
  real server, the load test extended where bandwidth changes, and the in-game checks in that plan passed on
  two PCs.
