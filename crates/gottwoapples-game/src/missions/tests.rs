use super::*;
use crate::mem::VehGuard;

const VALID_MASK: u32 = 0x8000_0000;
const BLIP_ELEM_SIZE: usize = 0x160;

/// Heap-backed fake `g_CBlipPool` mirroring the verified 1.0.2.1 `CBlip` layout
/// (`docs/research/mp2/s3-missions-blips.md` §1.1–§1.2).
struct FakeBlipPool {
    storage: Vec<u8>,
    flags: Vec<u32>,
    max_count: usize,
    /// Per-slot backing arrays pointed to by `CBlip + 0x48` (`applied_hashes.data`).
    applied_bufs: Vec<Box<[u32; 16]>>,
    /// Per-slot optional sprite override objects (`[vtable, sprite_hash]`).
    sprite_bufs: Vec<Box<[u32; 4]>>,
    /// Per-slot attached entity pointer (returned by fake `resolve_target_entity`).
    attached_entities: Vec<u64>,
    /// Per-slot world coordinates (returned by fake `read_blip_world_pos`).
    world_positions: Vec<Option<[f32; 3]>>,
}

impl FakeBlipPool {
    fn new(max_count: usize) -> Self {
        let mut applied_bufs = Vec::with_capacity(max_count);
        let mut sprite_bufs = Vec::with_capacity(max_count);
        for _ in 0..max_count {
            applied_bufs.push(Box::new([0u32; 16]));
            sprite_bufs.push(Box::new([0u32; 4]));
        }
        Self {
            storage: vec![0u8; max_count * BLIP_ELEM_SIZE],
            flags: vec![0u32; max_count],
            max_count,
            applied_bufs,
            sprite_bufs,
            attached_entities: vec![0; max_count],
            world_positions: vec![None; max_count],
        }
    }

    fn slab(&self) -> PoolSlab {
        PoolSlab::from_raw(
            self.storage.as_ptr() as usize,
            self.storage.as_ptr() as usize,
            BLIP_ELEM_SIZE,
            self.max_count,
            self.flags.as_ptr() as usize,
            VALID_MASK,
        )
        .expect("valid fake CBlip pool slab")
    }

    fn cblip_ptr(&self, slot: usize) -> u64 {
        (self.storage.as_ptr() as usize + slot * BLIP_ELEM_SIZE) as u64
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_blip(
        &mut self,
        slot: usize,
        gen7: u8,
        primary_style_hash: u32,
        priority_type_hash: u32,
        sprite_hash: u32,
        attached_entity: u64,
        world_pos: Option<[f32; 3]>,
        initial_modifiers: &[u32],
    ) -> u32 {
        assert!(slot < self.max_count);
        let handle = encode_blip_handle(slot, gen7);
        let base = slot * BLIP_ELEM_SIZE;
        self.storage[base..base + BLIP_ELEM_SIZE].fill(0);

        // Populate applied_hashes buffer: index 0 is primary_style_hash, followed by modifiers.
        let buf = &mut self.applied_bufs[slot];
        buf.fill(0);
        let mut count = 0usize;
        if primary_style_hash != 0 {
            buf[count] = primary_style_hash;
            count += 1;
        }
        for &m in initial_modifiers {
            if count < buf.len() {
                buf[count] = m;
                count += 1;
            }
        }
        let cap = buf.len() as u32;
        let data_ptr = buf.as_ptr() as u64;
        self.write_u32(base + OFF_CBLIP_APPLIED_HASHES_CAP, cap);
        self.write_u32(base + OFF_CBLIP_APPLIED_HASHES_COUNT, count as u32);
        self.write_u64(base + OFF_CBLIP_APPLIED_HASHES_DATA, data_ptr);

        self.write_u32(base + OFF_CBLIP_PRIMARY_STYLE_HASH, primary_style_hash);
        // Use a synthetic non-null target pointer (`USER_MIN_ADDR + slot * 0x100 + 0x10`)
        // so `target_ptr >= USER_MIN_ADDR` when an entity or coords target exists.
        let target_ptr = if attached_entity != 0 || world_pos.is_some() {
            (USER_MIN_ADDR + 0x1000 + slot * 0x100) as u64
        } else {
            0
        };
        self.write_u64(base + OFF_CBLIP_TARGET, target_ptr);
        self.write_u32(base + OFF_CBLIP_PRIORITY_TYPE_HASH, priority_type_hash);
        self.write_u16(base + OFF_CBLIP_VISUAL_FLAGS, 0x0015);
        self.storage[base + OFF_CBLIP_PRIORITY_RANK] = 7;
        self.storage[base + OFF_CBLIP_LAYER_INDEX] = 2;

        if sprite_hash != 0 {
            let sbuf = &mut self.sprite_bufs[slot];
            sbuf[0] = 0x1111_2222;
            sbuf[1] = 0x0000_0001;
            sbuf[2] = sprite_hash; // offset +0x08 (`OFF_SPRITE_OVERRIDE_HASH`)
            let sptr = sbuf.as_ptr() as u64;
            self.write_u64(base + OFF_CBLIP_SPRITE_OVERRIDE, sptr);
        }

        self.write_u32(base + OFF_CBLIP_HANDLE, handle);
        self.write_u32(base + OFF_CBLIP_POOL_INDEX, slot as u32);
        self.storage[base + OFF_CBLIP_PENDING_DELETE] = 0;
        self.storage[base + OFF_CBLIP_IS_INITIALIZED] = 1;

        self.attached_entities[slot] = attached_entity;
        self.world_positions[slot] = world_pos;
        self.flags[slot] = VALID_MASK | pack_blip_gen(gen7);
        handle
    }

    fn destroy_slot(&mut self, slot: usize) {
        self.flags[slot] = 0;
        self.attached_entities[slot] = 0;
        self.world_positions[slot] = None;
    }

    fn set_pending_delete(&mut self, slot: usize, pending: bool) {
        self.storage[slot * BLIP_ELEM_SIZE + OFF_CBLIP_PENDING_DELETE] = u8::from(pending);
    }

    fn applied_count(&self, slot: usize) -> usize {
        let off = slot * BLIP_ELEM_SIZE + OFF_CBLIP_APPLIED_HASHES_COUNT;
        u32::from_le_bytes(self.storage[off..off + 4].try_into().unwrap()) as usize
    }

    fn has_modifier(&self, slot: usize, mod_hash: u32) -> bool {
        let n = self.applied_count(slot).min(self.applied_bufs[slot].len());
        self.applied_bufs[slot][..n].contains(&mod_hash)
    }

    fn add_modifier_by_handle(&mut self, handle: u32, mod_hash: u32) -> bool {
        assert_ne!(mod_hash, 0, "mod_hash must never be 0");
        if !slab_is_blip_handle_live(&self.slab(), handle) {
            return false;
        }
        let (slot, _) = decode_blip_handle(handle);
        let n = self.applied_count(slot);
        let buf = &mut self.applied_bufs[slot];
        if buf[..n.min(buf.len())].contains(&mod_hash) {
            return true;
        }
        if n >= buf.len() {
            return false;
        }
        buf[n] = mod_hash;
        self.write_u32(
            slot * BLIP_ELEM_SIZE + OFF_CBLIP_APPLIED_HASHES_COUNT,
            (n + 1) as u32,
        );
        true
    }

    fn remove_modifier_by_handle(&mut self, handle: u32, mod_hash: u32) -> bool {
        assert_ne!(
            mod_hash, 0,
            "BLIP_REMOVE_MODIFIER must NEVER be called with mod_hash == 0"
        );
        if !slab_is_blip_handle_live(&self.slab(), handle) {
            return false;
        }
        let (slot, _) = decode_blip_handle(handle);
        let n = self.applied_count(slot).min(self.applied_bufs[slot].len());
        let buf = &mut self.applied_bufs[slot];
        let Some(pos) = buf[..n].iter().position(|&h| h == mod_hash) else {
            return false;
        };
        for i in pos..n - 1 {
            buf[i] = buf[i + 1];
        }
        buf[n - 1] = 0;
        self.write_u32(
            slot * BLIP_ELEM_SIZE + OFF_CBLIP_APPLIED_HASHES_COUNT,
            (n - 1) as u32,
        );
        true
    }

    fn write_u16(&mut self, off: usize, v: u16) {
        self.storage[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }

    fn write_u32(&mut self, off: usize, v: u32) {
        self.storage[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn write_u64(&mut self, off: usize, v: u64) {
        self.storage[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BackendCall {
    WriteAutosave(u8),
    SetActivityType(u8, bool),
    SetInstanceEnabled(u32, bool),
    SetSuppressAmbient(bool),
    SetMissionFlag(bool),
    BlockPlayerFlags(u32),
    UnlockPlayerFlags(u32),
    SetAllScriptAreasDisabled(bool),
    BlipAddMod(u32, u32),
    BlipRemMod(u32, u32),
}

struct FakeMissionBackend {
    pool: FakeBlipPool,
    on_mission_flag: u8,
    active_mission_hash: u32,
    autosave_blocked: u8,
    activity_type_bits: u32,
    script_instances: Vec<ScriptInstanceSlot>,
    suppress_ambient: u8,
    player_activity_flags: u32,
    all_script_areas_disabled: u8,
    local_player_ped: u64,
    waypoint_blip_ptr: u64,
    player_pins: Vec<[f32; 3]>,
    categories: HashMap<u32, u32>,
    script_owners: HashMap<u32, u32>,
    calls: Vec<BackendCall>,
}

impl FakeMissionBackend {
    fn new(pool_size: usize) -> Self {
        Self {
            pool: FakeBlipPool::new(pool_size),
            on_mission_flag: 0,
            active_mission_hash: 0,
            autosave_blocked: 0,
            activity_type_bits: ACTIVITY_TYPE_TOGGLEABLE_MASK,
            script_instances: Vec::new(),
            suppress_ambient: 0,
            player_activity_flags: 0,
            all_script_areas_disabled: 0,
            local_player_ped: 0x0000_0200_0000_1000,
            waypoint_blip_ptr: 0,
            player_pins: Vec::new(),
            categories: HashMap::new(),
            script_owners: HashMap::new(),
            calls: Vec::new(),
        }
    }

    fn target_to_slot(&self, target_ptr: u64) -> Option<usize> {
        let base = (USER_MIN_ADDR + 0x1000) as u64;
        if target_ptr < base {
            return None;
        }
        let delta = (target_ptr - base) as usize;
        if delta % 0x100 != 0 {
            return None;
        }
        let slot = delta / 0x100;
        (slot < self.pool.max_count).then_some(slot)
    }
}

impl MissionBackend for FakeMissionBackend {
    fn read_on_mission_flag(&self) -> Option<u8> {
        Some(self.on_mission_flag)
    }

    fn get_active_mission_hash(&self, _gt: &GameThread) -> u32 {
        self.active_mission_hash
    }

    fn read_autosave_blocked(&self) -> Option<u8> {
        Some(self.autosave_blocked)
    }

    fn write_autosave_blocked(&mut self, blocked: u8) -> bool {
        self.autosave_blocked = blocked;
        self.calls.push(BackendCall::WriteAutosave(blocked));
        true
    }

    fn read_activity_type_bits(&self, _gt: &GameThread) -> Option<u32> {
        Some(self.activity_type_bits)
    }

    fn set_activity_type_enabled(&mut self, _gt: &GameThread, activity_type: u8, enabled: bool) {
        assert!(
            (2..=12).contains(&activity_type)
                && (ACTIVITY_TYPE_TOGGLEABLE_MASK & (1u32 << activity_type)) != 0,
            "activity_type {activity_type} outside verified mask 0x1EFC"
        );
        if enabled {
            self.activity_type_bits |= 1u32 << activity_type;
        } else {
            self.activity_type_bits &= !(1u32 << activity_type);
        }
        self.calls
            .push(BackendCall::SetActivityType(activity_type, enabled));
    }

    fn collect_enabled_script_instances(&self, out: &mut Vec<ScriptInstanceSlot>) {
        out.clear();
        for &inst in &self.script_instances {
            if inst.enabled != 0 {
                out.push(inst);
            }
        }
    }

    fn set_instance_enabled(&mut self, _gt: &GameThread, inst_handle: u32, enabled: bool) {
        for inst in &mut self.script_instances {
            if inst.handle == inst_handle {
                inst.enabled = u8::from(enabled);
            }
        }
        self.calls
            .push(BackendCall::SetInstanceEnabled(inst_handle, enabled));
    }

    fn read_suppress_ambient_events(&self) -> Option<u8> {
        Some(self.suppress_ambient)
    }

    fn set_suppress_ambient_events(&mut self, _gt: &GameThread, suppress: bool) {
        self.suppress_ambient = u8::from(suppress);
        self.calls.push(BackendCall::SetSuppressAmbient(suppress));
    }

    fn set_mission_flag(&mut self, _gt: &GameThread, on_mission: bool) {
        self.on_mission_flag = u8::from(on_mission);
        self.calls.push(BackendCall::SetMissionFlag(on_mission));
    }

    fn read_player_activity_flags(&self) -> Option<u32> {
        Some(self.player_activity_flags)
    }

    fn block_player_activity_flags(&mut self, _gt: &GameThread, mask: u32) {
        self.player_activity_flags |= mask;
        self.calls.push(BackendCall::BlockPlayerFlags(mask));
    }

    fn unlock_player_activity_flags(&mut self, _gt: &GameThread, mask: u32) {
        self.player_activity_flags &= !mask;
        self.calls.push(BackendCall::UnlockPlayerFlags(mask));
    }

    fn read_all_script_areas_disabled(&self) -> Option<u8> {
        Some(self.all_script_areas_disabled)
    }

    fn set_all_script_areas_disabled(&mut self, _gt: &GameThread, disabled: bool) {
        self.all_script_areas_disabled = u8::from(disabled);
        self.calls
            .push(BackendCall::SetAllScriptAreasDisabled(disabled));
    }

    fn revalidate_blip_slab(&mut self) -> Option<PoolSlab> {
        Some(self.pool.slab())
    }

    fn read_local_player_ped(&self) -> u64 {
        self.local_player_ped
    }

    fn read_waypoint_blip_ptr(&self) -> u64 {
        self.waypoint_blip_ptr
    }

    fn read_player_pin_positions(&self, out: &mut Vec<[f32; 3]>) {
        out.clear();
        out.extend_from_slice(&self.player_pins);
    }

    fn snapshot_category_map(&self, out: &mut HashMap<u32, u32, FxBuildHasher>) {
        out.clear();
        for (&h, &cat) in &self.categories {
            out.insert(h, cat);
        }
    }

    fn snapshot_script_blip_owners(&self, out: &mut HashMap<u32, u32, FxBuildHasher>) {
        out.clear();
        for (&h, &owner) in &self.script_owners {
            out.insert(h, owner);
        }
    }

    fn resolve_target_entity(&self, _gt: &GameThread, target_ptr: u64) -> u64 {
        self.target_to_slot(target_ptr)
            .map(|s| self.pool.attached_entities[s])
            .unwrap_or(0)
    }

    fn read_blip_world_pos(
        &self,
        _gt: &GameThread,
        target_ptr: u64,
        _attached_entity: u64,
        _query_non_entity_vtable: bool,
    ) -> Option<[f32; 3]> {
        self.target_to_slot(target_ptr)
            .and_then(|s| self.pool.world_positions[s])
    }

    fn is_blip_handle_live(&self, _gt: &GameThread, handle: u32) -> bool {
        slab_is_blip_handle_live(&self.pool.slab(), handle)
    }

    fn blip_add_modifier(&mut self, _gt: &GameThread, handle: u32, mod_hash: u32) -> bool {
        self.calls.push(BackendCall::BlipAddMod(handle, mod_hash));
        self.pool.add_modifier_by_handle(handle, mod_hash)
    }

    fn blip_remove_modifier(&mut self, _gt: &GameThread, handle: u32, mod_hash: u32) -> bool {
        self.calls.push(BackendCall::BlipRemMod(handle, mod_hash));
        self.pool.remove_modifier_by_handle(handle, mod_hash)
    }
}

fn fake_gt() -> GameThread {
    // SAFETY: unit tests execute against `FakeMissionBackend` (no real engine calls).
    unsafe { GameThread::assert_current_thread() }
}

#[test]
fn pre_join_guard_blocks_active_mission_and_respects_baseline() {
    let gt = fake_gt();
    let backend = FakeMissionBackend::new(16);
    let mut lock = MissionLock::with_backend(backend, MissionLockConfig::default());

    // Freeroam: allowed.
    assert_eq!(lock.can_join(&gt), Ok(()));

    // Engine g_bOnMission == 1: blocked.
    lock.backend_mut().on_mission_flag = 1;
    assert_eq!(lock.can_join(&gt), Err(ERR_MISSION_ACTIVE));
    lock.backend_mut().on_mission_flag = 0;

    // Active mission hash without baseline: blocked.
    lock.backend_mut().active_mission_hash = 0xDEAD_BEEF;
    assert_eq!(lock.can_join(&gt), Err(ERR_MISSION_ACTIVE));

    // Capture freeroam completed-intro baseline hash: same hash is allowed,
    // any DIFFERENT non-zero mission hash is blocked.
    assert_eq!(lock.capture_mission_baseline(&gt), 0xDEAD_BEEF);
    assert_eq!(lock.can_join(&gt), Ok(()));

    lock.backend_mut().active_mission_hash = 0xCAFE_BABE;
    assert_eq!(lock.can_join(&gt), Err(ERR_MISSION_ACTIVE));
}

#[test]
fn blip_classification_keep_and_hide_rules() {
    let local_ped = 0x0000_0200_0000_5000u64;
    let wp_ptr = 0x0000_0200_0000_9999u64;
    let pins = [[500.0f32, -250.0, 12.0]];
    let ctx = BlipClassificationContext {
        local_player_ped: local_ped,
        waypoint_blip_ptr: wp_ptr,
        player_pin_positions: &pins,
    };

    let mut cfg = MissionLockConfig::default();
    assert!(cfg.hide_all_non_player_blips, "default policy must be true");
    cfg.keep_categories = vec![4]; // e.g. shops/services mapped by T1
    cfg.hide_categories = vec![1, 2];
    cfg.hide_priority_hashes = vec![0xAAAA_0001];
    cfg.hide_script_hashes = vec![0xBBBB_0002];

    let base_in = BlipClassificationInput {
        handle: encode_blip_handle(1, 1),
        cblip_ptr: 0x0000_0200_0000_1111,
        primary_style_hash: 0x1234_5678,
        priority_type_hash: 0,
        category_id: None,
        owner_script_hash: 0,
        attached_entity: 0,
        world_pos: None,
    };

    // 1. Exempt callback (co-op peer) ALWAYS kept.
    assert_eq!(
        classify_blip(&base_in, &ctx, &cfg, true),
        BlipDecision::Keep(BlipKeepReason::ExemptCallback)
    );

    // 2. Local player's own blip ALWAYS kept.
    let player_blip = BlipClassificationInput {
        attached_entity: local_ped,
        ..base_in
    };
    assert_eq!(
        classify_blip(&player_blip, &ctx, &cfg, false),
        BlipDecision::Keep(BlipKeepReason::LocalPlayer)
    );

    // 3a. Waypoint style hash ALWAYS kept.
    let wp_style = BlipClassificationInput {
        primary_style_hash: BLIP_STYLE_WAYPOINT,
        ..base_in
    };
    assert_eq!(
        classify_blip(&wp_style, &ctx, &cfg, false),
        BlipDecision::Keep(BlipKeepReason::WaypointOrPin)
    );

    // 3b. Waypoint CBlip* pointer ALWAYS kept.
    let wp_by_ptr = BlipClassificationInput {
        cblip_ptr: wp_ptr,
        ..base_in
    };
    assert_eq!(
        classify_blip(&wp_by_ptr, &ctx, &cfg, false),
        BlipDecision::Keep(BlipKeepReason::WaypointOrPin)
    );

    // 3c. Player pin coordinate match within 1.0 m kept; > 1.0 m NOT kept.
    let near_pin = BlipClassificationInput {
        world_pos: Some([500.5, -249.5, 40.0]), // dx^2+dy^2 = 0.5 <= 1.0
        ..base_in
    };
    assert_eq!(
        classify_blip(&near_pin, &ctx, &cfg, false),
        BlipDecision::Keep(BlipKeepReason::WaypointOrPin)
    );
    let far_pin = BlipClassificationInput {
        world_pos: Some([502.0, -250.0, 12.0]),
        ..base_in
    };
    assert_eq!(
        classify_blip(&far_pin, &ctx, &cfg, false),
        BlipDecision::Hide(BlipHideReason::NonPlayerPolicy)
    );

    // 4. Shop/service category kept unless owned by a hidden mission script.
    let shop = BlipClassificationInput {
        category_id: Some(4),
        ..base_in
    };
    assert_eq!(
        classify_blip(&shop, &ctx, &cfg, false),
        BlipDecision::Keep(BlipKeepReason::KeepCategory(4))
    );
    let shop_owned_by_mission = BlipClassificationInput {
        category_id: Some(4),
        owner_script_hash: 0xBBBB_0002,
        ..base_in
    };
    assert_eq!(
        classify_blip(&shop_owned_by_mission, &ctx, &cfg, false),
        BlipDecision::Hide(BlipHideReason::HideScriptHash(0xBBBB_0002))
    );

    // 5. Targeted mode (`hide_all_non_player_blips = false`).
    cfg.hide_all_non_player_blips = false;
    assert_eq!(
        classify_blip(&base_in, &ctx, &cfg, false),
        BlipDecision::Keep(BlipKeepReason::NotMissionOrActivity)
    );
    assert_eq!(
        classify_blip(
            &BlipClassificationInput {
                category_id: Some(1),
                ..base_in
            },
            &ctx,
            &cfg,
            false
        ),
        BlipDecision::Hide(BlipHideReason::HideCategory(1))
    );
    assert_eq!(
        classify_blip(
            &BlipClassificationInput {
                primary_style_hash: BLIP_STYLE_OBJECTIVE,
                ..base_in
            },
            &ctx,
            &cfg,
            false
        ),
        BlipDecision::Hide(BlipHideReason::HideStyleHash(BLIP_STYLE_OBJECTIVE))
    );
    assert_eq!(
        classify_blip(
            &BlipClassificationInput {
                priority_type_hash: 0xAAAA_0001,
                ..base_in
            },
            &ctx,
            &cfg,
            false
        ),
        BlipDecision::Hide(BlipHideReason::HidePriorityHash(0xAAAA_0001))
    );
}

#[test]
fn exact_restore_preserves_pre_existing_hidden_blips() {
    let _veh = VehGuard::install().expect("install VEH");
    let gt = fake_gt();
    let mut backend = FakeMissionBackend::new(32);
    let local_ped = backend.local_player_ped;

    // Slot 0: visible mission blip -> MUST be hidden on enter, restored on leave.
    let h_mission = backend
        .pool
        .spawn_blip(0, 1, BLIP_STYLE_OBJECTIVE, 0, 0, 0, None, &[]);
    // Slot 1: mission blip ALREADY hidden by game -> MUST be skipped on enter & STAY hidden on leave!
    let h_game_hidden = backend.pool.spawn_blip(
        1,
        2,
        BLIP_STYLE_OBJECTIVE,
        0,
        0,
        0,
        None,
        &[BLIP_MODIFIER_HIDDEN],
    );
    // Slot 2: exempt peer blip -> MUST NOT be touched.
    let h_peer = backend
        .pool
        .spawn_blip(2, 3, BLIP_STYLE_COOP_PLAYER, 0, 0, 0, None, &[]);
    // Slot 3: local player blip -> MUST NOT be touched.
    let h_local = backend
        .pool
        .spawn_blip(3, 4, 0x1111_1111, 0, 0, local_ped, None, &[]);
    // Slot 4: waypoint blip (matched by BOTH style and waypoint_blip_ptr) -> MUST NOT be touched.
    let h_wp = backend
        .pool
        .spawn_blip(4, 5, BLIP_STYLE_WAYPOINT, 0, 0, 0, None, &[]);
    backend.waypoint_blip_ptr = backend.pool.cblip_ptr(4);
    // Slot 5: pending_delete blip -> ignored completely.
    let _h_del = backend
        .pool
        .spawn_blip(5, 6, BLIP_STYLE_OBJECTIVE, 0, 0, 0, None, &[]);
    backend.pool.set_pending_delete(5, true);

    let mut lock = MissionLock::with_backend(backend, MissionLockConfig::default());
    lock.set_exempt_callback(move |h| h == h_peer);

    let t0 = Instant::now();
    lock.enter_at(&gt, t0);

    assert!(lock.is_active());
    assert!(lock.is_handle_hidden_by_mp(h_mission));
    assert!(!lock.is_handle_hidden_by_mp(h_game_hidden));
    assert!(!lock.is_handle_hidden_by_mp(h_peer));
    assert!(!lock.is_handle_hidden_by_mp(h_local));
    assert!(!lock.is_handle_hidden_by_mp(h_wp));

    assert!(lock.backend().pool.has_modifier(0, BLIP_MODIFIER_HIDDEN));
    assert!(lock.backend().pool.has_modifier(1, BLIP_MODIFIER_HIDDEN));
    assert!(!lock.backend().pool.has_modifier(2, BLIP_MODIFIER_HIDDEN));
    assert!(!lock.backend().pool.has_modifier(3, BLIP_MODIFIER_HIDDEN));
    assert!(!lock.backend().pool.has_modifier(4, BLIP_MODIFIER_HIDDEN));

    let c1 = lock.counters();
    assert_eq!(c1.hidden, 1);
    assert_eq!(c1.restored, 0);
    assert_eq!(c1.skipped, 4); // game_hidden + peer + local + wp
    assert_eq!(c1.skipped_already_hidden, 1);
    assert_eq!(c1.currently_hidden, 1);

    // Leave MP -> ONLY slot 0 has BLIP_MODIFIER_HIDDEN removed; slot 1 stays hidden!
    lock.leave(&gt);
    assert!(!lock.is_active());
    assert!(!lock.backend().pool.has_modifier(0, BLIP_MODIFIER_HIDDEN));
    assert!(
        lock.backend().pool.has_modifier(1, BLIP_MODIFIER_HIDDEN),
        "blip hidden by game before enter MUST stay hidden after leave"
    );
    assert!(!lock.backend().pool.has_modifier(2, BLIP_MODIFIER_HIDDEN));

    let c2 = lock.counters();
    assert_eq!(c2.restored, 1);
    assert_eq!(c2.currently_hidden, 0);
    // Verify BLIP_REMOVE_MODIFIER was ONLY ever called on h_mission.
    let rem_calls: Vec<(u32, u32)> = lock
        .backend()
        .calls
        .iter()
        .filter_map(|c| match *c {
            BackendCall::BlipRemMod(h, m) => Some((h, m)),
            _ => None,
        })
        .collect();
    assert_eq!(rem_calls, vec![(h_mission, BLIP_MODIFIER_HIDDEN)]);
}

#[test]
fn generation_recycling_prunes_stale_handles_and_protects_new_blips() {
    let _veh = VehGuard::install().expect("install VEH");
    let gt = fake_gt();
    let mut backend = FakeMissionBackend::new(32);

    // Slot 4 (gen 3): mission blip.
    let h_slot4_g3 = backend
        .pool
        .spawn_blip(4, 3, BLIP_STYLE_OBJECTIVE, 0, 0, 0, None, &[]);
    // Slot 7 (gen 1): mission blip (will be recycled right before leave, without an intervening sweep).
    let h_slot7_g1 = backend
        .pool
        .spawn_blip(7, 1, BLIP_STYLE_OBJECTIVE, 0, 0, 0, None, &[]);
    // Slot 9 (gen 5): mission blip whose modifier will be stripped externally mid-MP.
    let h_slot9_g5 = backend
        .pool
        .spawn_blip(9, 5, BLIP_STYLE_OBJECTIVE, 0, 0, 0, None, &[]);

    let mut cfg = MissionLockConfig::default();
    cfg.sweep_interval = Duration::from_millis(300);
    cfg.slots_per_frame = 32;

    let mut lock = MissionLock::with_backend(backend, cfg);
    let t0 = Instant::now();
    lock.enter_at(&gt, t0);
    assert_eq!(lock.hidden_handles_len(), 3);

    // 1. Slot 4 is destroyed and immediately recycled at gen 4 with BLIP_MODIFIER_HIDDEN
    // already applied by the game!
    lock.backend_mut().pool.destroy_slot(4);
    let h_slot4_g4 = lock.backend_mut().pool.spawn_blip(
        4,
        4,
        BLIP_STYLE_OBJECTIVE,
        0,
        0,
        0,
        None,
        &[BLIP_MODIFIER_HIDDEN],
    );

    // 2. A game script strips BLIP_MODIFIER_HIDDEN from slot 9 mid-MP.
    assert!(
        lock.backend_mut()
            .pool
            .remove_modifier_by_handle(h_slot9_g5, BLIP_MODIFIER_HIDDEN)
    );
    assert!(!lock.backend().pool.has_modifier(9, BLIP_MODIFIER_HIDDEN));

    // Run sweep at t0 + 300 ms.
    let mut budget = FrameBudget::start_frame();
    lock.tick_with_budget(&gt, t0 + Duration::from_millis(300), &mut budget);

    // Stale (4, gen 3) was pruned; new (4, gen 4) was NOT tracked because game hid it.
    assert!(!lock.is_handle_hidden_by_mp(h_slot4_g3));
    assert!(!lock.is_handle_hidden_by_mp(h_slot4_g4));
    assert_eq!(lock.counters().pruned, 1);

    // Slot 9 was re-hidden and remains tracked.
    assert!(lock.backend().pool.has_modifier(9, BLIP_MODIFIER_HIDDEN));
    assert!(lock.is_handle_hidden_by_mp(h_slot9_g5));
    assert_eq!(lock.counters().rehidden, 1);

    // 3. Now recycle slot 7 (gen 1 -> gen 2, game-hidden) WITHOUT running a sweep before leave!
    lock.backend_mut().pool.destroy_slot(7);
    let _h_slot7_g2 = lock.backend_mut().pool.spawn_blip(
        7,
        2,
        BLIP_STYLE_OBJECTIVE,
        0,
        0,
        0,
        None,
        &[BLIP_MODIFIER_HIDDEN],
    );

    // Leave MP:
    // - slot 4 (gen 4) stays game-hidden;
    // - slot 7 (gen 2) MUST NOT be unhidden because tracked handle was (7, gen 1);
    // - slot 9 (gen 5) IS restored!
    lock.leave(&gt);
    assert!(lock.backend().pool.has_modifier(4, BLIP_MODIFIER_HIDDEN));
    assert!(
        lock.backend().pool.has_modifier(7, BLIP_MODIFIER_HIDDEN),
        "recycled slot with newer gen must NOT be touched on leave"
    );
    assert!(!lock.backend().pool.has_modifier(9, BLIP_MODIFIER_HIDDEN));
    assert_eq!(lock.counters().restored, 1);
    assert_eq!(lock.counters().pruned, 2); // slot 4 on sweep + slot 7 on leave
    assert!(lock.is_handle_hidden_by_mp(h_slot7_g1) == false);
}

#[test]
fn lifecycle_idempotency_double_enter_double_leave_and_leave_without_enter() {
    let _veh = VehGuard::install().expect("install VEH");
    let gt = fake_gt();
    let mut backend = FakeMissionBackend::new(16);
    backend.autosave_blocked = 0;
    backend.suppress_ambient = 0;
    backend.activity_type_bits = 0x0000_0054; // bits 2, 4, 6
    backend
        .pool
        .spawn_blip(1, 1, BLIP_STYLE_OBJECTIVE, 0, 0, 0, None, &[]);

    let mut lock = MissionLock::with_backend(backend, MissionLockConfig { block_autosave: true, ..MissionLockConfig::default() });

    // 1. leave() before enter() -> complete no-op.
    lock.leave(&gt);
    assert!(!lock.is_active());
    assert!(lock.backend().calls.is_empty());

    // 2. enter() followed by double enter() -> second enter is a no-op and does NOT
    // overwrite saved pre-MP state (autosave=0, suppress_ambient=0, bits=0x54).
    let t0 = Instant::now();
    lock.enter_at(&gt, t0);
    let calls_after_first_enter = lock.backend().calls.len();
    assert_eq!(lock.backend().autosave_blocked, 1);
    assert_eq!(lock.backend().suppress_ambient, 1);
    assert_eq!(lock.backend().activity_type_bits, 0);

    lock.enter_at(&gt, t0 + Duration::from_millis(50));
    assert_eq!(lock.backend().calls.len(), calls_after_first_enter);

    // 3. leave() restores exact original pre-MP values.
    lock.leave(&gt);
    assert!(!lock.is_active());
    assert_eq!(lock.backend().autosave_blocked, 0);
    assert_eq!(lock.backend().suppress_ambient, 0);
    assert_eq!(lock.backend().activity_type_bits, 0x0000_0054);
    assert!(!lock.backend().pool.has_modifier(1, BLIP_MODIFIER_HIDDEN));

    // 4. Double leave() -> complete no-op.
    let calls_after_first_leave = lock.backend().calls.len();
    let counters_after_first_leave = lock.counters();
    lock.leave(&gt);
    assert_eq!(lock.backend().calls.len(), calls_after_first_leave);
    assert_eq!(lock.counters(), counters_after_first_leave);
}

#[test]
fn incremental_sweep_slicing_and_frame_budget() {
    let _veh = VehGuard::install().expect("install VEH");
    let gt = fake_gt();
    let backend = FakeMissionBackend::new(256);

    let mut cfg = MissionLockConfig::default();
    cfg.block_autosave = true;
    cfg.sweep_interval = Duration::from_millis(300);
    cfg.slots_per_frame = 64;
    cfg.max_hide_ops_per_frame = 16;

    let mut lock = MissionLock::with_backend(backend, cfg);
    let t0 = Instant::now();
    lock.enter_at(&gt, t0);
    assert_eq!(lock.counters().sweeps_completed, 1);

    // Spawn 4 new mission blips spread across the 4 64-slot slices.
    let h10 = lock
        .backend_mut()
        .pool
        .spawn_blip(10, 1, BLIP_STYLE_OBJECTIVE, 0, 0, 0, None, &[]);
    let h80 = lock
        .backend_mut()
        .pool
        .spawn_blip(80, 1, BLIP_STYLE_OBJECTIVE, 0, 0, 0, None, &[]);
    let h150 = lock
        .backend_mut()
        .pool
        .spawn_blip(150, 1, BLIP_STYLE_OBJECTIVE, 0, 0, 0, None, &[]);
    let h220 = lock
        .backend_mut()
        .pool
        .spawn_blip(220, 1, BLIP_STYLE_OBJECTIVE, 0, 0, 0, None, &[]);

    // Also simulate a script clearing autosave_blocked to verify P0 re-assertion.
    lock.backend_mut().autosave_blocked = 0;

    // 100 ms later: too soon for 300 ms sweep, but autosave IS re-asserted!
    let mut fresh = FrameBudget::with_cutoffs(100_000, 200_000, 300_000);
    lock.tick_with_budget(&gt, t0 + Duration::from_millis(100), &mut fresh);
    assert_eq!(lock.backend().autosave_blocked, 1);
    assert!(!lock.is_sweep_in_progress());
    assert!(!lock.is_handle_hidden_by_mp(h10));

    // 300 ms later: starts sweep, slice 1 visits slots 0..64 -> hides ONLY slot 10.
    let mut b1 = FrameBudget::with_cutoffs(100_000, 200_000, 300_000);
    lock.tick_with_budget(&gt, t0 + Duration::from_millis(300), &mut b1);
    assert!(lock.is_sweep_in_progress());
    assert_eq!(lock.sweep_cursor(), 64);
    assert!(lock.is_handle_hidden_by_mp(h10));
    assert!(!lock.is_handle_hidden_by_mp(h80));

    // Slice 2 visits slots 64..128 -> hides slot 80.
    let mut b2 = FrameBudget::with_cutoffs(100_000, 200_000, 300_000);
    lock.tick_with_budget(&gt, t0 + Duration::from_millis(316), &mut b2);
    assert_eq!(lock.sweep_cursor(), 128);
    assert!(lock.is_handle_hidden_by_mp(h80));
    assert!(!lock.is_handle_hidden_by_mp(h150));

    // Frame with EXHAUSTED P1 budget -> defers cleanly without advancing cursor.
    let mut exhausted = FrameBudget::with_cutoffs(0, 0, 0);
    lock.tick_with_budget(&gt, t0 + Duration::from_millis(332), &mut exhausted);
    assert_eq!(exhausted.deferred, 1);
    assert_eq!(lock.sweep_cursor(), 128);
    assert!(!lock.is_handle_hidden_by_mp(h150));

    // Slice 3 visits slots 128..192 -> hides slot 150.
    let mut b3 = FrameBudget::with_cutoffs(100_000, 200_000, 300_000);
    lock.tick_with_budget(&gt, t0 + Duration::from_millis(348), &mut b3);
    assert_eq!(lock.sweep_cursor(), 192);
    assert!(lock.is_handle_hidden_by_mp(h150));
    assert!(!lock.is_handle_hidden_by_mp(h220));

    // Slice 4 visits slots 192..256 -> hides slot 220 and completes sweep.
    let mut b4 = FrameBudget::with_cutoffs(100_000, 200_000, 300_000);
    lock.tick_with_budget(&gt, t0 + Duration::from_millis(364), &mut b4);
    assert!(!lock.is_sweep_in_progress());
    assert_eq!(lock.sweep_cursor(), 0);
    assert!(lock.is_handle_hidden_by_mp(h220));
    assert_eq!(lock.counters().sweeps_completed, 2);
}

#[test]
fn bitset_and_secondary_gates_save_restore_exact() {
    let _veh = VehGuard::install().expect("install VEH");
    let gt = fake_gt();

    // Part A: Default config -> secondary gates MUST stay OFF; only pre-enabled
    // bits inside 0x1EFC are disabled and later restored.
    let mut backend = FakeMissionBackend::new(8);
    // Bits set: 0 (non-toggleable), 2, 4, 7, 8 (non-toggleable), 10.
    let initial_bits = (1 << 0) | (1 << 2) | (1 << 4) | (1 << 7) | (1 << 8) | (1 << 10);
    backend.activity_type_bits = initial_bits;
    backend.autosave_blocked = 0;
    backend.suppress_ambient = 0;

    let mut lock = MissionLock::with_backend(backend, MissionLockConfig { block_autosave: true, ..MissionLockConfig::default() });
    lock.enter_at(&gt, Instant::now());

    // Autosave MUST be the very first write in enter().
    assert_eq!(lock.backend().calls[0], BackendCall::WriteAutosave(1));
    // Non-toggleable bits 0 and 8 untouched; toggleable bits 2,4,7,10 cleared.
    assert_eq!(lock.backend().activity_type_bits, (1 << 0) | (1 << 8));
    assert_eq!(lock.saved_activity_type_bits(), Some(initial_bits));

    // Secondary gates MUST NOT be called under default config.
    assert!(
        !lock.backend().calls.iter().any(|c| matches!(
            c,
            BackendCall::SetMissionFlag(_)
                | BackendCall::BlockPlayerFlags(_)
                | BackendCall::UnlockPlayerFlags(_)
                | BackendCall::SetAllScriptAreasDisabled(_)
                | BackendCall::SetInstanceEnabled(_, _)
        )),
        "optional secondary gates must default OFF"
    );

    // Exact activity-type calls on enter: ONLY bits {2, 4, 7, 10}.
    let disabled_types: Vec<u8> = lock
        .backend()
        .calls
        .iter()
        .filter_map(|c| match *c {
            BackendCall::SetActivityType(t, false) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(disabled_types, vec![2, 4, 7, 10]);

    lock.leave(&gt);
    assert_eq!(lock.backend().activity_type_bits, initial_bits);
    assert_eq!(lock.backend().autosave_blocked, 0);
    assert_eq!(lock.backend().suppress_ambient, 0);
    // Autosave restore MUST be the very last write in leave().
    assert_eq!(
        lock.backend().calls.last(),
        Some(&BackendCall::WriteAutosave(0))
    );
    let reenabled_types: Vec<u8> = lock
        .backend()
        .calls
        .iter()
        .filter_map(|c| match *c {
            BackendCall::SetActivityType(t, true) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(reenabled_types, vec![2, 4, 7, 10]);

    // Part B: Opt-in secondary gates + per-instance disable restore exact deltas.
    let mut b2 = FakeMissionBackend::new(8);
    b2.player_activity_flags = 0x0003; // bits 0 & 1 ALREADY blocked before MP
    b2.script_instances = vec![
        ScriptInstanceSlot {
            handle: encode_blip_handle(1, 2),
            enabled: 1,
        },
        ScriptInstanceSlot {
            handle: encode_blip_handle(2, 5),
            enabled: 0, // already disabled before MP
        },
    ];

    let mut cfg2 = MissionLockConfig::default();
    cfg2.block_autosave = true;
    cfg2.use_set_mission_flag = true;
    cfg2.block_player_activity_flags_mask = 0x000F; // requests bits 0..3 -> delta is 0x000C
    cfg2.disable_script_instances = true;
    cfg2.use_disable_all_script_areas_fallback = true;

    let mut lock2 = MissionLock::with_backend(b2, cfg2);
    lock2.enter_at(&gt, Instant::now());

    assert_eq!(lock2.backend().on_mission_flag, 1);
    assert_eq!(lock2.backend().player_activity_flags, 0x000F);
    assert_eq!(lock2.backend().all_script_areas_disabled, 1);
    assert_eq!(lock2.backend().script_instances[0].enabled, 0);
    assert!(
        lock2
            .backend()
            .calls
            .contains(&BackendCall::BlockPlayerFlags(0x000C)),
        "should only block the delta bits not already set"
    );

    lock2.leave(&gt);
    assert_eq!(lock2.backend().on_mission_flag, 0);
    assert_eq!(
        lock2.backend().player_activity_flags,
        0x0003,
        "pre-existing player activity block bits must be preserved on leave"
    );
    assert_eq!(lock2.backend().all_script_areas_disabled, 0);
    assert_eq!(lock2.backend().script_instances[0].enabled, 1);
    assert_eq!(lock2.backend().script_instances[1].enabled, 0);
    assert!(
        lock2
            .backend()
            .calls
            .contains(&BackendCall::UnlockPlayerFlags(0x000C))
    );
}

#[test]
fn dump_blips_returns_full_t1_diagnostics() {
    let _veh = VehGuard::install().expect("install VEH");
    let gt = fake_gt();
    let mut backend = FakeMissionBackend::new(16);

    let h_mission = backend.pool.spawn_blip(
        2,
        9,
        BLIP_STYLE_OBJECTIVE,
        0x5555_1234,
        0x7777_8888,
        0,
        Some([123.5, -456.25, 10.0]),
        &[0x1111_2222],
    );
    backend.categories.insert(h_mission, 2);
    backend.script_owners.insert(h_mission, 0x5B5E_EFFE);

    let h_dead = backend
        .pool
        .spawn_blip(3, 1, BLIP_STYLE_OBJECTIVE, 0, 0, 0, None, &[]);
    backend.pool.set_pending_delete(3, true);

    let mut lock = MissionLock::with_backend(backend, MissionLockConfig::default());
    let dump = lock.dump_blips(&gt);
    assert_eq!(dump.len(), 1);
    let info = &dump[0];
    assert_eq!(info.handle, h_mission);
    assert_ne!(info.handle, h_dead);
    assert_eq!(info.pool_index, 2);
    assert_eq!(info.generation, 9);
    assert_eq!(info.category_id, Some(2));
    assert_eq!(info.primary_style_hash, BLIP_STYLE_OBJECTIVE);
    assert_eq!(info.priority_type_hash, 0x5555_1234);
    assert_eq!(info.sprite_hash, 0x7777_8888);
    assert_eq!(info.owner_script_hash, 0x5B5E_EFFE);
    assert_eq!(info.priority_rank, 7);
    assert_eq!(info.layer_index, 2);
    assert_eq!(info.world_pos, Some([123.5, -456.25, 10.0]));
    assert_eq!(info.applied_hashes, vec![BLIP_STYLE_OBJECTIVE, 0x1111_2222]);
    assert!(!info.has_hidden_modifier);
    assert!(!info.hidden_by_mp);
    assert_eq!(
        info.decision,
        BlipDecision::Hide(BlipHideReason::HideStyleHash(BLIP_STYLE_OBJECTIVE))
    );

    let line = info.format_log_line();
    assert!(line.contains("0x1857A152"));
    assert!(line.contains("0x5B5EEFFE"));
    assert!(line.contains("cat=2"));
}

#[test]
fn rva_resolution_uses_table_override_or_s3_default() {
    // 1. Default table + existing `blip_pool` key must NOT poison `g_cblip_pool`.
    let json = r#"{
        "globals": {
            "blip_pool": "0x9e576c8",
            "local_player_ped": "0xab56e38",
            "g_scr_threads": "0x09df7858"
        },
        "functions": {
            "blip_lookup_handle": "0x015446d0"
        }
    }"#;
    let table = RvaTable::from_json_str(json, "test");
    let mr = MissionRvas::from_table(&table);
    assert_eq!(
        mr.g_cblip_pool, RVA_CBLIP_POOL,
        "must use S3 g_CBlipPool 0x07BC6828, NOT rvas.json blip_pool 0x09E576C8"
    );
    assert_eq!(mr.fn_blip_add_modifier_impl, RVA_BLIP_ADD_MODIFIER_IMPL);
    assert_eq!(mr.fn_blip_remove_modifier_impl, RVA_BLIP_REMOVE_MODIFIER_IMPL);
    assert_eq!(mr.g_autosave_blocked, RVA_AUTOSAVE_BLOCKED);
    assert_eq!(mr.g_activity_type_enabled_bits, RVA_ACTIVITY_TYPE_ENABLED_BITS);
    assert_eq!(mr.fn_set_activity_type_enabled, RVA_SET_ACTIVITY_TYPE_ENABLED);
    assert_eq!(mr.fn_blip_lookup_handle, 0x0154_46D0);

    // 2. Explicit `g_cblip_pool` override in rvas.json IS honored.
    let json_override = r#"{
        "globals": {
            "g_cblip_pool": "0x07BC9999",
            "g_autosave_blocked": "0x09DF8888"
        }
    }"#;
    let table2 = RvaTable::from_json_str(json_override, "override");
    let mr2 = MissionRvas::from_table(&table2);
    assert_eq!(mr2.g_cblip_pool, 0x07BC_9999);
    assert_eq!(mr2.g_autosave_blocked, 0x09DF_8888);
}

#[test]
fn live_category_map_and_script_owner_walkers_over_heap_buffers() {
    let _veh = VehGuard::install().expect("install VEH");

    // --- 1. Synthetic `g_BlipCategoryMap` SwissTable (stride 0x190, 2 layouts) ---
    let handles_cat2: [u32; 2] = [encode_blip_handle(1, 3), encode_blip_handle(5, 7)];
    let handles_cat_c: [u32; 1] = [encode_blip_handle(9, 2)];

    let mut group = vec![0x80u8; CATEGORY_SWISS_GROUP_STRIDE]; // all 16 slots empty (0x80)
    // Slot 0: Layout A `{ data: u64, count: u16, cap: u16 }` for category 2.
    group[0] = 0x15; // occupied (top bit 0)
    let s0 = 0x10;
    group[s0..s0 + 4].copy_from_slice(&2u32.to_le_bytes());
    group[s0 + 8..s0 + 16].copy_from_slice(&(handles_cat2.as_ptr() as u64).to_le_bytes());
    let cnt_cap_a: u64 = 2u64 | (4u64 << 16);
    group[s0 + 16..s0 + 24].copy_from_slice(&cnt_cap_a.to_le_bytes());

    // Slot 3: Layout B `{ cap: u32, count: u32, data: u64 }` for category 0xC.
    group[3] = 0x2A; // occupied
    let s3 = 0x10 + 3 * CATEGORY_SWISS_SLOT_STRIDE;
    group[s3..s3 + 4].copy_from_slice(&0xCu32.to_le_bytes());
    let cap_cnt_b: u64 = 4u64 | (1u64 << 32);
    group[s3 + 8..s3 + 16].copy_from_slice(&cap_cnt_b.to_le_bytes());
    group[s3 + 16..s3 + 24].copy_from_slice(&(handles_cat_c.as_ptr() as u64).to_le_bytes());

    let mut swiss_hdr = [0u8; 0x18];
    swiss_hdr[0x00..0x04].copy_from_slice(&1u32.to_le_bytes()); // group_count = 1
    swiss_hdr[0x04..0x08].copy_from_slice(&2u32.to_le_bytes()); // active_count = 2
    swiss_hdr[0x08..0x10].copy_from_slice(&(group.as_ptr() as u64).to_le_bytes());

    let mut cat_map = HashMap::with_hasher(FxBuildHasher);
    walk_blip_category_swiss_table(swiss_hdr.as_ptr() as usize, &mut cat_map);
    assert_eq!(cat_map.get(&handles_cat2[0]), Some(&2));
    assert_eq!(cat_map.get(&handles_cat2[1]), Some(&2));
    assert_eq!(cat_map.get(&handles_cat_c[0]), Some(&0xC));
    assert_eq!(cat_map.len(), 3);

    // --- 2. Synthetic `g_scr_threads` -> `GtaThread+0x378` -> `handler+0x30` ---
    let mut node_non_blip = [0u8; 0x38];
    node_non_blip[OFF_RESOURCE_TYPE..OFF_RESOURCE_TYPE + 2]
        .copy_from_slice(&0x0004u16.to_le_bytes()); // non-blip resource
    node_non_blip[OFF_RESOURCE_BLIP_HANDLE..OFF_RESOURCE_BLIP_HANDLE + 4]
        .copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());

    let mut node_blip = [0u8; 0x38];
    node_blip[OFF_RESOURCE_TYPE..OFF_RESOURCE_TYPE + 2]
        .copy_from_slice(&SCRIPT_RESOURCE_TYPE_BLIP.to_le_bytes());
    node_blip[OFF_RESOURCE_BLIP_HANDLE..OFF_RESOURCE_BLIP_HANDLE + 4]
        .copy_from_slice(&handles_cat2[0].to_le_bytes());
    node_blip[OFF_RESOURCE_NEXT..OFF_RESOURCE_NEXT + 8]
        .copy_from_slice(&(node_non_blip.as_ptr() as u64).to_le_bytes());

    let mut handler = [0u8; 0x80];
    handler[OFF_HANDLER_RESOURCE_LIST..OFF_HANDLER_RESOURCE_LIST + 8]
        .copy_from_slice(&(node_blip.as_ptr() as u64).to_le_bytes());

    let mut thread = vec![0u8; 0x400];
    let mission_script_hash = 0xCAFE_1234u32;
    thread[OFF_THREAD_SCRIPT_HASH..OFF_THREAD_SCRIPT_HASH + 4]
        .copy_from_slice(&mission_script_hash.to_le_bytes());
    thread[OFF_THREAD_HANDLER..OFF_THREAD_HANDLER + 8]
        .copy_from_slice(&(handler.as_ptr() as u64).to_le_bytes());

    let thread_ptrs: [u64; 1] = [thread.as_ptr() as u64];
    let mut scr_threads_hdr = [0u8; 0x10];
    scr_threads_hdr[0x00..0x08].copy_from_slice(&(thread_ptrs.as_ptr() as u64).to_le_bytes());
    scr_threads_hdr[0x08..0x0A].copy_from_slice(&1u16.to_le_bytes());

    let mut owner_map = HashMap::with_hasher(FxBuildHasher);
    walk_script_thread_blip_owners(
        scr_threads_hdr.as_ptr() as usize,
        OFF_THREAD_SCRIPT_HASH,
        &mut owner_map,
    );
    assert_eq!(owner_map.get(&handles_cat2[0]), Some(&mission_script_hash));
    assert_eq!(owner_map.len(), 1);
}

/// Gate 2: `0x09DF77C0` is "autosave in progress"; holding it killed the phone, map, weapon
/// wheel and wanted HUD. By default MP must never write it.
#[test]
fn default_config_never_touches_autosave_flag() {
    let _veh = VehGuard::install().expect("install VEH");
    let gt = fake_gt();
    let mut backend = FakeMissionBackend::new(16);
    backend.autosave_blocked = 0;
    let mut lock = MissionLock::with_backend(backend, MissionLockConfig::default());
    let t0 = Instant::now();
    lock.enter_at(&gt, t0);
    assert_eq!(lock.backend().autosave_blocked, 0);
    lock.tick(&gt, t0 + Duration::from_secs(1));
    assert_eq!(lock.backend().autosave_blocked, 0);
    lock.leave(&gt);
    assert_eq!(lock.backend().autosave_blocked, 0);
}
