# Co-op Car Radio Sync Research & Spec (`game_scarlett_master.exe` 1.0.2.1)

> **Target binary:** `game_scarlett_master.exe` (Xbox Series 1.0.2.1, SHA-256 `e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993`).
> **Proposed RVAs:** [rvas-proposed.json](rvas-proposed.json) (statically verified against the 1.0.2.1 executable; raw disassembly dumps are excluded from the public repository).

---

## Plain-Words Verdict

**Yes — full co-op car radio sync (station, on/off, exact song, and beat-accurate song position) is 100% achievable on 1.0.2.1 with zero `scrThread` / TLS hacks and a 21-byte backward-compatible TLV extension (`TAG_VEH_RADIO = 8`) on existing `PKT_VEHICLE_STATE` packets.**

Four binary discoveries make the difference between a rock-solid implementation and subtle silent bugs:

1. **GTA VI does NOT share GTA V's radio natives or global clock.**
   - Old names (`SET_VEH_RADIO_STATION`, `SET_RADIO_TO_STATION_NAME`, `SET_VEHICLE_RADIO_ENABLED`, `SET_RADIO_TRACK`, `GET_AUDIBLE_MUSIC_TRACK_TEXT_ID`) do not exist. GTA VI uses 32-bit JOAAT hashes on per-entity radio emitters (`CVehicle` audio component `'RADIO'` `0x6E24E5B7` + `0x70`).
   - Radio playlists are **per-session random** (`0x0AB7EF38` RNG, random start fraction `[0.1, 0.8]` in `0x002199C0`), NOT derived from the in-game clock. Syncing GTA clock `hour:minute` does **not** sync songs across two consoles/emulators.

2. **Exact song + exact millisecond sync is directly supported by the engine (bypassing two script-native traps).**
   - **Trap #1 (`_CHANGE_ENTITY_RADIO_STATION` `0x04C0E3F0`):** Its 2nd argument is looked up as metadata type **`0x36` (`audRadioStationList`)**, *not* a station hash! Passing a station hash from `_GET_ENTITY_RADIO_STATION` fails silently. Instead, tune the vehicle emitter directly with `radio_mgr_find_station_by_hash` (`0x009C9040`) + `radio_emitter_push_override` (`0x014E4FC0`) at **priority `4`** (same priority as the player's radio wheel — beats ambient spawn priority `1`, never locks out a player who later takes the wheel, and sets station + on/off atomically in one call with zero `scrThread` touch).
   - **Trap #2 (`_FORCE_RADIO_STATION_TRACK` `0x04C0BB20`):** Silent no-op unless `FREEZE_RADIO_STATION` (`station+0x650 == 1`) was called first, *and* expects metadata type `0x12` (`audForcedRadioTrackSettings`) rather than the `0x0F` sound hash returned by `GET_CURRENT_TRACK_SOUND_NAME`. Instead, Rockstar's own `audRadioStation::SaveState` (`0x02460180`) and `RestoreState` (`0x02460540`) prove that **any playing song is identified by `(track_list_hash [0x1C], track_sound_hash [0x0F])`** read from `[[track+0x2F0]+0x08]` and `[[track+0x2F8]+0x08]`, and can be started at any exact `f64` second offset (`req+0x38`) on an unfrozen station via `station_clear_queue` (`0x024303A0`) + `station_enqueue_track` (`0x0245E150`) — both mutex-protected by `station+0x158`.
   - For **same-song drift correction**, `AUDIO::_SKIP_RADIO_CURRENT_TRACK_TO_TIME` (`0x04C02A60`) works both **forward and backward** on an unfrozen station (`0x02460B30` -> `0x0243D2D0` -> `0x00807870` -> `0x00808300`).

3. **Passengers follow GTA VI's native rule automatically.**
   - `radio_mgr_update_player_veh` (`0x00AD8590`) sets `g_Radio+0xFFF` (`m_IsPlayerDriver`) by comparing `CVehicle::GetPedInSeat(veh, 0, 0) == g_LocalPlayer`.
   - Write helpers (`radio_mgr_get_player_emitter_mut` `0x00643DB0`, used by radio wheel/controls `0x036A7860` / `0x036A7920`) check `+0xFFF` and refuse passengers, while read/HUD/audio paths (`radio_mgr_get_player_emitter` `0x04FD4560`) do not. So when a co-op passenger rides inside a friend's `Role::Draw` copy car (`coop_try_enter_peer_car`), syncing that copy car's emitter automatically gives the passenger the driver's audio and radio wheel UI, while preserving GTA VI's driver-only control rule.

4. **Personal/phone radio never leaks if we read/write the vehicle emitter directly.**
   - `GET_PLAYER_RADIO_STATION_INDEX` (`0x04C07EA0`) and `_GET_PLAYER_RADIO_STATION_HASH` (`0x04C07EE0`) call `0x04FD4560`, which checks the local ped's personal radio (`g_Radio+0xFA0/+0xFA8`) **before** the car radio (`g_Radio+0xF90`). Reading and writing the vehicle emitter directly (`veh_get_emitter_const` `0x04FD45C0` / `veh_get_emitter_mut` `0x0183B510` or `_GET_ENTITY_RADIO_*`) completely isolates car radio from personal/phone radio.

---

## 1. Verified Natives, Engine Functions, Globals & `scrThread`/TLS Analysis (1.0.2.1)

### 1.1 Key Globals (Verified via RIP-relative references in `game_scarlett_master.exe`)

| Global | RVA | Type / Layout | Evidence |
|---|---|---|---|
| `g_RadioAudioEntity` | `0x0AB5CDF8` | `audRadioAudioEntity*` (pointer to singleton; **corrects VISE `game_ui.cpp:78` typo `0x4AB5CDF8`**) | `0x04C07EE0`, `0x04C08F20`, `0x04C02A60`, `0x04C08390` |
| `g_AudioClockMgr` | `0x0A924088` | `void*`; station `f64` seconds clock at `[*g + 0x1660 + station_id*0x468 + 0x3030]` | `0x04DA4590`, `0x051D3C80` |
| `g_LocalPlayer` | `0x0AB56E38` | `CPed*` (local player ped) | `0x04FD45B0`, `0x00643E00`, `0x00AD8590` |
| `g_PlayerVehicle` | `0x0AB760C8` | `CVehicle*` (current player vehicle) | `0x04C0C360`, `0x00AD8590` |
| `g_GameTimeMs` | `0x0ABBEF40` | `u32` (ms timestamp stamped onto radio override entries) | `0x0173BDC0`, `0x00FCE180` |
| `g_RadioRng` | `0x0AB7EF38` | `u64` (MWC RNG state `mul 0x5cdcfaa7`, used for random station/track shuffle) | `0x009C9040`, `0x04860EA0` |
| `g_RadioEmergencyDisableFlag` | `0x09E40E38` | `u8` (if nonzero, disables radio on vehicles with radio type `3`) | `0x05123680` |
| `g_MusicAudioEntity` | `0x0AB73228` | `void*` (scripted score/music controller, separate from car radio) | `0x04C07780`, `0x04C083A0` |
| `g_RadioTlsSlot` | `0x06E08B2C` | `u32` (C++ `thread_local` TLS index used by `station_get_current_track`, NOT `scrThread`) | `0x05103030`, `0x00074630` |

Key offsets on `g_RadioAudioEntity` (`*0x0AB5CDF8`):
- `+0x0040`: `audRadioStation* stations[]` (`+0x0840`: `i32 station_count`, `+0x0964`: `i32 unlocked_count`)
- `+0x0F54`: `u32 persistent_script_source_token` (used by `0x019770A0` when `persist=1`)
- `+0x0F58`: `u32 user_source_token` (used when `priority==3`)
- `+0x0F90`: `CVehicle* player_vehicle`
- `+0x0FA0` / `+0x0FA8`: open-addressed hash table `(cap, ptr)` of ped/personal radio emitters (keyed by ped model hash `[ped+0x20]+0x60`)
- `+0x0FFE`: `u8 m_IsPlayerInVehicle`; `+0x0FFF`: `u8 m_IsPlayerDriver`

### 1.2 Verified Script Natives (`AUDIO::`, 1.0.2.1)

Every handler below was verified against `game_scarlett_master.exe` to contain `movabs rcx, <hash>` and call/jump to the listed `impl`. **ABI** is x64 Windows (`rcx, rdx, r8, r9`, floats in `xmm0..xmm3`); `const ScriptHandle*` is a pointer to the 16-byte script handle used across `src/hook.rs`.

| Native | 64-bit Hash | Handler RVA | Impl RVA | Impl ABI | `scrThread`? | Verdict / Notes |
|---|---|---|---|---|---|---|
| `AUDIO::_GET_ENTITY_RADIO_IS_ON` | `0x2D6C7D8A73506B74` | `0x04BF3FF0` | `0x058CBD30` | `bool(const ScriptHandle* ent, bool raw_only)` | **No** | `raw_only=1` reads `[em+0x3D7]`; `raw_only=0` also checks `vtbl[+0x68](em)` (actually playing). |
| `AUDIO::_GET_ENTITY_RADIO_STATION` | `0x383462BD52AD0E50` | `0x04BF40D0` | `0x04C08790` | `void(u32* out_hash, const ScriptHandle* ent)` | **No** | Reads `[[[em+0x1C0]+0x360]+0x08]`; `0` if none. |
| `AUDIO::_GET_ENTITY_TUNED_RADIO_STATION` | `0x54A9D57ABE784094` | `0x04BF4140` | `0x04C08720` | `void(u32* out_hash, const ScriptHandle* ent)` | **No** | Reads `u32 [em+0x380]` (tuned hash while retuning). |
| `AUDIO::_GET_VEHICLE_RADIO_STATION_INDEX` | `0x33D8038EC5429B60` | `0x04BF50E0` | `0x017F1F60` | `i32(const ScriptHandle* veh)` | **No** | `-1` invalid/no audio, `0xFF` off, else station index. |
| `AUDIO::_CHANGE_ENTITY_RADIO_STATION` | `0xBB4785FF35F169D8` | `0x04BF27C0` | `0x04C0E3F0` | `bool(const ScriptHandle* ent, u32 station_list_hash, bool p2, bool persist)` | Only if `persist=0` | **TRAP:** `arg2` is type `0x36` (`audRadioStationList`), NOT a station hash! Do **not** use for station sync. |
| `AUDIO::_TURN_ENTITY_RADIO_ON` | `0x31B01D2DA84EFE7B` | `0x04BFA5C0` | `0x04BFB160` | `bool(const ScriptHandle* ent, bool persist)` | Only if `persist=0` | Pushes priority `8` ON override. Prefer direct prio `4` `radio_emitter_push_override`. |
| `AUDIO::_TURN_ENTITY_RADIO_OFF` | `0xE762788D92177600` | `0x04BFA550` | `0x04BFB230` | `bool(const ScriptHandle* ent, bool persist)` | Only if `persist=0` | Pushes priority `8` OFF override. Prefer direct prio `4` `radio_emitter_push_override`. |
| `AUDIO::_PUSH_ENTITY_RADIO_OVERRIDE` | `0x334FA1E99A0A0520` | `0x04BF73E0` | `0x01976EC0` | `bool(const ScriptHandle* ent, const ScriptRadioOverride** p)` | Only if `persist=0` | Takes script struct (`+0x04` = station hash); lower-level `0x014E4FC0` is simpler and takes `CVehicle*`'s emitter directly. |
| `AUDIO::_REMOVE_ENTITY_RADIO_OVERRIDE` | `0xA39D75E25DCB8010` | `0x04BF7DB0` | `0x04C046B0` | `bool(const ScriptHandle* ent)` | **Yes** (`persist=0`) | Removes from `em+0x2C0` (NOT station stack `+0x290`!). |
| `AUDIO::_REMOVE_ENTITY_RADIO_STATE_OVERRIDE` | `0x4ED9D3B85094E07B` | `0x04BF7E10` | `0x04C04620` | `bool(const ScriptHandle* ent)` | **Yes** (`persist=0`) | Removes from `em+0x2B0` using script thread token. |
| `AUDIO::GET_PLAYER_RADIO_STATION_INDEX` | `0x3F95236C1750883B` | `0x04BF4920` | `0x04C07EA0` | `i32()` | **No** | Checks personal radio before car radio; returns `0xFF` if off. |
| `AUDIO::_GET_PLAYER_RADIO_STATION_HASH` | `0x0329D4DB2FC4C2D5` | `0x04BF48C0` | `0x04C07EE0` | `void(u32* out_hash)` | **No** | Checks personal radio before car radio. |
| `AUDIO::_GET_LOCAL_PLAYER_RADIO_IS_ON` | `0x5B3F2FC4B516FABC` | `0x04BF4590` | `0x04C083B0` | `bool()` | **No** | Reads personal/ped radio `[em+0x3D7]` for `g_LocalPlayer`. |
| `AUDIO::GET_RADIO_STATION_NAME` | `0xFB9357464D7135EA` | `0x04BF4A40` | `0x04C07DD0` | `void(u32* out_hash, u32 index)` | **No** | Returns station hash or `joaat("OFF")` (`0x077E9145`). |
| `AUDIO::GET_NUM_UNLOCKED_RADIO_STATIONS` | `0xAF1FE2180E9DF134` | `0x04BF4630` | `0x04C08390` | `i32()` | **No** | Reads `[g_Radio + 0x964]`. |
| `AUDIO::DOES_PLAYER_VEH_HAVE_RADIO` | `0x0045375EEF69681D` | `0x04BF3610` | `0x04C0C360` | `bool()` | **No** | Calls `veh_has_radio_player(g_PlayerVehicle)`. |
| `AUDIO::GET_CURRENT_TRACK_SOUND_NAME` | `0x82C12348BE8EF532` | `0x04BF3D20` | `0x04C08F20` | `void(u32* out_hash, u32 station_hash)` | **No** | Reads `[[track+0x2F8]+0x08]` (type `0x0F` sound hash). |
| `AUDIO::_GET_CURRENT_TRACK_TIME` | `0x9F04FC8DDB7DC4CA` | `0x04BF3DF0` | `0x04C08E80` | `f32(u32 station_hash)` | **No** | Seconds elapsed on current music track (ms precision). |
| `AUDIO::_GET_CURRENT_TRACK_DURATION` | `0xBD161DCEA2827A85` | `0x04BF3CC0` | `0x04C08F70` | `f32(u32 station_hash)` | **No** | Current music track duration in seconds. |
| `AUDIO::_GET_CURRENT_TRACK_TIME_REMAINING` | `0xC5B48E0FBDE625BF` | `0x04BF3D90` | `0x04C08ED0` | `f32(u32 station_hash)` | **No** | Current music track remaining seconds. |
| `AUDIO::_SKIP_RADIO_CURRENT_TRACK_TO_TIME` | `0xB5F36A8274590B89` | `0x04BF97B0` | `0x04C02A60` | `bool(u32 station_hash, f32 target_s)` | **No** | Seeks forward or backward when station is unfrozen. **Used for drift correction.** |
| `AUDIO::_SKIP_RADIO_STATION_FORWARD` | `0x26B0B99597630CA0` | `0x04BF9850` | `0x04C029F0` | `bool(u32 station_hash, f32 delta_s)` | **No** | Adds `delta_s` to `f64 [station+0x3A8]` if unfrozen. |
| `AUDIO::SKIP_RADIO_FORWARD` | `0x71D163DA92244226` | `0x04BF9810` | `0x04C02A40` | `void()` | **No** | Skips all stations forward by `[0x06184B70]` s. |
| `AUDIO::FREEZE_RADIO_STATION` | `0xEC7A2C2F79854901` | `0x04BF3B30` | `0x04C0BAE0` | `void(u32 station_hash)` | **No** | Sets `station+0x650 = 1` and pauses station clock. |
| `AUDIO::UNFREEZE_RADIO_STATION` | `0xC84DC8F4AF232CC2` | `0x04BFA730` | `0x04BFB020` | `void(u32 station_hash)` | **No** | Clears `station+0x650` and resumes station clock. |
| `AUDIO::_FORCE_RADIO_STATION_TRACK` | `0x998A94AA11CD5714` | `0x04BF3AE0` | `0x04C0BB20` | `void(u32 station_hash, u32 forced_hash)` | **No** | **TRAP:** Needs `station+0x650==1` AND type `0x12` hash (not `0x0F`). Use `0x024303A0`+`0x0245E150` instead. |
| `AUDIO::IS_RADIO_RETUNING` | `0xB5DEB19A5EAE58C6` | `0x04BF66A0` | `0x04C064C0` | `bool()` | **No** | Checks `[player_emitter + 0x38C] == 3`. |
| `AUDIO::_SET_RADIO_EMITTER_FLAGS_FOR_VEHICLE` | `0x3EFE26EE3DC28856` | `0x04BF9280` | `0x04C02D50` | `void(const ScriptHandle* veh, u32 mask, bool val)` | **No** | Updates vehicle radio component flag bits `0..3` (`+0x10`). |
| `AUDIO::_SET_RADIO_STATION_MUSIC_ONLY` | `0xFD2745E884486216` | `0x04BF92E0` | `0x04C02D20` | `void(u32 station_hash, bool on)` | **No** | Writes `u8 [station + 0x652]`. |

### 1.3 Direct Engine Functions Used by Our Sync Path (All Zero `scrThread`, All Verified in Disassembly)

Because our hook already holds `CVehicle*` pointers (for both the local driven vehicle and every `Role::Draw` friend copy), calling the direct pointer helpers avoids `ScriptHandle` packing, skips ambient-emitter scans (`0x01977810`), and lets us write at **priority `4`** cleanly:

| Key (`rvas-proposed.json`) | RVA | Exact x64 ABI | Role in Sync |
|---|---|---|---|
| `veh_has_radio_player` | `0x05123680` | `bool(CVehicle* veh)` | Fast gate: returns `false` for vehicles with no radio (`type 0/2`) or disabled emergency radio (`type 3` when `[0x09E40E38] != 0`). |
| `veh_has_radio_direct` | `0x051235F0` | `bool(CVehicle* veh)` | Stricter check including vehicle audio property `0x17` and `[em+0x200]`. |
| `veh_get_emitter_const` | `0x04FD45C0` | `RadioEmitter*(CVehicle* veh)` | Non-creating read of vehicle's `'RADIO'` (`0x6E24E5B7`) audio component `+ 0x70`. |
| `veh_get_emitter_mut` | `0x0183B510` | `RadioEmitter*(CVehicle* veh)` | Resolves/initializes vehicle's `'RADIO'` emitter (`+0x70`) for writing. |
| `radio_mgr_find_station_by_hash` | `0x009C9040` | `audRadioStation*(RadioMgr*, u32 hash)` | Maps 32-bit station hash -> `audRadioStation*` (`0xEBE23568` = random unlocked). |
| `radio_mgr_get_station_by_index` | `0x05335960` | `audRadioStation*(RadioMgr*, u32 idx)` | Bounds-checked lookup into `[g_Radio + 0x40 + idx*8]`. |
| `radio_mgr_get_station_index` | `0x017F1FF0` | `i32(RadioMgr*, audRadioStation*)` | Reverse lookup (`0xFF` if not found). |
| `radio_mgr_get_player_emitter` | `0x04FD4560` | `RadioEmitter*(RadioMgr*)` | Read-only player emitter (personal radio first, then car). |
| `radio_mgr_get_player_emitter_mut` | `0x00643DB0` | `RadioEmitter*(RadioMgr*, bool create)` | Mutable player emitter (gates car radio on `[g_Radio+0xFFF]` driver flag). |
| `radio_mgr_update_player_veh` | `0x00AD8590` | `void(RadioMgr*)` | Per-frame driver/passenger detection + enter/exit radio transitions. |
| `radio_override_ctor` | `0x014E4890` | `RadioOverride*(RadioOverride* out)` | Initializes `0x40`-byte override struct (`prio=4, token=-1, flags=0x19`). |
| `radio_emitter_push_override` | `0x014E4FC0` | `bool(RadioEmitter*, const RadioOverride*)` | **Primary receiver setter:** atomically sets station + on/off at priority `4` (`flags |= 0x40` clears stale stack) and sets `em+0x3DF = 1`. |
| `radio_emitter_apply_tune_req` | `0x0173BD90` | `void(RadioEmitter*, const RadioTuneReq*, bool clear)` | Alternative station-only setter (`radio_tune_req_ctor` `0x00177370`). |
| `radio_emitter_apply_state_req` | `0x00FCE150` | `void(RadioEmitter*, const RadioStateReq*, bool clear)` | Alternative state-only setter (`radio_state_req_ctor` `0x02432790`). |
| `radio_emitter_turn_on` / `turn_off` | `0x0245C5B0` / `0x02432610` | `bool(em, token, persist)` / `void(em, prio, token, persist)` | Internal helpers behind `_TURN_ENTITY_RADIO_ON/OFF`. |
| `radio_emitter_remove_state_override` / `remove_override_2c0` | `0x057281E0` / `0x0245C430` | `void(RadioEmitter*, u32 token)` | Stack removal helpers (`+0x2B0` / `+0x2C0`). |
| `make_radio_source_token` | `0x019770A0` | `void(u32* out, i32 prio, bool persist)` | Proves why `persist=1` skips `scrThread` (`[g_Radio+0xF54]`) while `persist=0` calls `0x019770F0` -> `0x011712A0`. |
| `station_get_current_track` | `0x05103000` | `audRadioTrack*(audRadioStation*)` | Returns playing/prepared music track (`[trk+0x90]==1`), else `NULL` during DJ/ads. |
| `track_get_current_time` | `0x051D3B90` | `f64(audRadioTrack*)` | Exact playback seconds (`f64`). |
| `track_get_duration` | `0x04FC4550` | `f64(audRadioTrack*)` | Exact track duration (`f64`). |
| `station_clock_lookup` | `0x051D3C40` | `f64*(u16 station_id)` | Returns pointer to station's `f64` clock in seconds. |
| `station_skip_current_track_to_time` | `0x02460B30` | `bool(audRadioStation*, f64 target_s)` | Direct pointer inner of `_SKIP_RADIO_CURRENT_TRACK_TO_TIME` (calls `station_skip_forward` `0x0243D2D0`; tick runs `station_apply_skip` `0x00807870`). |
| `station_find_sound` | `0x024607A0` | `audSound*(audRadioStation*, u32 list_hash, const u32* sound_hash_ptr)` | Validates `sound_hash` exists in `station`'s unlocked track list (`list_hash`) and returns `audSound*` (`0x0F`). |
| `audio_meta_lookup_typed` / `_slot` | `0x04E7E0F0` / `0x05086440` | `void*(mgr, hash, type)` / `void*(hash, u32* slot, i32 type)` | Resolves `audRadioTrackListSettings*` (`type = 0x1C`) and `audSound*` (`type = 0x0F`). |
| `track_req_ctor` | `0x009B2EC0` | `RadioTrackRequest*(RadioTrackRequest* out)` | Zeroes `0x50`-byte request and sets `[out+0x08] = 1` (music track). |
| `station_clear_queue` | `0x024303A0` | `void(audRadioStation*)` | Acquires `station+0x158` mutex and stops all queued tracks. |
| `station_enqueue_track` | `0x0245E150` | `audRadioTrack*(audRadioStation*, const RadioTrackRequest*)` | **Primary track-force call:** creates, initializes, and enqueues `(list_ptr, sound_ptr, start_offset_s)` under `station+0x158` mutex. |
| `station_save_state` / `station_restore_state` | `0x02460180` / `0x02460540` | `void(audRadioStation*, SavedState*)` | Rockstar's own save/restore pair proving the exact `0x1C`+`0x0F`+`0x0245E150` contract. |

### 1.4 `scrThread` / TLS Safety Summary

- **Our recommended sync path touches ZERO `scrThread` state.**
  - Reading vehicle state (`veh_has_radio_player`, `veh_get_emitter_const`, `station_get_current_track`, `track_get_current_time`, `track_get_duration`) uses only C++ `thread_local` `[gs:0x58]` (`0x06E08B2C` -> `0x055DB994`, lazily initialized per OS thread) — never `scrThread`.
  - Writing vehicle state (`radio_override_ctor` + `radio_emitter_push_override` at priority `4` with `source_token = 0xFFFFFFFF`) bypasses `make_radio_source_token` (`0x019770A0`) completely.
  - Seeking (`_SKIP_RADIO_CURRENT_TRACK_TO_TIME` / `station_skip_current_track_to_time`) and forcing tracks (`station_find_sound` + `audio_meta_lookup_typed` + `station_clear_queue` + `station_enqueue_track`) never touch `scrThread`.
  - If any script native setter (`_TURN_ENTITY_RADIO_ON/OFF`, `_PUSH_ENTITY_RADIO_OVERRIDE`) is ever called for testing, **always pass `persist = 1`** so `0x019770A0` returns `[g_Radio + 0xF54]` instead of calling `0x019770F0` (which allocates from the 32-slot script table at `0x0AAEC160` and reads `scrThread` via `0x011712A0`).

### 1.5 Verified vs. Open (Needs Live In-Game Confirmation)

- **Verified directly in `game_scarlett_master.exe` 1.0.2.1:**
  - Every RVA, 64-bit native hash, x64 ABI, struct offset, global pointer, JOAAT32 constant (`OFF = 0x077E9145`, `RANDOM = 0xEBE23568`, `RADIO = 0x6E24E5B7`, `RADIO_GENRE_UNSPECIFIED = 0x52286504`), override priority ordering (`ambient=1 < player_wheel=4 < script=8`), driver-only gate (`g_Radio+0xFFF`), personal-radio precedence (`0x04FD4560`), and track save/restore/seek mechanics (`0x02460180`, `0x02460540`, `0x00807870`, `0x00808300`, `0x0245E150`).
- **Open (verify during live two-client test in §5):**
  1. **Immediate audio restart smoothness on `station_clear_queue` (`0x024303A0`) + `station_enqueue_track` (`0x0245E150`):** Confirm whether `req.start_clock_s = *station_clock_lookup(station->id)` vs `0.0` (as in `0x02460540`) produces the faster, cleaner transition with zero silence gap, and confirm `station+0x657` (initial random-fraction flag) stays `0` so `0x002199C0` does not overwrite `req+0x38`.
  2. **Copy-car audibility when standing outside near a friend's car:** Confirm whether `Role::Draw` friend cars automatically emit exterior 3D radio audio once `radio_emitter_push_override(em, &ov)` turns their emitter ON, or whether `AUDIO::_SET_RADIO_EMITTER_FLAGS_FOR_VEHICLE` (`0x04C02D50`) / door/window state is needed for exterior audibility when the local player is on foot next to the car.
  3. **Station unlock parity:** If Player A has unlocked an extra track list (story progression) that Player B has not, `station_find_sound` (`0x024607A0`) checks the unlock bitmask at `[list+0x20]/[list+0x10]` and returns `NULL`. Confirm whether falling back to `audio_meta_lookup_slot(sound_hash, &slot, 0x0F)` (`0x05086440`) plays the song cleanly anyway or if we should skip track-forcing when `0x024607A0` returns `NULL`.

---

## 2. How GTA VI Radio Time & Track Selection Work

### 2.1 Station Clock & Track Queue (Per-Session Random, Not Wall-Clock)

1. Each `audRadioStation` owns a station index `u16 [station + 0x08]` that indexes an `f64` clock in seconds inside `[0x0A924088] + 0x1660 + id * 0x468 + 0x3030` (`0x051D3C40` / `0x051D3C80`).
2. When `audRadioStation::UpdateTrackQueue` (`0x002199C0`) needs a new music track, it calls `0x0245DDB0` (shuffled selection via global RNG `0x0AB7EF38`). On first tune (`byte [station + 0x657] == 1`), it picks a random start fraction in `[0.1, 0.8]` (`0x001CB5A0`) and writes it into `req+0x40`.
3. **Consequence:** Two clients in the same co-op session will **not** naturally play the same song or timestamp on a given station, even with synced weather/clock.

### 2.2 Reading Exact Song + Position on the Sender

From `audRadioStation::SaveState` (`0x02460180`):

```asm
0x024601c4: call     0x5103000                 ; audRadioTrack* trk = station_get_current_track(station)
0x024601d1: mov      rax, qword ptr [rax + 0x2f8] ; audSound* (type 0x0F)
0x024601dd: mov      eax, dword ptr [rax + 8]  ; track_sound_hash
0x024601e3: mov      rax, qword ptr [rbx + 0x2f0] ; audRadioTrackListSettings* (type 0x1C)
0x024601ef: mov      eax, dword ptr [rax + 8]  ; track_list_hash
0x0246020e: call     0x51d3b90                 ; f64 current_time_s = track_get_current_time(trk)
```

- `station_get_current_track` (`0x05103000` -> `0x05103030` -> `0x05103080`) specifically filters for **music tracks** (`[trk+0x90] == 1`) in active/prepared states (`[trk+0x54] in {4,5}` or `2..=5` with `[trk+0x62]==1`).
- During DJ banter, news, or commercials, `station_get_current_track` returns `NULL` -> sender sends `track_sound_hash = 0`, `track_list_hash = 0`, `track_time_ms = 0` (station stays synced; receiver does not force a track).

### 2.3 Forcing Song + Exact Position on the Receiver

Two distinct operations, chosen cleanly by comparing local vs. remote track hashes on the target `audRadioStation*`:

1. **Same song (`local_sound == remote_sound`), drifted time:**
   - Compute latency-compensated target position using existing `ServerClock`:
     `target_s = (remote.track_time_ms as f64 / 1000.0) + ((clock_now_ms.wrapping_sub(remote.sent_server_ms) as i32).clamp(0, 5000) as f64 / 1000.0)`
   - Clamp `target_s` to `[0.0, (local_duration_s - 0.5).max(0.0)]`.
   - If `|local_time_s - target_s| > SEEK_THRESHOLD_S` (`2.0 s`) and cooldown (`>= 4.0 s`) elapsed:
     call `station_skip_current_track_to_time(station, target_s)` (`0x02460B30`, or `skip_radio_current_track_to_time` `0x04C02A60`).
   - Internally, `0x02460B30` computes `delta = target_s - cur_s`, adds `delta` to `f64 [station+0x3A8]` (`0x0243D2D0`), and on the station's next update `0x002196E0` -> `0x00807870` -> `0x00808300` re-enqueues the exact same track at `req+0x38 = target_s`! Works both **forward and backward**.

2. **Different song (`local_sound != remote_sound`, both remote hashes nonzero):**
   - Look up `sound_ptr = station_find_sound(station, remote.track_list_hash, &remote.track_sound_hash)` (`0x024607A0`).
     - Fallback if `NULL` (track list locked locally): optionally try `audio_meta_lookup_slot(remote.track_sound_hash, &slot, 0x0F)` (`0x05086440`).
   - Look up `list_ptr = audio_meta_lookup_typed(get_meta_mgr(2), remote.track_list_hash, 0x1C)` (`0x04DDB100(2)` -> `0x04E7E0F0`), or `audio_meta_lookup_slot(remote.track_list_hash, &slot, 0x1C)` (`0x05086440`).
   - If both `sound_ptr` and `list_ptr` are non-null:
     ```rust
     // Verified against 0x02460540, 0x02460C80, and 0x00808300:
     let mut req = [0u8; 0x50];
     track_req_ctor(req.as_mut_ptr());                              // 0x009B2EC0: zeroes +0x10..+0x4B, [req+0x08] = 1
     let clock_ptr = station_clock_lookup(*(station + 0x08));       // 0x051D3C40
     *(req + 0x00 as *mut f64) = if !clock_ptr.is_null() { *clock_ptr } else { 0.0 };
     *(req + 0x10 as *mut usize) = list_ptr as usize;               // type 0x1C
     *(req + 0x18 as *mut usize) = sound_ptr as usize;              // type 0x0F
     *(req + 0x38 as *mut f64)   = target_s.max(0.0);               // exact start offset in seconds!
     station_clear_queue(station);                                  // 0x024303A0 (mutex-locked)
     station_enqueue_track(station, req.as_ptr());                  // 0x0245E150 (mutex-locked)
     ```
   - Apply a **3.0 s debounce/cooldown** after forcing a track so audio streaming/buffering can transition `[trk+0x54]` to `4/5` before we re-check `local_sound` or `local_time_s` (prevents double-restarting a song while it buffers).

---

## 3. Protocol & Codebase Integration Spec

### 3.1 Existing Architecture (Audited)

- **Wire format (`crates/gottwoapples-coop-proto/src/lib.rs`):** `PKT_VEHICLE_STATE` (`VehicleState`) carries a trailing `ext: Vec<u8>` (up to `MAX_EXT = 900`) encoded as `[tag: u8][len: u16 LE][payload]` TLV records (`ext::records`, `ext::find`, `ext::merge`, `ext::keep_only`). Used tags: `1` (`TAG_ACTIONS`), `2` (`TAG_PED_LOOKS`), `3` (`TAG_VEH_LOOKS`), `4` (`TAG_PED_STATUS`), `5` (`TAG_VEH_STATUS`), `6` (`TAG_TRAFFIC`), `7` (`TAG_TRAFFIC_LINK`). Unknown tags are silently skipped by old clients.
- **Server pass-through (`server/src/lib.rs:679, 1338`):**
  - On `PKT_VEHICLE_STATE`, the server runs `ext::merge(&mut v.ext, &ext::without(ext::fit(&m.ext, MAX_EXT), ext::TAG_TRAFFIC_LINK))`. **An unmodified v2 server already relays any new tag `8` into the next `PKT_SNAPSHOT`!**
  - At the end of `tick()` (`server/src/lib.rs:1338`), the server runs `ext::keep_only(&mut v.ext, &[ext::TAG_VEH_STATUS])`, clearing non-status tags after one broadcast (just like `TAG_VEH_LOOKS`).
  - Therefore: sending `TAG_VEH_RADIO` **on change + every 2.5 s** works out-of-the-box on unmodified v2 servers, and adding `ext::TAG_VEH_RADIO` to `keep_only` in `server/src/lib.rs:1338` is a 1-line optional upgrade so late joiners get the radio state on their very first snapshot without waiting up to 2.5 s.
- **Client send/receive pipeline:**
  - Read in `src/hook.rs` (`read_coop_car_states` ~line 36625) -> `LocalCoopFrame` -> `src/coop.rs` (`send_car_states` ~line 1740) -> `CarBook` (`src/coop/cars.rs`, parallel to `looks_to_send` / `status_to_send`).
  - Receive in `CarBook::on_snapshot` (`src/coop/cars.rs:365-380`) -> `CarDraw` -> `CoopCarRender` -> `src/hook.rs` (`apply_coop_car_status` ~line 3595, main render loop ~line 36758) using `src/coop/sync.rs` (`CarApplied`, `CarPlan`, `plan_car`).
- **Passenger seat (`src/hook.rs:4905` `coop_try_enter_peer_car`, `crates/gottwoapples-coop-proto/src/seat.rs` `SeatKeeper`):**
  - The local player is warped into seat `1..=3` of a friend's `Role::Draw` copy car (`veh_handle`), keeping the friend as owner/driver (`Role::Draw` locally).
  - Because `g_Radio+0xF90` tracks `g_PlayerVehicle` (`0x0AB760C8`), which points to that copy car, mutating the copy car's radio emitter immediately drives the passenger's speakers and radio wheel HUD.

### 3.2 Protocol Addition: `ext::TAG_VEH_RADIO = 8` (`VehRadio`, 21 bytes)

Add to `crates/gottwoapples-coop-proto/src/lib.rs`:

```rust
pub const TAG_VEH_RADIO: u8 = 8;

/// Flags for VehRadio::flags.
pub const RADIO_ENABLED: u8   = 1 << 0; // car radio is powered on
pub const RADIO_HAS_TRACK: u8 = 1 << 1; // track_* fields are valid (music track playing)

/// 21-byte fixed header; decoder ignores trailing bytes for forward compatibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VehRadio {
    pub flags: u8,              // RADIO_ENABLED | RADIO_HAS_TRACK
    pub station_hash: u32,      // active station JOAAT hash (0 or 0x077E9145 when off)
    pub track_list_hash: u32,   // [[track+0x2F0]+0x08] (type 0x1C), 0 if !RADIO_HAS_TRACK
    pub track_sound_hash: u32,  // [[track+0x2F8]+0x08] (type 0x0F), 0 if !RADIO_HAS_TRACK
    pub track_time_ms: u32,     // (track_get_current_time * 1000.0) as u32
    pub sent_server_ms: u32,    // ServerClock ms when sampled (for latency compensation)
}
```

- **Wire size:** `3 + 21 = 24 bytes` inside `VehicleState.ext` (tiny compared to `MAX_EXT = 900`).
- **Backward compatibility:**
  - Old clients: `ext::records` skips unknown tag `8` cleanly.
  - New clients receiving from old clients: `ext::find(ext, TAG_VEH_RADIO)` returns `None` -> radio untouched.
  - Old servers: relayed immediately on every packet carrying `TAG_VEH_RADIO` (`server/src/lib.rs:679`).
  - Future fields: decoder accepts `buf.len() >= 21` and ignores extra trailing bytes.
- **No passenger->driver packet needed:** Verified in `0x00643DB0` (`0x00643DE2: mov dl, [rsi+0xFFF]`) that GTA VI does not allow passengers to change car radio stations. If a future feature ever adds passenger-side station requests, it can be a separate peer-action tag without touching `VehRadio`.

### 3.3 Sender Sampling & Send Rate (`src/hook.rs`, `src/coop/cars.rs`)

1. **Which cars send `VehRadio`:** Only cars we own (`Role::Control`) where `veh_has_radio_player(veh)` (`0x05123680`) is `true` and `sync_radio` config is enabled. (Skip if vehicle has no radio or is a traffic-only vehicle with no player inside, or only send for our driven/owned personal car — sending for any `Role::Control` car with a live emitter is cheap since we only emit on change + heartbeat.)
2. **How to sample (zero `scrThread`, ignores personal/phone radio):**
   - `em = veh_get_emitter_const(veh)` (`0x04FD45C0`). If `NULL`, emit `VehRadio { flags: 0, .. }` (off).
   - `enabled = *(em + 0x3D7) != 0` (optionally also check `vtbl[+0x68](em)` if needed, or read raw `[em+0x3D7]` so turning on is sent immediately even while retuning!).
   - `station_ptr = *(em + 0x1C0)`; `station_hash = if !station_ptr.is_null() && !(*(station_ptr+0x360)).is_null() { *(*(station_ptr+0x360) + 8) } else { *(em + 0x380) }`.
   - If `enabled && !station_ptr.is_null()`:
     - `trk = station_get_current_track(station_ptr)` (`0x05103000`).
     - If `!trk.is_null()`:
       - `list_ptr = *(trk + 0x2F0)`, `sound_ptr = *(trk + 0x2F8)`.
       - If both non-null, set `RADIO_HAS_TRACK`, read `track_list_hash = *(list_ptr + 8)`, `track_sound_hash = *(sound_ptr + 8)`, `track_time_ms = (track_get_current_time(trk).max(0.0) * 1000.0) as u32`, `sent_server_ms = server_clock_ms`.
3. **Send cadence (in `CarBook`, parallel to `looks_to_send`):**
   - **Immediate send** whenever any of `(enabled, station_hash, track_sound_hash, track_list_hash)` changes, OR when `track_time_ms` jumps by `> 1500 ms` from expected elapsed time (e.g., driver skipped track / script seek).
   - **Periodic heartbeat every `2500 ms`** while radio is ON (and every `5000 ms` while OFF), so newly arrived peers and unmodified v2 servers converge within 2.5 s.
   - Bandwidth: `< 10 B/s` steady state per car.

### 3.4 Receiver Apply Logic & Hysteresis (`src/coop/sync.rs`, `src/hook.rs`)

Add `RadioApply` state to `CarApplied` (in `src/coop/sync.rs`, pure testable logic parallel to `SirenApply`):

```rust
pub struct RadioApply {
    pub enabled: Option<bool>,
    pub station_hash: u32,
    pub last_track_sound: u32,
    pub last_track_force_ms: u32, // 3000 ms cooldown after station_enqueue_track
    pub last_seek_ms: u32,        // 4000 ms cooldown after _SKIP_RADIO_CURRENT_TRACK_TO_TIME
}
```

#### Step A: Per-Car Emitter Sync (Every `Role::Draw` Copy Car With Radio)
For each `Role::Draw` car with a received `VehRadio` and `veh_has_radio_player(veh) == true`:
1. **Only mutate the emitter on state/station edge (never every frame!)**:
   - Check if `(desired.enabled != local_enabled)` OR `(desired.enabled && desired.station_hash != 0 && desired.station_hash != local_station_hash)`.
   - Also allow a periodic re-verify every `2000 ms` in case the game's ambient system reset the emitter on spawn/respawn.
   - To apply:
     - `em = veh_get_emitter_mut(veh)` (`0x0183B510`).
     - `let mut ov = [0u8; 0x40]; radio_override_ctor(ov.as_mut_ptr());` (`0x014E4890`)
     - If `desired.enabled && desired.station_hash != 0 && desired.station_hash != 0x077E9145`:
       - `st = radio_mgr_find_station_by_hash(g_Radio, desired.station_hash)` (`0x009C9040`). If null, skip.
       - `*(ov + 0x00) = st;`
       - `*(ov + 0x20) = 0x0000_0001_0000_0001u64;` (state ON = 1)
     - Else (radio OFF):
       - `*(ov + 0x00) = 0;`
       - `*(ov + 0x20) = 0x0000_0002_0000_0002u64;` (state OFF = 2)
     - `*(ov + 0x28 as *mut i32) = 4;` (priority `4` = player wheel level)
     - `*(ov + 0x2C as *mut u32) = 0xFFFF_FFFF;` (user wildcard token)
     - `*(ov + 0x38) |= 0x40;` (`clear_existing = true` -> clears lower/old stack entries cleanly)
     - `radio_emitter_push_override(em, ov.as_ptr());` (`0x014E4FC0`)
   - **Why priority `4` + `clear_existing` is ideal:** It immediately overrides ambient spawn radio (priority `1`), updates `em+0x3DF = 1` for next-frame activation, and if the local player later takes over the driver seat (`Draw -> Control`), the player's own radio wheel (also priority `4` with `clear_existing = 1`) overrides it seamlessly with zero cleanup needed!

#### Step B: Per-Station Track & Position Sync (Global Station Conflict Resolution!)
**Critical architectural insight:** `audRadioStation` is a **singleton per station** in the local game! Every car tuned to Station X shares the same `audRadioStation*` track queue and clock.
Therefore, before applying track-force or seek for a station, run a **single station-authority pass per frame** across all active `Role::Draw` cars with `RADIO_ENABLED | RADIO_HAS_TRACK`:
1. **Never hijack a station the local player is actively driving with:** if the local player is the **driver** (`[g_Radio+0xFFF] != 0`) of a car tuned to `station_hash`, skip track/seek sync for `station_hash` (the local driver is authoritative for their own car!).
2. **Choose one winning `Role::Draw` car per `station_hash`:**
   - **Priority 1:** The `Role::Draw` copy car the local player is currently seated in as a passenger (`local_seat.veh_id == car.id`).
   - **Priority 2:** Otherwise, the **nearest** `Role::Draw` car within `35.0 m` tuned to `station_hash` (audible range). Ignore cars `> 35.0 m` away so distant friends don't stutter songs when you're not near them.
3. **Apply track & position to the winning `audRadioStation*` with hysteresis:**
   - Wait until the copy car's emitter has finished retuning (`[em+0x38C] != 3` and `[em+0x1C0] == station_ptr`).
   - Compute latency-compensated `target_s = remote.track_time_ms / 1000.0 + clamp(now_server_ms - remote.sent_server_ms, 0..=5000) / 1000.0`.
   - Read local `trk = station_get_current_track(station_ptr)`.
   - **Case 1 — Wrong song (`trk.is_null()` or `local_sound_hash != remote.track_sound_hash`):**
     - If `now_ms - last_track_force_ms >= 3000`:
       - Resolve `sound_ptr` (`0x024607A0`) and `list_ptr` (`0x04DDB100(2)` -> `0x04E7E0F0` type `0x1C`).
       - If both valid: call `station_clear_queue(station_ptr)` (`0x024303A0`) + `station_enqueue_track(station_ptr, &req)` (`0x0245E150`) with `req+0x38 = target_s`.
       - Record `last_track_force_ms = now_ms`, `last_seek_ms = now_ms`, `last_track_sound = remote.track_sound_hash`.
   - **Case 2 — Same song (`local_sound_hash == remote.track_sound_hash`):**
     - Read `local_s = track_get_current_time(trk)` (`0x051D3B90`) and `dur_s = track_get_duration(trk)` (`0x04FC4550`).
     - Guard near song end: if `dur_s > 0.0 && target_s >= dur_s - 2.0`, do not seek (let the song finish naturally).
     - **Hysteresis:** Only seek when `|local_s - target_s| > 2.0` AND `now_ms - last_seek_ms >= 4000` AND `now_ms - last_track_force_ms >= 3000`.
     - Call `station_skip_current_track_to_time(station_ptr, target_s.clamp(0.0, (dur_s - 0.5).max(0.0)))` (`0x02460B30`).
     - Record `last_seek_ms = now_ms`.

### 3.5 Touchpoints Summary (For the Implementer)

| File | Change |
|---|---|
| `crates/gottwoapples-coop-proto/src/lib.rs` | Add `ext::TAG_VEH_RADIO = 8`, `VehRadio` struct + `encode`/`decode` + roundtrip/truncation/ext-skip tests. |
| `server/src/lib.rs` | *(Optional 1-line improvement)* Add `ext::TAG_VEH_RADIO` to `ext::keep_only` at line 1338 so late joiners get radio on first snapshot. |
| `src/config.rs` | Add `pub sync_radio: bool` (default `true`) under `[coop]` (`sync_radio = true`). |
| `src/trainer.rs` | Add menu toggle `"Sync Car Radio"` bound to `coop.sync_radio` under the Co-op submenu. |
| `config/rvas.json` & `rvas.example.json` | Add the verified RVAs from `docs/research/radio/rvas-proposed.json` (and optional fields in `src/rvas.rs` so missing keys cleanly disable radio sync without crashing). |
| `src/coop/cars.rs` | Add `radio: Option<VehRadio>` to `Car` / `CarDraw`, plus `radio_to_send` change+heartbeat tracker (2.5 s ON / 5 s OFF). |
| `src/coop/sync.rs` | Add `RadioApply` + pure decision function (`plan_radio_emitter`, `pick_station_authority`, `plan_track_sync`) with hysteresis constants & unit tests. |
| `src/coop.rs` | Pass sampled local `VehRadio` through `LocalCoopFrame` -> `send_car_states`, and expose `CarDraw.radio` in `CoopCarRender`. |
| `src/hook.rs` | Sample local `Role::Control` cars in `read_coop_car_states`; apply emitter + station track sync in the co-op car render pass (gated on `cfg.coop.sync_radio`). |

---

## 4. Edge Cases

1. **Radio OFF (`enabled == false` or `station_hash == 0` / `0x077E9145` `"OFF"`):**
   - Sender sets `flags = 0`, `station_hash = 0` (or `0x077E9145`). Receiver pushes `state = 2` (OFF) at priority `4` with `clear_existing = true` — stops radio cleanly on the copy car without touching any station's track queue.
2. **Phone / Personal Radio (`g_Radio+0xFA0/+0xFA8`):**
   - `radio_mgr_update_player_veh` (`0x00AD8590`, lines 1732-1740 & 1823-1831) automatically turns OFF the local ped's personal radio when entering a vehicle with a radio.
   - Because our sender reads `veh_get_emitter_const(veh)` (`0x04FD45C0`) directly instead of `GET_PLAYER_RADIO_STATION_*` (`0x04FD4560`), a player listening to personal/phone radio on foot or in a radio-less vehicle never leaks that station onto a car.
3. **Entering & Leaving a Friend's Car:**
   - **Entering as passenger:** `0x00AD8590` sees `m_IsPlayerDriver == 0` (`+0xFFF`), so it does *not* overwrite the copy car with the passenger's last-driven station (`+0xF60`), and `0x04FD4560` immediately routes the copy car's emitter to the passenger's audio & radio wheel.
   - **Leaving as passenger:** `0x00AD8590` calls `0x02432610(em, prio=4, token=-1, 0)` on exit (`0x00AD8761..0x00AD8772`) if `vtbl[+0x58](em)` is false — which temporarily turns off the copy car's emitter locally! Our periodic re-verify (`2000 ms`) or immediate `on_exit` re-apply restores the copy car's synced radio if the friend is still playing it.
4. **Owner Change (`Draw <-> Control` handoff):**
   - Because we write copy cars at **priority `4`** with `source_token = 0xFFFFFFFF` (exact same level as the player's own radio controls), when a local player takes the wheel of a friend's car (`Draw -> Control`), the car starts on the friend's station and the new driver can immediately change stations or turn it off with the normal radio wheel — no stuck priority `8` script override!
   - If the implementer ever uses priority `8` script natives instead, they MUST call `radio_emitter_remove_state_override` (`0x057281E0`) AND remove `+0x290` on `Draw -> Control` handoff, or the new driver's wheel will be locked out.
5. **Cars Without a Radio (bicycles, some boats/planes/trailers) & Emergency Vehicles:**
   - `veh_has_radio_player(veh)` (`0x05123680`) reads `byte [settings + 0x0C]`:
     - `0` or `2`: **no radio** (bicycles, emergency vehicles without radio) -> skip sampling and applying.
     - `3`: radio enabled only when `byte [0x09E40E38] == 0` -> handled automatically by calling `0x05123680`!
     - Any other value (`1`, etc.): has radio.
6. **Multiple Friends Listening to Different Cars on the Same Station:**
   - Handled by §3.4 Step B (`pick_station_authority`): seated passenger car always wins; otherwise nearest audible friend car (`<= 35 m`); local driver always wins for their own station.
7. **DJ Talk / Commercials / Station Retuning / Missing Unlocked Track List:**
   - When `station_get_current_track` returns `NULL`, `RADIO_HAS_TRACK` is cleared -> receiver syncs station & power only, never clears the queue.
   - While `[em + 0x38C] == 3` (`IS_RADIO_RETUNING`), defer track-force/seek until retune finishes.
   - If `station_find_sound` (`0x024607A0`) returns `NULL`, skip track-forcing cleanly rather than crashing or silencing the station.
8. **Menu & Config Toggle (`[coop] sync_radio`):**
   - Default `true` in `config.rs`.
   - When toggled `false` mid-session: stop sending `TAG_VEH_RADIO` and stop applying incoming `VehRadio` (do not touch active stations). When toggled back `true`: clear `RadioApply` cache so the next snapshot immediately re-syncs.

---

## 5. Test Plan

### 5.1 Automated Unit Tests (Pure Rust, `cargo test --release --workspace`)
1. **`crates/gottwoapples-coop-proto`:**
   - `VehRadio` encode/decode roundtrip (all flags, zero hashes, max `u32` timestamps).
   - Decoder rejects `< 21` bytes (`None`) and accepts `> 21` bytes (forward-compatible trailing bytes).
   - `ext::records` + `ext::find` + `ext::merge` preserve `TAG_VEH_RADIO` alongside `TAG_VEH_STATUS` and `TAG_VEH_LOOKS`; unknown tag skipped cleanly.
2. **`src/coop/sync.rs`:**
   - `RadioApply` edge detection: unchanged station/state produces no emitter write; toggling OFF->ON or changing station produces exactly one write.
   - Hysteresis: drift `<= 2.0 s` produces no seek; drift `> 2.0 s` triggers seek once, then suppresses seeks for `4.0 s`; track mismatch triggers force once, then suppresses for `3.0 s`; near-end guard (`target_s >= dur_s - 2.0`) suppresses seek.
   - Station authority: local driver beats remote peer; seated passenger car beats closer non-seated friend car; friend car `> 35 m` away does not hijack local station.
3. **`src/coop/cars.rs`:**
   - Send scheduler emits immediately on station/on-off/track change or `> 1.5 s` time jump, and periodically every `2.5 s` ON / `5.0 s` OFF.

### 5.2 Live Two-Player In-Game Verification Checklist
1. **Shared car (driver + passenger):**
   - Player A enters car, turns radio ON, picks Station X. Player B enters A's copy car as passenger -> B hears Station X, sees Station X on the radio wheel, and hears the **same song within ~0.5–1.5 s** of A.
   - Player A cycles stations 3 times rapidly -> B follows each station change and lands on the same song without stuttering loops.
   - Player A turns radio OFF -> B's radio silences and radio wheel shows OFF.
   - Player B tries to change station as passenger -> follows GTA VI rule (no local override fighting the driver).
2. **Proximity (standing next to friend's car):**
   - Player B exits A's car and stands next to it while A changes station / turns radio off -> B hears the car's exterior radio mirror A (verify open question §1.5 #2).
3. **Owner handoff:**
   - Player A exits driver seat; Player B takes the driver seat (`Draw -> Control`) -> B can immediately switch stations with the normal radio wheel (proves priority `4` did not lock out the wheel).
4. **Edge cases:**
   - Personal/phone radio ON while on foot -> entering a car does not broadcast the personal station as the car's station.
   - Police cruiser / bicycle (`veh_has_radio_player == false`) -> no crash, no bogus packets.
   - Toggle `[coop] sync_radio = false` in trainer menu -> radio stops syncing immediately; toggle back `true` -> re-syncs within 2.5 s.
   - Mixed-version test: new client against unmodified v2 server + old client -> no disconnect, no parse error.
