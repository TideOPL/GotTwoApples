// SPDX-License-Identifier: GPL-3.0-or-later
//! Built-in `presence` sync module: logs player joins/leaves and shows a short plain-text HUD
//! notice line for a few seconds.

use std::time::{Duration, Instant};

use gottwoapples_mp_proto::ByeReason;

use crate::logger::LogHandle;
use crate::session::{RosterChange, RosterPlayer};
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Duration a join/leave HUD notice remains visible before fading out.
pub const PRESENCE_NOTICE_DURATION: Duration = Duration::from_secs(4);

/// Minimal built-in [`SyncModule`] proving the registry seam and providing join/leave presence.
pub struct PresenceModule {
    logger: Option<LogHandle>,
    local_player_id: u16,
    notice: Option<(String, Instant)>,
    notice_duration: Duration,
}

impl PresenceModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self {
            logger,
            local_player_id: 0,
            notice: None,
            notice_duration: PRESENCE_NOTICE_DURATION,
        }
    }

    /// Creates a `PresenceModule` with a custom notice duration (handy for fast unit tests).
    pub fn with_duration(logger: Option<LogHandle>, duration: Duration) -> Self {
        Self {
            logger,
            local_player_id: 0,
            notice: None,
            notice_duration: duration,
        }
    }

    fn show_notice(&mut self, text: String, now: Instant) {
        self.notice = Some((text, now + self.notice_duration));
    }

    fn log_info(&self, msg: &str) {
        if let Some(ref log) = self.logger {
            log.info(msg.to_owned());
        }
    }
}

impl SyncModule for PresenceModule {
    fn name(&self) -> &'static str {
        "presence"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, info: &SessionStartInfo) {
        self.local_player_id = info.local_player_id;
        self.notice = None;
        self.log_info(&format!(
            "[presence] joined '{}' (host: {}, id={})",
            info.server_name, info.host_name, info.local_player_id
        ));
    }

    fn on_session_end(&mut self, reason: &str) {
        self.log_info(&format!("[presence] session ended: {reason}"));
        self.local_player_id = 0;
        self.notice = None;
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if let Some((_, expires_at)) = &self.notice
            && ctx.now >= *expires_at
        {
            self.notice = None;
        }
    }

    fn on_roster_change(&mut self, change: &RosterChange, _roster: &[RosterPlayer]) {
        let now = Instant::now();
        match change {
            RosterChange::Joined { player_id, name } => {
                if *player_id == self.local_player_id {
                    return;
                }
                let text = format!("{name} joined");
                self.log_info(&format!("[presence] {text} (id={player_id})"));
                self.show_notice(text, now);
            }
            RosterChange::Left {
                player_id,
                name,
                reason,
            } => {
                if *player_id == self.local_player_id {
                    return;
                }
                let text = match reason {
                    ByeReason::Timeout => format!("{name} timed out"),
                    ByeReason::Kicked => format!("{name} was kicked"),
                    _ => format!("{name} left"),
                };
                self.log_info(&format!("[presence] {text} (id={player_id}, {reason:?})"));
                self.show_notice(text, now);
            }
            RosterChange::Synced => {}
        }
    }

    fn hud_notice(&self, now: Instant) -> Option<&str> {
        self.notice
            .as_ref()
            .and_then(|(text, expires_at)| (now < *expires_at).then_some(text.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetQueues;
    use crate::session::SessionSnapshot;
    use gottwoapples_game::budget::FrameBudget;
    use gottwoapples_game::rva::RvaTable;
    use std::sync::Arc;
    use tempfile::tempdir;

    #[test]
    fn presence_logs_joins_and_leaves_and_expires_hud_notice() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp.log");
        let prof_path = dir.path().join("profile.log");
        let log = LogHandle::start(log_path.clone(), prof_path);

        let mut presence = PresenceModule::with_duration(Some(log.clone()), Duration::from_millis(50));
        presence.on_session_start(&SessionStartInfo {
            local_player_id: 1,
            local_player_name: "Tide".into(),
            server_name: "Vice Lobby".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: gottwoapples_mp_proto::caps::ALL_V3,
            is_hosting: true,
        });

        // Local player join should not trigger a remote join notice.
        presence.on_roster_change(
            &RosterChange::Joined {
                player_id: 1,
                name: "Tide".into(),
            },
            &[],
        );
        assert_eq!(presence.hud_notice(Instant::now()), None);

        // Remote player joins -> HUD notice shown.
        presence.on_roster_change(
            &RosterChange::Joined {
                player_id: 2,
                name: "Alex".into(),
            },
            &[],
        );
        assert_eq!(presence.hud_notice(Instant::now()), Some("Alex joined"));

        // After duration elapses, `on_tick` clears the notice.
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let mut budget = FrameBudget::start_frame();
        let snap = SessionSnapshot::default();
        let future = Instant::now() + Duration::from_millis(100);
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &snap,
            now: future,
            dt_secs: 0.016,
            logger: Some(&log),
        };
        presence.on_tick(&mut ctx);
        assert_eq!(presence.hud_notice(future), None);

        // Remote player leaves -> HUD notice shown.
        presence.on_roster_change(
            &RosterChange::Left {
                player_id: 2,
                name: "Alex".into(),
                reason: ByeReason::Leaving,
            },
            &[],
        );
        assert_eq!(presence.hud_notice(Instant::now()), Some("Alex left"));

        // Session end clears notice.
        presence.on_session_end("Left");
        assert_eq!(presence.hud_notice(Instant::now()), None);

        log.shutdown();
        let logged = std::fs::read_to_string(&log_path).expect("read log");
        assert!(logged.contains("Alex joined"), "{logged}");
        assert!(logged.contains("Alex left"), "{logged}");
    }
}
