// SPDX-License-Identifier: GPL-3.0-or-later
//! In-memory server list store with TTL expiration, secret verification, and caps.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::RwLock;

use crate::clock::Clock;
use crate::model::{PublicServerEntry, ValidatedHeartbeat};

/// Configuration limits enforced by [`ServerStore`].
#[derive(Debug, Clone, Copy)]
pub struct StoreLimits {
    pub entry_ttl_ms: u64,
    pub max_servers: usize,
    pub max_servers_per_ip: usize,
    pub heartbeat_min_interval_ms: u64,
}

/// Stored server record (kept private; `secret` is never exposed on read).
#[derive(Debug, Clone)]
struct StoredServer {
    server_id: String,
    secret: String,
    name: String,
    host_name: String,
    players: u16,
    max_players: u16,
    mp_version: String,
    proto_version: u32,
    address: String,
    uses_tunnel: bool,
    region: Option<String>,
    owner_ip: IpAddr,
    last_seen_unix: u64,
    last_seen_mono_ms: u64,
}

impl StoredServer {
    fn is_expired(&self, now_mono_ms: u64, ttl_ms: u64) -> bool {
        now_mono_ms.saturating_sub(self.last_seen_mono_ms) >= ttl_ms
    }

    fn to_public(&self) -> PublicServerEntry {
        PublicServerEntry {
            server_id: self.server_id.clone(),
            name: self.name.clone(),
            host_name: self.host_name.clone(),
            players: self.players,
            max_players: self.max_players,
            mp_version: self.mp_version.clone(),
            proto_version: self.proto_version,
            address: self.address.clone(),
            uses_tunnel: self.uses_tunnel,
            region: self.region.clone(),
            last_seen: self.last_seen_unix,
        }
    }
}

/// Result of applying a validated heartbeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatOutcome {
    pub server_id: String,
    pub address: String,
    pub last_seen: u64,
    pub created: bool,
}

/// Errors produced by [`ServerStore::upsert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpsertError {
    /// Existing active entry has a different secret.
    SecretMismatch,
    /// Same `server_id` sent a heartbeat faster than `heartbeat_min_interval_secs`.
    TooFrequent { retry_after_secs: u64 },
    /// Client IP already owns `max_servers_per_ip` active servers.
    IpLimitReached { max_per_ip: usize },
    /// Global entry cap (`max_servers`) has been reached.
    GlobalLimitReached { max_servers: usize },
}

/// Errors produced by [`ServerStore::remove`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveError {
    NotFound,
    SecretMismatch,
}

/// Thread-safe in-memory server registry.
pub struct ServerStore {
    limits: StoreLimits,
    entries: RwLock<HashMap<String, StoredServer>>,
}

impl ServerStore {
    pub fn new(limits: StoreLimits) -> Self {
        Self {
            limits,
            entries: RwLock::new(HashMap::new()),
        }
    }

    /// Create or refresh a server entry.
    pub fn upsert(
        &self,
        hb: ValidatedHeartbeat,
        client_ip: IpAddr,
        clock: &dyn Clock,
    ) -> Result<HeartbeatOutcome, UpsertError> {
        let now_unix = clock.now_unix_secs();
        let now_mono = clock.monotonic_ms();

        let mut map = self.entries.write().expect("store rwlock poisoned");
        purge_map(&mut map, now_mono, self.limits.entry_ttl_ms);

        if let Some(existing) = map.get(&hb.server_id) {
            if !ct_eq(existing.secret.as_bytes(), hb.secret.as_bytes()) {
                return Err(UpsertError::SecretMismatch);
            }

            let elapsed = now_mono.saturating_sub(existing.last_seen_mono_ms);
            if elapsed < self.limits.heartbeat_min_interval_ms {
                let wait_ms = self.limits.heartbeat_min_interval_ms - elapsed;
                let retry_after_secs = wait_ms.div_ceil(1_000).max(1);
                return Err(UpsertError::TooFrequent { retry_after_secs });
            }

            if existing.owner_ip != client_ip {
                let count_for_ip = map
                    .values()
                    .filter(|entry| entry.owner_ip == client_ip)
                    .count();
                if count_for_ip >= self.limits.max_servers_per_ip {
                    return Err(UpsertError::IpLimitReached {
                        max_per_ip: self.limits.max_servers_per_ip,
                    });
                }
            }

            let entry = map
                .get_mut(&hb.server_id)
                .expect("checked existing server_id");
            entry.name = hb.name;
            entry.host_name = hb.host_name;
            entry.players = hb.players;
            entry.max_players = hb.max_players;
            entry.mp_version = hb.mp_version;
            entry.proto_version = hb.proto_version;
            entry.address = hb.address.clone();
            entry.uses_tunnel = hb.uses_tunnel;
            entry.region = hb.region;
            entry.owner_ip = client_ip;
            entry.last_seen_unix = now_unix;
            entry.last_seen_mono_ms = now_mono;

            Ok(HeartbeatOutcome {
                server_id: hb.server_id,
                address: hb.address,
                last_seen: now_unix,
                created: false,
            })
        } else {
            let count_for_ip = map
                .values()
                .filter(|entry| entry.owner_ip == client_ip)
                .count();
            if count_for_ip >= self.limits.max_servers_per_ip {
                return Err(UpsertError::IpLimitReached {
                    max_per_ip: self.limits.max_servers_per_ip,
                });
            }

            if map.len() >= self.limits.max_servers {
                return Err(UpsertError::GlobalLimitReached {
                    max_servers: self.limits.max_servers,
                });
            }

            let outcome = HeartbeatOutcome {
                server_id: hb.server_id.clone(),
                address: hb.address.clone(),
                last_seen: now_unix,
                created: true,
            };

            map.insert(
                hb.server_id.clone(),
                StoredServer {
                    server_id: hb.server_id,
                    secret: hb.secret,
                    name: hb.name,
                    host_name: hb.host_name,
                    players: hb.players,
                    max_players: hb.max_players,
                    mp_version: hb.mp_version,
                    proto_version: hb.proto_version,
                    address: hb.address,
                    uses_tunnel: hb.uses_tunnel,
                    region: hb.region,
                    owner_ip: client_ip,
                    last_seen_unix: now_unix,
                    last_seen_mono_ms: now_mono,
                },
            );

            Ok(outcome)
        }
    }

    /// Remove an active server entry if its secret matches.
    pub fn remove(
        &self,
        server_id: &str,
        secret: &str,
        clock: &dyn Clock,
    ) -> Result<(), RemoveError> {
        let now_mono = clock.monotonic_ms();
        let mut map = self.entries.write().expect("store rwlock poisoned");
        purge_map(&mut map, now_mono, self.limits.entry_ttl_ms);

        let Some(existing) = map.get(server_id) else {
            return Err(RemoveError::NotFound);
        };
        if !ct_eq(existing.secret.as_bytes(), secret.as_bytes()) {
            return Err(RemoveError::SecretMismatch);
        }
        map.remove(server_id);
        Ok(())
    }

    /// Return all non-expired servers, optionally filtered by `proto_version`,
    /// sorted by `players` descending, then `name` ascending (case-insensitive).
    pub fn list(&self, proto: Option<u32>, clock: &dyn Clock) -> Vec<PublicServerEntry> {
        let now_mono = clock.monotonic_ms();
        let map = self.entries.read().expect("store rwlock poisoned");

        let mut servers: Vec<PublicServerEntry> = map
            .values()
            .filter(|entry| !entry.is_expired(now_mono, self.limits.entry_ttl_ms))
            .filter(|entry| proto.is_none_or(|p| entry.proto_version == p))
            .map(StoredServer::to_public)
            .collect();

        servers.sort_by(|a, b| {
            b.players
                .cmp(&a.players)
                .then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                })
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.server_id.cmp(&b.server_id))
        });

        servers
    }

    /// Count currently active (non-expired) server entries.
    pub fn active_count(&self, clock: &dyn Clock) -> usize {
        let now_mono = clock.monotonic_ms();
        let map = self.entries.read().expect("store rwlock poisoned");
        map.values()
            .filter(|entry| !entry.is_expired(now_mono, self.limits.entry_ttl_ms))
            .count()
    }

    /// Explicitly purge expired entries and return how many were removed.
    pub fn purge_expired(&self, clock: &dyn Clock) -> usize {
        let now_mono = clock.monotonic_ms();
        let mut map = self.entries.write().expect("store rwlock poisoned");
        let before = map.len();
        purge_map(&mut map, now_mono, self.limits.entry_ttl_ms);
        before - map.len()
    }
}

fn purge_map(map: &mut HashMap<String, StoredServer>, now_mono_ms: u64, ttl_ms: u64) {
    map.retain(|_, entry| !entry.is_expired(now_mono_ms, ttl_ms));
}

/// Constant-time byte slice comparison (for equal-length secrets).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}
