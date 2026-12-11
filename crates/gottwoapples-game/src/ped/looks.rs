//! MetaPed appearance (outfit + worn clothing items) reading, diffing, encoding,
//! and asynchronous non-blocking per-ped apply queue for GotTwoApples MP.
//!
//! Pure logic ([`PedLooks`], [`plan_dress`], [`encode_looks_bytes`],
//! [`decode_looks_bytes`], [`MetaPedItemQueue`], [`MissingRvaLogOnce`]) has zero
//! game-memory dependencies and is unit-tested headlessly.
//!
//! Game-thread helpers ([`read_ped_looks`], [`read_ped_outfit_hash`],
//! [`read_worn_items`], [`apply_ped_outfit`], [`remove_ped_categories`],
//! [`step_metaped_item_queue`]) mirror the proven MetaPed paths verified in
//! `docs/research/looks/NOTES.md` (§1 Q1, §3, P1–P7):
//! - `apply_metaped_item_direct` (`0x019E4E60`) and `stream_and_apply_metaped_outfit`
//!   (`0x02797AE0`) have no `local_player_ped` check and work on any pooled `CPed*`.
//! - Engine core (`0x02778520`, P2) rejects applies when `>= 24` requests are pending
//!   on one ped or `>= 256` globally; [`MetaPedItemQueue`] enforces strict caps well
//!   below those limits (`MAX_PENDING_PER_PED = 20`, `MAX_PENDING_GLOBAL = 128`) and
//!   spaces commits with `APPLY_COOLDOWN_TICKS = 4`.
//! - Every mutating helper explicitly refuses to touch `local_player_ped`.

use std::collections::{HashMap, VecDeque};

use crate::entity::GameThread;
use crate::mem::{USER_MIN_ADDR, veh_read};
use crate::ped::{PedContext, read_entity_field};
use crate::rva::RvaTable;

// ---------------------------------------------------------------------------
// Limits & engine constants (docs/research/looks/NOTES.md §1 Q1, P2)
// ---------------------------------------------------------------------------

/// Maximum equipped removable MetaPed items captured/encoded per ped.
pub const MAX_LOOKS_ITEMS: usize = 48;

/// Maximum serialized byte size of [`encode_looks_bytes`] (`4 + 1 + 48 * 12 = 581`).
pub const MAX_ENCODED_LOOKS_BYTES: usize = 5 + MAX_LOOKS_ITEMS * 12;

/// Strict per-ped cap on pending MetaPed item requests (must stay `< 24` per NOTES P2).
pub const MAX_PENDING_PER_PED: usize = 20;

/// Strict global cap on pending MetaPed item requests across all copies (`< 256` per NOTES P2).
pub const MAX_PENDING_GLOBAL: usize = 128;

/// Maximum ticks to wait for a single MetaPed item handle to finish async streaming.
pub const ITEM_STREAM_TIMEOUT_TICKS: u16 = 90;

/// Minimum tick gap between consecutive `apply_metaped_item_direct` commits on the same ped.
pub const APPLY_COOLDOWN_TICKS: u64 = 4;

/// Default verified 1.0.2.1 `CMetaPedData` part list offsets (NOTES P7, `rvas-proposed.json`).
const DEFAULT_METAPED_PART_COUNT_OFF: u64 = 0x160;
const DEFAULT_METAPED_PART_BLOCKS_OFF: u64 = 0x168;
const DEFAULT_METAPED_PART_STRIDE: u64 = 0x28;
const DEFAULT_METAPED_PART_ITEM_OFF: u64 = 0x50;
const DEFAULT_METAPED_PART_CAT_OFF: u64 = 0x54;

// ---------------------------------------------------------------------------
// Pure appearance types, diffing, and compact encoding
// ---------------------------------------------------------------------------

/// One worn removable MetaPed item (base body parts excluded).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WornItem {
    /// Item catalog JOAAT hash (`*(u32*)(item_def + 0x50)`).
    pub item_hash: u32,
    /// Colorway / material variation hash (`0` = default / unspecified).
    pub var_hash: u32,
    /// Slot / category JOAAT hash (`*(u32*)(item_def + 0x54)`).
    pub category_hash: u32,
}

/// Complete MetaPed appearance snapshot (base outfit preset + worn overlay items).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PedLooks {
    /// Active outfit preset hash (`0` = none / unknown).
    pub outfit_hash: u32,
    /// Equipped removable MetaPed items (capped at [`MAX_LOOKS_ITEMS`]).
    pub items: Vec<WornItem>,
}

impl PedLooks {
    /// Returns `true` when neither an outfit hash nor any worn items are present.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.outfit_hash == 0 && self.items.is_empty()
    }

    /// Returns a normalized copy: drops zero-hash items, deduplicates by `item_hash`,
    /// sorts deterministically by `(category_hash, item_hash, var_hash)`, and caps to
    /// [`MAX_LOOKS_ITEMS`].
    pub fn canonicalized(&self) -> Self {
        let mut items: Vec<WornItem> = Vec::with_capacity(self.items.len().min(MAX_LOOKS_ITEMS));
        for &it in &self.items {
            if it.item_hash == 0 {
                continue;
            }
            if items.iter().any(|prev| prev.item_hash == it.item_hash) {
                continue;
            }
            items.push(it);
        }
        items.sort_unstable_by_key(|i| (i.category_hash, i.item_hash, i.var_hash));
        items.truncate(MAX_LOOKS_ITEMS);
        Self {
            outfit_hash: self.outfit_hash,
            items,
        }
    }
}

/// Compact little-endian encoding of [`PedLooks`]:
/// `outfit_hash: u32`, `count: u8`, then `count` tuples of `(item_hash, var_hash, category_hash)`.
///
/// Always canonicalizes and caps at [`MAX_LOOKS_ITEMS`] so the returned buffer never exceeds
/// [`MAX_ENCODED_LOOKS_BYTES`].
pub fn encode_looks_bytes(looks: &PedLooks) -> Vec<u8> {
    let canon = looks.canonicalized();
    let count = canon.items.len().min(MAX_LOOKS_ITEMS);
    let mut out = Vec::with_capacity(5 + count * 12);
    out.extend_from_slice(&canon.outfit_hash.to_le_bytes());
    out.push(count as u8);
    for it in &canon.items[..count] {
        out.extend_from_slice(&it.item_hash.to_le_bytes());
        out.extend_from_slice(&it.var_hash.to_le_bytes());
        out.extend_from_slice(&it.category_hash.to_le_bytes());
    }
    out
}

/// Decodes bytes produced by [`encode_looks_bytes`], rejecting truncated, oversized,
/// or trailing-garbage inputs.
pub fn decode_looks_bytes(bytes: &[u8]) -> Option<PedLooks> {
    if bytes.len() < 5 || bytes.len() > MAX_ENCODED_LOOKS_BYTES {
        return None;
    }
    let outfit_hash = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let count = usize::from(bytes[4]);
    if count > MAX_LOOKS_ITEMS {
        return None;
    }
    let expected = 5 + count * 12;
    if bytes.len() != expected {
        return None;
    }
    let mut items = Vec::with_capacity(count);
    let mut off = 5usize;
    for _ in 0..count {
        let item_hash =
            u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        let var_hash = u32::from_le_bytes([
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ]);
        let category_hash = u32::from_le_bytes([
            bytes[off + 8],
            bytes[off + 9],
            bytes[off + 10],
            bytes[off + 11],
        ]);
        off += 12;
        if item_hash != 0 {
            items.push(WornItem {
                item_hash,
                var_hash,
                category_hash,
            });
        }
    }
    Some(PedLooks { outfit_hash, items })
}

/// Diff result describing what to add and remove on a remote copy so it matches `want`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DressPlan {
    /// Items the copy lacks (or wears in the wrong colorway), as `(item_hash, var_hash)`.
    pub put_on: Vec<(u32, u32)>,
    /// Categories the copy wears that the remote player does NOT wear.
    pub take_off: Vec<u32>,
    /// Number of wanted items already present on the copy (regardless of variation).
    pub worn: usize,
    /// Number of items present on the copy that are not in `want`.
    pub extra: usize,
}

impl DressPlan {
    /// Returns `true` when nothing needs to be put on or taken off.
    #[inline]
    pub fn is_satisfied(&self) -> bool {
        self.put_on.is_empty() && self.take_off.is_empty()
    }
}

/// Computes the exact delta between `want` (remote player's looks) and `worn` (copy's
/// currently equipped removable MetaPed items).
///
/// Ported from the proven co-op planner (`src/coop.rs:3779`):
/// - Items are queued unless the copy already wears the same `item_hash` with matching
///   `var_hash` (a `0` variation on either side matches any variation).
/// - Categories are scheduled for removal (`take_off`) ONLY when `want.items` is a
///   complete list: non-empty AND strictly below [`MAX_LOOKS_ITEMS`] (an empty or capped
///   list may be incomplete and must never undress the copy).
pub fn plan_dress(want: &PedLooks, worn: &[WornItem]) -> DressPlan {
    let want_items: Vec<(u32, u32)> = want
        .items
        .iter()
        .filter(|i| i.item_hash != 0)
        .map(|i| (i.item_hash, i.var_hash))
        .collect();

    let mut plan = DressPlan::default();
    for &(item, var) in &want_items {
        let mut same_item = worn.iter().filter(|w| w.item_hash == item).peekable();
        if same_item.peek().is_some() {
            plan.worn += 1;
        }
        let exact_match = same_item.any(|w| w.var_hash == var || w.var_hash == 0 || var == 0);
        if !exact_match && !plan.put_on.contains(&(item, var)) {
            plan.put_on.push((item, var));
        }
    }

    let complete = !want_items.is_empty() && want.items.len() < MAX_LOOKS_ITEMS;
    for w in worn {
        if w.item_hash == 0 || want_items.iter().any(|&(i, _)| i == w.item_hash) {
            continue;
        }
        plan.extra += 1;
        if complete && w.category_hash != 0 && !plan.take_off.contains(&w.category_hash) {
            plan.take_off.push(w.category_hash);
        }
    }
    plan
}

/// Stack mode used when dressing remote copies item by item. Must stay `true`: non-stack
/// mode (`2`) replaces the copy's whole layer set with the single item being applied.
pub const REMOTE_COPY_STACK_MODE: bool = true;

/// Computes the engine `r8b` mode byte for `apply_metaped_item_direct`:
/// `2` (replace single item slot) for handle kind `1` in non-stack mode, `1` (additive merge)
/// otherwise. Never returns `0` (which strips the ped's body & clothing).
#[inline]
pub const fn metaped_apply_replace_flag(handle12b: &[u8; 12], stack_mode: bool) -> u8 {
    let handle_kind = handle12b[8] & 0x0F;
    if !stack_mode && handle_kind == 1 {
        2u8
    } else {
        1u8
    }
}

// ---------------------------------------------------------------------------
// Missing-RVA graceful degradation (log once per key)
// ---------------------------------------------------------------------------

/// Tracks which missing `rvas.json` keys have already been logged so graceful fallbacks
/// never spam the log file.
#[derive(Clone, Copy, Debug, Default)]
pub struct MissingRvaLogOnce {
    logged_bits: u32,
}

impl MissingRvaLogOnce {
    pub const fn new() -> Self {
        Self { logged_bits: 0 }
    }

    /// Marks `key` as logged and returns `true` only on the first occurrence.
    pub fn should_log(&mut self, key: &str) -> bool {
        let bit = match key {
            "get_ped_metaped_comp" => 1 << 0,
            "get_ped_metaped_data" => 1 << 1,
            "get_metaped_type" => 1 << 2,
            "lookup_metaped_outfit" => 1 << 3,
            "stream_and_apply_metaped_outfit" => 1 << 4,
            "apply_metaped_item_direct" => 1 << 5,
            "build_metaped_item_handle_12b" => 1 << 6,
            "request_metaped_handle_stream" => 1 << 7,
            "is_metaped_handle_loaded" => 1 << 8,
            "metaped_remove_categories" => 1 << 9,
            "meta_ped_outfit_store" => 1 << 10,
            _ => 1 << 31,
        };
        let fresh = (self.logged_bits & bit) == 0;
        self.logged_bits |= bit;
        fresh
    }
}

/// Returns the first missing `rvas.json` key required to read a ped's looks (`None` = ready).
pub fn check_read_rvas(rvas: &RvaTable) -> Option<&'static str> {
    if rvas.get("get_ped_metaped_data").is_none() {
        Some("get_ped_metaped_data")
    } else if rvas.get("get_ped_metaped_comp").is_none() {
        Some("get_ped_metaped_comp")
    } else {
        None
    }
}

/// Returns the first missing `rvas.json` key required to apply a MetaPed outfit (`None` = ready).
pub fn check_outfit_rvas(rvas: &RvaTable) -> Option<&'static str> {
    if rvas.get("lookup_metaped_outfit").is_none() {
        Some("lookup_metaped_outfit")
    } else if rvas.get("stream_and_apply_metaped_outfit").is_none()
        && rvas.get("apply_metaped_outfit_direct").is_none()
    {
        Some("stream_and_apply_metaped_outfit")
    } else {
        None
    }
}

/// Returns the first missing `rvas.json` key required for the item-by-item MetaPed path (`None` = ready).
pub fn check_item_rvas(rvas: &RvaTable) -> Option<&'static str> {
    if rvas.get("apply_metaped_item_direct").is_none()
        && rvas.get("apply_metaped_outfit_direct").is_none()
    {
        Some("apply_metaped_item_direct")
    } else if rvas.get("build_metaped_item_handle_12b").is_none() {
        Some("build_metaped_item_handle_12b")
    } else if rvas.get("request_metaped_handle_stream").is_none() {
        Some("request_metaped_handle_stream")
    } else if rvas.get("is_metaped_handle_loaded").is_none() {
        Some("is_metaped_handle_loaded")
    } else if rvas.get("get_ped_metaped_data").is_none() {
        Some("get_ped_metaped_data")
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Per-ped async streaming & apply queue (pure state machine + game ops trait)
// ---------------------------------------------------------------------------

/// Disposition of a single queued MetaPed item apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DressOutcome {
    /// Accepted by `apply_metaped_item_direct`.
    Applied,
    /// Rejected by `apply_metaped_item_direct`.
    Refused,
    /// Target ped was destroyed or vanished before its turn.
    PedGone,
    /// Target ped has no draw handler or `CMetaPedData` yet.
    NoMetaPed,
    /// Item does not belong to the copy's MetaPed catalog/body type.
    NotInCatalogue,
    /// Variation hash is invalid for `(mp_type, item_hash)`.
    BadVariation,
    /// `build_metaped_item_handle_12b` produced an empty handle.
    NoHandle,
    /// Async streaming did not complete within [`ITEM_STREAM_TIMEOUT_TICKS`].
    StreamTimedOut,
    /// Safety refusal: target ped was the local player ped.
    LocalPlayerBlocked,
}

impl DressOutcome {
    /// Short diagnostic label used in rate-limited failure logs.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Refused => "refused",
            Self::PedGone => "ped_gone",
            Self::NoMetaPed => "no_metaped",
            Self::NotInCatalogue => "not_in_catalogue",
            Self::BadVariation => "bad_variation",
            Self::NoHandle => "no_handle",
            Self::StreamTimedOut => "stream_timed_out",
            Self::LocalPlayerBlocked => "local_player_blocked",
        }
    }
}

/// Result of calling [`MetaPedItemQueue::enqueue`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnqueueResult {
    Queued,
    Duplicate,
    PedLimitReached,
    GlobalLimitReached,
    Invalid,
}

/// One completed item outcome produced by [`MetaPedItemQueue::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemStepOutcome {
    pub ped: u64,
    pub item_hash: u32,
    pub outcome: DressOutcome,
}

/// Abstraction over RAGE MetaPed streaming/apply natives so [`MetaPedItemQueue`] is
/// deterministically unit-tested without a live game.
pub trait MetaPedOps {
    /// Returns `true` if `ped` is the local player's ped (must NEVER be modified).
    fn is_local_player(&mut self, ped: u64) -> bool;
    /// Returns `true` if `ped` is currently live in the ped pool.
    fn is_ped_live(&mut self, ped: u64) -> bool;
    /// Returns `true` if `ped` has a valid draw handler (`[ped + 0x28] != 0`) and `CMetaPedData`.
    fn is_ped_drawable(&mut self, ped: u64) -> bool;
    /// Validates `(item_hash, var_hash)` against `ped`'s MetaPed catalog and builds the 12-byte handle.
    fn prepare_handle(
        &mut self,
        ped: u64,
        item_hash: u32,
        var_hash: u32,
    ) -> Result<[u8; 12], DressOutcome>;
    /// Non-blocking residency check (`is_metaped_handle_loaded`).
    fn is_handle_loaded(&mut self, handle12b: &[u8; 12]) -> bool;
    /// Non-blocking async stream request (`request_metaped_handle_stream`).
    fn request_handle_stream(&mut self, handle12b: &[u8; 12]);
    /// Enqueues the loaded item onto `ped` (`apply_metaped_item_direct`).
    fn apply_item_direct(&mut self, ped: u64, handle12b: &[u8; 12]) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QueuedItem {
    ped: u64,
    item_hash: u32,
    var_hash: u32,
}

#[derive(Clone, Copy, Debug)]
struct ActiveStream {
    ped: u64,
    item_hash: u32,
    var_hash: u32,
    handle12b: [u8; 12],
    ticks_left: u16,
}

/// Non-blocking per-ped MetaPed item streaming & apply queue.
///
/// Enforces:
/// - `< 24` pending requests per ped (`max_per_ped`, clamped to `<= 23`, default `20`);
/// - `< 256` pending requests globally (`max_global`, clamped to `<= 255`, default `128`);
/// - at most 1 active stream poll or 1 dequeue+apply per tick (never stalls a frame);
/// - per-ped cooldown (`APPLY_COOLDOWN_TICKS = 4`) between consecutive engine commits.
#[derive(Debug)]
pub struct MetaPedItemQueue {
    entries: VecDeque<QueuedItem>,
    active: Option<ActiveStream>,
    ped_cooldown_until: HashMap<u64, u64>,
    outcomes: HashMap<u64, Vec<(u32, DressOutcome)>>,
    max_per_ped: usize,
    max_global: usize,
    stream_timeout_ticks: u16,
    cooldown_ticks: u64,
}

impl Default for MetaPedItemQueue {
    fn default() -> Self {
        Self::new(
            MAX_PENDING_PER_PED,
            MAX_PENDING_GLOBAL,
            ITEM_STREAM_TIMEOUT_TICKS,
            APPLY_COOLDOWN_TICKS,
        )
    }
}

impl MetaPedItemQueue {
    /// Creates a queue with explicit caps (clamped strictly below engine limits 24 / 256).
    pub fn new(
        max_per_ped: usize,
        max_global: usize,
        stream_timeout_ticks: u16,
        cooldown_ticks: u64,
    ) -> Self {
        Self {
            entries: VecDeque::new(),
            active: None,
            ped_cooldown_until: HashMap::new(),
            outcomes: HashMap::new(),
            max_per_ped: max_per_ped.clamp(1, 23),
            max_global: max_global.clamp(1, 255),
            stream_timeout_ticks: stream_timeout_ticks.max(1),
            cooldown_ticks,
        }
    }

    /// Configured per-ped pending limit (guaranteed `< 24`).
    #[inline]
    pub const fn max_per_ped(&self) -> usize {
        self.max_per_ped
    }

    /// Configured global pending limit (guaranteed `< 256`).
    #[inline]
    pub const fn max_global(&self) -> usize {
        self.max_global
    }

    /// Total queued + actively streaming items across all peds.
    #[inline]
    pub fn total_pending(&self) -> usize {
        self.entries.len() + usize::from(self.active.is_some())
    }

    /// Pending items (queued + active stream) currently targeting `ped`.
    pub fn pending_for_ped(&self, ped: u64) -> usize {
        let queued = self.entries.iter().filter(|e| e.ped == ped).count();
        let active = usize::from(self.active.is_some_and(|a| a.ped == ped));
        queued + active
    }

    /// Returns `true` if `ped` still has any queued or actively streaming item.
    #[inline]
    pub fn has_pending_for(&self, ped: u64) -> bool {
        self.pending_for_ped(ped) > 0
    }

    /// Returns `true` if the queue has no queued or actively streaming work.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.active.is_none()
    }

    /// Enqueues `(item_hash, var_hash)` for `ped`, enforcing deduplication and per-ped/global caps.
    pub fn enqueue(&mut self, ped: u64, item_hash: u32, var_hash: u32) -> EnqueueResult {
        if ped == 0 || item_hash == 0 {
            return EnqueueResult::Invalid;
        }
        if self.active.is_some_and(|a| {
            a.ped == ped && a.item_hash == item_hash && a.var_hash == var_hash
        }) || self
            .entries
            .iter()
            .any(|e| e.ped == ped && e.item_hash == item_hash && e.var_hash == var_hash)
        {
            return EnqueueResult::Duplicate;
        }
        if self.pending_for_ped(ped) >= self.max_per_ped {
            return EnqueueResult::PedLimitReached;
        }
        if self.total_pending() >= self.max_global {
            return EnqueueResult::GlobalLimitReached;
        }
        self.entries.push_back(QueuedItem {
            ped,
            item_hash,
            var_hash,
        });
        EnqueueResult::Queued
    }

    /// Cancels all pending items, active stream, cooldown, and cached outcomes for `ped`
    /// (called on despawn or model swap).
    pub fn cancel_ped(&mut self, ped: u64) {
        self.entries.retain(|e| e.ped != ped);
        if self.active.is_some_and(|a| a.ped == ped) {
            self.active = None;
        }
        self.ped_cooldown_until.remove(&ped);
        self.outcomes.remove(&ped);
    }

    /// Clears all state (session end).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.active = None;
        self.ped_cooldown_until.clear();
        self.outcomes.clear();
    }

    /// Drains recorded outcomes for `ped` since the previous call, oldest first.
    pub fn take_outcomes(&mut self, ped: u64) -> Vec<(u32, DressOutcome)> {
        self.outcomes.remove(&ped).unwrap_or_default()
    }

    fn record_outcome(&mut self, ped: u64, item_hash: u32, outcome: DressOutcome) -> ItemStepOutcome {
        let list = self.outcomes.entry(ped).or_default();
        if list.len() >= 128 {
            list.drain(..64);
        }
        list.push((item_hash, outcome));
        ItemStepOutcome {
            ped,
            item_hash,
            outcome,
        }
    }

    /// Advances the async streaming/apply state machine by at most one non-blocking step.
    pub fn step(&mut self, tick: u64, ops: &mut impl MetaPedOps) -> Option<ItemStepOutcome> {
        // 1. Poll active async stream if one is in flight.
        if let Some(mut act) = self.active.take() {
            if ops.is_local_player(act.ped) {
                return Some(self.record_outcome(
                    act.ped,
                    act.item_hash,
                    DressOutcome::LocalPlayerBlocked,
                ));
            }
            if !ops.is_ped_live(act.ped) {
                return Some(self.record_outcome(act.ped, act.item_hash, DressOutcome::PedGone));
            }
            if !ops.is_ped_drawable(act.ped) {
                return Some(self.record_outcome(act.ped, act.item_hash, DressOutcome::NoMetaPed));
            }
            if ops.is_handle_loaded(&act.handle12b) {
                let cd = self.ped_cooldown_until.get(&act.ped).copied().unwrap_or(0);
                if tick < cd {
                    // Ready to apply, wait for per-ped commit spacing without consuming timeout.
                    self.active = Some(act);
                    return None;
                }
                let ok = ops.apply_item_direct(act.ped, &act.handle12b);
                if ok {
                    self.ped_cooldown_until
                        .insert(act.ped, tick.saturating_add(self.cooldown_ticks));
                    return Some(self.record_outcome(act.ped, act.item_hash, DressOutcome::Applied));
                }
                return Some(self.record_outcome(act.ped, act.item_hash, DressOutcome::Refused));
            }
            if act.ticks_left > 1 {
                act.ticks_left -= 1;
                self.active = Some(act);
                return None;
            }
            return Some(self.record_outcome(
                act.ped,
                act.item_hash,
                DressOutcome::StreamTimedOut,
            ));
        }

        // 2. Dequeue the first item whose target ped is not currently on commit cooldown.
        let ready_idx = self.entries.iter().position(|e| {
            let cd = self.ped_cooldown_until.get(&e.ped).copied().unwrap_or(0);
            tick >= cd
        })?;
        let item = self.entries.remove(ready_idx)?;

        if ops.is_local_player(item.ped) {
            return Some(self.record_outcome(
                item.ped,
                item.item_hash,
                DressOutcome::LocalPlayerBlocked,
            ));
        }
        if !ops.is_ped_live(item.ped) {
            return Some(self.record_outcome(item.ped, item.item_hash, DressOutcome::PedGone));
        }
        if !ops.is_ped_drawable(item.ped) {
            return Some(self.record_outcome(item.ped, item.item_hash, DressOutcome::NoMetaPed));
        }

        let handle12b = match ops.prepare_handle(item.ped, item.item_hash, item.var_hash) {
            Ok(h) => h,
            Err(why) => return Some(self.record_outcome(item.ped, item.item_hash, why)),
        };

        if ops.is_handle_loaded(&handle12b) {
            let ok = ops.apply_item_direct(item.ped, &handle12b);
            if ok {
                self.ped_cooldown_until
                    .insert(item.ped, tick.saturating_add(self.cooldown_ticks));
                return Some(self.record_outcome(item.ped, item.item_hash, DressOutcome::Applied));
            }
            return Some(self.record_outcome(item.ped, item.item_hash, DressOutcome::Refused));
        }

        // Kick off non-blocking async stream and poll on subsequent ticks.
        ops.request_handle_stream(&handle12b);
        self.active = Some(ActiveStream {
            ped: item.ped,
            item_hash: item.item_hash,
            var_hash: item.var_hash,
            handle12b,
            ticks_left: self.stream_timeout_ticks,
        });
        None
    }
}

/// Outcome of [`apply_ped_outfit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutfitApplyResult {
    /// Outfit streaming/apply was submitted; carries the resolved outfit hash.
    Applied(u32),
    /// Requested outfit hash was `0` (nothing to apply).
    SkippedEmpty,
    /// Target ped was the local player ped (refused by rule).
    LocalPlayerBlocked,
    /// Target ped is not live or has no MetaPed data / model info.
    NotDrawable,
    /// Requested outfit hash did not resolve for this ped's model.
    OutfitNotFound,
    /// Required `rvas.json` key was absent or `0`.
    MissingRva(&'static str),
}

// ---------------------------------------------------------------------------
// Game-thread RAGE ABI helpers (read & apply)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MetaPedOutfitHandle {
    outfit_hash: u32,
    metaped_key: u32,
    flags: u32,
}

#[repr(C, align(32))]
#[derive(Clone, Copy, Default)]
struct AlignedZero32([u8; 32]);

#[repr(C)]
#[derive(Clone, Copy)]
struct MetaPedVarBuf {
    cap: u32,
    count: u32,
    data: *mut u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MetaPedCatSlice {
    ptr: *const u32,
    count: u32,
    _pad: u32,
}

const _: () = assert!(core::mem::size_of::<MetaPedOutfitHandle>() == 12);
const _: () = assert!(core::mem::size_of::<MetaPedCatSlice>() == 16);

#[inline]
fn is_local_player_ped(ctx: &PedContext<'_>, ped: u64) -> bool {
    if ctx.base == 0 || ctx.rvas.local_player_ped == 0 || (ped as usize) < USER_MIN_ADDR {
        return false;
    }
    let Some(addr) = ctx.base.checked_add(ctx.rvas.local_player_ped) else {
        return false;
    };
    veh_read::<u64>(addr as usize) == Some(ped)
}

#[inline]
fn is_ped_live_in_ctx(ctx: &PedContext<'_>, ped: u64) -> bool {
    if (ped as usize) < USER_MIN_ADDR {
        return false;
    }
    match ctx.ped_slab {
        Some(slab) => slab.slot_if_live(ped as usize, None).is_some(),
        None => true,
    }
}

#[inline]
fn ped_has_draw_handler(ctx: &PedContext<'_>, ped: u64) -> bool {
    read_entity_field::<u64>(ctx.ped_slab, ped, ctx.rvas.entity_draw_handler)
        .is_some_and(|p| (p as usize) >= USER_MIN_ADDR)
}

/// Returns `true` if `ped` has a live `CMetaPedData` component (human MetaPed, false for animals).
pub fn ped_has_metaped(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64) -> bool {
    if ctx.base == 0 || (ped as usize) < USER_MIN_ADDR {
        return false;
    }
    let Some(check_rva) = ctx
        .rvas
        .get("get_ped_metaped_data")
        .or_else(|| ctx.rvas.get("get_ped_metaped_comp"))
        .or_else(|| ctx.rvas.get("check_ped_has_metaped"))
    else {
        return false;
    };
    let Some(ent_id) = read_entity_field::<u32>(ctx.ped_slab, ped, ctx.rvas.ped_entity_id) else {
        return false;
    };
    if ent_id == 0 {
        return false;
    }
    // SAFETY: verified 1-arg ECS component lookup `(u32 ent_id) -> ptr` on main thread.
    let f: extern "system" fn(u32) -> u64 =
        unsafe { core::mem::transmute((ctx.base + check_rva) as usize) };
    (f(ent_id) as usize) >= USER_MIN_ADDR
}

fn read_ped_metaped_type(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64) -> u8 {
    let Some(rva) = ctx.rvas.get("get_metaped_type") else {
        return 0;
    };
    let Some(mi) = read_entity_field::<u64>(ctx.ped_slab, ped, ctx.rvas.entity_model_info_off)
    else {
        return 0;
    };
    if (mi as usize) < USER_MIN_ADDR {
        return 0;
    }
    let Some(h64) = veh_read::<u64>((mi + ctx.rvas.model_info_hash64_off) as usize) else {
        return 0;
    };
    if h64 == 0 {
        return 0;
    }
    // SAFETY: verified 1-arg `get_metaped_type(u64 model_hash64) -> u8` on main thread.
    let f: extern "system" fn(u64) -> u8 =
        unsafe { core::mem::transmute((ctx.base + rva) as usize) };
    f(h64)
}

/// First valid outfit hash in `g_MetaPedOutfitStore` for `metaped_key` (`[CBaseModelInfo + 0x21C]`).
pub fn first_metaped_outfit_for_key(ctx: &PedContext<'_>, metaped_key: u32) -> Option<u32> {
    let store_rva = ctx.rvas.get("meta_ped_outfit_store")?;
    if ctx.base == 0 || metaped_key == 0 {
        return None;
    }
    let store = veh_read::<u64>((ctx.base + store_rva) as usize)?;
    if (store as usize) < USER_MIN_ADDR {
        return None;
    }
    let cap = veh_read::<u32>(store as usize)?;
    let buckets = veh_read::<u64>((store + 0x08) as usize)?;
    if cap == 0 || !cap.is_power_of_two() || cap > 65_536 || (buckets as usize) < USER_MIN_ADDR {
        return None;
    }
    let mask = cap - 1;
    let mut idx = metaped_key & mask;
    let mut bucket = None;
    for _ in 0..cap.min(4096) {
        let b = buckets + u64::from(idx) * 0x18;
        let k = veh_read::<u32>(b as usize)?;
        if k == 0 {
            break;
        }
        if k == metaped_key {
            bucket = Some(b);
            break;
        }
        idx = (idx + 1) & mask;
    }
    let b = bucket?;
    let count = veh_read::<u32>((b + 0x0c) as usize)?;
    let arr = veh_read::<u64>((b + 0x10) as usize)?;
    if count == 0 || (arr as usize) < USER_MIN_ADDR {
        return None;
    }
    let mut fallback = None;
    for k in 0..count.min(128) {
        let entry = arr + u64::from(k) * 0x20;
        let Some(oh) = veh_read::<u32>(entry as usize) else {
            break;
        };
        if oh == 0 {
            continue;
        }
        if veh_read::<u8>((entry + 0x18) as usize).unwrap_or(0) != 0 {
            return Some(oh);
        }
        fallback.get_or_insert(oh);
    }
    fallback
}

/// Reads a ped's active outfit preset hash from `CPedMetaPedComp` (`get_ped_metaped_comp`).
///
/// Returns `None` if `get_ped_metaped_comp` is missing or the ped has no MetaPed component;
/// returns `Some(0)` if the component exists with no active preset hash.
pub fn read_ped_outfit_hash(_gt: &GameThread, ctx: &PedContext<'_>, ent_id: u32) -> Option<u32> {
    if ctx.base == 0 || ent_id == 0 {
        return None;
    }
    let rva = ctx.rvas.get("get_ped_metaped_comp")?;
    // SAFETY: verified 1-arg `get_ped_metaped_comp(u32 ent_id) -> CPedMetaPedComp*`.
    let get_mp: extern "system" fn(u32) -> u64 =
        unsafe { core::mem::transmute((ctx.base + rva) as usize) };
    let comp = get_mp(ent_id);
    if (comp as usize) < USER_MIN_ADDR {
        return None;
    }
    let active_cnt = veh_read::<u32>((comp + 0x154) as usize).unwrap_or(0);
    let stack_ptr = veh_read::<u64>((comp + 0x158) as usize).unwrap_or(0);
    if active_cnt == 0 || (stack_ptr as usize) < USER_MIN_ADDR {
        return Some(0);
    }
    let slot0 = veh_read::<u64>(stack_ptr as usize).unwrap_or(0);
    if (slot0 as usize) < USER_MIN_ADDR {
        return Some(0);
    }
    let type_nib = veh_read::<u8>((slot0 + 0x3e8) as usize).unwrap_or(3) & 0x0f;
    if type_nib == 3 {
        return Some(0);
    }
    Some(veh_read::<u32>((slot0 + 0x3e0) as usize).unwrap_or(0))
}

/// Reads all equipped removable MetaPed items on `ped` (base body parts excluded).
///
/// Mirrors `read_equipped_metaped_parts` (`src/hook.rs:26385`) and NOTES P7.
/// Returns `None` if `get_ped_metaped_data` is missing or `ped` has no `CMetaPedData`.
pub fn read_worn_items(gt: &GameThread, ctx: &PedContext<'_>, ped: u64) -> Option<Vec<WornItem>> {
    if ctx.base == 0 || (ped as usize) < USER_MIN_ADDR {
        return None;
    }
    let rva_data = ctx.rvas.get("get_ped_metaped_data")?;
    let ent_id = read_entity_field::<u32>(ctx.ped_slab, ped, ctx.rvas.ped_entity_id)?;
    if ent_id == 0 {
        return None;
    }
    // SAFETY: verified 1-arg `get_ped_metaped_data(u32 ent_id) -> CMetaPedData*` (NOTES P7).
    let get_mp: extern "system" fn(u32) -> u64 =
        unsafe { core::mem::transmute((ctx.base + rva_data) as usize) };
    let mp_data = get_mp(ent_id);
    if (mp_data as usize) < USER_MIN_ADDR {
        return None;
    }

    let count_off = ctx
        .rvas
        .get("metaped_part_count_off")
        .unwrap_or(DEFAULT_METAPED_PART_COUNT_OFF);
    let blocks_off = ctx
        .rvas
        .get("metaped_part_blocks_off")
        .unwrap_or(DEFAULT_METAPED_PART_BLOCKS_OFF);
    let stride = ctx
        .rvas
        .get("metaped_part_stride")
        .unwrap_or(DEFAULT_METAPED_PART_STRIDE);
    let item_off = ctx
        .rvas
        .get("metaped_part_item_off")
        .unwrap_or(DEFAULT_METAPED_PART_ITEM_OFF);
    let cat_off = ctx
        .rvas
        .get("metaped_part_cat_off")
        .unwrap_or(DEFAULT_METAPED_PART_CAT_OFF);

    let count = veh_read::<u32>((mp_data + count_off) as usize)
        .unwrap_or(0)
        .min(128);
    let default_var = ctx.rvas.get("metaped_default_var_hash").unwrap_or(0) as u32;
    let mp_type = read_ped_metaped_type(gt, ctx, ped);
    let rva_is_base = ctx.rvas.get("is_base_body_cat");
    let rva_validate = ctx.rvas.get("metaped_validate_item_var");

    let mut items = Vec::with_capacity((count as usize).min(MAX_LOOKS_ITEMS));
    for i in 0..count {
        let chunk_addr = (mp_data + blocks_off + u64::from(i / 3) * 8) as usize;
        let Some(chunk) = veh_read::<u64>(chunk_addr) else {
            break;
        };
        if (chunk as usize) < USER_MIN_ADDR {
            continue;
        }
        let slot_ptr = chunk + u64::from(i % 3) * stride;
        let Some(item_ptr) = veh_read::<u64>(slot_ptr as usize) else {
            continue;
        };
        if (item_ptr as usize) < USER_MIN_ADDR {
            continue;
        }
        let Some(item_hash) = veh_read::<u32>((item_ptr + item_off) as usize) else {
            continue;
        };
        let Some(cat_hash) = veh_read::<u32>((item_ptr + cat_off) as usize) else {
            continue;
        };
        if item_hash == 0 {
            continue;
        }
        if let Some(r_base) = rva_is_base {
            // SAFETY: verified 1-arg `is_base_body_cat(u32 cat_hash) -> u8`.
            let is_base: extern "system" fn(u32) -> u8 =
                unsafe { core::mem::transmute((ctx.base + r_base) as usize) };
            if is_base(cat_hash) != 0 {
                continue;
            }
        }
        if items.iter().any(|p: &WornItem| p.item_hash == item_hash) {
            continue;
        }
        let mut equipped_var = default_var;
        if let Some(r_val) = rva_validate {
            // SAFETY: verified 3-arg `metaped_validate_item_var(u8 mp_type, u32 item, u32 var) -> u8`.
            let validate: extern "system" fn(u8, u32, u32) -> u8 =
                unsafe { core::mem::transmute((ctx.base + r_val) as usize) };
            for off in [0x08u64, 0x0cu64, 0x10u64, 0x14u64, 0x18u64] {
                if let Some(cand) = veh_read::<u32>((slot_ptr + off) as usize)
                    && cand != 0
                    && cand != item_hash
                    && cand != cat_hash
                    && validate(mp_type, item_hash, cand) != 0
                {
                    equipped_var = cand;
                    break;
                }
            }
        }
        items.push(WornItem {
            item_hash,
            var_hash: equipped_var,
            category_hash: cat_hash,
        });
        if items.len() >= MAX_LOOKS_ITEMS {
            break;
        }
    }
    Some(items)
}

/// Reads a live ped's complete canonical [`PedLooks`] (active outfit preset + worn items).
///
/// Safe to call on the local player ped (read-only) or any remote copy ped.
/// Returns `None` if `ped` is invalid, non-MetaPed (e.g. animal), or required RVAs are missing.
pub fn read_ped_looks(gt: &GameThread, ctx: &PedContext<'_>, ped: u64) -> Option<PedLooks> {
    if ctx.base == 0 || (ped as usize) < USER_MIN_ADDR {
        return None;
    }
    let ent_id = read_entity_field::<u32>(ctx.ped_slab, ped, ctx.rvas.ped_entity_id)?;
    if ent_id == 0 {
        return None;
    }
    let items = read_worn_items(gt, ctx, ped)?;
    let outfit_hash = read_ped_outfit_hash(gt, ctx, ent_id).unwrap_or(0);
    Some(
        PedLooks {
            outfit_hash,
            items,
        }
        .canonicalized(),
    )
}

/// Applies a MetaPed outfit preset to a non-local `CPed*` asynchronously via
/// `stream_and_apply_metaped_outfit` (or `apply_metaped_outfit_direct` fallback).
///
/// NEVER modifies `local_player_ped`. When `outfit_hash != 0`, looks up that exact outfit
/// for the ped's `model_id` (returns [`OutfitApplyResult::OutfitNotFound`] if the outfit does
/// not exist for that model rather than applying an unrelated random outfit).
pub fn apply_ped_outfit(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    outfit_hash: u32,
) -> OutfitApplyResult {
    if outfit_hash == 0 {
        return OutfitApplyResult::SkippedEmpty;
    }
    if is_local_player_ped(ctx, ped) {
        return OutfitApplyResult::LocalPlayerBlocked;
    }
    if let Some(missing) = check_outfit_rvas(ctx.rvas) {
        return OutfitApplyResult::MissingRva(missing);
    }
    if ctx.base == 0 || !is_ped_live_in_ctx(ctx, ped) || !ped_has_metaped(gt, ctx, ped) {
        return OutfitApplyResult::NotDrawable;
    }
    let Some(model_info) = read_entity_field::<u64>(ctx.ped_slab, ped, ctx.rvas.entity_model_info_off)
    else {
        return OutfitApplyResult::NotDrawable;
    };
    if (model_info as usize) < USER_MIN_ADDR {
        return OutfitApplyResult::NotDrawable;
    }
    let Some(model_id) = veh_read::<u32>((model_info + 0x5c) as usize) else {
        return OutfitApplyResult::NotDrawable;
    };

    let mut oh = MetaPedOutfitHandle::default();
    if let Some(lookup_rva) = ctx.rvas.get("lookup_metaped_outfit") {
        // SAFETY: verified 3-arg `LookupMetaPedOutfit(&mut handle12, u32 model_id, u32 outfit_hash)`.
        let lookup_fn: extern "system" fn(
            *mut MetaPedOutfitHandle,
            u32,
            u32,
        ) -> *mut MetaPedOutfitHandle =
            unsafe { core::mem::transmute((ctx.base + lookup_rva) as usize) };
        lookup_fn(&mut oh, model_id, outfit_hash);
    }
    if oh.outfit_hash == 0 {
        return OutfitApplyResult::OutfitNotFound;
    }

    if let Some(stream_rva) = ctx.rvas.get("stream_and_apply_metaped_outfit") {
        let mut out_token = [0u32; 4];
        let zero_filter = AlignedZero32::default();
        // SAFETY: verified 6-arg `StreamAndApplyMetaPedOutfit(&mut token12, CPed*, mode=2, &oh, detail=0, &zero)` (NOTES P5).
        let stream_apply: extern "system" fn(
            *mut [u32; 4],
            u64,
            u8,
            *const MetaPedOutfitHandle,
            u8,
            *const AlignedZero32,
        ) = unsafe { core::mem::transmute((ctx.base + stream_rva) as usize) };
        stream_apply(&mut out_token, ped, 2, &oh, 0, &zero_filter);
    } else if let Some(direct_rva) = ctx.rvas.get("apply_metaped_outfit_direct") {
        let zero_a = AlignedZero32::default();
        let zero_b = AlignedZero32::default();
        // SAFETY: verified 6-arg `ApplyMetaPedOutfitDirect(CPed*, &oh, mode=2, 0, &zero32, &zero32)`.
        let direct_apply: extern "system" fn(
            u64,
            *const MetaPedOutfitHandle,
            u8,
            u32,
            *const AlignedZero32,
            *const AlignedZero32,
        ) -> u8 = unsafe { core::mem::transmute((ctx.base + direct_rva) as usize) };
        let _ = direct_apply(ped, &oh, 2, 0, &zero_a, &zero_b);
    } else {
        return OutfitApplyResult::MissingRva("stream_and_apply_metaped_outfit");
    }

    OutfitApplyResult::Applied(oh.outfit_hash)
}

/// Removes worn MetaPed items in `cats` from a non-local `CPed*` via `metaped_remove_categories` (NOTES P6).
///
/// NEVER modifies `local_player_ped`. Returns `Err(reason)` if blocked, missing RVA, or ped invalid.
pub fn remove_ped_categories(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    cats: &[u32],
) -> Result<usize, &'static str> {
    if cats.is_empty() {
        return Ok(0);
    }
    if is_local_player_ped(ctx, ped) {
        return Err("local_player_blocked");
    }
    let Some(rva) = ctx.rvas.get("metaped_remove_categories") else {
        return Err("metaped_remove_categories");
    };
    if ctx.base == 0 || !is_ped_live_in_ctx(ctx, ped) || !ped_has_metaped(gt, ctx, ped) {
        return Err("not_drawable");
    }
    let slice = MetaPedCatSlice {
        ptr: cats.as_ptr(),
        count: cats.len() as u32,
        _pad: 0,
    };
    // SAFETY: verified 4-arg `metaped_remove_categories(ped, &MetaPedCatSlice, null, flags=1)` (NOTES P6).
    let remove_cats: extern "system" fn(u64, *const MetaPedCatSlice, *mut u8, u8) =
        unsafe { core::mem::transmute((ctx.base + rva) as usize) };
    remove_cats(ped, &slice, core::ptr::null_mut(), 1u8);
    Ok(cats.len())
}

fn query_metaped_variations_native(
    ctx: &PedContext<'_>,
    mp_type: u8,
    item_hash: u32,
) -> Option<u32> {
    let rva = ctx.rvas.get("metaped_get_variations")?;
    if ctx.base == 0 || item_hash == 0 {
        return None;
    }
    let mut storage = [0u32; 64];
    let mut buf = MetaPedVarBuf {
        cap: storage.len() as u32,
        count: 0,
        data: storage.as_mut_ptr(),
    };
    // SAFETY: verified 3-arg `metaped_get_variations(u32 mp_type, u32 item_hash, *mut MetaPedVarBuf) -> u8`.
    let get_vars: extern "system" fn(u32, u32, *mut MetaPedVarBuf) -> u8 =
        unsafe { core::mem::transmute((ctx.base + rva) as usize) };
    if get_vars(u32::from(mp_type), item_hash, &mut buf) == 0 || buf.count == 0 {
        return None;
    }
    let n = (buf.count as usize).min(storage.len());
    let blacklist = ctx.rvas.get("metaped_var_blacklist").unwrap_or(0) as u32;
    storage[..n]
        .iter()
        .copied()
        .find(|&vh| vh != 0 && (blacklist == 0 || vh != blacklist))
}

struct GameMetaPedOps<'a> {
    gt: &'a GameThread,
    ctx: &'a PedContext<'a>,
}

impl MetaPedOps for GameMetaPedOps<'_> {
    fn is_local_player(&mut self, ped: u64) -> bool {
        is_local_player_ped(self.ctx, ped)
    }

    fn is_ped_live(&mut self, ped: u64) -> bool {
        is_ped_live_in_ctx(self.ctx, ped)
    }

    fn is_ped_drawable(&mut self, ped: u64) -> bool {
        ped_has_draw_handler(self.ctx, ped) && ped_has_metaped(self.gt, self.ctx, ped)
    }

    fn prepare_handle(
        &mut self,
        ped: u64,
        item_hash: u32,
        requested_var: u32,
    ) -> Result<[u8; 12], DressOutcome> {
        let Some(rva_build) = self.ctx.rvas.get("build_metaped_item_handle_12b") else {
            return Err(DressOutcome::NoHandle);
        };
        let mp_type = read_ped_metaped_type(self.gt, self.ctx, ped);
        let default_var = self.ctx.rvas.get("metaped_default_var_hash").unwrap_or(0) as u32;
        let mut var_hash = if requested_var != 0 {
            requested_var
        } else {
            query_metaped_variations_native(self.ctx, mp_type, item_hash).unwrap_or(default_var)
        };

        if let Some(rva_lookup) = self.ctx.rvas.get("metaped_lookup_item") {
            // SAFETY: verified 2-arg `metaped_lookup_item(u8 mp_type, u32 item_hash) -> ptr`.
            let lookup: extern "system" fn(u8, u32) -> u64 =
                unsafe { core::mem::transmute((self.ctx.base + rva_lookup) as usize) };
            if (lookup(mp_type, item_hash) as usize) < USER_MIN_ADDR {
                return Err(DressOutcome::NotInCatalogue);
            }
        }

        if let Some(rva_val) = self.ctx.rvas.get("metaped_validate_item_var") {
            // SAFETY: verified 3-arg `metaped_validate_item_var(u8 mp_type, u32 item, u32 var) -> u8`.
            let validate: extern "system" fn(u8, u32, u32) -> u8 =
                unsafe { core::mem::transmute((self.ctx.base + rva_val) as usize) };
            if var_hash != 0 && validate(mp_type, item_hash, var_hash) == 0 {
                if requested_var == 0
                    && default_var != 0
                    && var_hash != default_var
                    && validate(mp_type, item_hash, default_var) != 0
                {
                    var_hash = default_var;
                } else if requested_var == 0 && validate(mp_type, item_hash, 0) != 0 {
                    var_hash = 0;
                } else {
                    return Err(DressOutcome::BadVariation);
                }
            }
        }

        let mut handle12b = [0u8; 12];
        // SAFETY: verified 4-arg `build_metaped_item_handle_12b(&mut h12, item, mp_type, var)` (NOTES P3).
        let build_h: extern "system" fn(*mut [u8; 12], u32, u8, u32) -> *mut [u8; 12] =
            unsafe { core::mem::transmute((self.ctx.base + rva_build) as usize) };
        let _ = build_h(&mut handle12b, item_hash, mp_type, var_hash);
        if u32::from_le_bytes([handle12b[0], handle12b[1], handle12b[2], handle12b[3]]) == 0 {
            return Err(DressOutcome::NoHandle);
        }

        // Set component LOD mask for non-local copy ped (fallback to 0x0F if helper absent).
        let mut lod_set = false;
        if let (Some(r_comp), Some(r_lod)) = (
            self.ctx.rvas.get("get_ped_metaped_comp"),
            self.ctx.rvas.get("metaped_set_handle_lod_mask"),
        ) && let Some(ent_id) =
            read_entity_field::<u32>(self.ctx.ped_slab, ped, self.ctx.rvas.ped_entity_id)
            && ent_id != 0
        {
            let get_comp: extern "system" fn(u32) -> u64 =
                unsafe { core::mem::transmute((self.ctx.base + r_comp) as usize) };
            let comp = get_comp(ent_id);
            if (comp as usize) >= USER_MIN_ADDR
                && let (Some(lod_cnt), Some(lod_arr)) = (
                    veh_read::<u32>((comp + 0x154) as usize),
                    veh_read::<u64>((comp + 0x300) as usize),
                )
                && (lod_arr as usize) >= USER_MIN_ADDR
            {
                let set_lod: extern "system" fn(u32, u64, *mut [u8; 12]) =
                    unsafe { core::mem::transmute((self.ctx.base + r_lod) as usize) };
                set_lod(lod_cnt, lod_arr, &mut handle12b);
                lod_set = true;
            }
        }
        if !lod_set {
            handle12b[0x0a] = 0x0f;
        }

        Ok(handle12b)
    }

    fn is_handle_loaded(&mut self, handle12b: &[u8; 12]) -> bool {
        let Some(rva) = self.ctx.rvas.get("is_metaped_handle_loaded") else {
            return false;
        };
        // SAFETY: verified 1-arg `is_metaped_handle_loaded(*const [u8; 12]) -> u8` (NOTES P4).
        let f: extern "system" fn(*const [u8; 12]) -> u8 =
            unsafe { core::mem::transmute((self.ctx.base + rva) as usize) };
        f(handle12b) != 0
    }

    fn request_handle_stream(&mut self, handle12b: &[u8; 12]) {
        let Some(rva) = self.ctx.rvas.get("request_metaped_handle_stream") else {
            return;
        };
        let mut req_out = [0u8; 32];
        let zero16 = [0u8; 16];
        let zero32 = [0u8; 32];
        // SAFETY: verified 6-arg `request_metaped_handle_stream(&mut out32, &h12, 0x1d, &zero16, &zero32, &zero32)`.
        let f: extern "system" fn(
            *mut [u8; 32],
            *const [u8; 12],
            u8,
            *const [u8; 16],
            *const [u8; 32],
            *const [u8; 32],
        ) = unsafe { core::mem::transmute((self.ctx.base + rva) as usize) };
        f(&mut req_out, handle12b, 0x1d, &zero16, &zero32, &zero32);
    }

    fn apply_item_direct(&mut self, ped: u64, handle12b: &[u8; 12]) -> bool {
        let Some(apply_rva) = self
            .ctx
            .rvas
            .get("apply_metaped_item_direct")
            .or_else(|| self.ctx.rvas.get("apply_metaped_outfit_direct"))
        else {
            return false;
        };
        let zero_a = AlignedZero32::default();
        let zero_b = AlignedZero32::default();
        // Additive merge (mode 1), exactly like the menu's Wardrobe (METAPED_STACK_MODE = true).
        // Mode 2 replaces the whole MetaPed layer set with this single item, which stripped
        // remote copies down to one piece of clothing and left them invisible (beta 5 report).
        let mode = metaped_apply_replace_flag(handle12b, REMOTE_COPY_STACK_MODE);
        // SAFETY: verified 6-arg `apply_metaped_item_direct(ped, &h12, mode, null, &zero32, &zero32) -> u8` (NOTES P1/P2).
        // Delegates MUST be valid non-null 32-byte buffers (copied by 32-byte load).
        let f: extern "system" fn(
            u64,
            *const [u8; 12],
            u8,
            *const u8,
            *const [u8; 32],
            *const [u8; 32],
        ) -> u8 = unsafe { core::mem::transmute((self.ctx.base + apply_rva) as usize) };
        f(ped, handle12b, mode, core::ptr::null(), &zero_a.0, &zero_b.0) != 0
    }
}

/// Steps the non-blocking MetaPed item queue once on the game thread.
///
/// Returns `None` immediately if required `rvas.json` keys are missing or no item completed this tick.
pub fn step_metaped_item_queue(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    queue: &mut MetaPedItemQueue,
    tick: u64,
) -> Option<ItemStepOutcome> {
    if ctx.base == 0 || check_item_rvas(ctx.rvas).is_some() {
        return None;
    }
    let mut ops = GameMetaPedOps { gt, ctx };
    queue.step(tick, &mut ops)
}

// ---------------------------------------------------------------------------
// Unit tests (diffing, queue per-ped/global limits, async streaming, encoding)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_copies_are_dressed_additively_never_replaced() {
        // Mode 2 (replace) wiped copies down to one item and made them invisible (beta 5).
        assert!(REMOTE_COPY_STACK_MODE);
        for kind in 0u8..16 {
            let mut h = [0u8; 12];
            h[8] = kind;
            assert_eq!(metaped_apply_replace_flag(&h, REMOTE_COPY_STACK_MODE), 1, "kind {kind}");
        }
    }

    fn item(cat: u32, id: u32, var: u32) -> WornItem {
        WornItem {
            item_hash: id,
            var_hash: var,
            category_hash: cat,
        }
    }

    #[test]
    fn canonicalize_and_encode_decode_roundtrip_with_caps() {
        let raw = PedLooks {
            outfit_hash: 0xDEAD_BEEF,
            items: vec![
                item(20, 0xB2, 0x22),
                item(10, 0xA1, 0x11),
                item(10, 0xA1, 0x99), // duplicate item_hash dropped
                item(5, 0, 0xFF),     // zero item_hash dropped
            ],
        };
        let canon = raw.canonicalized();
        assert_eq!(canon.items.len(), 2);
        assert_eq!(canon.items[0], item(10, 0xA1, 0x11));
        assert_eq!(canon.items[1], item(20, 0xB2, 0x22));

        let bytes = encode_looks_bytes(&raw);
        assert_eq!(bytes.len(), 5 + 2 * 12);
        assert_eq!(decode_looks_bytes(&bytes), Some(canon));

        // Capping above MAX_LOOKS_ITEMS
        let huge = PedLooks {
            outfit_hash: 0x1234,
            items: (1..=80u32).map(|i| item(i, 0x1000 + i, i * 3)).collect(),
        };
        let encoded_huge = encode_looks_bytes(&huge);
        assert_eq!(encoded_huge.len(), MAX_ENCODED_LOOKS_BYTES);
        let decoded_huge = decode_looks_bytes(&encoded_huge).expect("decode capped");
        assert_eq!(decoded_huge.items.len(), MAX_LOOKS_ITEMS);

        // Reject malformed/truncated/trailing/over-cap buffers
        assert_eq!(decode_looks_bytes(&[]), None);
        assert_eq!(decode_looks_bytes(&bytes[..bytes.len() - 1]), None);
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert_eq!(decode_looks_bytes(&trailing), None);
        let mut bad_count = vec![0u8; 5];
        bad_count[4] = (MAX_LOOKS_ITEMS + 1) as u8;
        assert_eq!(decode_looks_bytes(&bad_count), None);
    }

    #[test]
    fn plan_dress_diffs_missing_colorways_and_never_undresses_on_partial_or_empty() {
        let want = PedLooks {
            outfit_hash: 0x0F,
            items: vec![
                item(5, 0xA1, 0x11),
                item(6, 0xB2, 0x22),
                item(8, 0xC3, 0),
            ],
        };
        // Copy wears jacket in wrong color, an extra hat (cat 7), and C3 in some color
        let worn = [
            item(5, 0xA1, 0x99),
            item(7, 0x7A7, 0x1),
            item(8, 0xC3, 0x5),
        ];
        let p = plan_dress(&want, &worn);
        assert_eq!(p.put_on, vec![(0xA1, 0x11), (0xB2, 0x22)]);
        assert_eq!(p.take_off, vec![7]);
        assert_eq!((p.worn, p.extra), (2, 1));
        assert!(!p.is_satisfied());

        // Fully dressed
        let dressed = [
            item(5, 0xA1, 0x11),
            item(6, 0xB2, 0x22),
            item(8, 0xC3, 0x5),
        ];
        let ok = plan_dress(&want, &dressed);
        assert!(ok.is_satisfied());
        assert_eq!((ok.worn, ok.extra), (3, 0));

        // Empty want list must NOT remove categories from copy
        let empty = PedLooks {
            outfit_hash: 0x0F,
            items: vec![],
        };
        let p_empty = plan_dress(&empty, &worn);
        assert!(p_empty.put_on.is_empty());
        assert!(p_empty.take_off.is_empty());
        assert_eq!(p_empty.extra, 3);

        // Capped want list (len == MAX_LOOKS_ITEMS) must NOT remove categories
        let capped = PedLooks {
            outfit_hash: 0,
            items: (1..=MAX_LOOKS_ITEMS as u32)
                .map(|i| item(100 + i, 0x100 + i, 1))
                .collect(),
        };
        let p_cap = plan_dress(&capped, &worn);
        assert_eq!(p_cap.put_on.len(), MAX_LOOKS_ITEMS);
        assert!(p_cap.take_off.is_empty());
    }

    struct FakeOps {
        local_ped: u64,
        live_peds: Vec<u64>,
        drawable_peds: Vec<u64>,
        /// How many polls until handle becomes loaded (0 = loaded immediately).
        load_polls_needed: u16,
        poll_counts: HashMap<u32, u16>,
        applied: Vec<(u64, u32)>,
        refuse_items: Vec<u32>,
    }

    impl FakeOps {
        fn new(peds: &[u64]) -> Self {
            Self {
                local_ped: 0x1000_0001,
                live_peds: peds.to_vec(),
                drawable_peds: peds.to_vec(),
                load_polls_needed: 0,
                poll_counts: HashMap::new(),
                applied: Vec::new(),
                refuse_items: Vec::new(),
            }
        }
    }

    impl MetaPedOps for FakeOps {
        fn is_local_player(&mut self, ped: u64) -> bool {
            ped == self.local_ped
        }
        fn is_ped_live(&mut self, ped: u64) -> bool {
            self.live_peds.contains(&ped)
        }
        fn is_ped_drawable(&mut self, ped: u64) -> bool {
            self.drawable_peds.contains(&ped)
        }
        fn prepare_handle(
            &mut self,
            _ped: u64,
            item_hash: u32,
            var_hash: u32,
        ) -> Result<[u8; 12], DressOutcome> {
            let mut h = [0u8; 12];
            h[0..4].copy_from_slice(&item_hash.to_le_bytes());
            h[4..8].copy_from_slice(&var_hash.to_le_bytes());
            h[8] = 1;
            Ok(h)
        }
        fn is_handle_loaded(&mut self, handle12b: &[u8; 12]) -> bool {
            let item = u32::from_le_bytes([handle12b[0], handle12b[1], handle12b[2], handle12b[3]]);
            let entry = self.poll_counts.entry(item).or_insert(0);
            if *entry >= self.load_polls_needed {
                true
            } else {
                *entry += 1;
                false
            }
        }
        fn request_handle_stream(&mut self, _handle12b: &[u8; 12]) {}
        fn apply_item_direct(&mut self, ped: u64, handle12b: &[u8; 12]) -> bool {
            let item = u32::from_le_bytes([handle12b[0], handle12b[1], handle12b[2], handle12b[3]]);
            if self.refuse_items.contains(&item) {
                return false;
            }
            self.applied.push((ped, item));
            true
        }
    }

    #[test]
    fn queue_enforces_per_ped_and_global_limits_and_dedupes() {
        let mut q = MetaPedItemQueue::default();
        assert!(q.max_per_ped() < 24, "must stay strictly below engine 24-request cap");
        assert!(q.max_global() < 256, "must stay strictly below engine 256 global cap");

        let ped_a = 0x2000_0010;
        let ped_b = 0x2000_0020;

        // Invalid & duplicate checks
        assert_eq!(q.enqueue(0, 1, 1), EnqueueResult::Invalid);
        assert_eq!(q.enqueue(ped_a, 0, 1), EnqueueResult::Invalid);
        assert_eq!(q.enqueue(ped_a, 100, 1), EnqueueResult::Queued);
        assert_eq!(q.enqueue(ped_a, 100, 1), EnqueueResult::Duplicate);

        // Fill ped_a up to MAX_PENDING_PER_PED
        for i in 1..MAX_PENDING_PER_PED {
            assert_eq!(
                q.enqueue(ped_a, 100 + i as u32, 1),
                EnqueueResult::Queued
            );
        }
        assert_eq!(q.pending_for_ped(ped_a), MAX_PENDING_PER_PED);
        // Next item for ped_a is rejected by per-ped cap
        assert_eq!(
            q.enqueue(ped_a, 999, 1),
            EnqueueResult::PedLimitReached
        );
        // Another ped can still enqueue independently
        assert_eq!(q.enqueue(ped_b, 500, 1), EnqueueResult::Queued);

        // Global limit test with custom tight queue
        let mut small = MetaPedItemQueue::new(10, 12, 10, 0);
        for i in 1..=10u32 {
            assert_eq!(small.enqueue(ped_a, i, 1), EnqueueResult::Queued);
        }
        assert_eq!(small.enqueue(ped_b, 1, 1), EnqueueResult::Queued);
        assert_eq!(small.enqueue(ped_b, 2, 1), EnqueueResult::Queued);
        assert_eq!(small.enqueue(ped_b, 3, 1), EnqueueResult::GlobalLimitReached);
    }

    #[test]
    fn queue_streams_async_respects_cooldown_and_never_touches_local_player() {
        let ped = 0x2000_0100;
        let mut ops = FakeOps::new(&[ped, 0x1000_0001]);
        ops.load_polls_needed = 2; // requires 2 async polls before loaded

        let mut q = MetaPedItemQueue::new(20, 128, 5, 4);
        // Enqueue local player -> must be blocked by safety check
        assert_eq!(q.enqueue(ops.local_ped, 0xAA, 1), EnqueueResult::Queued);
        let blocked = q.step(1, &mut ops).expect("local blocked");
        assert_eq!(blocked.outcome, DressOutcome::LocalPlayerBlocked);
        assert!(ops.applied.is_empty());

        // Enqueue 2 items for remote copy
        assert_eq!(q.enqueue(ped, 0x11, 1), EnqueueResult::Queued);
        assert_eq!(q.enqueue(ped, 0x22, 2), EnqueueResult::Queued);

        // Tick 2: dequeue 0x11, first is_handle_loaded = false -> starts async stream
        assert_eq!(q.step(2, &mut ops), None);
        assert_eq!(q.pending_for_ped(ped), 2);
        // Tick 3: poll #2 -> still loading
        assert_eq!(q.step(3, &mut ops), None);
        // Tick 4: poll #3 -> loaded -> applied, sets cooldown until tick 8
        let res1 = q.step(4, &mut ops).expect("item 0x11 applied");
        assert_eq!(res1.item_hash, 0x11);
        assert_eq!(res1.outcome, DressOutcome::Applied);

        // Ticks 5..7: ped on cooldown -> nothing dequeued
        assert_eq!(q.step(5, &mut ops), None);
        assert_eq!(q.step(7, &mut ops), None);
        // Tick 8: cooldown elapsed -> dequeues 0x22 and starts stream
        assert_eq!(q.step(8, &mut ops), None);
        assert_eq!(q.step(9, &mut ops), None);
        let res2 = q.step(10, &mut ops).expect("item 0x22 applied");
        assert_eq!(res2.item_hash, 0x22);
        assert_eq!(res2.outcome, DressOutcome::Applied);
        assert!(q.is_empty());
        assert_eq!(ops.applied, vec![(ped, 0x11), (ped, 0x22)]);
    }

    #[test]
    fn queue_times_out_unloaded_items_and_cancels_on_despawn() {
        let ped = 0x2000_0200;
        let mut ops = FakeOps::new(&[ped]);
        ops.load_polls_needed = 99; // never finishes within timeout=3

        let mut q = MetaPedItemQueue::new(20, 128, 3, 0);
        q.enqueue(ped, 0x33, 1);
        assert_eq!(q.step(1, &mut ops), None); // starts stream (ticks_left = 3)
        assert_eq!(q.step(2, &mut ops), None); // ticks_left -> 2
        assert_eq!(q.step(3, &mut ops), None); // ticks_left -> 1
        let timed_out = q.step(4, &mut ops).expect("timed out");
        assert_eq!(timed_out.outcome, DressOutcome::StreamTimedOut);

        // Cancel on despawn clears pending items and outcomes
        q.enqueue(ped, 0x44, 1);
        q.cancel_ped(ped);
        assert!(q.is_empty());
        assert!(q.take_outcomes(ped).is_empty());
    }

    #[test]
    fn missing_rva_checks_and_log_once_behave_cleanly() {
        let empty = RvaTable::default();
        assert_eq!(check_read_rvas(&empty), Some("get_ped_metaped_data"));
        assert_eq!(check_outfit_rvas(&empty), Some("lookup_metaped_outfit"));
        assert_eq!(check_item_rvas(&empty), Some("apply_metaped_item_direct"));

        let mut once = MissingRvaLogOnce::new();
        assert!(once.should_log("get_ped_metaped_data"));
        assert!(!once.should_log("get_ped_metaped_data"));
        assert!(once.should_log("apply_metaped_item_direct"));
        assert!(!once.should_log("apply_metaped_item_direct"));
    }
}
