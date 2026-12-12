// SPDX-License-Identifier: GPL-3.0-or-later
//! Publishes every live GotTwoApples MP remote player and vehicle copy from [`sync::world`] into
//! `gottwoapples-hookhub`'s shared protected-entities table so the menu's Empty World, Clear Area,
//! and nearby-destroy loops never delete or disrupt MP copies.

use gottwoapples_hookhub::HookHub;

use crate::logger::LogHandle;
use crate::sync::world;
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

enum HubTarget {
    /// Lazily attaches to the process-wide `HookHub::attach_or_create()`.
    Global,
    /// Dedicated isolated `HookHub` for unit tests.
    #[cfg(test)]
    Isolated(HookHub),
}

/// [`SyncModule`] that mirrors live `SyncWorld` remote player & vehicle copy pointers into
/// HookHub's shared protected-entities table, writing only when the set changes and clearing on
/// session end.
pub struct ProtectCopiesModule {
    logger: Option<LogHandle>,
    hub: HubTarget,
    last_published: Vec<u64>,
    scratch: Vec<u64>,
    attach_warned: bool,
}

impl ProtectCopiesModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self {
            logger,
            hub: HubTarget::Global,
            last_published: Vec::new(),
            scratch: Vec::new(),
            attach_warned: false,
        }
    }

    #[cfg(test)]
    pub fn with_hub(hub: HookHub, logger: Option<LogHandle>) -> Self {
        Self {
            logger,
            hub: HubTarget::Isolated(hub),
            last_published: Vec::new(),
            scratch: Vec::new(),
            attach_warned: false,
        }
    }

    fn resolve_hub(&mut self) -> Option<&HookHub> {
        match &self.hub {
            HubTarget::Global => match HookHub::attach_or_create() {
                Ok(h) => Some(h),
                Err(err) => {
                    if !self.attach_warned {
                        self.attach_warned = true;
                        if let Some(ref log) = self.logger {
                            log.warn(format!(
                                "[protect] HookHub unavailable ({err}); MP copies not published to menu"
                            ));
                        }
                    }
                    None
                }
            },
            #[cfg(test)]
            HubTarget::Isolated(h) => Some(h),
        }
    }

    fn clear_table(&mut self) {
        self.last_published.clear();
        self.scratch.clear();
        if let Some(hub) = self.resolve_hub() {
            hub.clear_protected_entities();
        }
    }

    fn publish_if_changed(&mut self) {
        self.scratch.clear();
        world::with_world(|w| {
            for vc in w.vehicle_copies.values() {
                if vc.entity != 0 {
                    self.scratch.push(vc.entity);
                }
            }
            for pc in w.player_copies.values() {
                if pc.entity != 0 {
                    self.scratch.push(pc.entity);
                }
            }
            for ec in w.entity_copies.values() {
                if ec.entity != 0 {
                    self.scratch.push(ec.entity);
                }
            }
        });
        self.scratch.sort_unstable();
        self.scratch.dedup();

        if self.scratch == self.last_published {
            return;
        }

        // Split borrows via local resolve: clone into `last_published` only when hub write occurs.
        let published = match &self.hub {
            HubTarget::Global => match HookHub::attach_or_create() {
                Ok(hub) => {
                    hub.set_protected_entities(&self.scratch);
                    true
                }
                Err(err) => {
                    if !self.attach_warned {
                        self.attach_warned = true;
                        if let Some(ref log) = self.logger {
                            log.warn(format!(
                                "[protect] HookHub unavailable ({err}); MP copies not published to menu"
                            ));
                        }
                    }
                    false
                }
            },
            #[cfg(test)]
            HubTarget::Isolated(hub) => {
                hub.set_protected_entities(&self.scratch);
                true
            }
        };

        if published {
            self.last_published.clear();
            self.last_published.extend_from_slice(&self.scratch);
        }
    }
}

impl Drop for ProtectCopiesModule {
    fn drop(&mut self) {
        if !self.last_published.is_empty() {
            self.clear_table();
        }
    }
}

impl SyncModule for ProtectCopiesModule {
    fn name(&self) -> &'static str {
        "protect"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, _info: &SessionStartInfo) {
        self.clear_table();
    }

    fn on_session_end(&mut self, _reason: &str) {
        self.clear_table();
    }

    fn on_tick(&mut self, _ctx: &mut TickCtx<'_>) {
        self.publish_if_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetQueues;
    use crate::session::SessionSnapshot;
    use crate::sync::world::{PlayerCopy, VehicleCopy};
    use gottwoapples_game::budget::FrameBudget;
    use gottwoapples_game::rva::RvaTable;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn isolated_hub_pair(tag: &str) -> (HookHub, HookHub) {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let map = format!("Local\\G2A_ProtectTest_{tag}_{pid}_{id}");
        let mtx = format!("Local\\G2A_ProtectTestMtx_{tag}_{pid}_{id}");
        let writer = HookHub::attach_or_create_named(&map, &mtx).expect("create writer hub");
        let reader = HookHub::attach_or_create_named(&map, &mtx).expect("attach reader hub");
        (writer, reader)
    }

    fn test_session_start() -> SessionStartInfo {
        SessionStartInfo {
            local_player_id: 1,
            local_player_name: "Tide".into(),
            server_name: "Protect Test".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: gottwoapples_mp_proto::caps::ALL_V3,
            is_hosting: true,
        }
    }

    fn tick_module(module: &mut ProtectCopiesModule) {
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let mut budget = FrameBudget::start_frame();
        let snap = SessionSnapshot::default();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &snap,
            now: Instant::now(),
            dt_secs: 0.016,
            logger: None,
        };
        module.on_tick(&mut ctx);
    }

    #[test]
    fn publishes_world_copies_only_on_change_and_clears_on_session_end() {
        world::clear();
        let (writer_hub, reader_hub) = isolated_hub_pair("lifecycle");
        let mut module = ProtectCopiesModule::with_hub(writer_hub, None);

        module.on_session_start(&test_session_start());
        let gen_after_start = reader_hub.protected_entities_generation();
        assert!(reader_hub.protected_entities().is_empty());

        // Empty world tick must not trigger a HookHub write.
        tick_module(&mut module);
        assert_eq!(reader_hub.protected_entities_generation(), gen_after_start);

        // Populate SyncWorld with live player/vehicle copies plus a pending spawn (`entity = 0`).
        world::with_world(|w| {
            w.vehicle_copies.insert(
                10,
                VehicleCopy {
                    entity: 0,
                    owner_id: 2,
                    model: 0xAA,
                },
            );
            w.vehicle_copies.insert(
                11,
                VehicleCopy {
                    entity: 0x1000_2000,
                    owner_id: 2,
                    model: 0xBB,
                },
            );
            w.player_copies.insert(2, PlayerCopy { entity: 0x1000_1000 });
            w.player_copies.insert(3, PlayerCopy { entity: 0 });
            w.entity_copies.insert(
                0x8000_0001,
                crate::sync::world::EntityCopy {
                    entity: 0x1000_4000,
                    kind: gottwoapples_mp_proto::EntityKind::Ped,
                    owner_id: 2,
                    model: 0xCC,
                },
            );
            w.entity_copies.insert(
                0x8000_0002,
                crate::sync::world::EntityCopy {
                    entity: 0,
                    kind: gottwoapples_mp_proto::EntityKind::Vehicle,
                    owner_id: 2,
                    model: 0xDD,
                },
            );
        });

        tick_module(&mut module);
        let gen_after_first = reader_hub.protected_entities_generation();
        assert_eq!(gen_after_first, gen_after_start + 1);
        assert_eq!(
            reader_hub.protected_entities(),
            vec![0x1000_1000, 0x1000_2000, 0x1000_4000]
        );

        // Unchanged world on subsequent ticks must be a no-op (generation unchanged).
        tick_module(&mut module);
        tick_module(&mut module);
        assert_eq!(reader_hub.protected_entities_generation(), gen_after_first);

        // Mutate world: remove vehicle 11, spawn player 3.
        world::with_world(|w| {
            w.vehicle_copies.remove(&11);
            w.player_copies.insert(3, PlayerCopy { entity: 0x1000_3000 });
        });
        tick_module(&mut module);
        assert_eq!(
            reader_hub.protected_entities_generation(),
            gen_after_first + 1
        );
        assert_eq!(
            reader_hub.protected_entities(),
            vec![0x1000_1000, 0x1000_3000, 0x1000_4000]
        );

        // Session end clears the shared HookHub table.
        module.on_session_end("Done");
        assert!(reader_hub.protected_entities().is_empty());
        assert!(!reader_hub.is_entity_protected(0x1000_1000));
        world::clear();
    }

    #[test]
    fn registered_in_default_modules_after_vehicles_and_players() {
        let names: Vec<&'static str> = crate::sync::modules().iter().map(|m| m.name()).collect();
        let veh_idx = names.iter().position(|&n| n == "vehicles").expect("vehicles");
        let ped_idx = names.iter().position(|&n| n == "players").expect("players");
        let prot_idx = names.iter().position(|&n| n == "protect").expect("protect");
        assert!(prot_idx > veh_idx && prot_idx > ped_idx, "{names:?}");
    }
}
