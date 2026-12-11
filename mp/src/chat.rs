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
/// Prefix used on local system / command response lines so the UI can highlight them cleanly.
pub const SYSTEM_PREFIX: &str = "[MP]";

/// Built-in client slash commands listed by `/help`.
pub const CHAT_COMMANDS: &[(&str, &str)] = &[
    ("/help", "List all available chat commands"),
    ("/tp <username>", "Teleport to a player in your session"),
];

/// Parsed client-side slash command entered into the chat box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatCommand {
    /// `/help` — display all available commands locally in chat.
    Help,
    /// `/tp <username>` — teleport local player (or driven vehicle) to `<username>`.
    Teleport { target: String },
    /// Command entered with missing arguments (e.g. `/tp` with no username).
    UsageError { usage: &'static str },
    /// Unrecognized `/...` command name.
    Unknown { command: String },
}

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

/// Monotonic generation counter bumped whenever lines are added or cleared.
#[inline]
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Parses a leading-slash chat command (e.g. `/help`, `/tp Alex`).
///
/// Returns `None` if `raw` does not start with `'/'` after stripping control characters and
/// surrounding whitespace (meaning it should be sent as normal chat).
pub fn parse_command(raw: &str) -> Option<ChatCommand> {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    let without_slash = trimmed.strip_prefix('/')?;
    let body = without_slash.trim();
    if body.is_empty() {
        return Some(ChatCommand::UsageError {
            usage: "Type /help for available commands.",
        });
    }

    let (cmd_raw, rest_raw) = match body.find(char::is_whitespace) {
        Some(idx) => (&body[..idx], body[idx..].trim()),
        None => (body, ""),
    };
    let cmd = cmd_raw.to_ascii_lowercase();
    match cmd.as_str() {
        "help" | "?" => Some(ChatCommand::Help),
        "tp" | "teleport" => {
            let target = rest_raw.trim_matches('"').trim();
            if target.is_empty() {
                Some(ChatCommand::UsageError {
                    usage: "Usage: /tp <username>",
                })
            } else {
                Some(ChatCommand::Teleport {
                    target: target.to_owned(),
                })
            }
        }
        _ => Some(ChatCommand::Unknown {
            command: format!("/{cmd_raw}"),
        }),
    }
}

/// Adds a local system/command response line (`"[MP] ..."`), never sent over the network.
pub fn push_system_line(text: &str, now: Instant) {
    let Some(clean) = sanitize_message(text) else {
        return;
    };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    log.push_back(ChatLine {
        text: format!("{SYSTEM_PREFIX} {clean}"),
        at: now,
    });
    while log.len() > MAX_KEPT_LINES {
        log.pop_front();
    }
    GENERATION.fetch_add(1, Ordering::Release);
}

/// Pushes the `/help` command listing locally into the chat window.
pub fn push_help_lines(now: Instant) {
    push_system_line("Available commands:", now);
    for &(usage, desc) in CHAT_COMMANDS {
        push_system_line(&format!("{usage} \u{2014} {desc}"), now);
    }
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

    #[test]
    fn parse_command_handles_help_tp_quotes_usage_and_unknown_commands() {
        assert_eq!(parse_command("hello everyone"), None);
        assert_eq!(parse_command("ratio 3/8 is fine"), None);
        assert_eq!(parse_command("  /help  "), Some(ChatCommand::Help));
        assert_eq!(parse_command("/HELP extra"), Some(ChatCommand::Help));
        assert_eq!(parse_command("/?"), Some(ChatCommand::Help));

        assert_eq!(
            parse_command("/tp Alex"),
            Some(ChatCommand::Teleport {
                target: "Alex".into()
            })
        );
        assert_eq!(
            parse_command("/TP \"Vice Driver\""),
            Some(ChatCommand::Teleport {
                target: "Vice Driver".into()
            })
        );
        assert_eq!(
            parse_command("/teleport Lucia_VP"),
            Some(ChatCommand::Teleport {
                target: "Lucia_VP".into()
            })
        );
        assert_eq!(
            parse_command("/tp   "),
            Some(ChatCommand::UsageError {
                usage: "Usage: /tp <username>"
            })
        );
        assert_eq!(
            parse_command("/"),
            Some(ChatCommand::UsageError {
                usage: "Type /help for available commands."
            })
        );
        assert_eq!(
            parse_command("/fly"),
            Some(ChatCommand::Unknown {
                command: "/fly".into()
            })
        );

        clear();
        let g0 = generation();
        let now = Instant::now();
        push_help_lines(now);
        assert!(generation() > g0);
        let lines = visible_lines(now, false);
        assert!(lines.iter().any(|l| l.contains("/help")));
        assert!(lines.iter().any(|l| l.contains("/tp <username>")));
        clear();
    }
}
