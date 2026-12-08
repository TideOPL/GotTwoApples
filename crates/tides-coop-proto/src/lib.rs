//! The co-op wire format, shared by the trainer (in the game) and `tides-server` (the dedicated
//! server), so the two can never disagree about a packet.
//!
//! Every packet starts with a fixed 96-byte header, optionally followed by extension records
//! (see [`ext`]): builds that do not know them read the header and ignore the rest.
//! Every packet header is 96 bytes over UDP. Players send `HELLO` once, then `STATE` 20 times a second, and
//! `BYE` when they leave. A host or server relays each player's `STATE` to everyone else.
//!
//! Packets from a dedicated server carry [`FLAG_SERVER`]. They are not a player: they carry the
//! server's name, its player count ([`ServerInfo`]), the world clock and weather, and, in a `BYE`,
//! why the player was disconnected ([`DisconnectReason`]).

/// Compact binary wire magic (`MYCP`).
pub const COOP_MAGIC: [u8; 4] = *b"MYCP";
/// Protocol revision `1`.
pub const COOP_PROTO_VER: u8 = 1;
/// Size of the fixed packet header (`96` bytes); extension records may follow it.
pub const COOP_PACKET_SIZE: usize = 96;
/// Largest packet sent or accepted, header and extension records together.
pub const COOP_MAX_PACKET: usize = 1200;
/// Maximum simultaneous remote peers tracked (memory & perf cap).
pub const MAX_COOP_PEERS: usize = 8;
/// Default UDP port for IPv6 / IPv4 P2P Co-Op lobbies.
pub const DEFAULT_COOP_PORT: u16 = 7788;

pub const PKT_HELLO: u8 = 1;
pub const PKT_STATE: u8 = 2;
pub const PKT_BYE: u8 = 3;

pub const FLAG_IN_VEHICLE: u16 = 1 << 0;
pub const FLAG_IS_HOST: u16 = 1 << 1;
pub const FLAG_SYNC_WORLD: u16 = 1 << 2;


/// Compact 96-byte binary UDP packet exchanged at 20 Hz between Co-Op peers.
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
    /// Extension records after the header (see [`ext`]), passed on untouched by servers.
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
    /// Encodes this packet: the 96-byte little-endian header, then its extension records.
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = self.encode_header().to_vec();
        let room = COOP_MAX_PACKET - COOP_PACKET_SIZE;
        buf.extend_from_slice(&self.ext[..self.ext.len().min(room)]);
        buf
    }

    /// The fixed 96-byte header alone.
    pub fn encode_header(&self) -> [u8; COOP_PACKET_SIZE] {
        let mut buf = [0u8; COOP_PACKET_SIZE];
        buf[0..4].copy_from_slice(&COOP_MAGIC);
        buf[4] = COOP_PROTO_VER;
        buf[5] = self.kind;
        buf[6..8].copy_from_slice(&self.flags.to_le_bytes());
        buf[8..12].copy_from_slice(&self.peer_id.to_le_bytes());

        let name_bytes = self.name.as_bytes();
        let copy_len = name_bytes.len().min(12);
        buf[12..12 + copy_len].copy_from_slice(&name_bytes[..copy_len]);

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
        buf
    }

    /// Decodes a 96-byte binary `MYCP` UDP datagram, rejecting invalid magic/version/NaN coordinates.
    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < COOP_PACKET_SIZE {
            return None;
        }
        if buf[0..4] != COOP_MAGIC || buf[4] != COOP_PROTO_VER {
            return None;
        }
        let kind = buf[5];
        if kind != PKT_HELLO && kind != PKT_STATE && kind != PKT_BYE {
            return None;
        }
        let rd_u16 = |o: usize| u16::from_le_bytes([buf[o], buf[o + 1]]);
        let rd_u32 = |o: usize| u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
        let rd_i32 = |o: usize| i32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
        let rd_u64 = |o: usize| {
            u64::from_le_bytes([
                buf[o],
                buf[o + 1],
                buf[o + 2],
                buf[o + 3],
                buf[o + 4],
                buf[o + 5],
                buf[o + 6],
                buf[o + 7],
            ])
        };
        let rd_f32 = |o: usize| f32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);

        let name_end = buf[12..24].iter().position(|&b| b == 0).unwrap_or(12);
        let name = String::from_utf8_lossy(&buf[12..12 + name_end])
            .trim()
            .to_owned();
        let pos = [rd_f32(32), rd_f32(36), rd_f32(40)];
        let vel = [rd_f32(44), rd_f32(48), rd_f32(52)];
        let heading_deg = rd_f32(56);
        let veh_pos = [rd_f32(68), rd_f32(72), rd_f32(76)];
        let veh_heading_deg = rd_f32(80);
        if !pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0)
            || !vel.iter().all(|v| v.is_finite() && v.abs() < 1_000.0)
            || !heading_deg.is_finite()
            || !veh_pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0)
            || !veh_heading_deg.is_finite()
        {
            return None;
        }
        Some(Self {
            kind,
            flags: rd_u16(6),
            peer_id: rd_u32(8),
            name: if name.is_empty() { "Peer".to_owned() } else { name },
            ped_model: rd_u64(24),
            pos,
            vel,
            heading_deg,
            veh_model: rd_u64(60),
            veh_pos,
            veh_heading_deg,
            weapon_hash: rd_u32(84),
            weather_id: rd_i32(88),
            hour: buf[92].min(23),
            minute: buf[93].min(59),
            seq: rd_u16(94),
            ext: buf[COOP_PACKET_SIZE..buf.len().min(COOP_MAX_PACKET)].to_vec(),
        })
    }
}

/// Set on packets sent by a dedicated server (not a player, so nothing is spawned for it).
pub const FLAG_SERVER: u16 = 1 << 3;
/// The player rides in another player's car: `veh_model` holds that player's peer id (the low
/// 32 bits) instead of a model, and `FLAG_IN_VEHICLE` is clear so no car is spawned for them.
pub const FLAG_PASSENGER: u16 = 1 << 4;

/// Player count and limit, packed into the `weapon_hash` field of a server's `STATE` packets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerInfo {
    pub players: u8,
    pub max_players: u8,
}

impl ServerInfo {
    pub fn pack(self) -> u32 {
        u32::from(self.players) | (u32::from(self.max_players) << 8)
    }

    pub fn unpack(v: u32) -> Self {
        Self { players: (v & 0xFF) as u8, max_players: ((v >> 8) & 0xFF) as u8 }
    }
}

/// Why a server sent a player a `BYE`, in its `weapon_hash` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum DisconnectReason {
    ServerStopped = 1,
    Kicked = 2,
    ServerFull = 3,
    Banned = 4,
}

impl DisconnectReason {
    pub fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            1 => Self::ServerStopped,
            2 => Self::Kicked,
            3 => Self::ServerFull,
            4 => Self::Banned,
            _ => return None,
        })
    }

    /// Plain text for the player.
    pub fn message(self) -> &'static str {
        match self {
            Self::ServerStopped => "The server was shut down",
            Self::Kicked => "You were kicked from the server",
            Self::ServerFull => "The server is full",
            Self::Banned => "You are banned from this server",
        }
    }
}

/// A server packet: the world clock and weather (`weather_id` -1 = leave it alone) for one player.
pub fn server_state(name: &str, info: ServerInfo, sync_world: bool, hour: u8, minute: u8, weather_id: i32, seq: u16) -> CoopPacket {
    let mut flags = FLAG_SERVER | FLAG_IS_HOST;
    if sync_world {
        flags |= FLAG_SYNC_WORLD;
    }
    CoopPacket {
        kind: PKT_STATE,
        flags,
        peer_id: SERVER_PEER_ID,
        name: name.to_owned(),
        weapon_hash: info.pack(),
        weather_id,
        hour,
        minute,
        seq,
        ..CoopPacket::default()
    }
}

/// A server's goodbye to one player.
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

/// The peer id a server uses for its own packets (players pick random non-zero ids).
pub const SERVER_PEER_ID: u32 = 0xFFFF_FFFF;

/// Minutes from `a` to `b` around the clock, as the shorter way (0..=720).
pub fn clock_gap_minutes(a: (u8, u8), b: (u8, u8)) -> u32 {
    let am = u32::from(a.0) * 60 + u32::from(a.1);
    let bm = u32::from(b.0) * 60 + u32::from(b.1);
    let d = am.abs_diff(bm);
    d.min(1440 - d)
}

/// Extension records: a run of `[tag: u8][len: u8][len bytes]` after the header. Unknown tags
/// are skipped, so new kinds of data can be added without breaking older builds.
pub mod ext {
    /// What the player is doing: [`crate::ActionState`].
    pub const TAG_ACTIONS: u8 = 1;
    /// How the player's character looks: [`crate::PedLooks`].
    pub const TAG_PED_LOOKS: u8 = 2;
    /// How the player's car looks: [`crate::VehLooks`].
    pub const TAG_VEH_LOOKS: u8 = 3;

    /// Appends one record (payloads over 255 bytes are not allowed and are dropped).
    pub fn push(ext: &mut Vec<u8>, tag: u8, payload: &[u8]) {
        if let Ok(len) = u8::try_from(payload.len()) {
            ext.push(tag);
            ext.push(len);
            ext.extend_from_slice(payload);
        }
    }

    /// Every complete record, in order.
    pub fn records(ext: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
        let mut i = 0usize;
        std::iter::from_fn(move || {
            let tag = *ext.get(i)?;
            let len = usize::from(*ext.get(i + 1)?);
            let body = ext.get(i + 2..i + 2 + len)?;
            i += 2 + len;
            Some((tag, body))
        })
    }

    /// The first record with `tag`.
    pub fn find(ext: &[u8], tag: u8) -> Option<&[u8]> {
        records(ext).find(|(t, _)| *t == tag).map(|(_, b)| b)
    }
}

/// Little-endian field writer and reader for record payloads.
struct W(Vec<u8>);
impl W {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn f32(&mut self, v: f32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
}
struct R<'a>(&'a [u8], usize);
impl R<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let b = self.0.get(self.1..self.1 + N)?;
        self.1 += N;
        b.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }
    fn f32(&mut self) -> Option<f32> {
        self.take().map(f32::from_le_bytes).filter(|v| v.is_finite())
    }
}

/// Action bits in [`ActionState::flags`].
pub mod act {
    /// Aiming a weapon (at [`crate::ActionState::aim_at`]).
    pub const AIMING: u32 = 1 << 0;
    /// Knocked over and flopping about.
    pub const RAGDOLL: u32 = 1 << 1;
    /// In the air after a jump.
    pub const IN_AIR: u32 = 1 << 2;
}

/// Emote bits in [`ActionState::anim_flags`].
pub mod anim {
    pub const LOOP: u8 = 1 << 0;
    pub const UPPER_BODY: u8 = 1 << 1;
    pub const HOLD_LAST: u8 = 1 << 2;
}

/// What a player is doing right now (sent in every `STATE`). One-off moves (a shot, a jump, a
/// punch, falling over) are counters that go up by one each time, so a lost packet loses none.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActionState {
    /// [`act`] bits.
    pub flags: u32,
    /// Where they aim (world position), while aiming.
    pub aim_at: [f32; 3],
    pub shots: u16,
    pub jumps: u8,
    pub ragdolls: u8,
    pub melees: u8,
    /// 0 standing, 1 crouched, 2 low stealth, 3 alert, 4 prone.
    pub stance: u8,
    /// Emote playing: clip dictionary and clip (0 = none), [`anim`] bits, and a counter that
    /// changes each time one is started (so the same emote twice plays twice).
    pub anim_dict: u32,
    pub anim_clip: u32,
    pub anim_flags: u8,
    pub anim_seq: u8,
    /// Walk style (movement style hash), 0 = the character's own.
    pub walk_style: u32,
}

impl ActionState {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(36));
        w.u32(self.flags).f32(self.aim_at[0]).f32(self.aim_at[1]).f32(self.aim_at[2]);
        w.u16(self.shots).u8(self.jumps).u8(self.ragdolls).u8(self.melees).u8(self.stance);
        w.u32(self.anim_dict).u32(self.anim_clip).u8(self.anim_flags).u8(self.anim_seq).u32(self.walk_style);
        w.0
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut r = R(b, 0);
        Some(Self {
            flags: r.u32()?,
            aim_at: [r.f32()?, r.f32()?, r.f32()?],
            shots: r.u16()?,
            jumps: r.u8()?,
            ragdolls: r.u8()?,
            melees: r.u8()?,
            stance: r.u8()?,
            anim_dict: r.u32()?,
            anim_clip: r.u32()?,
            anim_flags: r.u8()?,
            anim_seq: r.u8()?,
            walk_style: r.u32()?,
        })
    }
}

/// How a player's character looks: the outfit, then the clothing items worn on top of it, each
/// packed as `item << 32 | variation`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PedLooks {
    /// Changes whenever the look changes, so others only re-dress on a change.
    pub version: u32,
    pub outfit: u32,
    pub items: Vec<u64>,
}

impl PedLooks {
    /// Items beyond this many are not sent (a record holds 255 bytes).
    pub const MAX_ITEMS: usize = 30;

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        let n = self.items.len().min(Self::MAX_ITEMS);
        w.u32(self.version).u32(self.outfit).u8(n as u8);
        for &i in &self.items[..n] {
            w.u64(i);
        }
        w.0
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut r = R(b, 0);
        let version = r.u32()?;
        let outfit = r.u32()?;
        let n = usize::from(r.u8()?);
        let items = (0..n).map(|_| r.u64()).collect::<Option<Vec<_>>>()?;
        Some(Self { version, outfit, items })
    }
}

/// How a player's car looks: its livery and every fitted part (paint included), as
/// `(category, item)` pairs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VehLooks {
    /// Changes whenever the look changes.
    pub version: u32,
    /// -1 = leave it alone.
    pub livery: i16,
    pub mods: Vec<(u32, u32)>,
}

impl VehLooks {
    /// Parts beyond this many are not sent (a record holds 255 bytes).
    pub const MAX_MODS: usize = 30;

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        let n = self.mods.len().min(Self::MAX_MODS);
        w.u32(self.version).u16(self.livery as u16).u8(n as u8);
        for &(c, i) in &self.mods[..n] {
            w.u32(c).u32(i);
        }
        w.0
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut r = R(b, 0);
        let version = r.u32()?;
        let livery = r.u16()? as i16;
        let n = usize::from(r.u8()?);
        let mods = (0..n).map(|_| Some((r.u32()?, r.u32()?))).collect::<Option<Vec<_>>>()?;
        Some(Self { version, livery, mods })
    }
}

/// A version number for a look: changes when anything in it changes (never 0).
pub fn looks_version(parts: impl IntoIterator<Item = u64>) -> u32 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.to_le_bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    ((h >> 32) as u32 ^ h as u32).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_records_survive_and_old_readers_ignore_them() {
        let actions = ActionState {
            flags: act::AIMING | act::IN_AIR,
            aim_at: [1.0, 2.0, 3.0],
            shots: 7,
            jumps: 2,
            ragdolls: 3,
            melees: 4,
            stance: 1,
            anim_dict: 9,
            anim_clip: 10,
            anim_flags: anim::LOOP,
            anim_seq: 5,
            walk_style: 12,
        };
        let looks = PedLooks { version: 3, outfit: 0xABC, items: (1..=40).collect() };
        let car = VehLooks { version: 5, livery: -1, mods: (0..40).map(|i| (i, i * 2)).collect() };
        let mut p = CoopPacket { kind: PKT_STATE, peer_id: 5, ..CoopPacket::default() };
        ext::push(&mut p.ext, ext::TAG_ACTIONS, &actions.to_bytes());
        ext::push(&mut p.ext, 99, b"from the future");
        ext::push(&mut p.ext, ext::TAG_PED_LOOKS, &looks.to_bytes());
        ext::push(&mut p.ext, ext::TAG_VEH_LOOKS, &car.to_bytes());
        let raw = p.encode();
        assert!(raw.len() > COOP_PACKET_SIZE);
        let d = CoopPacket::decode(&raw).unwrap();
        assert_eq!(ActionState::from_bytes(ext::find(&d.ext, ext::TAG_ACTIONS).unwrap()), Some(actions));
        // Long lists are cut to what fits in a record.
        let got_looks = PedLooks::from_bytes(ext::find(&d.ext, ext::TAG_PED_LOOKS).unwrap()).unwrap();
        assert_eq!(got_looks.items, looks.items[..PedLooks::MAX_ITEMS]);
        assert_eq!(got_looks.outfit, 0xABC);
        let got_car = VehLooks::from_bytes(ext::find(&d.ext, ext::TAG_VEH_LOOKS).unwrap()).unwrap();
        assert_eq!(got_car.mods, car.mods[..VehLooks::MAX_MODS]);
        assert_eq!(got_car.livery, -1);
        assert!(raw.len() <= COOP_MAX_PACKET);
        assert_ne!(looks_version([1, 2]), looks_version([2, 1]));
        // An older build reads only the header.
        let header_only = CoopPacket::decode(&raw[..COOP_PACKET_SIZE]).unwrap();
        assert_eq!(header_only.peer_id, 5);
        assert!(header_only.ext.is_empty());
        // A cut-off record is ignored, not misread.
        assert!(ext::records(&d.ext[..d.ext.len() - 1]).all(|(t, _)| t != ext::TAG_VEH_LOOKS));
    }

    #[test]
    fn server_packets_roundtrip() {
        let p = server_state("My Server", ServerInfo { players: 3, max_players: 8 }, true, 21, 30, 4, 9);
        let d = CoopPacket::decode(&p.encode()).unwrap();
        assert_ne!(d.flags & FLAG_SERVER, 0);
        assert_ne!(d.flags & FLAG_SYNC_WORLD, 0);
        assert_eq!(ServerInfo::unpack(d.weapon_hash), ServerInfo { players: 3, max_players: 8 });
        assert_eq!((d.hour, d.minute, d.weather_id), (21, 30, 4));
        assert_eq!(d.name, "My Server");
        let b = CoopPacket::decode(&server_bye("S", DisconnectReason::Kicked).encode()).unwrap();
        assert_eq!(b.kind, PKT_BYE);
        assert_eq!(DisconnectReason::from_u32(b.weapon_hash), Some(DisconnectReason::Kicked));
    }

    #[test]
    fn clock_gap_wraps_midnight() {
        assert_eq!(clock_gap_minutes((23, 59), (0, 1)), 2);
        assert_eq!(clock_gap_minutes((12, 0), (12, 0)), 0);
        assert_eq!(clock_gap_minutes((0, 0), (12, 0)), 720);
    }
}
