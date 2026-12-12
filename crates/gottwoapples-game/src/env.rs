// SPDX-License-Identifier: GPL-3.0-or-later
//! Game-thread clock and weather helpers for GotTwoApples MP.
//!
//! Ported from Menyoo's verified trainer/hook clock and weather routines
//! (`src/trainer.rs`, `src/hook.rs`):
//! - Clock reads/writes target `g_Clock::ms_dateTime` (`clock_datetime` +
//!   `clock_hour`/`clock_minute`/`clock_second`) and invoke `clock_set_time`
//!   when available.
//! - Weather reads inspect `g_Weather` (`weather_struct` count at `+0x00` and
//!   `weather_next_type` at `+0x314`; live composite weathers are IDs `17..=167`).
//! - Weather writes use the engine's "set now and keep" path
//!   `weather_set_persist(type, 2)` after clearing `weather_set_lock(0)`, which
//!   also re-reads precipitation/rain/hail/fog settings into live state.
//! - Weather release clears the lock, scripted weather, and persisted override
//!   and restores the natural regional cycle.
//!
//! Every public helper requires `&`[`GameThread`] so off-thread workers cannot
//! touch RAGE world state or invoke engine functions off the main simulation
//! thread.

use crate::entity::GameThread;
use crate::mem::{USER_MIN_ADDR, veh_read, veh_write};
use crate::rva::RvaTable;

/// Mode flag passed to `weather_set_persist(weather_id, 2)` ("set now and keep",
/// refreshing live precipitation/rain/hail/fog parameters).
const WEATHER_PERSIST_MODE_NOW_AND_KEEP: u32 = 2;

/// Default struct offsets (1.0.2.1) used only if absent from `rvas.json`.
const DEFAULT_CLOCK_HOUR_OFF: u64 = 0x10;
const DEFAULT_CLOCK_MINUTE_OFF: u64 = 0x14;
const DEFAULT_CLOCK_SECOND_OFF: u64 = 0x18;
const DEFAULT_WEATHER_PREV_TYPE_OFF: u64 = 0x310;
const DEFAULT_WEATHER_NEXT_TYPE_OFF: u64 = 0x314;
const DEFAULT_WEATHER_INTERP_OFF: u64 = 0x318;
const DEFAULT_WEATHER_FORCE_LOCK_OFF: u64 = 0x350;

#[inline]
fn lookup_rva(rvas: &RvaTable, key: &str, fallback: u64) -> Option<u64> {
    rvas.get(key).or_else(|| (fallback != 0).then_some(fallback))
}

#[inline]
fn resolve_addr(title_base: u64, rva: u64) -> Option<usize> {
    if title_base < USER_MIN_ADDR as u64 || rva == 0 {
        return None;
    }
    let addr = title_base.checked_add(rva)?;
    usize::try_from(addr).ok()
}

/// Reads the current in-game clock `(hour, minute)` (`0..=23`, `0..=59`) from
/// `g_Clock::ms_dateTime` via syscall-free VEH-guarded loads.
///
/// Returns `None` if `title_base` or `clock_datetime` is missing, unreadable,
/// or holds an out-of-range hour/minute.
pub fn read_clock(_gt: &GameThread, title_base: u64, rvas: &RvaTable) -> Option<(u8, u8)> {
    let clock_rva = lookup_rva(rvas, "clock_datetime", rvas.clock_datetime)?;
    let cb = resolve_addr(title_base, clock_rva)?;
    let hour_off =
        lookup_rva(rvas, "clock_hour", rvas.clock_hour).unwrap_or(DEFAULT_CLOCK_HOUR_OFF) as usize;
    let min_off = lookup_rva(rvas, "clock_minute", rvas.clock_minute)
        .unwrap_or(DEFAULT_CLOCK_MINUTE_OFF) as usize;

    let h = veh_read::<i32>(cb.checked_add(hour_off)?)?;
    let m = veh_read::<i32>(cb.checked_add(min_off)?)?;
    if (0..24).contains(&h) && (0..60).contains(&m) {
        Some((h as u8, m as u8))
    } else {
        None
    }
}

/// Sets the in-game clock to `(hour, minute, second)` on the main simulation
/// thread.
///
/// Prefers the native engine function `clock_set_time(h, m, s)` when resolved
/// from `rvas.json`, falling back to direct VEH-guarded writes into
/// `g_Clock::ms_dateTime` (`trainer::direct_set_clock_time`).
pub fn set_clock(
    _gt: &GameThread,
    title_base: u64,
    rvas: &RvaTable,
    hour: u8,
    minute: u8,
    second: u8,
) -> bool {
    if title_base < USER_MIN_ADDR as u64 {
        return false;
    }
    let h = i32::from(hour).rem_euclid(24);
    let m = i32::from(minute).rem_euclid(60);
    let s = i32::from(second).rem_euclid(60);

    if let Some(fn_rva) = lookup_rva(rvas, "clock_set_time", rvas.fn_clock_set_time)
        && let Some(addr) = resolve_addr(title_base, fn_rva)
    {
        // SAFETY: Caller holds `&GameThread` (RAGE main simulation thread) and
        // `clock_set_time` has verified Win64 ABI `fn(i32, i32, i32)`.
        let f: extern "system" fn(i32, i32, i32) = unsafe { core::mem::transmute(addr) };
        f(h, m, s);
        return true;
    }

    let Some(clock_rva) = lookup_rva(rvas, "clock_datetime", rvas.clock_datetime) else {
        return false;
    };
    let Some(cb) = resolve_addr(title_base, clock_rva) else {
        return false;
    };
    let hour_off =
        lookup_rva(rvas, "clock_hour", rvas.clock_hour).unwrap_or(DEFAULT_CLOCK_HOUR_OFF) as usize;
    let min_off = lookup_rva(rvas, "clock_minute", rvas.clock_minute)
        .unwrap_or(DEFAULT_CLOCK_MINUTE_OFF) as usize;
    let sec_off = lookup_rva(rvas, "clock_second", rvas.clock_second)
        .unwrap_or(DEFAULT_CLOCK_SECOND_OFF) as usize;

    let (Some(ah), Some(am), Some(as_)) = (
        cb.checked_add(hour_off),
        cb.checked_add(min_off),
        cb.checked_add(sec_off),
    ) else {
        return false;
    };
    let ok1 = veh_write::<i32>(ah, h);
    let ok2 = veh_write::<i32>(am, m);
    let ok3 = veh_write::<i32>(as_, s);
    ok1 && ok2 && ok3
}

/// Reads whether the game clock is currently paused (`clock_pause_flag` bit 0).
pub fn read_clock_paused(_gt: &GameThread, title_base: u64, rvas: &RvaTable) -> Option<bool> {
    let rva = lookup_rva(rvas, "clock_pause_flag", rvas.clock_pause_flag)?;
    let addr = resolve_addr(title_base, rva)?;
    let raw = veh_read::<u8>(addr)?;
    Some((raw & 1) != 0)
}

/// Pauses or resumes the game clock via `clock_pause_flag` bit 0.
pub fn set_clock_paused(
    _gt: &GameThread,
    title_base: u64,
    rvas: &RvaTable,
    paused: bool,
) -> bool {
    let Some(rva) = lookup_rva(rvas, "clock_pause_flag", rvas.clock_pause_flag) else {
        return false;
    };
    let Some(addr) = resolve_addr(title_base, rva) else {
        return false;
    };
    let Some(cur) = veh_read::<u8>(addr) else {
        return false;
    };
    let next = if paused { cur | 1 } else { cur & !1 };
    veh_write::<u8>(addr, next)
}

/// Reads the current target weather type ID from `g_Weather` (`weather_next_type`),
/// validated against the live weather type count at `g_Weather + 0x00`.
///
/// Real in-game composite weathers are IDs `17..=167` within the table count.
pub fn read_weather(_gt: &GameThread, title_base: u64, rvas: &RvaTable) -> Option<i32> {
    let ws_rva = lookup_rva(rvas, "weather_struct", rvas.weather_struct)?;
    let wb = resolve_addr(title_base, ws_rva)?;
    let next_off = lookup_rva(rvas, "weather_next_type", rvas.weather_next_type)
        .unwrap_or(DEFAULT_WEATHER_NEXT_TYPE_OFF) as usize;

    let count = veh_read::<u32>(wb)?;
    let next = veh_read::<i32>(wb.checked_add(next_off)?)?;
    (count > 0 && next >= 0 && (next as u32) < count).then_some(next)
}

/// Offset of the weather type array pointer inside `g_Weather` (`rvas.json`
/// `weather_types_ptr_off`), and the size of one weather type entry.
const DEFAULT_WEATHER_TYPES_PTR_OFF: u64 = 0x38;
const WEATHER_TYPE_STRIDE: usize = 0x38;
/// More weather types than this means the table pointer is wrong.
const MAX_WEATHER_TYPES: u32 = 512;

/// Reads the name hash of every weather type in `g_Weather`, in ID order (the first `u32` of
/// each `0x38`-byte entry is the lowercase joaat hash of the type's name). Match them with
/// [`crate::weather_names`].
pub fn read_weather_type_hashes(
    _gt: &GameThread,
    title_base: u64,
    rvas: &RvaTable,
) -> Option<Vec<u32>> {
    let ws_rva = lookup_rva(rvas, "weather_struct", rvas.weather_struct)?;
    let wb = resolve_addr(title_base, ws_rva)?;
    let ptr_off = rvas
        .get("weather_types_ptr_off")
        .unwrap_or(DEFAULT_WEATHER_TYPES_PTR_OFF) as usize;
    let count = veh_read::<u32>(wb)?;
    if count == 0 || count > MAX_WEATHER_TYPES {
        return None;
    }
    let arr = veh_read::<u64>(wb.checked_add(ptr_off)?)?;
    if arr < USER_MIN_ADDR as u64 {
        return None;
    }
    (0..count as usize)
        .map(|i| veh_read::<u32>((arr as usize).checked_add(i * WEATHER_TYPE_STRIDE)?))
        .collect()
}

fn call_weather_set_lock(title_base: u64, rvas: &RvaTable, lock: bool) -> bool {
    if let Some(lock_rva) = rvas.get("weather_set_lock")
        && let Some(addr) = resolve_addr(title_base, lock_rva)
    {
        // SAFETY: Caller holds `&GameThread`; `weather_set_lock` takes `u8`.
        let f: extern "system" fn(u8) = unsafe { core::mem::transmute(addr) };
        f(u8::from(lock));
        return true;
    }
    false
}

/// Sets and persists the weather to `weather_id` on the main simulation thread.
///
/// Ported from `hook.rs::apply_weather`: validates `0 <= weather_id < count`
/// against `g_Weather`, unlocks any active weather lock via `weather_set_lock(0)`,
/// and invokes `weather_set_persist(weather_id, 2)` ("set now and keep", which
/// also updates live rain/hail/fog precipitation parameters).
///
/// Falls back to `force_weather(id, id, 0.0, 1)` or direct `g_Weather` writes
/// when `weather_set_persist` is absent from `rvas.json`.
pub fn set_weather_persist(
    _gt: &GameThread,
    title_base: u64,
    rvas: &RvaTable,
    weather_id: i32,
) -> bool {
    if title_base < USER_MIN_ADDR as u64 || weather_id < 0 {
        return false;
    }
    let Some(ws_rva) = lookup_rva(rvas, "weather_struct", rvas.weather_struct) else {
        return false;
    };
    let Some(wb) = resolve_addr(title_base, ws_rva) else {
        return false;
    };
    let Some(count) = veh_read::<u32>(wb) else {
        return false;
    };
    if count == 0 || (weather_id as u32) >= count {
        return false;
    }

    if let Some(persist_rva) =
        lookup_rva(rvas, "weather_set_persist", rvas.fn_weather_set_persist)
        && let Some(addr) = resolve_addr(title_base, persist_rva)
    {
        let _ = call_weather_set_lock(title_base, rvas, false);
        // SAFETY: Caller holds `&GameThread`; `weather_set_persist` has verified
        // Win64 ABI `fn(i32, u32)` and `weather_id` is bounds-checked `< count`.
        let f: extern "system" fn(i32, u32) = unsafe { core::mem::transmute(addr) };
        f(weather_id, WEATHER_PERSIST_MODE_NOW_AND_KEEP);
        return true;
    }

    if let Some(force_rva) = lookup_rva(rvas, "force_weather", rvas.fn_force_weather)
        && let Some(addr) = resolve_addr(title_base, force_rva)
    {
        // SAFETY: Caller holds `&GameThread`; `force_weather` has verified
        // Win64 ABI `fn(i32, i32, f32, u8)` and `weather_id` is `< count`.
        let f: extern "system" fn(i32, i32, f32, u8) = unsafe { core::mem::transmute(addr) };
        f(weather_id, weather_id, 0.0, 1);
        return true;
    }

    let prev_off = lookup_rva(rvas, "weather_prev_type", rvas.weather_prev_type)
        .unwrap_or(DEFAULT_WEATHER_PREV_TYPE_OFF) as usize;
    let next_off = lookup_rva(rvas, "weather_next_type", rvas.weather_next_type)
        .unwrap_or(DEFAULT_WEATHER_NEXT_TYPE_OFF) as usize;
    let interp_off = lookup_rva(rvas, "weather_interp", rvas.weather_interp)
        .unwrap_or(DEFAULT_WEATHER_INTERP_OFF) as usize;
    let lock_off = lookup_rva(rvas, "weather_force_lock", rvas.weather_force_lock)
        .unwrap_or(DEFAULT_WEATHER_FORCE_LOCK_OFF) as usize;

    let (Some(ap), Some(an), Some(ai), Some(al)) = (
        wb.checked_add(prev_off),
        wb.checked_add(next_off),
        wb.checked_add(interp_off),
        wb.checked_add(lock_off),
    ) else {
        return false;
    };
    let ok1 = veh_write::<i32>(ap, weather_id);
    let ok2 = veh_write::<i32>(an, weather_id);
    let ok3 = veh_write::<f32>(ai, 0.0);
    let ok4 = veh_write::<u8>(al, 1);
    ok1 && ok2 && ok3 && ok4
}

/// Releases any forced/persisted/scripted weather override and restores the
/// game's natural weather cycle on the main simulation thread.
///
/// Ported from `hook.rs::release_weather_script`: unlocks weather via
/// `weather_set_lock(0)`, clears any scripted override (`weather_clear_scripted`),
/// clears the persisted weather (`weather_clear_persist`), and restores the
/// natural cycle (`weather_restore_cycle`).
pub fn release_weather(_gt: &GameThread, title_base: u64, rvas: &RvaTable) -> bool {
    if title_base < USER_MIN_ADDR as u64 {
        return false;
    }

    let mut ran = call_weather_set_lock(title_base, rvas, false);
    for (key, fallback) in [
        ("weather_clear_scripted", 0u64),
        ("weather_clear_persist", rvas.fn_weather_clear_persist),
        ("weather_restore_cycle", rvas.fn_weather_restore_cycle),
    ] {
        if let Some(rva) = lookup_rva(rvas, key, fallback)
            && let Some(addr) = resolve_addr(title_base, rva)
        {
            // SAFETY: Caller holds `&GameThread`; each weather clear/restore
            // entry point has verified zero-argument Win64 ABI `fn()`.
            let f: extern "system" fn() = unsafe { core::mem::transmute(addr) };
            f();
            ran = true;
        }
    }

    if !ran
        && let Some(ws_rva) = lookup_rva(rvas, "weather_struct", rvas.weather_struct)
        && let Some(wb) = resolve_addr(title_base, ws_rva)
    {
        let lock_off = lookup_rva(rvas, "weather_force_lock", rvas.weather_force_lock)
            .unwrap_or(DEFAULT_WEATHER_FORCE_LOCK_OFF) as usize;
        if let Some(al) = wb.checked_add(lock_off) {
            ran = veh_write::<u8>(al, 0);
        }
    }

    ran
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::VehGuard;
    use std::sync::Mutex;

    static CALL_LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn clear_log() {
        CALL_LOG.lock().unwrap().clear();
    }

    fn take_log() -> Vec<String> {
        std::mem::take(&mut *CALL_LOG.lock().unwrap())
    }

    extern "system" fn stub_clock_set_time(h: i32, m: i32, s: i32) {
        CALL_LOG
            .lock()
            .unwrap()
            .push(format!("clock_set_time({h},{m},{s})"));
    }

    extern "system" fn stub_weather_set_lock(lock: u8) {
        CALL_LOG
            .lock()
            .unwrap()
            .push(format!("weather_set_lock({lock})"));
    }

    extern "system" fn stub_weather_set_persist(wid: i32, mode: u32) {
        CALL_LOG
            .lock()
            .unwrap()
            .push(format!("weather_set_persist({wid},{mode})"));
    }

    extern "system" fn stub_weather_clear_scripted() {
        CALL_LOG
            .lock()
            .unwrap()
            .push("weather_clear_scripted()".into());
    }

    extern "system" fn stub_weather_clear_persist() {
        CALL_LOG
            .lock()
            .unwrap()
            .push("weather_clear_persist()".into());
    }

    extern "system" fn stub_weather_restore_cycle() {
        CALL_LOG
            .lock()
            .unwrap()
            .push("weather_restore_cycle()".into());
    }

    fn rvas_from_pairs(pairs: &[(&str, u64)]) -> RvaTable {
        let mut json = String::from("{");
        for (i, (k, v)) in pairs.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&format!("\"{k}\": \"0x{v:x}\""));
        }
        json.push('}');
        RvaTable::from_json_str(&json, "test")
    }

    #[test]
    fn read_and_direct_write_clock_and_pause_flag() {
        let _veh = VehGuard::install().expect("install VEH");
        let gt = unsafe { GameThread::assert_current_thread() };

        let mut clock_buf = vec![0u8; 0x40];
        let mut pause_byte = 0u8;
        let base = USER_MIN_ADDR as u64;
        let clock_rva = (clock_buf.as_ptr() as u64) - base;
        let pause_rva = ((&raw mut pause_byte) as u64) - base;

        let rvas = rvas_from_pairs(&[
            ("clock_datetime", clock_rva),
            ("clock_hour", 0x10),
            ("clock_minute", 0x14),
            ("clock_second", 0x18),
            ("clock_pause_flag", pause_rva),
        ]);

        // Initial zeros -> 00:00.
        assert_eq!(read_clock(&gt, base, &rvas), Some((0, 0)));
        assert_eq!(read_clock_paused(&gt, base, &rvas), Some(false));

        // Direct fallback write updates hour/minute/second.
        assert!(set_clock(&gt, base, &rvas, 18, 45, 30));
        assert_eq!(read_clock(&gt, base, &rvas), Some((18, 45)));
        let sec = i32::from_le_bytes(clock_buf[0x18..0x1C].try_into().unwrap());
        assert_eq!(sec, 30);

        // Pause flag toggle preserves upper bits.
        pause_byte = 0xA0;
        assert!(set_clock_paused(&gt, base, &rvas, true));
        assert_eq!(pause_byte, 0xA1);
        assert_eq!(read_clock_paused(&gt, base, &rvas), Some(true));
        assert!(set_clock_paused(&gt, base, &rvas, false));
        assert_eq!(pause_byte, 0xA0);
        assert_eq!(read_clock_paused(&gt, base, &rvas), Some(false));

        // Out-of-range clock returns None.
        clock_buf[0x10..0x14].copy_from_slice(&99i32.to_le_bytes());
        assert_eq!(read_clock(&gt, base, &rvas), None);
    }

    #[test]
    fn set_clock_prefers_native_fn_when_present() {
        let _veh = VehGuard::install().expect("install VEH");
        let gt = unsafe { GameThread::assert_current_thread() };
        clear_log();

        let base = USER_MIN_ADDR as u64;
        let fn_rva = (stub_clock_set_time as *const () as usize as u64) - base;
        let rvas = rvas_from_pairs(&[("clock_set_time", fn_rva)]);

        assert!(set_clock(&gt, base, &rvas, 23, 59, 0));
        assert_eq!(take_log(), vec!["clock_set_time(23,59,0)"]);
    }

    #[test]
    fn weather_read_bounds_and_persist_and_release_call_order() {
        let _veh = VehGuard::install().expect("install VEH");
        let gt = unsafe { GameThread::assert_current_thread() };
        clear_log();

        let mut weather_buf = vec![0u8; 0x400];
        // g_Weather + 0x00 = weather count (168 composite weathers).
        weather_buf[0..4].copy_from_slice(&168u32.to_le_bytes());
        // g_Weather + 0x314 = current next weather ID (44 = rain + thunder).
        weather_buf[0x314..0x318].copy_from_slice(&44i32.to_le_bytes());

        let base = USER_MIN_ADDR as u64;
        let ws_rva = (weather_buf.as_ptr() as u64) - base;
        let lock_rva = (stub_weather_set_lock as *const () as usize as u64) - base;
        let persist_rva = (stub_weather_set_persist as *const () as usize as u64) - base;
        let clear_scripted_rva =
            (stub_weather_clear_scripted as *const () as usize as u64) - base;
        let clear_persist_rva = (stub_weather_clear_persist as *const () as usize as u64) - base;
        let restore_cycle_rva = (stub_weather_restore_cycle as *const () as usize as u64) - base;

        let rvas = rvas_from_pairs(&[
            ("weather_struct", ws_rva),
            ("weather_next_type", 0x314),
            ("weather_set_lock", lock_rva),
            ("weather_set_persist", persist_rva),
            ("weather_clear_scripted", clear_scripted_rva),
            ("weather_clear_persist", clear_persist_rva),
            ("weather_restore_cycle", restore_cycle_rva),
        ]);

        // Reads composite weather ID 44.
        assert_eq!(read_weather(&gt, base, &rvas), Some(44));

        // Rejects negative and out-of-range weather IDs without calling native fns.
        assert!(!set_weather_persist(&gt, base, &rvas, -1));
        assert!(!set_weather_persist(&gt, base, &rvas, 168));
        assert!(take_log().is_empty());

        // Valid composite weather ID unlocks then invokes weather_set_persist(id, 2).
        assert!(set_weather_persist(&gt, base, &rvas, 148));
        assert_eq!(
            take_log(),
            vec!["weather_set_lock(0)", "weather_set_persist(148,2)"]
        );

        // Release invokes unlock, clear_scripted, clear_persist, restore_cycle in order.
        assert!(release_weather(&gt, base, &rvas));
        assert_eq!(
            take_log(),
            vec![
                "weather_set_lock(0)",
                "weather_clear_scripted()",
                "weather_clear_persist()",
                "weather_restore_cycle()",
            ]
        );

        // Out-of-range weather in memory yields None.
        weather_buf[0x314..0x318].copy_from_slice(&200i32.to_le_bytes());
        assert_eq!(read_weather(&gt, base, &rvas), None);
    }

    #[test]
    fn config_rvas_json_exposes_all_env_keys_via_get() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("config")
            .join("rvas.json");
        let rvas = RvaTable::load_from_file(&path).expect("load config/rvas.json");
        for key in [
            "clock_datetime",
            "clock_hour",
            "clock_minute",
            "clock_second",
            "clock_pause_flag",
            "clock_set_time",
            "weather_struct",
            "weather_prev_type",
            "weather_next_type",
            "weather_interp",
            "weather_force_lock",
            "weather_set_lock",
            "weather_clear_scripted",
            "weather_set_persist",
            "weather_clear_persist",
            "weather_restore_cycle",
            "force_weather",
        ] {
            assert!(
                rvas.get(key).is_some(),
                "expected non-zero RVA for '{key}' in config/rvas.json"
            );
        }
    }
}
