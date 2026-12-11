// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure state machines for live player model swaps and MetaPed outfit/clothing sync:
//! - [`LocalLooksTracker`]: 500 ms local polling, debounced change detection, immediate send on
//!   join, and idempotent re-send to newcomers.
//! - [`ModelSwapTracker`]: seamless mid-session model change pre-streaming and swap gating.
//! - [`RemoteLooksController`]: per-copy outfit -> item-diff -> read-back verify lifecycle that
//!   re-applies after respawn or model change and avoids fighting the game.

use std::time::{Duration, Instant};

use gottwoapples_game::ped::{
    DressOutcome, DressPlan, MAX_LOOKS_ITEMS, ModelPoll, PedLooks, WornItem, plan_dress,
};
use gottwoapples_mp_proto::{MAX_PED_LOOKS_ITEMS, PedLooksItem, PedLooksState};

// ---------------------------------------------------------------------------
// Timing constants
// ---------------------------------------------------------------------------

/// How often the local player's MetaPed looks are polled for changes (~500 ms).
pub const LOCAL_LOOKS_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Stability window before transmitting a detected local clothing change (~400 ms,
/// so a change settles and transmits within ~0.5–1.0 s without spamming mid-browse).
pub const LOCAL_LOOKS_DEBOUNCE: Duration = Duration::from_millis(400);
/// Coalescing window when multiple newcomers join back-to-back.
pub const NEWCOMER_RESEND_COALESCE: Duration = Duration::from_millis(250);

/// Maximum time to wait for a new remote ped model to stream during a mid-session swap.
pub const MODEL_SWAP_TIMEOUT: Duration = Duration::from_secs(10);

/// Delay after applying a MetaPed outfit before queuing overlay items so the outfit
/// finishes streaming first and does not overwrite the items.
pub const OUTFIT_SETTLE_DELAY: Duration = Duration::from_millis(1500);
/// Brief delay after spawning a copy when `outfit_hash == 0` so the draw handler initializes.
pub const POST_SPAWN_NO_OUTFIT_DELAY: Duration = Duration::from_millis(250);
/// Interval between queue-drain checks while items are streaming.
pub const QUEUE_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Delay after the item queue drains before reading back worn items.
pub const ITEMS_SETTLE_DELAY: Duration = Duration::from_millis(1500);
/// Hard cap on waiting for queued items to drain.
pub const ITEMS_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Retry delay when a fresh copy does not have MetaPed data yet.
pub const NO_METAPED_RETRY_DELAY: Duration = Duration::from_secs(2);
/// Delay before running a single gentle drift read-back check after settling.
pub const DRIFT_RECHECK_DELAY: Duration = Duration::from_secs(8);
/// Minimum interval between diagnostic looks log lines per player.
pub const LOOKS_LOG_COOLDOWN: Duration = Duration::from_millis(500);

// ---------------------------------------------------------------------------
// Game <-> protocol conversions
// ---------------------------------------------------------------------------

/// Converts a game-crate [`PedLooks`] into a wire [`PedLooksState`] with `version`.
pub fn game_to_proto_looks(version: u32, looks: &PedLooks) -> PedLooksState {
    let canon = looks.canonicalized();
    let items = canon
        .items
        .into_iter()
        .take(MAX_PED_LOOKS_ITEMS)
        .map(|w| PedLooksItem {
            item_hash: w.item_hash,
            var_hash: w.var_hash,
            category_hash: w.category_hash,
        })
        .collect();
    PedLooksState {
        version,
        outfit_hash: canon.outfit_hash,
        items,
    }
}

/// Converts a wire [`PedLooksState`] into a game-crate [`PedLooks`].
pub fn proto_to_game_looks(looks: &PedLooksState) -> PedLooks {
    let items = looks
        .items
        .iter()
        .take(MAX_LOOKS_ITEMS)
        .filter(|i| i.item_hash != 0)
        .map(|i| WornItem {
            item_hash: i.item_hash,
            var_hash: i.var_hash,
            category_hash: i.category_hash,
        })
        .collect();
    PedLooks {
        outfit_hash: looks.outfit_hash,
        items,
    }
    .canonicalized()
}

// ---------------------------------------------------------------------------
// 1. Local looks polling, change detection & debounce
// ---------------------------------------------------------------------------

/// Tracks the local player's appearance, debounces rapid changes, sends on join,
/// and replays the current look (same version) when a newcomer joins.
#[derive(Clone, Debug)]
pub struct LocalLooksTracker {
    poll_interval: Duration,
    debounce: Duration,
    version: u32,
    next_poll_at: Option<Instant>,
    last_sent_canon: Option<PedLooks>,
    last_sent_wire: Option<PedLooksState>,
    pending_change: Option<(PedLooks, Instant)>,
    newcomer_resend_at: Option<Instant>,
}

impl Default for LocalLooksTracker {
    fn default() -> Self {
        Self::new(LOCAL_LOOKS_POLL_INTERVAL, LOCAL_LOOKS_DEBOUNCE)
    }
}

impl LocalLooksTracker {
    pub const fn new(poll_interval: Duration, debounce: Duration) -> Self {
        Self {
            poll_interval,
            debounce,
            version: 0,
            next_poll_at: None,
            last_sent_canon: None,
            last_sent_wire: None,
            pending_change: None,
            newcomer_resend_at: None,
        }
    }

    /// Resets all state on session start or end.
    pub fn reset(&mut self) {
        self.version = 0;
        self.next_poll_at = None;
        self.last_sent_canon = None;
        self.last_sent_wire = None;
        self.pending_change = None;
        self.newcomer_resend_at = None;
    }

    /// Latest transmitted looks snapshot, if any.
    #[inline]
    pub fn last_sent(&self) -> Option<&PedLooksState> {
        self.last_sent_wire.as_ref()
    }

    /// Returns `true` when it is time to read the local player's MetaPed state.
    #[inline]
    pub fn poll_due(&self, now: Instant) -> bool {
        self.next_poll_at.is_none_or(|t| now >= t)
    }

    /// Nudges the next poll to run immediately (e.g. after the local player changes model).
    pub fn trigger_immediate_poll(&mut self, now: Instant) {
        self.next_poll_at = Some(now);
    }

    /// Schedules a coalesced re-send of the current look (same version) for a newcomer.
    pub fn on_newcomer_joined(&mut self, now: Instant) {
        if self.last_sent_wire.is_some() && self.newcomer_resend_at.is_none() {
            self.newcomer_resend_at = Some(now + NEWCOMER_RESEND_COALESCE);
        }
    }

    /// Returns a coalesced newcomer resend payload once due (does not bump `version`).
    pub fn take_newcomer_resend(&mut self, now: Instant) -> Option<PedLooksState> {
        let due = self.newcomer_resend_at?;
        if now < due {
            return None;
        }
        self.newcomer_resend_at = None;
        self.last_sent_wire.clone()
    }

    /// Feeds a freshly read local [`PedLooks`] at `now`.
    ///
    /// - On join (first non-empty reading): emits immediately as `v1`.
    /// - On change: waits until the same new canonical look holds for `debounce`, then
    ///   bumps `version` and emits once.
    /// - On unchanged look: clears any transient pending change and emits `None`.
    pub fn observe(&mut self, now: Instant, reading: &PedLooks) -> Option<PedLooksState> {
        self.next_poll_at = Some(now + self.poll_interval);
        let canon = reading.canonicalized();

        if self.last_sent_canon.is_none() {
            if canon.is_empty() {
                return None;
            }
            self.version = 1;
            let wire = game_to_proto_looks(self.version, &canon);
            self.last_sent_canon = Some(canon);
            self.last_sent_wire = Some(wire.clone());
            self.pending_change = None;
            self.newcomer_resend_at = None;
            return Some(wire);
        }

        if self.last_sent_canon.as_ref() == Some(&canon) {
            self.pending_change = None;
            return None;
        }

        // Ignore transient all-empty reads (e.g. mid-model-swap frame before MetaPed loads).
        if canon.is_empty() {
            return None;
        }

        match &self.pending_change {
            Some((prev_pending, since)) if prev_pending == &canon => {
                if now.saturating_duration_since(*since) >= self.debounce {
                    self.version = self.version.wrapping_add(1).max(1);
                    let wire = game_to_proto_looks(self.version, &canon);
                    self.last_sent_canon = Some(canon);
                    self.last_sent_wire = Some(wire.clone());
                    self.pending_change = None;
                    self.newcomer_resend_at = None;
                    Some(wire)
                } else {
                    None
                }
            }
            _ => {
                if self.debounce.is_zero() {
                    self.version = self.version.wrapping_add(1).max(1);
                    let wire = game_to_proto_looks(self.version, &canon);
                    self.last_sent_canon = Some(canon);
                    self.last_sent_wire = Some(wire.clone());
                    self.pending_change = None;
                    self.newcomer_resend_at = None;
                    Some(wire)
                } else {
                    self.pending_change = Some((canon, now));
                    None
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Seamless mid-session model change tracker
// ---------------------------------------------------------------------------

/// Decision returned by [`ModelSwapTracker::evaluate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelSwapAction {
    /// Current copy already matches the desired model (or target is 0 / previously failed).
    KeepCurrent,
    /// Caller should poll/request `target_model` asynchronously via `ModelRequestBook`.
    NeedPoll(u64),
    /// New model is still streaming; keep the existing copy alive and visible.
    Streaming,
    /// New model is loaded and ready — despawn old and spawn new on this frame!
    SwapNow { from_model: u64, to_model: u64 },
    /// New model is invalid or timed out — stay on current copy and log once.
    Failed { target_model: u64, reason: &'static str },
}

/// Tracks pre-streaming for a mid-session model change on a live remote player copy.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModelSwapTracker {
    pending: Option<(u64, Instant)>,
    failed_model: Option<u64>,
}

impl ModelSwapTracker {
    pub const fn new() -> Self {
        Self {
            pending: None,
            failed_model: None,
        }
    }

    pub fn reset(&mut self) {
        self.pending = None;
        self.failed_model = None;
    }

    /// Evaluates whether a live copy with `current_model` should pre-stream or swap to `desired_model`.
    ///
    /// Pass `poll = None` to ask whether a model poll is needed; if [`ModelSwapAction::NeedPoll`]
    /// is returned, poll `ModelRequestBook` and call `evaluate` again with `Some(poll_result)`.
    pub fn evaluate(
        &mut self,
        current_model: u64,
        desired_model: u64,
        poll: Option<ModelPoll>,
        now: Instant,
    ) -> ModelSwapAction {
        if desired_model == 0 || desired_model == current_model {
            self.pending = None;
            self.failed_model = None;
            return ModelSwapAction::KeepCurrent;
        }
        if self.failed_model == Some(desired_model) {
            return ModelSwapAction::KeepCurrent;
        }
        let requested_at = match self.pending {
            Some((m, t)) if m == desired_model => t,
            _ => {
                self.pending = Some((desired_model, now));
                now
            }
        };
        match poll {
            None => ModelSwapAction::NeedPoll(desired_model),
            Some(ModelPoll::Ready(_)) => {
                self.pending = None;
                self.failed_model = None;
                ModelSwapAction::SwapNow {
                    from_model: current_model,
                    to_model: desired_model,
                }
            }
            Some(ModelPoll::InvalidModel) => {
                self.pending = None;
                self.failed_model = Some(desired_model);
                ModelSwapAction::Failed {
                    target_model: desired_model,
                    reason: "invalid model hash",
                }
            }
            Some(ModelPoll::Loading { .. } | ModelPoll::QueueFull) => {
                if now.saturating_duration_since(requested_at) >= MODEL_SWAP_TIMEOUT {
                    self.pending = None;
                    self.failed_model = Some(desired_model);
                    ModelSwapAction::Failed {
                        target_model: desired_model,
                        reason: "model stream timed out",
                    }
                } else {
                    ModelSwapAction::Streaming
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Per-remote-copy looks applicator state machine
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DressPhase {
    Idle,
    WaitingForOutfit {
        items_at: Instant,
        round: u8,
    },
    WaitingForItems {
        round: u8,
        queued_count: usize,
        wait_since: Instant,
        settled: bool,
        check_at: Instant,
        applied_total: usize,
        worn_before: usize,
    },
    Done {
        drift_check_at: Instant,
        drift_checked: bool,
    },
}

/// Next game-thread operation requested by [`RemoteLooksController::poll_action`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteLooksAction {
    /// Nothing to do this tick.
    None,
    /// Apply base MetaPed outfit preset to the copy.
    ApplyOutfit {
        version: u32,
        outfit_hash: u32,
        item_count: usize,
    },
    /// Read copy's worn items, diff against `want`, remove extra categories, and enqueue missing items.
    RunItemRound {
        version: u32,
        round: u8,
        want: PedLooks,
    },
    /// Check whether queued items for this copy have drained (and read back once settled).
    CheckItems {
        version: u32,
        round: u8,
        settled: bool,
        timed_out: bool,
        queued_count: usize,
        want: PedLooks,
    },
    /// Single gentle read-back check after settling to verify the game didn't strip the copy.
    DriftCheck {
        version: u32,
        want: PedLooks,
    },
}

/// Per-remote-player appearance sync controller.
#[derive(Clone, Debug)]
pub struct RemoteLooksController {
    desired: Option<PedLooksState>,
    applied_entity: u64,
    applied_version: Option<u32>,
    items_disabled: bool,
    phase: DressPhase,
    last_log_at: Option<Instant>,
}

impl Default for RemoteLooksController {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteLooksController {
    pub const fn new() -> Self {
        Self {
            desired: None,
            applied_entity: 0,
            applied_version: None,
            items_disabled: false,
            phase: DressPhase::Idle,
            last_log_at: None,
        }
    }

    /// Records a received `PedLooksState` from the network. Returns `true` if newer/accepted.
    pub fn on_received(&mut self, looks: PedLooksState) -> bool {
        if let Some(cur) = &self.desired
            && (looks.version < cur.version
                || (looks.version == cur.version && looks == *cur))
        {
            return false;
        }
        self.desired = Some(looks);
        true
    }

    /// Resets per-copy application state when the copy is respawned or re-modeled,
    /// preserving `desired` so the new copy is dressed immediately.
    pub fn on_copy_replaced(&mut self) {
        self.applied_entity = 0;
        self.applied_version = None;
        self.items_disabled = false;
        self.phase = DressPhase::Idle;
    }

    /// Disables item-by-item dressing on this copy (e.g. missing RVAs or game not drawing items).
    pub fn disable_items(&mut self) {
        self.items_disabled = true;
        self.phase = DressPhase::Idle;
    }

    #[inline]
    pub fn items_disabled(&self) -> bool {
        self.items_disabled
    }

    #[inline]
    pub fn desired(&self) -> Option<&PedLooksState> {
        self.desired.as_ref()
    }

    #[inline]
    pub fn desired_outfit_hash(&self) -> u32 {
        self.desired.as_ref().map_or(0, |l| l.outfit_hash)
    }

    #[inline]
    pub fn applied_version(&self) -> Option<u32> {
        self.applied_version
    }

    /// Rate-limit check for diagnostic log lines for this player.
    pub fn allow_log(&mut self, now: Instant) -> bool {
        if self
            .last_log_at
            .is_some_and(|t| now.saturating_duration_since(t) < LOOKS_LOG_COOLDOWN)
        {
            return false;
        }
        self.last_log_at = Some(now);
        true
    }

    /// Advances the controller for live copy `entity` at `now` and returns what the
    /// game thread should do next.
    pub fn poll_action(
        &mut self,
        entity: u64,
        just_spawned_with_outfit: bool,
        now: Instant,
    ) -> RemoteLooksAction {
        if entity == 0 {
            return RemoteLooksAction::None;
        }
        let Some(desired) = self.desired.as_ref() else {
            return RemoteLooksAction::None;
        };

        let entity_changed = self.applied_entity != entity;
        let version_changed = self.applied_version != Some(desired.version);

        if entity_changed || version_changed {
            self.applied_entity = entity;
            self.applied_version = Some(desired.version);
            if entity_changed {
                self.items_disabled = false;
            }
            if just_spawned_with_outfit && desired.outfit_hash != 0 {
                // Spawn already applied the desired outfit preset directly; wait for it to settle,
                // then queue overlay items.
                if desired.items.is_empty() || self.items_disabled {
                    self.phase = DressPhase::Done {
                        drift_check_at: now + DRIFT_RECHECK_DELAY,
                        drift_checked: false,
                    };
                } else {
                    self.phase = DressPhase::WaitingForOutfit {
                        items_at: now + OUTFIT_SETTLE_DELAY,
                        round: 0,
                    };
                }
                return RemoteLooksAction::None;
            }
            self.phase = DressPhase::Idle;
            if desired.outfit_hash != 0 {
                return RemoteLooksAction::ApplyOutfit {
                    version: desired.version,
                    outfit_hash: desired.outfit_hash,
                    item_count: desired.items.len(),
                };
            }
            // No base outfit preset; jump straight to overlay items (after brief post-spawn delay
            // if the copy was just created).
            if desired.items.is_empty() || self.items_disabled {
                self.phase = DressPhase::Done {
                    drift_check_at: now + DRIFT_RECHECK_DELAY,
                    drift_checked: false,
                };
                return RemoteLooksAction::None;
            }
            let delay = if entity_changed {
                POST_SPAWN_NO_OUTFIT_DELAY
            } else {
                Duration::ZERO
            };
            self.phase = DressPhase::WaitingForOutfit {
                items_at: now + delay,
                round: 0,
            };
            if delay.is_zero() {
                return RemoteLooksAction::RunItemRound {
                    version: desired.version,
                    round: 0,
                    want: proto_to_game_looks(desired),
                };
            }
            return RemoteLooksAction::None;
        }

        match self.phase {
            DressPhase::Idle => RemoteLooksAction::None,
            DressPhase::WaitingForOutfit { items_at, round } => {
                if now < items_at {
                    return RemoteLooksAction::None;
                }
                if desired.items.is_empty() || self.items_disabled {
                    self.phase = DressPhase::Done {
                        drift_check_at: now + DRIFT_RECHECK_DELAY,
                        drift_checked: false,
                    };
                    return RemoteLooksAction::None;
                }
                RemoteLooksAction::RunItemRound {
                    version: desired.version,
                    round,
                    want: proto_to_game_looks(desired),
                }
            }
            DressPhase::WaitingForItems {
                round,
                queued_count,
                wait_since,
                settled,
                check_at,
                ..
            } => {
                if now < check_at {
                    return RemoteLooksAction::None;
                }
                let timed_out = now.saturating_duration_since(wait_since) >= ITEMS_WAIT_TIMEOUT;
                RemoteLooksAction::CheckItems {
                    version: desired.version,
                    round,
                    settled,
                    timed_out,
                    queued_count,
                    want: proto_to_game_looks(desired),
                }
            }
            DressPhase::Done {
                drift_check_at,
                drift_checked,
            } => {
                if !drift_checked && now >= drift_check_at {
                    self.phase = DressPhase::Done {
                        drift_check_at,
                        drift_checked: true,
                    };
                    RemoteLooksAction::DriftCheck {
                        version: desired.version,
                        want: proto_to_game_looks(desired),
                    }
                } else {
                    RemoteLooksAction::None
                }
            }
        }
    }

    /// Called right after [`RemoteLooksAction::ApplyOutfit`] runs.
    pub fn on_outfit_applied(&mut self, applied: bool, now: Instant) {
        let has_items = self.desired.as_ref().is_some_and(|l| !l.items.is_empty());
        if !has_items || self.items_disabled {
            self.phase = DressPhase::Done {
                drift_check_at: now + DRIFT_RECHECK_DELAY,
                drift_checked: false,
            };
            return;
        }
        let delay = if applied {
            OUTFIT_SETTLE_DELAY
        } else {
            Duration::ZERO
        };
        self.phase = DressPhase::WaitingForOutfit {
            items_at: now + delay,
            round: 0,
        };
    }

    /// Called when [`RemoteLooksAction::RunItemRound`] found no MetaPed data on the copy yet.
    pub fn on_round_no_metaped(&mut self, round: u8, now: Instant) {
        if round == 0 {
            self.phase = DressPhase::WaitingForOutfit {
                items_at: now + NO_METAPED_RETRY_DELAY,
                round: 1,
            };
        } else {
            self.phase = DressPhase::Done {
                drift_check_at: now + DRIFT_RECHECK_DELAY,
                drift_checked: true,
            };
        }
    }

    /// Called after [`RemoteLooksAction::RunItemRound`] computed `plan` and enqueued `queued_count` items.
    pub fn on_round_queued(&mut self, round: u8, plan: &DressPlan, queued_count: usize, now: Instant) {
        if queued_count == 0 && plan.take_off.is_empty() {
            self.phase = DressPhase::Done {
                drift_check_at: now + DRIFT_RECHECK_DELAY,
                drift_checked: false,
            };
            return;
        }
        let prev_applied = match self.phase {
            DressPhase::WaitingForItems { applied_total, .. } => applied_total,
            _ => 0,
        };
        let prev_worn = match self.phase {
            DressPhase::WaitingForItems { worn_before, .. } => worn_before,
            _ => plan.worn,
        };
        self.phase = DressPhase::WaitingForItems {
            round,
            queued_count,
            wait_since: now,
            settled: false,
            check_at: now + QUEUE_POLL_INTERVAL,
            applied_total: prev_applied,
            worn_before: prev_worn,
        };
    }

    /// Called during [`RemoteLooksAction::CheckItems`] when the item queue still has pending entries.
    pub fn on_items_still_pending(&mut self, now: Instant) {
        if let DressPhase::WaitingForItems {
            ref mut check_at, ..
        } = self.phase
        {
            *check_at = now + QUEUE_POLL_INTERVAL;
        }
    }

    /// Called during [`RemoteLooksAction::CheckItems`] once the queue has drained, to wait
    /// `ITEMS_SETTLE_DELAY` for the game to finish rendering before read-back.
    pub fn on_items_queue_drained(&mut self, now: Instant) {
        if let DressPhase::WaitingForItems {
            ref mut settled,
            ref mut check_at,
            ..
        } = self.phase
        {
            *settled = true;
            *check_at = now + ITEMS_SETTLE_DELAY;
        }
    }

    /// Called after settling and reading back worn items. Returns `true` if item-by-item was
    /// automatically disabled because the game accepted items but none appeared on the copy.
    pub fn on_items_verified(
        &mut self,
        round: u8,
        applied_now: usize,
        plan: &DressPlan,
        now: Instant,
    ) -> bool {
        let (applied_total, worn_before) = match self.phase {
            DressPhase::WaitingForItems {
                applied_total,
                worn_before,
                ..
            } => (applied_total + applied_now, worn_before),
            _ => (applied_now, 0),
        };

        if plan.is_satisfied() {
            self.phase = DressPhase::Done {
                drift_check_at: now + DRIFT_RECHECK_DELAY,
                drift_checked: false,
            };
            return false;
        }

        if round == 0 {
            // One retry round in case the base outfit finished streaming after the items.
            self.phase = DressPhase::WaitingForOutfit {
                items_at: now,
                round: 1,
            };
            return false;
        }

        let fell_back = applied_total > 0 && plan.worn <= worn_before;
        if fell_back {
            self.items_disabled = true;
        }
        self.phase = DressPhase::Done {
            drift_check_at: now + DRIFT_RECHECK_DELAY,
            drift_checked: true,
        };
        fell_back
    }

    /// Called after [`RemoteLooksAction::DriftCheck`] reads back current `(outfit_hash, worn)`.
    /// If drift is detected, schedules ONE re-apply pass (never loops).
    pub fn on_drift_checked(
        &mut self,
        current_outfit: Option<u32>,
        worn: Option<&[WornItem]>,
        now: Instant,
    ) -> bool {
        let Some(desired) = self.desired.as_ref() else {
            return false;
        };
        let outfit_drifted = desired.outfit_hash != 0
            && current_outfit.is_some_and(|cur| cur != 0 && cur != desired.outfit_hash);
        let items_drifted = !self.items_disabled
            && !desired.items.is_empty()
            && worn.is_some_and(|w| {
                let want = proto_to_game_looks(desired);
                !plan_dress(&want, w).put_on.is_empty()
            });

        if outfit_drifted {
            // Trigger one clean re-apply of outfit + items by resetting applied_version,
            // while keeping drift_checked = true once done.
            self.applied_version = None;
            return true;
        }
        if items_drifted {
            self.phase = DressPhase::WaitingForOutfit {
                items_at: now,
                round: 1, // single pass only, no further retry
            };
            return true;
        }
        false
    }
}

/// Formats failure tallies by reason from [`MetaPedItemQueue::take_outcomes`] for log lines.
pub fn format_outcome_failures(outcomes: &[(u32, DressOutcome)]) -> (usize, String) {
    let applied = outcomes
        .iter()
        .filter(|&&(_, o)| o == DressOutcome::Applied)
        .count();
    let reasons = [
        DressOutcome::Refused,
        DressOutcome::NotInCatalogue,
        DressOutcome::BadVariation,
        DressOutcome::StreamTimedOut,
        DressOutcome::NoHandle,
        DressOutcome::NoMetaPed,
        DressOutcome::PedGone,
        DressOutcome::LocalPlayerBlocked,
    ];
    let mut parts = Vec::new();
    for r in reasons {
        let n = outcomes.iter().filter(|&&(_, o)| o == r).count();
        if n > 0 {
            parts.push(format!("{}={n}", r.label()));
        }
    }
    let summary = if parts.is_empty() {
        String::new()
    } else {
        format!(" failed:[{}]", parts.join(", "))
    };
    (applied, summary)
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn worn_item(cat: u32, id: u32, var: u32) -> WornItem {
        WornItem {
            item_hash: id,
            var_hash: var,
            category_hash: cat,
        }
    }

    #[test]
    fn local_looks_tracker_sends_on_join_debounces_changes_and_resends_to_newcomers() {
        let mut tracker = LocalLooksTracker::default();
        let t0 = Instant::now();

        // Empty reading on join does not send yet.
        assert!(tracker.poll_due(t0));
        assert_eq!(tracker.observe(t0, &PedLooks::default()), None);
        assert!(!tracker.poll_due(t0 + Duration::from_millis(200)));
        assert!(tracker.poll_due(t0 + LOCAL_LOOKS_POLL_INTERVAL));

        // First real reading on join emits immediately as v1!
        let look1 = PedLooks {
            outfit_hash: 0x1111,
            items: vec![worn_item(1, 0xA1, 0x01)],
        };
        let t1 = t0 + LOCAL_LOOKS_POLL_INTERVAL;
        let sent1 = tracker.observe(t1, &look1).expect("join must emit immediately");
        assert_eq!(sent1.version, 1);
        assert_eq!(sent1.outfit_hash, 0x1111);
        assert_eq!(sent1.items.len(), 1);

        // Unchanged reading emits nothing.
        let t2 = t1 + LOCAL_LOOKS_POLL_INTERVAL;
        assert_eq!(tracker.observe(t2, &look1), None);

        // Rapid clothing browse: look2 -> look3 within debounce window does NOT emit look2.
        let look2 = PedLooks {
            outfit_hash: 0x2222,
            items: vec![worn_item(1, 0xB2, 0x02)],
        };
        let look3 = PedLooks {
            outfit_hash: 0x3333,
            items: vec![worn_item(1, 0xC3, 0x03), worn_item(2, 0xD4, 0x04)],
        };
        let t3 = t2 + LOCAL_LOOKS_POLL_INTERVAL;
        assert_eq!(tracker.observe(t3, &look2), None, "first observation starts debounce");
        let t4 = t3 + LOCAL_LOOKS_POLL_INTERVAL;
        assert_eq!(
            tracker.observe(t4, &look3),
            None,
            "changing again resets debounce to look3"
        );
        // After debounce elapses with look3 stable -> emits v2!
        let t5 = t4 + LOCAL_LOOKS_POLL_INTERVAL;
        let sent2 = tracker.observe(t5, &look3).expect("stable change emits v2");
        assert_eq!(sent2.version, 2);
        assert_eq!(sent2.outfit_hash, 0x3333);
        assert_eq!(sent2.items.len(), 2);

        // Newcomer joins -> coalesced resend emits same v2 (without bumping version).
        tracker.on_newcomer_joined(t5 + Duration::from_millis(10));
        tracker.on_newcomer_joined(t5 + Duration::from_millis(50)); // coalesced
        assert_eq!(tracker.take_newcomer_resend(t5 + Duration::from_millis(100)), None);
        let resend = tracker
            .take_newcomer_resend(t5 + Duration::from_millis(300))
            .expect("newcomer resend");
        assert_eq!(resend, sent2);
        assert_eq!(resend.version, 2);
        assert_eq!(tracker.take_newcomer_resend(t5 + Duration::from_secs(1)), None);
    }

    #[test]
    fn model_swap_tracker_prestreams_then_swaps_and_reapplies_looks() {
        let mut swap = ModelSwapTracker::new();
        let mut looks = RemoteLooksController::new();
        let t0 = Instant::now();

        let model_a = 0x6b13_b6b4_3f95_9856u64;
        let model_b = 0xfbf1_dae4_1545_b75du64;
        let copy_a = 0x2000_0010u64;
        let copy_b = 0x2000_0020u64;

        // Receive looks v1 and apply to copy A.
        let v1 = PedLooksState {
            version: 1,
            outfit_hash: 0xAA01,
            items: vec![PedLooksItem {
                item_hash: 0x501,
                var_hash: 0x11,
                category_hash: 0x10,
            }],
        };
        assert!(looks.on_received(v1.clone()));
        assert!(matches!(
            looks.poll_action(copy_a, false, t0),
            RemoteLooksAction::ApplyOutfit { version: 1, outfit_hash: 0xAA01, item_count: 1 }
        ));
        looks.on_outfit_applied(true, t0);
        assert_eq!(looks.applied_version(), Some(1));

        // Same model -> KeepCurrent.
        assert_eq!(swap.evaluate(model_a, model_a, None, t0), ModelSwapAction::KeepCurrent);

        // Remote switches protagonist to model_b -> asks to poll, streams without despawning copy_a.
        assert_eq!(swap.evaluate(model_a, model_b, None, t0), ModelSwapAction::NeedPoll(model_b));
        assert_eq!(
            swap.evaluate(
                model_a,
                model_b,
                Some(ModelPoll::Loading {
                    model_id: 42,
                    newly_requested: true,
                }),
                t0 + Duration::from_millis(50)
            ),
            ModelSwapAction::Streaming
        );

        // Model finishes streaming -> SwapNow!
        assert_eq!(
            swap.evaluate(
                model_a,
                model_b,
                Some(ModelPoll::Ready(42)),
                t0 + Duration::from_millis(200)
            ),
            ModelSwapAction::SwapNow {
                from_model: model_a,
                to_model: model_b
            }
        );

        // Copy replaced by copy_b -> looks automatically re-applies v1 to copy_b!
        looks.on_copy_replaced();
        assert_eq!(looks.desired_outfit_hash(), 0xAA01);
        assert!(matches!(
            looks.poll_action(copy_b, false, t0 + Duration::from_millis(200)),
            RemoteLooksAction::ApplyOutfit { version: 1, outfit_hash: 0xAA01, item_count: 1 }
        ));

        // Invalid model fails once and stops retrying until desired model changes.
        let bad = 0xBAD0_0001;
        assert_eq!(
            swap.evaluate(model_b, bad, Some(ModelPoll::InvalidModel), t0),
            ModelSwapAction::Failed {
                target_model: bad,
                reason: "invalid model hash"
            }
        );
        assert_eq!(swap.evaluate(model_b, bad, None, t0), ModelSwapAction::KeepCurrent);
    }

    #[test]
    fn remote_looks_controller_applies_once_verifies_and_handles_drift_without_looping() {
        let mut ctrl = RemoteLooksController::new();
        let t0 = Instant::now();
        let ped = 0x3000_0010;

        let v1 = PedLooksState {
            version: 1,
            outfit_hash: 0xBEEF,
            items: vec![PedLooksItem {
                item_hash: 0x7001,
                var_hash: 0x22,
                category_hash: 0x05,
            }],
        };
        assert!(ctrl.on_received(v1.clone()));
        // Duplicate or older version ignored.
        assert!(!ctrl.on_received(v1));

        // Copy spawned with desired outfit already applied -> skips redundant ApplyOutfit,
        // waits OUTFIT_SETTLE_DELAY before queuing items.
        assert_eq!(ctrl.poll_action(ped, true, t0), RemoteLooksAction::None);
        assert_eq!(
            ctrl.poll_action(ped, false, t0 + Duration::from_millis(500)),
            RemoteLooksAction::None
        );
        let t_items = t0 + OUTFIT_SETTLE_DELAY;
        let round0 = ctrl.poll_action(ped, false, t_items);
        assert!(matches!(round0, RemoteLooksAction::RunItemRound { version: 1, round: 0, .. }));

        // Queue 1 item -> poll after 500ms -> queue drained -> settle 1500ms -> verify satisfied.
        let plan_missing = DressPlan {
            put_on: vec![(0x7001, 0x22)],
            take_off: vec![],
            worn: 0,
            extra: 0,
        };
        ctrl.on_round_queued(0, &plan_missing, 1, t_items);
        let t_q = t_items + QUEUE_POLL_INTERVAL;
        assert!(matches!(
            ctrl.poll_action(ped, false, t_q),
            RemoteLooksAction::CheckItems { settled: false, .. }
        ));
        ctrl.on_items_queue_drained(t_q);
        let t_verify = t_q + ITEMS_SETTLE_DELAY;
        assert!(matches!(
            ctrl.poll_action(ped, false, t_verify),
            RemoteLooksAction::CheckItems { settled: true, .. }
        ));
        let plan_done = DressPlan {
            put_on: vec![],
            take_off: vec![],
            worn: 1,
            extra: 0,
        };
        assert!(!ctrl.on_items_verified(0, 1, &plan_done, t_verify));

        // Done: no work until single drift check at +8s.
        assert_eq!(
            ctrl.poll_action(ped, false, t_verify + Duration::from_secs(3)),
            RemoteLooksAction::None
        );
        assert!(matches!(
            ctrl.poll_action(ped, false, t_verify + DRIFT_RECHECK_DELAY),
            RemoteLooksAction::DriftCheck { version: 1, .. }
        ));
        // No drift -> silent forever until version changes.
        assert!(!ctrl.on_drift_checked(
            Some(0xBEEF),
            Some(&[worn_item(0x05, 0x7001, 0x22)]),
            t_verify + DRIFT_RECHECK_DELAY
        ));
        assert_eq!(
            ctrl.poll_action(ped, false, t_verify + Duration::from_secs(60)),
            RemoteLooksAction::None
        );
    }
}
