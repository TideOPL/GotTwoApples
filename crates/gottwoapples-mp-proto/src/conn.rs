// SPDX-License-Identifier: GPL-3.0-or-later
//! Connection lifecycle packets (`HELLO`, `WELCOME`, `REFUSE`, `PING`, `PONG`, `BYE`)
//! and unconnected server browser queries (`INFO_REQUEST`, `INFO_RESPONSE`).

use crate::wire::{Reader, Writer};
use crate::{
    DecodeError, EncodeError, MAX_NAME_BYTES, MAX_REASON_BYTES, MAX_SERVER_NAME_BYTES, MAX_VERSION_BYTES,
};

/// Client -> Server: request to join a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    /// Client-chosen random nonce so resent `HELLO`s are idempotent.
    pub nonce: u32,
    /// Multiplayer mod version string (e.g. `"1.0.0"`), at most [`MAX_VERSION_BYTES`] bytes.
    pub mp_version: String,
    /// Player display name, at most [`MAX_NAME_BYTES`] bytes.
    pub player_name: String,
    /// Capability bitmask ([`crate::caps`]) supported/requested by the client.
    pub caps: u32,
}

impl Hello {
    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        w.u32(self.nonce);
        w.str_u8(&self.mp_version, MAX_VERSION_BYTES)?;
        w.str_u8(&self.player_name, MAX_NAME_BYTES)?;
        w.u32(self.caps);
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let nonce = r.u32()?;
        let mp_version = r.str_u8(MAX_VERSION_BYTES)?;
        let player_name = r.str_u8(MAX_NAME_BYTES)?;
        let caps = r.u32()?;
        Ok(Self { nonce, mp_version, player_name, caps })
    }
}

/// Server -> Client: session join accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Welcome {
    /// Echoed from [`Hello::nonce`].
    pub nonce: u32,
    /// Session token assigned to this connection (non-zero for active sessions).
    pub session_token: u32,
    /// Assigned player network id (`1..=65535`).
    pub player_id: u16,
    /// Server display name, at most [`MAX_SERVER_NAME_BYTES`] bytes.
    pub server_name: String,
    /// Host player's display name, at most [`MAX_NAME_BYTES`] bytes.
    pub host_player_name: String,
    /// Maximum players allowed on this server.
    pub max_players: u8,
    /// Player state send rate in Hz (typically 30).
    pub player_tick_hz: u8,
    /// Vehicle state send rate in Hz (typically 30).
    pub vehicle_tick_hz: u8,
    /// Traffic entity state send rate in Hz (typically 15 or 20).
    pub traffic_tick_hz: u8,
    /// Authoritative server clock in milliseconds (wrapping `u32`).
    pub server_time_ms: u32,
    /// Negotiated capability bitmask (`client_caps & server_caps`, [`crate::caps`]).
    pub caps: u32,
}

impl Welcome {
    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        w.u32(self.nonce).u32(self.session_token).u16(self.player_id);
        w.str_u8(&self.server_name, MAX_SERVER_NAME_BYTES)?;
        w.str_u8(&self.host_player_name, MAX_NAME_BYTES)?;
        w.u8(self.max_players)
            .u8(self.player_tick_hz)
            .u8(self.vehicle_tick_hz)
            .u8(self.traffic_tick_hz)
            .u32(self.server_time_ms)
            .u32(self.caps);
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let nonce = r.u32()?;
        let session_token = r.u32()?;
        let player_id = r.u16()?;
        let server_name = r.str_u8(MAX_SERVER_NAME_BYTES)?;
        let host_player_name = r.str_u8(MAX_NAME_BYTES)?;
        let max_players = r.u8()?;
        let player_tick_hz = r.u8()?;
        let vehicle_tick_hz = r.u8()?;
        let traffic_tick_hz = r.u8()?;
        let server_time_ms = r.u32()?;
        let caps = r.u32()?;
        Ok(Self {
            nonce,
            session_token,
            player_id,
            server_name,
            host_player_name,
            max_players,
            player_tick_hz,
            vehicle_tick_hz,
            traffic_tick_hz,
            server_time_ms,
            caps,
        })
    }
}

/// Machine-readable reason why a `HELLO` was refused or a player was disconnected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RefuseReason {
    Unknown = 0,
    ServerFull = 1,
    Banned = 2,
    VersionMismatch = 3,
    NameTaken = 4,
    InvalidName = 5,
    Kicked = 6,
    ServerStopping = 7,
    TimedOut = 8,
    PasswordInvalid = 9,
}

impl RefuseReason {
    /// Converts a wire discriminant into a [`RefuseReason`].
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Unknown,
            1 => Self::ServerFull,
            2 => Self::Banned,
            3 => Self::VersionMismatch,
            4 => Self::NameTaken,
            5 => Self::InvalidName,
            6 => Self::Kicked,
            7 => Self::ServerStopping,
            8 => Self::TimedOut,
            9 => Self::PasswordInvalid,
            _ => return None,
        })
    }

    /// Default human-readable description when [`Refuse::message`] is empty.
    pub fn default_message(self) -> &'static str {
        match self {
            Self::Unknown => "Connection refused by the server.",
            Self::ServerFull => "The server is full.",
            Self::Banned => "You are banned from this server.",
            Self::VersionMismatch => "MP version or protocol mismatch: update to the same build.",
            Self::NameTaken => "That player name is already in use on this server.",
            Self::InvalidName => "Player name is invalid.",
            Self::Kicked => "You were kicked from the server.",
            Self::ServerStopping => "The server is shutting down.",
            Self::TimedOut => "Connection timed out.",
            Self::PasswordInvalid => "Invalid server password.",
        }
    }
}

/// Server -> Client: connection refused or forced disconnect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refuse {
    pub reason: RefuseReason,
    /// Optional human-readable detail (at most [`MAX_REASON_BYTES`] bytes; empty = use default).
    pub message: String,
}

impl Refuse {
    /// Returns `self.message` if non-empty, otherwise [`RefuseReason::default_message`].
    pub fn display_message(&self) -> &str {
        if self.message.is_empty() {
            self.reason.default_message()
        } else {
            &self.message
        }
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        w.u8(self.reason as u8);
        w.str_u8(&self.message, MAX_REASON_BYTES)?;
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let code = r.u8()?;
        let reason = RefuseReason::from_u8(code).ok_or(DecodeError::Malformed("unknown refuse reason"))?;
        let message = r.str_u8(MAX_REASON_BYTES)?;
        Ok(Self { reason, message })
    }
}

/// Latency and clock-offset probe (`PING`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ping {
    /// Sender's local monotonic timestamp in milliseconds (`t1`).
    pub client_time_ms: u32,
    /// Nonce echoed in [`Pong`] to match replies to probes.
    pub nonce: u32,
}

impl Ping {
    pub(crate) fn write(&self, w: &mut Writer) {
        w.u32(self.client_time_ms).u32(self.nonce);
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self { client_time_ms: r.u32()?, nonce: r.u32()? })
    }
}

/// Latency and clock-offset reply (`PONG`) carrying NTP-style 4-timestamp data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pong {
    /// Echoed [`Ping::client_time_ms`] (`t1`).
    pub client_time_ms: u32,
    /// Server timestamp when the `PING` was received (`t2`).
    pub server_rx_ms: u32,
    /// Server timestamp when this `PONG` was sent (`t3`).
    pub server_tx_ms: u32,
    /// Echoed [`Ping::nonce`].
    pub nonce: u32,
}

/// Result of computing round-trip time and clock offset from a `PING`/`PONG` exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSample {
    /// Round-trip network delay in milliseconds (`(t4 - t1) - (t3 - t2)`), clamped to `>= 0`.
    pub rtt_ms: u32,
    /// Estimated `server_clock - client_clock` offset in milliseconds:
    /// `client_time_ms + clock_offset_ms ≈ server_time_ms`.
    pub clock_offset_ms: i64,
}

impl Pong {
    /// Computes RTT and clock offset using the NTP 4-timestamp formula given the client's
    /// local receive timestamp `client_rx_ms` (`t4`). Handles wrapping `u32` timestamps.
    pub fn compute_sample(&self, client_rx_ms: u32) -> ClockSample {
        let total_client = i64::from(client_rx_ms.wrapping_sub(self.client_time_ms) as i32);
        let server_proc = i64::from(self.server_tx_ms.wrapping_sub(self.server_rx_ms) as i32).max(0);
        let rtt = (total_client - server_proc).max(0) as u32;
        let d1 = i64::from(self.server_rx_ms.wrapping_sub(self.client_time_ms) as i32);
        let d2 = i64::from(self.server_tx_ms.wrapping_sub(client_rx_ms) as i32);
        let clock_offset_ms = (d1 + d2) / 2;
        ClockSample { rtt_ms: rtt, clock_offset_ms }
    }

    pub(crate) fn write(&self, w: &mut Writer) {
        w.u32(self.client_time_ms)
            .u32(self.server_rx_ms)
            .u32(self.server_tx_ms)
            .u32(self.nonce);
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            client_time_ms: r.u32()?,
            server_rx_ms: r.u32()?,
            server_tx_ms: r.u32()?,
            nonce: r.u32()?,
        })
    }
}

/// Reason for a `BYE` packet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ByeReason {
    #[default]
    Leaving = 0,
    Timeout = 1,
    Kicked = 2,
    ServerShutdown = 3,
    Error = 4,
}

impl ByeReason {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Leaving,
            1 => Self::Timeout,
            2 => Self::Kicked,
            3 => Self::ServerShutdown,
            4 => Self::Error,
            _ => return None,
        })
    }
}

/// Clean disconnect notification (`BYE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bye {
    pub reason: ByeReason,
    /// Session token of the leaving client (`0` when initiated by server).
    pub session_token: u32,
}

impl Bye {
    pub(crate) fn write(&self, w: &mut Writer) {
        w.u8(self.reason as u8).u32(self.session_token);
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let code = r.u8()?;
        let reason = ByeReason::from_u8(code).ok_or(DecodeError::Malformed("unknown bye reason"))?;
        let session_token = r.u32()?;
        Ok(Self { reason, session_token })
    }
}

/// Unconnected browser query (`INFO_REQUEST`): ask a server for public browser metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InfoRequest {
    /// Random 64-bit nonce echoed in [`InfoResponse`] to prevent spoofed replies.
    pub nonce: u64,
}

impl InfoRequest {
    pub(crate) fn write(&self, w: &mut Writer) {
        w.u64(self.nonce);
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self { nonce: r.u64()? })
    }
}

/// Wire flag bits for [`InfoResponse`].
mod info_flag {
    pub const PUBLIC: u8 = 1 << 0;
    pub const USES_TUNNEL: u8 = 1 << 1;
}

/// Unconnected browser reply (`INFO_RESPONSE`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoResponse {
    /// Echoed [`InfoRequest::nonce`] to reject spoofed packets.
    pub nonce: u64,
    /// Server display name (at most [`MAX_SERVER_NAME_BYTES`] bytes).
    pub server_name: String,
    /// Host player display name (at most [`MAX_NAME_BYTES`] bytes).
    pub host_name: String,
    /// Currently connected players.
    pub players: u8,
    /// Maximum players allowed.
    pub max_players: u8,
    /// Multiplayer mod version string (e.g. `"1.0.0"`, at most [`MAX_VERSION_BYTES`] bytes).
    pub mp_version: String,
    /// Whether this server is listed publicly in the server browser.
    pub public: bool,
    /// Whether connections to this server go through a relay/tunnel.
    pub uses_tunnel: bool,
}

impl InfoResponse {
    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        w.u64(self.nonce);
        w.str_u8(&self.server_name, MAX_SERVER_NAME_BYTES)?;
        w.str_u8(&self.host_name, MAX_NAME_BYTES)?;
        w.u8(self.players).u8(self.max_players);
        w.str_u8(&self.mp_version, MAX_VERSION_BYTES)?;
        let mut flags = 0u8;
        if self.public {
            flags |= info_flag::PUBLIC;
        }
        if self.uses_tunnel {
            flags |= info_flag::USES_TUNNEL;
        }
        w.u8(flags);
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let nonce = r.u64()?;
        let server_name = r.str_u8(MAX_SERVER_NAME_BYTES)?;
        let host_name = r.str_u8(MAX_NAME_BYTES)?;
        let players = r.u8()?;
        let max_players = r.u8()?;
        let mp_version = r.str_u8(MAX_VERSION_BYTES)?;
        let flags = r.u8()?;
        Ok(Self {
            nonce,
            server_name,
            host_name,
            players,
            max_players,
            mp_version,
            public: flags & info_flag::PUBLIC != 0,
            uses_tunnel: flags & info_flag::USES_TUNNEL != 0,
        })
    }
}
