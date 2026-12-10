// SPDX-License-Identifier: GPL-3.0-or-later
//! Text chat: a small process-wide log of recent chat lines shown on the HUD.
//!
//! - The game-thread [`crate::driver::SessionDriver`] pushes lines received from other players
//!   (reliable `EventPayload::Chat` with a non-zero, server-stamped `sender_id`).
//! - The UI thread pushes our own sent lines (the server does not echo them back) and reads
//!   the visible lines for the HUD every poll.
//!
//! Lines stay on screen for [`CHAT_LINE_LIFETIME`]; while the chat box is open the last
//! [`MAX_VISIBLE_LINES`] are shown regardless of age.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gottwoapples_mp_proto::events::MAX_CHAT_BYTES;

/// How long a chat line stays on the HUD after it arrives.
pub const CHAT_LINE_LIFETIME: Duration = Duration::from_secs(15);
/// Most lines shown at once.
pub const MAX_VISIBLE_LINES: usize = 8;
/// Most characters a player can type into the chat box.
pub const MAX_CHAT_INPUT_CHARS: usize = 120;
/// Lines kept in memory.
const MAX_KEPT_LINES: usize = 32;
/// Prefix the server reserves for its own structured session events (never sent as chat).
const RESERVED_PREFIX: &str = "$G2MP:";

struct ChatLine {
    text: String,
    at: Instant,
}

static LOG: Mutex<VecDeque<ChatLine>> = Mutex::new(VecDeque::new());
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Cleans a message before sending or showing it: drops control characters, trims, caps it at
/// the protocol's byte limit (on a character boundary), and never lets it look like a reserved
/// session event. Returns `None` when nothing is left to send.
pub fn sanitize_message(raw: &str) -> Option<String> {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    let mut text = cleaned.trim();
    while let Some(rest) = text.strip_prefix(RESERVED_PREFIX) {
        text = rest.trim_start();
    }
    if text.is_empty() {
        return None;
    }
    let mut end = 0;
    for (i, ch) in text.char_indices() {
        let next = i + ch.len_utf8();
        if next > MAX_CHAT_BYTES {
            break;
        }
        end = next;
    }
    Some(text[..end].trim_end().to_owned()).filter(|s| !s.is_empty())
}

/// `"Name: message"`.
pub fn format_line(name: &str, text: &str) -> String {
    let name = name.trim();
    let name = if name.is_empty() { "Player" } else { name };
    format!("{name}: {text}")
}

/// Adds a line from `name` (already-sanitized `text` is re-sanitized defensively).
pub fn push_line(name: &str, text: &str, now: Instant) {
    let Some(text) = sanitize_message(text) else { return };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    log.push_back(ChatLine {
        text: format_line(name, &text),
        at: now,
    });
    while log.len() > MAX_KEPT_LINES {
        log.pop_front();
    }
    GENERATION.fetch_add(1, Ordering::Release);
}

/// Forgets every line (new session).
pub fn clear() {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
    GENERATION.fetch_add(1, Ordering::Release);
}

/// Lines to draw now, oldest first: recent ones only, or the last few when `show_all`.
pub fn visible_lines(now: Instant, show_all: bool) -> Vec<String> {
    let log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let recent: Vec<&ChatLine> = log
        .iter()
        .filter(|l| show_all || now.saturating_duration_since(l.at) < CHAT_LINE_LIFETIME)
        .collect();
    let skip = recent.len().saturating_sub(MAX_VISIBLE_LINES);
    recent[skip..].iter().map(|l| l.text.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_trims_strips_controls_and_reserved_prefix() {
        assert_eq!(sanitize_message("  hi\tthere\n "), Some("hithere".into()));
        assert_eq!(sanitize_message("   "), None);
        assert_eq!(sanitize_message("$G2MP:J:1:Fake"), Some("J:1:Fake".into()));
        assert_eq!(sanitize_message("$G2MP:$G2MP:"), None);
        let long = "é".repeat(150); // 300 bytes
        let s = sanitize_message(&long).unwrap();
        assert!(s.len() <= MAX_CHAT_BYTES && s.chars().all(|c| c == 'é'));
    }

    #[test]
    fn lines_expire_unless_chat_is_open_and_cap_at_max_visible() {
        clear();
        let t0 = Instant::now();
        for i in 0..10 {
            push_line("Andy", &format!("m{i}"), t0);
        }
        let v = visible_lines(t0, false);
        assert_eq!(v.len(), MAX_VISIBLE_LINES);
        assert_eq!(v.last().unwrap(), "Andy: m9");
        let later = t0 + CHAT_LINE_LIFETIME;
        assert!(visible_lines(later, false).is_empty());
        assert_eq!(visible_lines(later, true).len(), MAX_VISIBLE_LINES);
        push_line("", "x", later);
        assert_eq!(visible_lines(later, false), vec!["Player: x".to_string()]);
        clear();
        assert!(visible_lines(later, true).is_empty());
    }
}
