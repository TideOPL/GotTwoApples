// SPDX-License-Identifier: GPL-3.0-or-later
//! Map/minimap blips for remote player copies.
//!
//! Ported from the working `COOP_BLIP` implementation in `src/hook.rs` + `src/coop.rs` without
//! depending on `menyoo-dx12`.
//!
//! Every remote player receives one plain **entity blip** attached directly to their spawned
//! ped copy (`copy.entity`). Because `MissionLock` exempts blips whose attached target satisfies
//! `world.is_copy(target_entity)`, entity blips on registered `world.player_copies` are
//! automatically spared by the mission lock.

use std::ffi::CString;

use gottwoapples_game::entity::{GameThread, Vec4A};
use gottwoapples_game::mem::USER_MIN_ADDR;
use gottwoapples_game::rva::RvaTable;

use crate::logger::LogHandle;

/// Ticks to wait before retrying after entity-blip creation returns `0`.
pub const BLIP_RETRY_COOLDOWN_TICKS: u64 = 60;
/// Periodic liveness check cadence (ticks, ~1.5 s at 60 fps) against `g_BlipManager`.
pub const BLIP_HEALTH_CHECK_INTERVAL_TICKS: u64 = 90;

/// Verified GTA VI `1.0.2.1` HudColorMgr JOAAT32 hashes for stable per-player blip colours.
pub const PEER_BLIP_COLOR_HASHES: [u32; 6] = [
    0x20D8_288E, // COLOR_BLUE
    0x30A7_7F66, // COLOR_GREEN
    0x9608_5F9C, // COLOR_YELLOW
    0x5616_46E4, // COLOR_PINK
    0x333F_C632, // COLOR_RED
    0x41DD_2EAF, // COLOR_WHITE
];

/// Deterministic HUD colour hash for `player_id`.
#[inline]
pub const fn peer_color_hash(player_id: u16) -> u32 {
    let idx = (player_id.saturating_sub(1) as usize) % PEER_BLIP_COLOR_HASHES.len();
    PEER_BLIP_COLOR_HASHES[idx]
}

/// Which blip engine capabilities are available from the loaded [`RvaTable`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlipCaps {
    pub can_entity: bool,
    pub can_text: bool,
    pub can_color: bool,
}

impl BlipCaps {
    pub fn from_rvas(rvas: &RvaTable) -> Self {
        let has_common = rvas.fn_blip_destroy_res != 0
            && rvas.fn_blip_dtor_res != 0
            && rvas.fn_blip_lookup_handle != 0
            && (rvas.blip_style_coop_player != 0 || rvas.blip_style_coop_fallback != 0);
        Self {
            can_entity: has_common && rvas.fn_blip_add_for_entity_res != 0,
            can_text: rvas.fn_blip_lookup_handle != 0
                && rvas.get("blip_text_ctor").is_some()
                && rvas.get("blip_set_text_direct").is_some()
                && rvas.get("blip_text_dtor").is_some(),
            can_color: rvas.fn_blip_override_colour_inner != 0,
        }
    }
}

/// Desired blip state for one remote player on the current tick.
#[derive(Clone, Copy, Debug)]
pub struct PlayerBlipTarget<'a> {
    pub player_id: u16,
    pub name: &'a str,
    /// Live copy ped pointer (`0` when spawn is still pending).
    pub live_ped: u64,
}

/// Pure blip reconciliation action returned by [`PlayerBlipBook::plan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlipAction {
    Remove {
        player_id: u16,
        reason: &'static str,
    },
    CreateEntity {
        player_id: u16,
        ped: u64,
        name: String,
    },
    SetName {
        player_id: u16,
        name: String,
    },
}

#[derive(Clone, Debug)]
struct BookEntry {
    player_id: u16,
    attached_ped: u64,
    name: String,
    failed_ped: u64,
    retry_after_tick: u64,
}

/// Pure state machine tracking one entity blip per remote player.
#[derive(Clone, Debug, Default)]
pub struct PlayerBlipBook {
    entries: Vec<BookEntry>,
}

impl PlayerBlipBook {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn active_count(&self) -> usize {
        self.entries.iter().filter(|e| e.attached_ped != 0).count()
    }

    pub fn attached_ped(&self, player_id: u16) -> Option<u64> {
        self.entries
            .iter()
            .find(|e| e.player_id == player_id && e.attached_ped != 0)
            .map(|e| e.attached_ped)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Computes the minimal set of blip create/remove/rename actions for `targets` on `tick`.
    pub fn plan(
        &mut self,
        caps: BlipCaps,
        tick: u64,
        targets: &[PlayerBlipTarget<'_>],
    ) -> Vec<BlipAction> {
        let mut ops = Vec::new();
        if !caps.can_entity {
            for e in &self.entries {
                if e.attached_ped != 0 {
                    ops.push(BlipAction::Remove {
                        player_id: e.player_id,
                        reason: "blip RVAs unavailable",
                    });
                }
            }
            return ops;
        }

        // 1. Remove blips for players no longer present.
        let mut gone = Vec::new();
        for e in &self.entries {
            if !targets.iter().any(|t| t.player_id == e.player_id) {
                if e.attached_ped != 0 {
                    ops.push(BlipAction::Remove {
                        player_id: e.player_id,
                        reason: "player removed",
                    });
                }
                gone.push(e.player_id);
            }
        }
        if !gone.is_empty() {
            self.entries.retain(|e| !gone.contains(&e.player_id));
        }

        // 2. Reconcile each present player.
        for t in targets {
            let idx = match self.entries.iter().position(|e| e.player_id == t.player_id) {
                Some(i) => i,
                None => {
                    self.entries.push(BookEntry {
                        player_id: t.player_id,
                        attached_ped: 0,
                        name: String::new(),
                        failed_ped: 0,
                        retry_after_tick: 0,
                    });
                    self.entries.len() - 1
                }
            };
            let e = &mut self.entries[idx];
            let ped_valid = (t.live_ped as usize) >= USER_MIN_ADDR;

            if e.attached_ped != 0 {
                if ped_valid && e.attached_ped == t.live_ped {
                    if caps.can_text && e.name != t.name {
                        ops.push(BlipAction::SetName {
                            player_id: t.player_id,
                            name: t.name.to_owned(),
                        });
                    }
                } else {
                    ops.push(BlipAction::Remove {
                        player_id: t.player_id,
                        reason: if ped_valid {
                            "copy ped replaced"
                        } else {
                            "copy ped despawned"
                        },
                    });
                    if ped_valid && e.failed_ped != t.live_ped {
                        ops.push(BlipAction::CreateEntity {
                            player_id: t.player_id,
                            ped: t.live_ped,
                            name: t.name.to_owned(),
                        });
                    }
                }
            } else if ped_valid && tick >= e.retry_after_tick && e.failed_ped != t.live_ped {
                ops.push(BlipAction::CreateEntity {
                    player_id: t.player_id,
                    ped: t.live_ped,
                    name: t.name.to_owned(),
                });
            }
        }
        ops
    }

    pub fn note_created(&mut self, player_id: u16, ped: u64, name: &str) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.attached_ped = ped;
            e.name.clear();
            e.name.push_str(name);
            e.failed_ped = 0;
            e.retry_after_tick = 0;
        }
    }

    pub fn note_removed(&mut self, player_id: u16) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.attached_ped = 0;
        }
    }

    pub fn note_named(&mut self, player_id: u16, name: &str) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.name.clear();
            e.name.push_str(name);
        }
    }

    pub fn note_create_failed(&mut self, player_id: u16, ped: u64, tick: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.failed_ped = ped;
            e.retry_after_tick = tick.saturating_add(BLIP_RETRY_COOLDOWN_TICKS);
        }
    }

    pub fn note_vanished(&mut self, player_id: u16, tick: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.attached_ped = 0;
            e.failed_ped = 0;
            e.retry_after_tick = tick.saturating_add(1);
        }
    }
}

// ---------------------------------------------------------------------------
// Game-thread `CScriptResource_Blip` runtime (no `menyoo-dx12` dependency)
// ---------------------------------------------------------------------------

/// 64-byte (`0x40`) `CScriptResource_Blip` pinned on the heap so the engine's weak entity
/// reference slot at `+0x38` stays at a stable address for the blip's lifetime.
#[repr(C, align(16))]
struct ScriptResourceBlip {
    words: [u64; 8],
}

const _: () = assert!(core::mem::size_of::<ScriptResourceBlip>() == 0x40);

impl ScriptResourceBlip {
    #[inline]
    fn handle(&self) -> u32 {
        self.words[2] as u32
    }
}

struct LivePlayerBlip {
    player_id: u16,
    name: String,
    handle: u32,
    res: Box<ScriptResourceBlip>,
}

/// Game-thread manager owning live `CScriptResource_Blip` handles for all remote players.
pub struct PlayerBlipManager {
    book: PlayerBlipBook,
    live: Vec<LivePlayerBlip>,
    primary_style_failed: bool,
    missing_core_logged: bool,
    missing_text_logged: bool,
}

impl Default for PlayerBlipManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerBlipManager {
    pub fn new() -> Self {
        Self {
            book: PlayerBlipBook::new(),
            live: Vec::new(),
            primary_style_failed: false,
            missing_core_logged: false,
            missing_text_logged: false,
        }
    }

    #[inline]
    pub fn live_count(&self) -> usize {
        self.live.len()
    }

    /// Reconciles blips for all remote players on the game thread.
    pub fn step(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        tick: u64,
        targets: &[PlayerBlipTarget<'_>],
        logger: Option<&LogHandle>,
    ) {
        if base == 0 {
            return;
        }
        let caps = BlipCaps::from_rvas(rvas);
        if !caps.can_entity {
            if !self.missing_core_logged {
                self.missing_core_logged = true;
                if let Some(log) = logger {
                    log.info(
                        "[players] blips disabled: missing blip_add_for_entity_res / destroy / dtor / lookup / style RVAs",
                    );
                }
            }
            return;
        }
        self.missing_core_logged = false;
        if !caps.can_text && !self.missing_text_logged {
            self.missing_text_logged = true;
            if let Some(log) = logger {
                log.info(
                    "[players] blip_text_* RVAs missing: remote player blips will render without name labels",
                );
            }
        } else if caps.can_text {
            self.missing_text_logged = false;
        }

        // Periodic liveness check against `g_BlipManager`: recreate if the game removed a blip.
        if tick % BLIP_HEALTH_CHECK_INTERVAL_TICKS == 0 {
            let mut vanished = Vec::new();
            let mut i = 0;
            while i < self.live.len() {
                if blip_lookup_handle(gt, base, rvas, self.live[i].handle) == 0 {
                    vanished.push(self.live.remove(i));
                } else {
                    i += 1;
                }
            }
            for mut b in vanished {
                b.res.words[2] = 0;
                blip_dtor_only(gt, base, rvas, b.res.as_mut());
                self.book.note_vanished(b.player_id, tick);
            }
        }

        let ops = self.book.plan(caps, tick, targets);
        if ops.is_empty() {
            return;
        }

        let primary_style = rvas.blip_style_coop_player as u32;
        let fallback_style = rvas.blip_style_coop_fallback as u32;
        let pick_styles = |primary_failed: bool| -> (u32, u32) {
            if !primary_failed && primary_style != 0 {
                (primary_style, fallback_style)
            } else {
                (fallback_style, 0)
            }
        };

        for op in ops {
            match op {
                BlipAction::Remove { player_id, reason } => {
                    self.remove_for_player(gt, base, rvas, player_id, reason, logger);
                }
                BlipAction::CreateEntity {
                    player_id,
                    ped,
                    name,
                } => {
                    let (first, second) = pick_styles(self.primary_style_failed);
                    let mut used_style = first;
                    let mut created = blip_create_entity(gt, base, rvas, ped, first);
                    if created.is_none() && second != 0 && second != first {
                        self.primary_style_failed = true;
                        used_style = second;
                        created = blip_create_entity(gt, base, rvas, ped, second);
                    }
                    if let Some((handle, res)) = created {
                        if caps.can_text {
                            blip_set_name(gt, base, rvas, handle, &name);
                        }
                        let color = if caps.can_color {
                            blip_set_color(gt, base, rvas, &res, player_id)
                        } else {
                            None
                        };
                        self.live.push(LivePlayerBlip {
                            player_id,
                            name: name.clone(),
                            handle,
                            res,
                        });
                        self.book.note_created(player_id, ped, &name);
                        if let Some(log) = logger {
                            log.info(format!(
                                "[players] added entity blip {handle:#x} (style={used_style:#x}, color={:#x}) for '{}' (#{player_id})",
                                color.unwrap_or(0),
                                name
                            ));
                        }
                    } else {
                        self.book.note_create_failed(player_id, ped, tick);
                    }
                }
                BlipAction::SetName { player_id, name } => {
                    if let Some(b) = self.live.iter_mut().find(|b| b.player_id == player_id) {
                        blip_set_name(gt, base, rvas, b.handle, &name);
                        b.name = name.clone();
                        self.book.note_named(player_id, &name);
                    }
                }
            }
        }
    }

    /// Immediately removes any live blip owned by `player_id` (call before despawning the ped).
    pub fn remove_for_player(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        player_id: u16,
        reason: &str,
        logger: Option<&LogHandle>,
    ) {
        if let Some(idx) = self.live.iter().position(|b| b.player_id == player_id) {
            let b = self.live.remove(idx);
            blip_destroy(gt, base, rvas, b, reason, logger);
        }
        self.book.note_removed(player_id);
    }

    /// Destroys every live blip on session teardown (when on the game thread).
    pub fn clear_all(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        reason: &str,
        logger: Option<&LogHandle>,
    ) {
        let old = std::mem::take(&mut self.live);
        self.book.clear();
        for b in old {
            blip_destroy(gt, base, rvas, b, reason, logger);
        }
    }

    /// Clears pure bookkeeping without calling game natives (headless / non-game teardown).
    pub fn clear_headless(&mut self) {
        self.live.clear();
        self.book.clear();
    }
}

fn blip_lookup_handle(_gt: &GameThread, base: u64, rvas: &RvaTable, handle: u32) -> u64 {
    if base == 0 || handle == 0 || rvas.fn_blip_lookup_handle == 0 {
        return 0;
    }
    // SAFETY: verified `blip_lookup_handle(u32) -> CBlip*` (zero `scrThread` TLS).
    let f: extern "system" fn(u32) -> u64 =
        unsafe { core::mem::transmute((base + rvas.fn_blip_lookup_handle) as usize) };
    f(handle)
}

fn blip_create_entity(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped: u64,
    style: u32,
) -> Option<(u32, Box<ScriptResourceBlip>)> {
    if base == 0
        || (ped as usize) < USER_MIN_ADDR
        || style == 0
        || rvas.fn_blip_add_for_entity_res == 0
    {
        return None;
    }
    let mut res = Box::new(ScriptResourceBlip { words: [0; 8] });
    let zero_off = Vec4A([0.0; 4]);
    // SAFETY: verified `CScriptResource_Blip` entity ctor (`0x029E97C0`), zero `scrThread` TLS;
    // `res` stays heap-pinned until `blip_destroy` invokes `blip_destroy_res` + `blip_dtor_res`.
    let ctor: extern "system" fn(
        *mut ScriptResourceBlip,
        *const u32,
        u32,
        u64,
        u32,
        *const Vec4A,
        u8,
    ) -> *mut ScriptResourceBlip =
        unsafe { core::mem::transmute((base + rvas.fn_blip_add_for_entity_res) as usize) };
    ctor(res.as_mut(), &style, style, ped, 0, &zero_off, 0);
    let h = res.handle();
    (h != 0).then_some((h, res))
}

fn blip_set_color(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    res: &ScriptResourceBlip,
    player_id: u16,
) -> Option<u32> {
    let handle = res.handle();
    let weak_ref = res.words[7];
    if base == 0 || handle == 0 || weak_ref == 0 || rvas.fn_blip_override_colour_inner == 0 {
        return None;
    }
    let color_hash = peer_color_hash(player_id);
    // SAFETY: verified `0x029E9CB0(handle, weak_ref, enable=1, color_hash) -> u8` (zero TLS).
    let set_col: extern "system" fn(u32, u64, u8, u32) -> u8 =
        unsafe { core::mem::transmute((base + rvas.fn_blip_override_colour_inner) as usize) };
    (set_col(handle, weak_ref, 1, color_hash) != 0).then_some(color_hash)
}

fn blip_set_name(gt: &GameThread, base: u64, rvas: &RvaTable, handle: u32, name: &str) {
    let (Some(r_ctor), Some(r_set), Some(r_dtor)) = (
        rvas.get("blip_text_ctor"),
        rvas.get("blip_set_text_direct"),
        rvas.get("blip_text_dtor"),
    ) else {
        return;
    };
    let cblip = blip_lookup_handle(gt, base, rvas, handle);
    if (cblip as usize) < USER_MIN_ADDR {
        return;
    }
    let clean: String = name.chars().filter(|&c| c != '\0').take(48).collect();
    let label = if clean.trim().is_empty() {
        "Player"
    } else {
        clean.trim()
    };
    let Ok(cstr) = CString::new(label) else {
        return;
    };
    let mut text_buf = [0u64; 4];
    // SAFETY: verified `MAP::_BLIP_SET_TEXT` inner sequence (`ctor` -> `set_text_direct` -> `dtor`).
    let ctor: extern "system" fn(*mut u64, *const core::ffi::c_char, u8) -> *mut u64 =
        unsafe { core::mem::transmute((base + r_ctor) as usize) };
    let set_text: extern "system" fn(u64, *const u64) =
        unsafe { core::mem::transmute((base + r_set) as usize) };
    let dtor: extern "system" fn(*mut u64) =
        unsafe { core::mem::transmute((base + r_dtor) as usize) };
    ctor(text_buf.as_mut_ptr(), cstr.as_ptr(), 1);
    set_text(cblip, text_buf.as_ptr());
    dtor(text_buf.as_mut_ptr());
}

fn blip_dtor_only(_gt: &GameThread, base: u64, rvas: &RvaTable, res: &mut ScriptResourceBlip) {
    if base != 0 && rvas.fn_blip_dtor_res != 0 {
        // SAFETY: verified `CScriptResource_Blip::~CScriptResource_Blip` (`0x01AAEF80`).
        let dtor: extern "system" fn(*mut ScriptResourceBlip) =
            unsafe { core::mem::transmute((base + rvas.fn_blip_dtor_res) as usize) };
        dtor(res);
    }
}

fn blip_destroy(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    mut b: LivePlayerBlip,
    reason: &str,
    logger: Option<&LogHandle>,
) {
    if base != 0 && rvas.fn_blip_destroy_res != 0 {
        // SAFETY: verified `CScriptResource_Blip::Destroy` (`0x058EF0B0`), zero `scrThread` TLS.
        let destroy: extern "system" fn(*mut ScriptResourceBlip) =
            unsafe { core::mem::transmute((base + rvas.fn_blip_destroy_res) as usize) };
        destroy(b.res.as_mut());
    }
    blip_dtor_only(gt, base, rvas, b.res.as_mut());
    if let Some(log) = logger {
        log.info(format!(
            "[players] removed entity blip {:#x} for '{}' (#{}) ({reason})",
            b.handle, b.name, b.player_id
        ));
    }
}
