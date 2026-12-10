// SPDX-License-Identifier: GPL-3.0-or-later
//! Reusable `scrThread`-free `CScriptResource_Blip` helpers for GotTwoApples MP.
//!
//! Uses the verified GTA VI Xbox Series `1.0.2.1` inner blip constructors and
//! setters (`blip_add_for_entity_res`, `blip_add_for_coords_res`,
//! `blip_destroy_res`, `blip_dtor_res`, `blip_lookup_handle`, `set_blip_coords`,
//! `set_blip_sprite`, `set_blip_scale`, `blip_text_ctor` / `blip_set_text_direct`
//! / `blip_text_dtor`, `blip_set_text_by_hash`, `blip_override_colour_inner`)
//! proven by the co-op prototype, guarded by `&GameThread` so off-thread code
//! cannot accidentally call RAGE main-thread functions.

use std::ffi::CString;

use crate::entity::{GameThread, Vec4A};
use crate::mem::{USER_MIN_ADDR, veh_read, veh_write};
use crate::missions::OFF_CBLIP_IS_INITIALIZED;
use crate::rva::RvaTable;

/// Maximum UTF-8 characters kept in a blip label.
pub const MAX_BLIP_LABEL_CHARS: usize = 48;

/// Verified `CBlip + 0x10C` max display distance/range (`f32`, `FLT_MAX` = map-wide).
/// Source: `docs/research/mp2/s3-missions-blips.md` §1.2 (`0x00C1BEF0`).
pub const OFF_CBLIP_MAX_DISPLAY_DIST: usize = 0x10C;

/// Verified GTA VI `1.0.2.1` HudColorMgr JOAAT32 hashes for deterministic per-player blip colors.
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

/// Sanitizes and truncates a player name for display as a map blip label.
///
/// Strips NUL and control characters, trims surrounding whitespace, truncates
/// to `max_chars` Unicode scalar values (appending `"..."` when truncated and
/// `max_chars >= 4`), and falls back to `"Player"` if the result is empty.
pub fn sanitize_blip_label(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c != '\0' && !c.is_control())
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "Player".to_owned();
    }
    let limit = max_chars.max(1);
    let char_count = trimmed.chars().count();
    if char_count <= limit {
        return trimmed.to_owned();
    }
    if limit <= 3 {
        return trimmed.chars().take(limit).collect();
    }
    let mut out: String = trimmed.chars().take(limit - 3).collect();
    let trimmed_len = out.trim_end().len();
    out.truncate(trimmed_len);
    out.push_str("...");
    out
}

/// Which blip engine capabilities are available from the loaded [`RvaTable`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlipCapabilities {
    pub can_entity: bool,
    pub can_coords: bool,
    pub can_move: bool,
    pub can_text: bool,
    pub can_text_by_hash: bool,
    pub can_color: bool,
    pub can_sprite: bool,
    pub can_scale: bool,
}

impl BlipCapabilities {
    /// Inspects `rvas` to determine which `scrThread`-free blip operations are available.
    pub fn from_rvas(rvas: &RvaTable) -> Self {
        let has_common = rvas.fn_blip_destroy_res != 0
            && rvas.fn_blip_dtor_res != 0
            && rvas.fn_blip_lookup_handle != 0
            && (rvas.blip_style_coop_player != 0 || rvas.blip_style_coop_fallback != 0);
        Self {
            can_entity: has_common && rvas.fn_blip_add_for_entity_res != 0,
            can_coords: has_common && rvas.fn_blip_add_for_coords_res != 0,
            can_move: rvas.fn_set_blip_coords != 0,
            can_text: rvas.fn_blip_lookup_handle != 0
                && rvas.get("blip_text_ctor").is_some()
                && rvas.get("blip_set_text_direct").is_some()
                && rvas.get("blip_text_dtor").is_some(),
            can_text_by_hash: rvas.get("blip_set_text_by_hash").is_some(),
            can_color: rvas.fn_blip_override_colour_inner != 0,
            can_sprite: rvas.fn_set_blip_sprite != 0,
            can_scale: rvas.fn_set_blip_scale != 0,
        }
    }

    /// True if either entity-attached or coords-based blip creation is available.
    #[inline]
    pub const fn any_create(self) -> bool {
        self.can_entity || self.can_coords
    }

    /// Returns a concise human-readable diagnostic naming which core blip RVA
    /// group is missing, or `None` when creation is supported.
    pub fn missing_core_reason(rvas: &RvaTable) -> Option<&'static str> {
        if rvas.blip_style_coop_player == 0 && rvas.blip_style_coop_fallback == 0 {
            return Some("missing blip_style_coop_player / blip_style_coop_fallback");
        }
        if rvas.fn_blip_add_for_entity_res == 0 && rvas.fn_blip_add_for_coords_res == 0 {
            return Some("missing blip_add_for_entity_res / blip_add_for_coords_res");
        }
        if rvas.fn_blip_destroy_res == 0 || rvas.fn_blip_dtor_res == 0 {
            return Some("missing blip_destroy_res / blip_dtor_res");
        }
        if rvas.fn_blip_lookup_handle == 0 {
            return Some("missing blip_lookup_handle");
        }
        None
    }
}

/// 64-byte (`0x40`) `CScriptResource_Blip` pinned on the heap so the engine's
/// weak entity-reference slot at `+0x38` stays at a stable address for the
/// lifetime of the blip.
#[repr(C, align(16))]
pub struct ScriptResourceBlip {
    words: [u64; 8],
}

const _: () = assert!(core::mem::size_of::<ScriptResourceBlip>() == 0x40);

impl ScriptResourceBlip {
    #[inline]
    pub const fn zeroed() -> Self {
        Self { words: [0; 8] }
    }

    /// Live `CBlip` handle stored at `+0x10` (`words[2] as u32`).
    #[inline]
    pub const fn handle(&self) -> u32 {
        self.words[2] as u32
    }

    /// Weak reference token stored at `+0x38` (`words[7]`).
    #[inline]
    pub const fn weak_ref(&self) -> u64 {
        self.words[7]
    }
}

/// Owned, heap-pinned `CScriptResource_Blip` handle created on the game thread.
///
/// Must be destroyed on the game thread via [`destroy_blip`] (or
/// [`destroy_vanished_blip`] if already gone from `g_BlipManager`) before being
/// dropped so the engine never holds a dangling weak-ref pointer.
pub struct OwnedBlip {
    handle: u32,
    is_entity: bool,
    res: Box<ScriptResourceBlip>,
}

impl OwnedBlip {
    /// Returns the engine `CBlip` handle (`(pool_idx << 8) | gen`).
    #[inline]
    pub const fn handle(&self) -> u32 {
        self.handle
    }

    /// True if attached to an entity (`blip_add_for_entity_res`), false for a coords blip.
    #[inline]
    pub const fn is_entity(&self) -> bool {
        self.is_entity
    }

    /// Engine weak-reference word at `CScriptResource_Blip + 0x38`.
    #[inline]
    pub fn weak_ref(&self) -> u64 {
        self.res.weak_ref()
    }
}

/// Resolves a live `CBlip*` pointer from `g_BlipManager` (`0` if absent or pending delete).
pub fn lookup_blip_handle(_gt: &GameThread, base: u64, rvas: &RvaTable, handle: u32) -> u64 {
    if (base as usize) < USER_MIN_ADDR || handle == 0 || rvas.fn_blip_lookup_handle == 0 {
        return 0;
    }
    let Some(fn_addr) = base.checked_add(rvas.fn_blip_lookup_handle) else {
        return 0;
    };
    // SAFETY: verified `blip_lookup_handle(u32) -> CBlip*` (`0x015446D0`), zero `scrThread` TLS.
    let f: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute(fn_addr as usize) };
    f(handle)
}

/// Returns `true` when `handle` resolves to a live `CBlip*` in `g_BlipManager`.
#[inline]
pub fn is_blip_live(gt: &GameThread, base: u64, rvas: &RvaTable, handle: u32) -> bool {
    (lookup_blip_handle(gt, base, rvas, handle) as usize) >= USER_MIN_ADDR
}

/// Creates an entity-attached blip on `entity` with the given style hash.
pub fn create_entity_blip(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    entity: u64,
    style: u32,
) -> Option<OwnedBlip> {
    if (base as usize) < USER_MIN_ADDR
        || (entity as usize) < USER_MIN_ADDR
        || style == 0
        || rvas.fn_blip_add_for_entity_res == 0
    {
        return None;
    }
    let fn_addr = base.checked_add(rvas.fn_blip_add_for_entity_res)?;
    let mut res = Box::new(ScriptResourceBlip::zeroed());
    let zero_off = Vec4A([0.0; 4]);
    // SAFETY: verified `CScriptResource_Blip` entity ctor (`0x029E97C0`), zero `scrThread` TLS;
    // `res` stays heap-pinned inside `OwnedBlip` until `destroy_blip` runs `Destroy` + `~dtor`.
    let ctor: extern "system" fn(
        *mut ScriptResourceBlip,
        *const u32,
        u32,
        u64,
        u32,
        *const Vec4A,
        u8,
    ) -> *mut ScriptResourceBlip = unsafe { core::mem::transmute(fn_addr as usize) };
    ctor(res.as_mut(), &style, style, entity, 0, &zero_off, 0);
    let handle = res.handle();
    if handle != 0 {
        Some(OwnedBlip {
            handle,
            is_entity: true,
            res,
        })
    } else {
        // Unlink any partial state safely if ctor returned handle == 0.
        blip_dtor_only(_gt, base, rvas, res.as_mut());
        None
    }
}

/// Creates a coords-based blip at `pos` with the given style hash.
pub fn create_coords_blip(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    pos: [f32; 3],
    style: u32,
) -> Option<OwnedBlip> {
    if (base as usize) < USER_MIN_ADDR
        || style == 0
        || rvas.fn_blip_add_for_coords_res == 0
        || !pos.iter().all(|v| v.is_finite())
    {
        return None;
    }
    let fn_addr = base.checked_add(rvas.fn_blip_add_for_coords_res)?;
    let mut res = Box::new(ScriptResourceBlip::zeroed());
    let v = Vec4A([pos[0], pos[1], pos[2], 0.0]);
    // SAFETY: verified `CScriptResource_Blip` coords ctor (`0x029E9930`), zero `scrThread` TLS.
    let ctor: extern "system" fn(
        *mut ScriptResourceBlip,
        *const u32,
        *const Vec4A,
    ) -> *mut ScriptResourceBlip = unsafe { core::mem::transmute(fn_addr as usize) };
    ctor(res.as_mut(), &style, &v);
    let handle = res.handle();
    if handle != 0 {
        Some(OwnedBlip {
            handle,
            is_entity: false,
            res,
        })
    } else {
        blip_dtor_only(_gt, base, rvas, res.as_mut());
        None
    }
}

/// Moves a coords blip to `pos` via `MAP::SET_BLIP_COORDS` (`0x044EF2D0`).
pub fn set_blip_coords(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: u32,
    pos: [f32; 3],
) -> bool {
    if (base as usize) < USER_MIN_ADDR
        || handle == 0
        || rvas.fn_set_blip_coords == 0
        || !pos.iter().all(|v| v.is_finite())
    {
        return false;
    }
    let Some(fn_addr) = base.checked_add(rvas.fn_set_blip_coords) else {
        return false;
    };
    let v = Vec4A([pos[0], pos[1], pos[2], 0.0]);
    // SAFETY: verified `set_blip_coords(u32 handle, *const Vec4A) -> u8` (`0x044EF2D0`), zero TLS.
    let move_fn: extern "system" fn(u32, *const Vec4A) -> u8 =
        unsafe { core::mem::transmute(fn_addr as usize) };
    move_fn(handle, &v) != 0
}

/// Sets a custom UTF-8 display label on `handle` via the `MAP::_BLIP_SET_TEXT`
/// inner sequence (`blip_text_ctor` -> `blip_set_text_direct` -> `blip_text_dtor`).
pub fn set_blip_text(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: u32,
    name: &str,
) -> bool {
    if (base as usize) < USER_MIN_ADDR || handle == 0 {
        return false;
    }
    let (Some(r_ctor), Some(r_set), Some(r_dtor)) = (
        rvas.get("blip_text_ctor"),
        rvas.get("blip_set_text_direct"),
        rvas.get("blip_text_dtor"),
    ) else {
        return false;
    };
    let cblip = lookup_blip_handle(gt, base, rvas, handle);
    if (cblip as usize) < USER_MIN_ADDR {
        return false;
    }
    let label = sanitize_blip_label(name, MAX_BLIP_LABEL_CHARS);
    let Ok(cstr) = CString::new(label) else {
        return false;
    };
    let (Some(a_ctor), Some(a_set), Some(a_dtor)) = (
        base.checked_add(r_ctor),
        base.checked_add(r_set),
        base.checked_add(r_dtor),
    ) else {
        return false;
    };
    let mut text_buf = [0u64; 4];
    // SAFETY: verified `MAP::_BLIP_SET_TEXT` inner sequence (`ctor` -> `set_text_direct` -> `dtor`).
    let ctor: extern "system" fn(*mut u64, *const core::ffi::c_char, u8) -> *mut u64 =
        unsafe { core::mem::transmute(a_ctor as usize) };
    let set_text: extern "system" fn(u64, *const u64) =
        unsafe { core::mem::transmute(a_set as usize) };
    let dtor: extern "system" fn(*mut u64) = unsafe { core::mem::transmute(a_dtor as usize) };
    ctor(text_buf.as_mut_ptr(), cstr.as_ptr(), 1);
    set_text(cblip, text_buf.as_ptr());
    dtor(text_buf.as_mut_ptr());
    true
}

/// Sets a blip's label by pre-hashed text label (`MAP::_BLIP_SET_TEXT_BY_HASH`).
pub fn set_blip_text_by_hash(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: u32,
    text_hash: u32,
) -> bool {
    if (base as usize) < USER_MIN_ADDR || handle == 0 || text_hash == 0 {
        return false;
    }
    let Some(r_fn) = rvas.get("blip_set_text_by_hash") else {
        return false;
    };
    let Some(fn_addr) = base.checked_add(r_fn) else {
        return false;
    };
    // SAFETY: verified `blip_set_text_by_hash(u32 handle, u32 text_hash)` (`0x020F47F0`).
    let f: extern "system" fn(u32, u32) = unsafe { core::mem::transmute(fn_addr as usize) };
    f(handle, text_hash);
    true
}

/// Overrides a blip's HUD colour using the `scrThread`-free inner of
/// `MAP::_BLIP_OVERRIDE_COLOUR` (`0x029E9CB0`).
pub fn set_blip_color(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    blip: &OwnedBlip,
    color_hash: u32,
) -> bool {
    let handle = blip.handle();
    let weak_ref = blip.weak_ref();
    if (base as usize) < USER_MIN_ADDR
        || handle == 0
        || weak_ref == 0
        || color_hash == 0
        || rvas.fn_blip_override_colour_inner == 0
    {
        return false;
    }
    let Some(fn_addr) = base.checked_add(rvas.fn_blip_override_colour_inner) else {
        return false;
    };
    // SAFETY: verified `0x029E9CB0(handle, weak_ref, enable=1, color_hash) -> u8`, zero TLS.
    let set_col: extern "system" fn(u32, u64, u8, u32) -> u8 =
        unsafe { core::mem::transmute(fn_addr as usize) };
    set_col(handle, weak_ref, 1, color_hash) != 0
}

/// Overrides a blip's sprite hash (`MAP::SET_BLIP_SPRITE`, `0x01544690`).
pub fn set_blip_sprite(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: u32,
    sprite_hash: u32,
) -> bool {
    if (base as usize) < USER_MIN_ADDR
        || handle == 0
        || sprite_hash == 0
        || rvas.fn_set_blip_sprite == 0
    {
        return false;
    }
    let Some(fn_addr) = base.checked_add(rvas.fn_set_blip_sprite) else {
        return false;
    };
    // SAFETY: verified `set_blip_sprite(u32 handle, u32 sprite_hash, u8 flag)` (`0x01544690`).
    let f: extern "system" fn(u32, u32, u8) = unsafe { core::mem::transmute(fn_addr as usize) };
    f(handle, sprite_hash, 1);
    true
}

/// Sets a blip's icon scale (`HUD::SET_BLIP_SCALE`, `0x044F7DB0`).
pub fn set_blip_scale(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: u32,
    scale: f32,
) -> bool {
    if (base as usize) < USER_MIN_ADDR
        || handle == 0
        || rvas.fn_set_blip_scale == 0
        || !scale.is_finite()
        || scale <= 0.0
    {
        return false;
    }
    let Some(fn_addr) = base.checked_add(rvas.fn_set_blip_scale) else {
        return false;
    };
    // SAFETY: verified `set_blip_scale(u32 handle, f32 scale) -> u8` (`0x044F7DB0`).
    let f: extern "system" fn(u32, f32) -> u8 = unsafe { core::mem::transmute(fn_addr as usize) };
    f(handle, scale) != 0
}

/// Ensures a live `CBlip` is long-range (visible map-wide on both pause map and
/// radar at any distance) by clearing any finite short-range cutoff stored at
/// `CBlip + 0x10C` (`max_display_distance`, default `f32::MAX`).
pub fn ensure_blip_long_range(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: u32,
) -> bool {
    let cblip = lookup_blip_handle(gt, base, rvas, handle) as usize;
    if cblip < USER_MIN_ADDR {
        return false;
    }
    if veh_read::<u8>(cblip + OFF_CBLIP_IS_INITIALIZED) != Some(1) {
        return false;
    }
    let Some(cur_range) = veh_read::<f32>(cblip + OFF_CBLIP_MAX_DISPLAY_DIST) else {
        return false;
    };
    // Only touch the field if a finite short-range cutoff is present; `f32::MAX` is already map-wide.
    if cur_range.is_finite() && cur_range > 0.0 && cur_range < 1_000_000.0 {
        return veh_write::<f32>(cblip + OFF_CBLIP_MAX_DISPLAY_DIST, f32::MAX);
    }
    true
}

fn blip_dtor_only(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    res: &mut ScriptResourceBlip,
) {
    if (base as usize) >= USER_MIN_ADDR
        && rvas.fn_blip_dtor_res != 0
        && let Some(fn_addr) = base.checked_add(rvas.fn_blip_dtor_res)
    {
        // SAFETY: verified `CScriptResource_Blip::~CScriptResource_Blip` (`0x01AAEF80`).
        let dtor: extern "system" fn(*mut ScriptResourceBlip) =
            unsafe { core::mem::transmute(fn_addr as usize) };
        dtor(res);
    }
}

/// Destroys a live [`OwnedBlip`] cleanly on the game thread and unlinks its
/// weak entity reference before freeing the heap allocation.
///
/// If the engine already deleted the underlying `CBlip` (for example because
/// the attached copy ped was despawned earlier in the same frame), safely skips
/// `blip_destroy_res` and runs only the weak-ref destructor.
pub fn destroy_blip(gt: &GameThread, base: u64, rvas: &RvaTable, mut blip: OwnedBlip) {
    let still_live = is_blip_live(gt, base, rvas, blip.handle);
    if still_live {
        if (base as usize) >= USER_MIN_ADDR
            && rvas.fn_blip_destroy_res != 0
            && let Some(fn_addr) = base.checked_add(rvas.fn_blip_destroy_res)
        {
            // SAFETY: verified `CScriptResource_Blip::Destroy` (`0x058EF0B0`), zero TLS.
            let destroy: extern "system" fn(*mut ScriptResourceBlip) =
                unsafe { core::mem::transmute(fn_addr as usize) };
            destroy(blip.res.as_mut());
        }
    } else {
        blip.res.words[2] = 0;
    }
    blip_dtor_only(gt, base, rvas, blip.res.as_mut());
}

/// Cleans up an [`OwnedBlip`] whose handle is already known to be absent from
/// `g_BlipManager` (zeroes handle and unlinks weak entity reference).
pub fn destroy_vanished_blip(gt: &GameThread, base: u64, rvas: &RvaTable, mut blip: OwnedBlip) {
    blip.res.words[2] = 0;
    blip_dtor_only(gt, base, rvas, blip.res.as_mut());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_blip_label_cleans_trims_truncates_and_falls_back() {
        assert_eq!(sanitize_blip_label("  Lucia \r\n\0 ", 48), "Lucia");
        assert_eq!(sanitize_blip_label("   \0\t\n ", 48), "Player");
        assert_eq!(sanitize_blip_label("ShortName", 16), "ShortName");

        let trunc = sanitize_blip_label("A Very Long Player Display Name Indeed", 16);
        assert!(trunc.ends_with("..."), "got {trunc:?}");
        assert!(trunc.chars().count() <= 16, "got {trunc:?}");

        // Unicode-safe truncation (never panics on multi-byte chars).
        let uni = sanitize_blip_label("Élodie·Ángel·José·María", 10);
        assert!(uni.ends_with("..."), "got {uni:?}");
        assert!(uni.chars().count() <= 10, "got {uni:?}");

        // Tiny limit <= 3 omits ellipsis cleanly.
        assert_eq!(sanitize_blip_label("Hello", 3), "Hel");
    }

    #[test]
    fn peer_color_hash_is_deterministic_and_cycles_palette() {
        assert_eq!(peer_color_hash(1), PEER_BLIP_COLOR_HASHES[0]);
        assert_eq!(peer_color_hash(2), PEER_BLIP_COLOR_HASHES[1]);
        assert_eq!(
            peer_color_hash(1 + PEER_BLIP_COLOR_HASHES.len() as u16),
            PEER_BLIP_COLOR_HASHES[0]
        );
        // player_id == 0 does not underflow.
        assert_eq!(peer_color_hash(0), PEER_BLIP_COLOR_HASHES[0]);
    }

    #[test]
    fn capabilities_reflect_populated_rvas() {
        let empty = RvaTable::default();
        let caps_empty = BlipCapabilities::from_rvas(&empty);
        assert!(!caps_empty.any_create());
        assert!(BlipCapabilities::missing_core_reason(&empty).is_some());

        let json = r#"{
            "globals": {
                "blip_style_coop_player": "0x4849BA91",
                "blip_style_coop_fallback": "0xFAAB68A9"
            },
            "functions": {
                "blip_add_for_entity_res": "0x029E97C0",
                "blip_add_for_coords_res": "0x029E9930",
                "blip_destroy_res": "0x058EF0B0",
                "blip_dtor_res": "0x01AAEF80",
                "blip_lookup_handle": "0x015446D0",
                "set_blip_coords": "0x044EF2D0",
                "set_blip_sprite": "0x01544690",
                "set_blip_scale": "0x044F7DB0",
                "blip_text_ctor": "0x0375E010",
                "blip_set_text_direct": "0x00C1B770",
                "blip_text_dtor": "0x00C1B950",
                "blip_set_text_by_hash": "0x020F47F0",
                "blip_override_colour_inner": "0x029E9CB0"
            }
        }"#;
        let full = RvaTable::from_json_str(json, "test");
        let caps = BlipCapabilities::from_rvas(&full);
        assert!(caps.can_entity);
        assert!(caps.can_coords);
        assert!(caps.can_move);
        assert!(caps.can_text);
        assert!(caps.can_text_by_hash);
        assert!(caps.can_color);
        assert!(caps.can_sprite);
        assert!(caps.can_scale);
        assert!(BlipCapabilities::missing_core_reason(&full).is_none());
    }
}
