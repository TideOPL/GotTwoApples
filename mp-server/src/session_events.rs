// SPDX-License-Identifier: GPL-3.0-or-later
//! Server-originated session notifications (`PlayerJoined`, `PlayerLeft`, and compact 1 Hz
//! `Roster` broadcasts) encoded over protocol v3 reliable `EventPayload::Chat` messages with
//! `sender_id == 0`.
//!
//! Because `crates/gottwoapples-mp-proto` v3 does not yet define dedicated join/leave/roster
//! event variants, `mp-server` reserves `sender_id == 0` with the `$G2MP:` prefix for structured
//! server session events. All client-originated chat events are stamped with the sender's non-zero
//! `player_id` (`>= 1`) before relay, so clients cannot spoof server session events.

use std::collections::BTreeMap;

use gottwoapples_mp_proto::{ByeReason, EventPayload, MAX_CHAT_BYTES, ReliableEvent};

const PREFIX: &str = "$G2MP:";

/// One entry in the periodic server roster broadcast (for the HUD player list & ping readout).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RosterEntry {
    pub player_id: u16,
    pub name: String,
    /// Measured round-trip time in milliseconds (`0` until the first sample arrives).
    pub ping_ms: u16,
}

/// Structured server-originated session event carried over the reliable ordered channel.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionEvent {
    PlayerJoined {
        player_id: u16,
        name: String,
    },
    PlayerLeft {
        player_id: u16,
        name: String,
        reason: ByeReason,
    },
    RosterPart {
        generation: u32,
        part: u8,
        parts: u8,
        entries: Vec<RosterEntry>,
    },
    /// Current operator player IDs (sent to clients that negotiated `caps::CHAT_COMMANDS`).
    /// Current host player id (`0` = none) and operator ids.
    OpList {
        host_id: u16,
        player_ids: Vec<u16>,
    },
    /// Order from the server (on behalf of the host or an operator): teleport to a player.
    TeleportToPlayer {
        target_id: u16,
    },
    /// Order from the server: teleport to a world position.
    TeleportToPos {
        pos: [f32; 3],
    },
    /// Host only: set the game clock (the host's world sync then broadcasts it).
    SetTime {
        hour: u8,
        minute: u8,
    },
    /// Host only: set the weather ID, or `-1` to restore the natural weather cycle.
    SetWeather {
        weather: i32,
    },
    /// A one-line server message for this player (command results and errors).
    Notice {
        text: String,
    },
}

/// Percent-escapes delimiters (`%`, `:`, `;`, `=`) so arbitrary UTF-8 player names round-trip cleanly.
fn escape_field(s: &str) -> String {
    let mut utf8 = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '%' => utf8.push_str("%25"),
            ':' => utf8.push_str("%3A"),
            ';' => utf8.push_str("%3B"),
            '=' => utf8.push_str("%3D"),
            _ => utf8.push(ch),
        }
    }
    utf8
}

fn unescape_field(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Encodes a `PlayerJoined` notification as an [`EventPayload::Chat`] guaranteed `<= MAX_CHAT_BYTES`.
pub fn encode_player_joined(player_id: u16, name: &str) -> EventPayload {
    let head = format!("{PREFIX}J:{player_id}:");
    let escaped = escape_field(name);
    let max_body = MAX_CHAT_BYTES.saturating_sub(head.len());
    let body = truncate_escaped(&escaped, max_body);
    EventPayload::Chat { text: format!("{head}{body}") }
}

/// Encodes a `PlayerLeft` notification as an [`EventPayload::Chat`] guaranteed `<= MAX_CHAT_BYTES`.
pub fn encode_player_left(player_id: u16, name: &str, reason: ByeReason) -> EventPayload {
    let head = format!("{PREFIX}L:{player_id}:{}:", reason as u8);
    let escaped = escape_field(name);
    let max_body = MAX_CHAT_BYTES.saturating_sub(head.len());
    let body = truncate_escaped(&escaped, max_body);
    EventPayload::Chat { text: format!("{head}{body}") }
}

/// Encodes a full roster snapshot into one or more [`EventPayload::Chat`] messages, each guaranteed
/// to fit within [`MAX_CHAT_BYTES`] (200 bytes) even with long UTF-8 player names.
pub fn encode_roster_events(generation: u32, entries: &[RosterEntry]) -> Vec<EventPayload> {
    // Reserve room for "$G2MP:R:<u32>:255/255:" (worst-case header = 27 bytes).
    const WORST_HEADER_BYTES: usize = 28;
    let max_body = MAX_CHAT_BYTES.saturating_sub(WORST_HEADER_BYTES);

    let encoded_entries: Vec<String> = entries
        .iter()
        .map(|e| {
            let prefix = format!("{}={}=", e.player_id, e.ping_ms);
            let escaped = escape_field(&e.name);
            let avail = max_body.saturating_sub(prefix.len());
            let name_part = truncate_escaped(&escaped, avail);
            format!("{prefix}{name_part}")
        })
        .collect();

    if encoded_entries.is_empty() {
        return vec![EventPayload::Chat {
            text: format!("{PREFIX}R:{generation}:0/1:"),
        }];
    }

    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    for item in encoded_entries {
        let sep = usize::from(!current.is_empty());
        if !current.is_empty() && current.len() + sep + item.len() > max_body {
            chunks.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(';');
        }
        current.push_str(&item);
    }
    if !current.is_empty() {
        chunks.push(current);
    }

    let parts = chunks.len().min(u8::MAX as usize) as u8;
    chunks
        .into_iter()
        .take(usize::from(parts))
        .enumerate()
        .map(|(i, body)| EventPayload::Chat {
            text: format!("{PREFIX}R:{generation}:{i}/{parts}:{body}"),
        })
        .collect()
}

/// Encodes the host id and operator list (`$G2MP:O:1;4,7`, host `0` = none).
pub fn encode_op_list(host_id: u16, player_ids: &[u16]) -> EventPayload {
    let mut ids: Vec<String> = Vec::new();
    let mut len = PREFIX.len() + 8;
    for id in player_ids {
        let s = id.to_string();
        if len + s.len() + 1 > MAX_CHAT_BYTES {
            break;
        }
        len += s.len() + 1;
        ids.push(s);
    }
    EventPayload::Chat {
        text: format!("{PREFIX}O:{host_id};{}", ids.join(",")),
    }
}

/// Encodes an order to teleport to `target_id` (`$G2MP:T:P:<id>`).
pub fn encode_teleport_to_player(target_id: u16) -> EventPayload {
    EventPayload::Chat {
        text: format!("{PREFIX}T:P:{target_id}"),
    }
}

/// Encodes an order to teleport to a world position (`$G2MP:T:X:<x>:<y>:<z>`).
pub fn encode_teleport_to_pos(pos: [f32; 3]) -> EventPayload {
    EventPayload::Chat {
        text: format!("{PREFIX}T:X:{:.2}:{:.2}:{:.2}", pos[0], pos[1], pos[2]),
    }
}

/// Encodes a time-of-day change for the host (`$G2MP:W:T:<h>:<m>`).
pub fn encode_set_time(hour: u8, minute: u8) -> EventPayload {
    EventPayload::Chat {
        text: format!("{PREFIX}W:T:{}:{}", hour.min(23), minute.min(59)),
    }
}

/// Encodes a weather change for the host (`$G2MP:W:W:<id>`, `-1` = natural cycle).
pub fn encode_set_weather(weather: i32) -> EventPayload {
    EventPayload::Chat {
        text: format!("{PREFIX}W:W:{}", weather.max(-1)),
    }
}

/// Encodes a one-line notice for one player (`$G2MP:N:<text>`), truncated to fit.
pub fn encode_notice(text: &str) -> EventPayload {
    let head = format!("{PREFIX}N:");
    let escaped = escape_field(text);
    let body = truncate_escaped(&escaped, MAX_CHAT_BYTES.saturating_sub(head.len()));
    EventPayload::Chat {
        text: format!("{head}{body}"),
    }
}

fn finite_coord(s: &str) -> Option<f32> {
    let v = s.parse::<f32>().ok()?;
    (v.is_finite() && v.abs() < 100_000.0).then_some(v)
}

/// Truncates an already-escaped string to at most `max_bytes` UTF-8 bytes without cutting a
/// multi-byte UTF-8 sequence or a `%XX` escape sequence in half.
fn truncate_escaped(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    let mut slice = &s[..end];
    // Avoid trailing incomplete `%` or `%X`.
    if let Some(last_pct) = slice.rfind('%')
        && slice.len() - last_pct < 3
    {
        slice = &slice[..last_pct];
    }
    slice
}

/// Attempts to decode a server-originated (`sender_id == 0`) [`ReliableEvent`] into a [`SessionEvent`].
///
/// Returns `None` for normal player chat or any other gameplay event.
pub fn decode_session_event(ev: &ReliableEvent) -> Option<SessionEvent> {
    if ev.sender_id != 0 {
        return None;
    }
    let EventPayload::Chat { text } = &ev.payload else {
        return None;
    };
    let rest = text.strip_prefix(PREFIX)?;
    let (kind, body) = rest.split_once(':')?;
    match kind {
        "J" => {
            let (id_s, name_s) = body.split_once(':')?;
            let player_id = id_s.parse::<u16>().ok()?;
            let name = unescape_field(name_s)?;
            Some(SessionEvent::PlayerJoined { player_id, name })
        }
        "L" => {
            let (id_s, after_id) = body.split_once(':')?;
            let (reason_s, name_s) = after_id.split_once(':')?;
            let player_id = id_s.parse::<u16>().ok()?;
            let reason = ByeReason::from_u8(reason_s.parse::<u8>().ok()?)?;
            let name = unescape_field(name_s)?;
            Some(SessionEvent::PlayerLeft { player_id, name, reason })
        }
        "R" => {
            let (gen_s, after_gen) = body.split_once(':')?;
            let (part_spec, entries_s) = after_gen.split_once(':')?;
            let (part_s, parts_s) = part_spec.split_once('/')?;
            let generation = gen_s.parse::<u32>().ok()?;
            let part = part_s.parse::<u8>().ok()?;
            let parts = parts_s.parse::<u8>().ok()?;
            if parts == 0 || part >= parts {
                return None;
            }
            let mut entries = Vec::new();
            if !entries_s.is_empty() {
                for item in entries_s.split(';') {
                    let mut fields = item.splitn(3, '=');
                    let player_id = fields.next()?.parse::<u16>().ok()?;
                    let ping_ms = fields.next()?.parse::<u16>().ok()?;
                    let name = unescape_field(fields.next()?)?;
                    entries.push(RosterEntry { player_id, name, ping_ms });
                }
            }
            Some(SessionEvent::RosterPart { generation, part, parts, entries })
        }
        "O" => {
            let (host, list) = body.split_once(';')?;
            let host_id = host.parse::<u16>().ok()?;
            let mut player_ids = Vec::new();
            if !list.is_empty() {
                for id in list.split(',') {
                    player_ids.push(id.parse::<u16>().ok()?);
                }
            }
            Some(SessionEvent::OpList {
                host_id,
                player_ids,
            })
        }
        "T" => {
            let (mode, args) = body.split_once(':')?;
            match mode {
                "P" => Some(SessionEvent::TeleportToPlayer {
                    target_id: args.parse().ok()?,
                }),
                "X" => {
                    let mut it = args.split(':');
                    let pos = [
                        finite_coord(it.next()?)?,
                        finite_coord(it.next()?)?,
                        finite_coord(it.next()?)?,
                    ];
                    if it.next().is_some() {
                        return None;
                    }
                    Some(SessionEvent::TeleportToPos { pos })
                }
                _ => None,
            }
        }
        "W" => {
            let (mode, args) = body.split_once(':')?;
            match mode {
                "T" => {
                    let (h, m) = args.split_once(':')?;
                    let hour = h.parse::<u8>().ok().filter(|&h| h <= 23)?;
                    let minute = m.parse::<u8>().ok().filter(|&m| m <= 59)?;
                    Some(SessionEvent::SetTime { hour, minute })
                }
                "W" => {
                    let weather = args.parse::<i32>().ok().filter(|&w| w >= -1)?;
                    Some(SessionEvent::SetWeather { weather })
                }
                _ => None,
            }
        }
        "N" => Some(SessionEvent::Notice {
            text: unescape_field(body)?,
        }),
        _ => None,
    }
}

/// Reassembles multi-part [`SessionEvent::RosterPart`] messages into complete rosters.
#[derive(Clone, Debug, Default)]
pub struct RosterAssembler {
    current_gen: Option<u32>,
    expected_parts: u8,
    received: BTreeMap<u8, Vec<RosterEntry>>,
}

impl RosterAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one `RosterPart`; returns `Some(all_entries)` once every part for that generation arrives.
    pub fn push(&mut self, generation: u32, part: u8, parts: u8, entries: Vec<RosterEntry>) -> Option<Vec<RosterEntry>> {
        if parts == 0 || part >= parts {
            return None;
        }
        if self.current_gen != Some(generation) {
            self.current_gen = Some(generation);
            self.expected_parts = parts;
            self.received.clear();
        }
        self.received.insert(part, entries);
        if self.received.len() == usize::from(self.expected_parts) {
            let mut out = Vec::new();
            for chunk in std::mem::take(&mut self.received).into_values() {
                out.extend(chunk);
            }
            self.current_gen = None;
            self.expected_parts = 0;
            Some(out)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_and_leave_roundtrip_with_special_chars() {
        let joined = ReliableEvent {
            event_seq: 0,
            sender_id: 0,
            payload: encode_player_joined(7, "A:B;C=D%E"),
        };
        assert_eq!(
            decode_session_event(&joined),
            Some(SessionEvent::PlayerJoined { player_id: 7, name: "A:B;C=D%E".into() })
        );

        let left = ReliableEvent {
            event_seq: 1,
            sender_id: 0,
            payload: encode_player_left(7, "A:B;C=D%E", ByeReason::Kicked),
        };
        assert_eq!(
            decode_session_event(&left),
            Some(SessionEvent::PlayerLeft {
                player_id: 7,
                name: "A:B;C=D%E".into(),
                reason: ByeReason::Kicked,
            })
        );
    }

    #[test]
    fn command_session_events_roundtrip_and_reject_bad_values() {
        let ev = |payload| ReliableEvent {
            event_seq: 0,
            sender_id: 0,
            payload,
        };
        assert_eq!(
            decode_session_event(&ev(encode_op_list(1, &[2, 9]))),
            Some(SessionEvent::OpList {
                host_id: 1,
                player_ids: vec![2, 9]
            })
        );
        assert_eq!(
            decode_session_event(&ev(encode_op_list(0, &[]))),
            Some(SessionEvent::OpList {
                host_id: 0,
                player_ids: vec![]
            })
        );
        assert_eq!(
            decode_session_event(&ev(encode_teleport_to_player(4))),
            Some(SessionEvent::TeleportToPlayer { target_id: 4 })
        );
        assert_eq!(
            decode_session_event(&ev(encode_teleport_to_pos([-1203.5, 455.25, 12.0]))),
            Some(SessionEvent::TeleportToPos {
                pos: [-1203.5, 455.25, 12.0]
            })
        );
        assert_eq!(
            decode_session_event(&ev(encode_set_time(19, 30))),
            Some(SessionEvent::SetTime {
                hour: 19,
                minute: 30
            })
        );
        assert_eq!(
            decode_session_event(&ev(encode_set_weather(-1))),
            Some(SessionEvent::SetWeather { weather: -1 })
        );
        assert_eq!(
            decode_session_event(&ev(encode_notice("Kicked Bob: spam; 100% sure"))),
            Some(SessionEvent::Notice {
                text: "Kicked Bob: spam; 100% sure".into()
            })
        );
        let long = encode_notice(&"é".repeat(300));
        let EventPayload::Chat { text } = &long else {
            panic!()
        };
        assert!(text.len() <= MAX_CHAT_BYTES);

        let bad = |t: &str| decode_session_event(&ev(EventPayload::Chat { text: t.into() }));
        assert_eq!(bad("$G2MP:W:T:24:00"), None);
        assert_eq!(bad("$G2MP:W:W:-5"), None);
        assert_eq!(bad("$G2MP:T:X:NaN:0:0"), None);
        assert_eq!(bad("$G2MP:T:X:1:2"), None);
        assert_eq!(bad("$G2MP:O:1,x"), None);

        // Players cannot forge orders: anything with a non-zero sender is ordinary chat.
        let forged = ReliableEvent {
            event_seq: 0,
            sender_id: 3,
            payload: encode_teleport_to_player(1),
        };
        assert_eq!(decode_session_event(&forged), None);
    }

    #[test]
    fn non_zero_sender_cannot_spoof_session_events() {
        let spoof = ReliableEvent {
            event_seq: 0,
            sender_id: 3,
            payload: encode_player_joined(99, "Spoofer"),
        };
        assert_eq!(decode_session_event(&spoof), None);
    }

    #[test]
    fn large_roster_splits_under_max_chat_bytes_and_reassembles() {
        let entries: Vec<RosterEntry> = (1..=12)
            .map(|i| RosterEntry {
                player_id: i,
                name: format!("LongPlayerName_{i:02}_WithChars"),
                ping_ms: i * 11,
            })
            .collect();
        let payloads = encode_roster_events(42, &entries);
        assert!(payloads.len() >= 2, "12 long names should span multiple parts");

        let mut asm = RosterAssembler::new();
        let mut final_roster = None;
        for (idx, payload) in payloads.into_iter().enumerate() {
            if let EventPayload::Chat { ref text } = payload {
                assert!(text.len() <= MAX_CHAT_BYTES, "part too long: {}", text.len());
            }
            let ev = ReliableEvent { event_seq: idx as u16, sender_id: 0, payload };
            match decode_session_event(&ev).expect("valid roster part") {
                SessionEvent::RosterPart { generation, part, parts, entries } => {
                    assert_eq!(generation, 42);
                    if let Some(done) = asm.push(generation, part, parts, entries) {
                        final_roster = Some(done);
                    }
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(final_roster, Some(entries));
    }
}
