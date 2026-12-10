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
#[derive(Clone, Debug, PartialEq, Eq)]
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
