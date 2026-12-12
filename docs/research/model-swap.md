# Player model swap and vehicle spawning

Notes behind `/changemodel` and `/vehicle` (GotTwoApples MP 1.0.2).

## Model keys

A model's 64-bit key is the low 64 bits of **MurmurHash3_x64_128, seed 0**, of the lower-case
model name (`gottwoapples_game::model_names::model_key`). Checked against:

| Name | Key | Known as |
|---|---|---|
| `player_story000_00` | `0x6B13B6B43F959856` | Lucia (`protag_model_hash_0`) |
| `player_story000_01` | `0xFBF1DAE41545B75D` | Jason (`protag_model_hash_1`) |
| `coquette4` | `0x96F79E5E3405B7E9` | Kerosene `vehicles.txt` |
| `tempesta` | `0xC5DFEB180225A12A` | Kerosene `vehicles.txt` |

`get_model_id_from_hash64(key, &id, 0)` (retried with `1`) gives `0x3FFFFF` for a model this
build doesn't have.

## Swap sequence

From the old trainer (`TideTrainer-pr`, `main`, `src/hook.rs` `finish_ped_spawn_now`, role 5),
implemented in `crates/gottwoapples-game/src/ped/player_swap.rs`:

1. Stream the model (`request_model_by_id`, poll `is_model_loaded_by_id`).
2. `ped_params_ctor(&params, &model_id, &mat44)` at the player's position, then set
   `[0]=1u16, [4]=7u32 (mission), [8]=6u16 (owner), [0x60]=0, [0x64]=1, [0x69]=1`.
3. `create_ped_direct`, `set_ped_random_variation(ped, 0, 0)`, `add_ped_to_world(ped, 0,0,0,0,0)`,
   dress the MetaPed (the restore outfit is applied here, while it isn't the player yet),
   `reset_entity_alpha`.
4. Clear the old ped's tasks; `ped_set_mission_owner(new, 6)`.
5. `change_player_ped(old, new, 0, 1)` (last argument: replenish health).
6. `post_swap_flag()`, `get_post_swap_mgr()` + `post_swap_mgr_commit(mgr)`,
   `ped_refresh_post_swap(entity_id)`, `replenish_ped_health`, `ped_replenish_special_cores`,
   `reset_entity_alpha`.
7. If the local ped is now the new ped, `destroy_entity(old, 0)`; otherwise destroy the new one.

Kerosene (0.10.2) does the same through script natives (`CHANGE_PLAYER_PED`,
`0x0AB768C90340657C`) and refuses swaps in vehicles; it switches a dead borrowed ped back after
2.5 s, which the MP client copies. `SET_PLAYER_MODEL` does nothing in this build.

## Vehicle spawns

`spawn_vehicle_copy(..., SpawnPurpose::Player)` through the vehicle sync module's
`VehicleSpawner`, tagged with bit 63 (`mp/src/sync/vehicles/local_spawn.rs`), because the
engine's async-create completions are drained process-wide and unknown requests are destroyed.
After the spawn: damage proof off, the preset applied for police/taxi versions
(`apply_vehicle_looks`), then `warp_ped_into_vehicle_seat_raw` into the driver seat
(`resolve_driver_seat_idx`), retried for up to 30 ticks. Police cars are the plain model plus a
factory preset (Kerosene `vehicles.txt` third column).

## Sources

- `TideTrainer-pr` `src/hook.rs` (old GotTwoApples Trainer).
- Kerosene 0.10.2: `peds.txt`, `vehicles.txt`, `locales/en-US.ini`, `CHANGELOG.md`.
