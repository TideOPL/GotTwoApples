// SPDX-License-Identifier: GPL-3.0-or-later
//! Protocol v1, the 96-byte `MYCP` packet of legacy builds before co-op v2.
//!
//! Kept only so the two generations can tell each other apart:
//! - a v2 server answers a v1 `HELLO` or `STATE` with a v1 server `BYE` whose reason is
//!   [`DisconnectReason::VersionMismatch`], so an old trainer leaves with a message instead of
//!   waiting for a reply that never comes (old builds know reasons 1-4 only, so they print their
//!   generic "Disconnected by the server");
//! - a v2 client that hears nothing back sends a v1 `HELLO` ([`probe_hello`]): an old server or
//!   host answers it in v1, which tells the client the server is older (see [`crate::client`]).
//!
//! Layout (little-endian): magic `MYCP` 0..4, version (1) 4, kind 5, flags u16 6, peer id u32 8,
//! name 12..24, ped model u64 24, pos 3×f32 32, vel 3×f32 44, heading f32 56, vehicle model u64
//! 60, vehicle pos 3×f32 68, vehicle heading f32 80, weapon hash u32 84 (a server's `ServerInfo` or
//! `DisconnectReason`), weather i32 88, hour 92, minute 93, seq u16 94; extension records may follow.

use crate::{COOP_MAGIC, COOP_MAX_PACKET, DisconnectReason, ServerInfo};

/// This module's protocol version.
pub const PROTO_VER: u8 = 1;
/// Size of a v1 packet header.
pub const PACKET_SIZE: usize = 96;

pub const PKT_HELLO: u8 = 1;
pub const PKT_STATE: u8 = 2;
pub const PKT_BYE: u8 = 3;

pub const FLAG_IN_VEHICLE: u16 = 1 << 0;
pub const FLAG_IS_HOST: u16 = 1 << 1;
pub const FLAG_SYNC_WORLD: u16 = 1 << 2;
/// Set on packets sent by a dedicated server.
pub const FLAG_SERVER: u16 = 1 << 3;
pub const FLAG_PASSENGER: u16 = 1 << 4;

/// The peer id a v1 server uses for its own packets.
pub const SERVER_PEER_ID: u32 = 0xFFFF_FFFF;

/// A v1 packet header and its extension records.
#[derive(Clone, Debug, PartialEq)]
pub struct CoopPacket {
    pub kind: u8,
    pub flags: u16,
    pub peer_id: u32,
    pub name: String,
    pub ped_model: u64,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading_deg: f32,
    pub veh_model: u64,
    pub veh_pos: [f32; 3],
    pub veh_heading_deg: f32,
    pub weapon_hash: u32,
    pub weather_id: i32,
    pub hour: u8,
    pub minute: u8,
    pub seq: u16,
    pub ext: Vec<u8>,
}

impl Default for CoopPacket {
    fn default() -> Self {
        Self {
            kind: PKT_STATE,
            flags: 0,
            peer_id: 0,
            name: "Player".to_owned(),
            ped_model: 0,
            pos: [0.0; 3],
            vel: [0.0; 3],
            heading_deg: 0.0,
            veh_model: 0,
            veh_pos: [0.0; 3],
            veh_heading_deg: 0.0,
            weapon_hash: 0,
            weather_id: -1,
            hour: 12,
            minute: 0,
            seq: 0,
            ext: Vec::new(),
        }
    }
}

impl CoopPacket {
    /// The 96-byte header, then the extension records.
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = vec![0u8; PACKET_SIZE];
        buf[0..4].copy_from_slice(&COOP_MAGIC);
        buf[4] = PROTO_VER;
        buf[5] = self.kind;
        buf[6..8].copy_from_slice(&self.flags.to_le_bytes());
        buf[8..12].copy_from_slice(&self.peer_id.to_le_bytes());
        let name = self.name.as_bytes();
        let n = name.len().min(12);
        buf[12..12 + n].copy_from_slice(&name[..n]);
        buf[24..32].copy_from_slice(&self.ped_model.to_le_bytes());
        for i in 0..3 {
            buf[32 + i * 4..36 + i * 4].copy_from_slice(&self.pos[i].to_le_bytes());
            buf[44 + i * 4..48 + i * 4].copy_from_slice(&self.vel[i].to_le_bytes());
            buf[68 + i * 4..72 + i * 4].copy_from_slice(&self.veh_pos[i].to_le_bytes());
        }
        buf[56..60].copy_from_slice(&self.heading_deg.to_le_bytes());
        buf[60..68].copy_from_slice(&self.veh_model.to_le_bytes());
        buf[80..84].copy_from_slice(&self.veh_heading_deg.to_le_bytes());
        buf[84..88].copy_from_slice(&self.weapon_hash.to_le_bytes());
        buf[88..92].copy_from_slice(&self.weather_id.to_le_bytes());
        buf[92] = self.hour;
        buf[93] = self.minute;
        buf[94..96].copy_from_slice(&self.seq.to_le_bytes());
        let room = COOP_MAX_PACKET - PACKET_SIZE;
        buf.extend_from_slice(&self.ext[..self.ext.len().min(room)]);
        buf
    }

    /// Reads a v1 packet exactly as v1 builds do (None for anything else).
    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < PACKET_SIZE || buf[0..4] != COOP_MAGIC || buf[4] != PROTO_VER {
            return None;
        }
        let kind = buf[5];
        if !matches!(kind, PKT_HELLO | PKT_STATE | PKT_BYE) {
            return None;
        }
        let u16_at = |o: usize| u16::from_le_bytes([buf[o], buf[o + 1]]);
        let u32_at = |o: usize| u32::from_le_bytes(buf[o..o + 4].try_into().unwrap());
        let u64_at = |o: usize| u64::from_le_bytes(buf[o..o + 8].try_into().unwrap());
        let f32_at = |o: usize| f32::from_le_bytes(buf[o..o + 4].try_into().unwrap());
        let name_end = buf[12..24].iter().position(|&b| b == 0).unwrap_or(12);
        let name = String::from_utf8_lossy(&buf[12..12 + name_end]).trim().to_owned();
        let pos = [f32_at(32), f32_at(36), f32_at(40)];
        let vel = [f32_at(44), f32_at(48), f32_at(52)];
        let veh_pos = [f32_at(68), f32_at(72), f32_at(76)];
        let (heading_deg, veh_heading_deg) = (f32_at(56), f32_at(80));
        if !pos.iter().chain(&veh_pos).all(|v| v.is_finite() && v.abs() < 100_000.0)
            || !vel.iter().all(|v| v.is_finite() && v.abs() < 1_000.0)
            || !heading_deg.is_finite()
            || !veh_heading_deg.is_finite()
        {
            return None;
        }
        Some(Self {
            kind,
            flags: u16_at(6),
            peer_id: u32_at(8),
            name: if name.is_empty() { "Peer".to_owned() } else { name },
            ped_model: u64_at(24),
            pos,
            vel,
            heading_deg,
            veh_model: u64_at(60),
            veh_pos,
            veh_heading_deg,
            weapon_hash: u32_at(84),
            weather_id: i32::from_le_bytes(buf[88..92].try_into().unwrap()),
            hour: buf[92].min(23),
            minute: buf[93].min(59),
            seq: u16_at(94),
            ext: buf[PACKET_SIZE..buf.len().min(COOP_MAX_PACKET)].to_vec(),
        })
    }
}

/// A v1 server's goodbye to one player; v1 builds show `reason`'s message (their generic one for
/// a reason they do not know).
pub fn server_bye(name: &str, reason: DisconnectReason) -> CoopPacket {
    CoopPacket {
        kind: PKT_BYE,
        flags: FLAG_SERVER,
        peer_id: SERVER_PEER_ID,
        name: name.to_owned(),
        weapon_hash: reason as u32,
        ..CoopPacket::default()
    }
}

/// A v1 server's regular info packet (name, player count, clock and weather).
pub fn server_state(name: &str, info: ServerInfo, hour: u8, minute: u8, weather_id: i32) -> CoopPacket {
    CoopPacket {
        kind: PKT_STATE,
        flags: FLAG_SERVER | FLAG_IS_HOST | FLAG_SYNC_WORLD,
        peer_id: SERVER_PEER_ID,
        name: name.to_owned(),
        weapon_hash: info.pack(),
        weather_id,
        hour,
        minute,
        ..CoopPacket::default()
    }
}

/// The `HELLO` a v2 client sends to find out whether an unanswering server is a v1 one.
pub fn probe_hello(peer_id: u32, name: &str) -> CoopPacket {
    CoopPacket { kind: PKT_HELLO, peer_id, name: name.to_owned(), ..CoopPacket::default() }
}

/// The `BYE` that takes a probe back off a v1 server's player list.
pub fn probe_bye(peer_id: u32, name: &str) -> CoopPacket {
    CoopPacket { kind: PKT_BYE, peer_id, name: name.to_owned(), ..CoopPacket::default() }
}

/// True for a v1 packet a server should answer with a refusal: a player's `HELLO` or `STATE`.
pub fn is_player_join_or_state(p: &CoopPacket) -> bool {
    (p.flags & FLAG_SERVER) == 0 && p.peer_id != 0 && p.peer_id != SERVER_PEER_ID && matches!(p.kind, PKT_HELLO | PKT_STATE)
}
