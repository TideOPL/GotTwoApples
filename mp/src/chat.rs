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

/// Who may use a chat command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandAccess {
    /// Every player.
    Everyone,
    /// The host and operators.
    Admin,
    /// The host only.
    Host,
}

/// One `/help` line.
#[derive(Clone, Copy, Debug)]
pub struct CommandInfo {
    pub usage: &'static str,
    pub description: &'static str,
    pub access: CommandAccess,
}

/// `/help` lines, at most [`MAX_VISIBLE_LINES`] for the host so the whole list stays on screen.
pub const CHAT_COMMANDS: &[CommandInfo] = &[
    CommandInfo {
        usage: "/help [command] \u{00B7} /list",
        description: "help \u{00B7} players (Tab completes)",
        access: CommandAccess::Everyone,
    },
    CommandInfo {
        usage: "/tp [player]",
        description: "teleport to your waypoint, or to a player",
        access: CommandAccess::Everyone,
    },
    CommandInfo {
        usage: "/time \u{00B7} /weather",
        description: "show the time or weather",
        access: CommandAccess::Everyone,
    },
    CommandInfo {
        usage: "/tp <player> <player> \u{00B7} /tp all [player]",
        description: "move players",
        access: CommandAccess::Admin,
    },
    CommandInfo {
        usage: "/time set <day|noon|night|midnight|HH:MM>",
        description: "",
        access: CommandAccess::Admin,
    },
    CommandInfo {
        usage: "/weather <name|reset|17-167>",
        description: "",
        access: CommandAccess::Admin,
    },
    CommandInfo {
        usage: "/kick <player> [reason]",
        description: "",
        access: CommandAccess::Admin,
    },
    CommandInfo {
        usage: "/op \u{00B7} /deop <player>",
        description: "host only",
        access: CommandAccess::Host,
    },
];

/// Command names offered by Tab completion (aliases included).
const COMPLETION_NAMES: &[(&str, CommandAccess)] = &[
    ("deop", CommandAccess::Host),
    ("help", CommandAccess::Everyone),
    ("kick", CommandAccess::Admin),
    ("list", CommandAccess::Everyone),
    ("op", CommandAccess::Host),
    ("teleport", CommandAccess::Everyone),
    ("time", CommandAccess::Everyone),
    ("tp", CommandAccess::Everyone),
    ("weather", CommandAccess::Everyone),
];

/// Named times for `/time set` (hour, minute).
pub const TIME_PRESETS: &[(&str, (u8, u8))] = &[
    ("day", (7, 0)),
    ("noon", (12, 0)),
    ("night", (19, 0)),
    ("midnight", (0, 0)),
];

/// Lowest and highest weather IDs accepted by `/weather <ID>` (live composite weathers).
pub const WEATHER_ID_RANGE: (i32, i32) = (17, 167);

/// Parsed client-side slash command entered into the chat box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatCommand {
    /// `/help` — list the commands this player can use.
    Help,
    /// `/help <command>` — explain one command and the values it takes.
    HelpTopic { topic: String },
    /// `/list` — list the players in the session.
    List,
    /// `/tp` — teleport to your own map waypoint.
    TeleportToWaypoint,
    /// `/tp <player>` — teleport yourself (or your driven vehicle) to a player.
    Teleport { target: String },
    /// `/tp <player> <player>` — move one player to another (host/OP).
    TeleportPlayer { player: String, target: String },
    /// `/tp @a [player]` (or `all` / `*`) — move everyone to a player, or to your waypoint
    /// (host/OP).
    TeleportAll { target: Option<String> },
    /// `/op <player>` (host).
    Op { target: String },
    /// `/deop <player>` (host).
    Deop { target: String },
    /// `/kick <player> [reason]` (host/OP).
    Kick { target: String, reason: String },
    /// `/time` — show the current time.
    ShowTime,
    /// `/time set <...>` (host/OP).
    SetTime { hour: u8, minute: u8 },
    /// `/weather` — show the current weather.
    ShowWeather,
    /// `/weather <ID|reset>` (host/OP); `-1` restores the natural cycle.
    SetWeather { weather: i32 },
    /// `/weather <name>` (host/OP): looked up in the game's weather table before sending.
    SetWeatherNamed { name: String },
    /// A known command with bad or missing arguments.
    UsageError { usage: String },
    /// Unrecognized `/...` command name.
    Unknown { command: String },
}

/// Splits command arguments on whitespace, keeping `"quoted names"` together.
pub fn tokenize(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut had_quotes = false;
    for ch in body.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            had_quotes = true;
        } else if ch.is_whitespace() && !in_quotes {
            if !cur.is_empty() || had_quotes {
                out.push(std::mem::take(&mut cur));
            }
            had_quotes = false;
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() || had_quotes {
        out.push(cur);
    }
    out.retain(|t| !t.trim().is_empty());
    out.iter_mut().for_each(|t| *t = t.trim().to_owned());
    out
}

/// Parses `HH`, `HH:MM` or a [`TIME_PRESETS`] name.
pub fn parse_time_value(raw: &str) -> Option<(u8, u8)> {
    let v = raw.trim().to_ascii_lowercase();
    if let Some(&(_, hm)) = TIME_PRESETS.iter().find(|(n, _)| *n == v) {
        return Some(hm);
    }
    let (h, m) = match v.split_once(':') {
        Some((h, m)) => (h.parse::<u8>().ok()?, m.parse::<u8>().ok()?),
        None => (v.parse::<u8>().ok()?, 0),
    };
    (h <= 23 && m <= 59).then_some((h, m))
}

/// Result of parsing a `/weather` argument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WeatherValue {
    Id(i32),
    /// Back to the natural weather cycle.
    Reset,
    /// A weather name (a keyword such as `rain`, or a type name such as `am_shower_w`), matched
    /// against the game's weather table when the command runs.
    Named(String),
}

/// Parses `reset`, a weather ID, or a weather name.
pub fn parse_weather_value(raw: &str) -> Option<WeatherValue> {
    let v = raw.trim().to_ascii_lowercase();
    if matches!(v.as_str(), "reset" | "natural" | "normal" | "auto") {
        return Some(WeatherValue::Reset);
    }
    if let Ok(id) = v.parse::<i32>() {
        return (WEATHER_ID_RANGE.0..=WEATHER_ID_RANGE.1)
            .contains(&id)
            .then_some(WeatherValue::Id(id));
    }
    let is_name = !v.is_empty()
        && v.len() <= 40
        && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    is_name.then_some(WeatherValue::Named(v))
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

/// Words that mean "every player" in `/tp`: Minecraft's `@a`, plus `all` and `*` for keyboards
/// where `@` is awkward (on a UK layout the `'`/`@` key also opens the ViceHook console).
const ALL_PLAYERS_SELECTORS: [&str; 3] = ["@a", "all", "*"];

fn is_all_players(word: &str) -> bool {
    ALL_PLAYERS_SELECTORS
        .iter()
        .any(|sel| word.eq_ignore_ascii_case(sel))
}

/// Parses a leading-slash chat command (e.g. `/help`, `/tp Alex`, `/tp @a Andy`).
///
/// Returns `None` if `raw` does not start with `'/'` after stripping control characters and
/// surrounding whitespace (meaning it should be sent as normal chat).
pub fn parse_command(raw: &str) -> Option<ChatCommand> {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    let without_slash = trimmed.strip_prefix('/')?;
    let body = without_slash.trim();
    if body.is_empty() {
        return Some(usage("Type /help for available commands."));
    }

    let (cmd_raw, rest_raw) = match body.find(char::is_whitespace) {
        Some(idx) => (&body[..idx], body[idx..].trim()),
        None => (body, ""),
    };
    let args = tokenize(rest_raw);
    let cmd = cmd_raw.to_ascii_lowercase();
    Some(match cmd.as_str() {
        "help" | "?" => match args.first() {
            None => ChatCommand::Help,
            Some(topic) => ChatCommand::HelpTopic {
                topic: topic.trim_start_matches('/').to_ascii_lowercase(),
            },
        },
        "list" | "players" | "who" => ChatCommand::List,
        "tp" | "teleport" => match args.as_slice() {
            [] => ChatCommand::TeleportToWaypoint,
            [all] if is_all_players(all) => ChatCommand::TeleportAll { target: None },
            [all, target] if is_all_players(all) => ChatCommand::TeleportAll {
                target: Some(target.clone()),
            },
            [target] => ChatCommand::Teleport {
                target: target.clone(),
            },
            [player, target] => {
                if is_all_players(target) {
                    usage("Usage: /tp all [player]")
                } else {
                    ChatCommand::TeleportPlayer {
                        player: player.clone(),
                        target: target.clone(),
                    }
                }
            }
            _ => usage("Usage: /tp [player] [player] \u{2014} put names with spaces in \"quotes\""),
        },
        "op" | "deop" => match args.as_slice() {
            [target] if cmd == "op" => ChatCommand::Op {
                target: target.clone(),
            },
            [target] => ChatCommand::Deop {
                target: target.clone(),
            },
            _ => usage(&format!("Usage: /{cmd} <player>")),
        },
        "kick" => match args.split_first() {
            Some((target, reason)) => ChatCommand::Kick {
                target: target.clone(),
                reason: reason.join(" "),
            },
            None => usage("Usage: /kick <player> [reason]"),
        },
        "time" => {
            let value = match args.as_slice() {
                [] => return Some(ChatCommand::ShowTime),
                [set, v] if set.eq_ignore_ascii_case("set") => v,
                [v] => v,
                _ => return Some(usage("Usage: /time set <day|noon|night|midnight|HH:MM>")),
            };
            match parse_time_value(value) {
                Some((hour, minute)) => ChatCommand::SetTime { hour, minute },
                None => usage("Usage: /time set <day|noon|night|midnight|HH:MM>"),
            }
        }
        "weather" => match args.as_slice() {
            [] => ChatCommand::ShowWeather,
            [v] => match parse_weather_value(v) {
                Some(WeatherValue::Id(id)) => ChatCommand::SetWeather { weather: id },
                Some(WeatherValue::Reset) => ChatCommand::SetWeather { weather: -1 },
                Some(WeatherValue::Named(name)) => ChatCommand::SetWeatherNamed { name },
                None => usage(&format!(
                    "Usage: /weather <name|reset|{}-{}> \u{2014} press Tab after /weather for names",
                    WEATHER_ID_RANGE.0, WEATHER_ID_RANGE.1
                )),
            },
            _ => usage("Usage: /weather <name|reset|ID>"),
        },
        _ => ChatCommand::Unknown {
            command: format!("/{cmd_raw}"),
        },
    })
}

fn usage(text: &str) -> ChatCommand {
    ChatCommand::UsageError {
        usage: text.to_owned(),
    }
}

/// Whether a player with these rights may use a command with `access`.
pub fn has_access(access: CommandAccess, can_admin: bool, is_host: bool) -> bool {
    match access {
        CommandAccess::Everyone => true,
        CommandAccess::Admin => can_admin || is_host,
        CommandAccess::Host => is_host,
    }
}

/// `"Players (3/8): Tide (host), Andy (OP), Lucia"`, listing the host first.
pub fn format_player_list(names: &[(String, bool, bool)], max_players: u8) -> String {
    let mut sorted: Vec<&(String, bool, bool)> = names.iter().collect();
    sorted.sort_by_key(|(_, host, _)| !*host);
    let parts: Vec<String> = sorted
        .iter()
        .map(|(name, host, op)| {
            let mut s = name.clone();
            if *host {
                s.push_str(" (host)");
            } else if *op {
                s.push_str(" (OP)");
            }
            s
        })
        .collect();
    let cap = if max_players > 0 {
        format!("/{max_players}")
    } else {
        String::new()
    };
    format!("Players ({}{cap}): {}", names.len(), parts.join(", "))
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

/// Weather keywords grouped for `/help weather` (every keyword in exactly one group).
const WEATHER_HELP_GROUPS: &[(&str, &[&str])] = &[
    (
        "Sun & cloud",
        &[
            "clear", "clearcool", "sunny", "highpressure", "highpressurecool", "cloudy",
            "scatteredclouds", "mixedclouds", "heavyclouds",
        ],
    ),
    (
        "Overcast & fog",
        &[
            "overcast", "lightovercast", "brightovercast", "stormclouds", "fog", "thickfog",
            "seafog", "misty", "patchymist",
        ],
    ),
    (
        "Haze & rain",
        &[
            "haze", "hazecool", "heavyhaze", "drizzle", "showers", "heavyshowers", "heavyshowers2",
            "rain", "heavyrain",
        ],
    ),
    (
        "Storm",
        &["thunder", "lightning", "thunderstorm", "tropicalstorm", "hurricane", "hail", "sandstorm"],
    ),
];

/// `/help <command>`: what the command does and the values it takes, or `None` if `topic`
/// isn't a command. Host/OP-only parts are marked; everyone can read them.
pub fn command_help(topic: &str) -> Option<Vec<String>> {
    let t = topic.trim().trim_start_matches('/').to_ascii_lowercase();
    let lines: Vec<String> = match t.as_str() {
        "help" | "?" => vec![
            "/help \u{2014} lists the commands you can use.".into(),
            "/help <command> \u{2014} explains one, e.g. /help tp. Tab completes command names."
                .into(),
        ],
        "list" | "players" | "who" => vec![
            "/list \u{2014} shows everyone in the session and the player count, with (host) and (OP) tags."
                .into(),
            "Also /players or /who.".into(),
        ],
        "tp" | "teleport" => vec![
            "/tp \u{2014} teleport to your map waypoint (set one on the map first).".into(),
            "/tp <player> \u{2014} teleport to a player. Part of a name works (/tp luc); use \"quotes\" for names with spaces."
                .into(),
            "Host/OP: /tp <player> <player> \u{2014} move the first player to the second.".into(),
            "Host/OP: /tp all [player] \u{2014} move everyone to that player, or to your waypoint. @a and * work too."
                .into(),
        ],
        "time" => {
            let presets: Vec<String> = TIME_PRESETS
                .iter()
                .map(|(n, (h, m))| format!("{n} ({h:02}:{m:02})"))
                .collect();
            vec![
                "/time \u{2014} shows the game time.".into(),
                "Host/OP: /time set <value> \u{2014} sets it for everyone.".into(),
                format!("Values: {}, or a time like 18 or 18:30.", presets.join(", ")),
            ]
        }
        "weather" => {
            let mut v = vec![
                "/weather \u{2014} shows the current weather.".into(),
                format!(
                    "Host/OP: /weather <name|{}-{}|reset> sets it for all (reset = the game's own).",
                    WEATHER_ID_RANGE.0, WEATHER_ID_RANGE.1
                ),
            ];
            v.extend(
                WEATHER_HELP_GROUPS
                    .iter()
                    .map(|(group, names)| format!("{group}: {}", names.join(" "))),
            );
            v
        }
        "kick" => vec![
            "Host/OP: /kick <player> [reason] \u{2014} removes a player from the session.".into(),
            "The reason is shown to them. The host and you can't be kicked.".into(),
        ],
        "op" | "deop" => vec![
            "Host only: /op <player> \u{2014} lets a player use host commands (moving players, /time set, /weather, /kick)."
                .into(),
            "/deop <player> takes it away. OP ends when they leave, or when the host leaves a dedicated server."
                .into(),
        ],
        _ => return None,
    };
    Some(lines)
}

/// Pushes the `/help <command>` text into the chat window.
pub fn push_command_help(topic: &str, now: Instant) {
    match command_help(topic) {
        Some(lines) => {
            for line in lines {
                push_system_line(&line, now);
            }
        }
        None => push_system_line(
            &format!(
                "There's no /{} command. Type /help for the list.",
                topic.trim_start_matches('/')
            ),
            now,
        ),
    }
}

/// Pushes the `/help` listing of the commands this player may use into the chat window.
pub fn push_help_lines(now: Instant, can_admin: bool, is_host: bool) {
    for info in CHAT_COMMANDS {
        if has_access(info.access, can_admin, is_host) {
            if info.description.is_empty() {
                push_system_line(info.usage, now);
            } else {
                push_system_line(
                    &format!("{} \u{2014} {}", info.usage, info.description),
                    now,
                );
            }
        }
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

/// What Tab completion knows about the session.
#[derive(Clone, Debug, Default)]
pub struct CompletionCtx {
    /// Every player name in the session, including the local player.
    pub players: Vec<String>,
    pub local_name: String,
    /// Host or operator.
    pub can_admin: bool,
    pub is_host: bool,
}

fn quote_if_needed(name: &str) -> String {
    if name.chars().any(char::is_whitespace) {
        format!("\"{name}\"")
    } else {
        name.to_owned()
    }
}

/// Splits `line` into the text before the token being typed and that partial token.
fn split_partial(line: &str) -> (&str, &str) {
    let quotes = line.matches('"').count();
    let start = if quotes % 2 == 1 {
        line.rfind('"').unwrap_or(0)
    } else {
        line.rfind(char::is_whitespace).map_or(0, |i| i + 1)
    };
    line.split_at(start)
}

/// The text kept before the completed token, the partial token, and every candidate for it.
pub fn completion_candidates(
    line: &str,
    ctx: &CompletionCtx,
) -> Option<(String, String, Vec<String>)> {
    let line = line.trim_start();
    if !line.starts_with('/') {
        return None;
    }
    let (before, partial) = split_partial(line);
    let typed = tokenize(before.strip_prefix('/').unwrap_or(before));
    let others = || -> Vec<String> {
        ctx.players
            .iter()
            .filter(|n| !n.eq_ignore_ascii_case(&ctx.local_name))
            .map(|n| quote_if_needed(n))
            .collect()
    };
    let everyone = || -> Vec<String> { ctx.players.iter().map(|n| quote_if_needed(n)).collect() };
    let admin = ctx.can_admin || ctx.is_host;

    let candidates: Vec<String> = if typed.is_empty() {
        COMPLETION_NAMES
            .iter()
            .filter(|(_, access)| has_access(*access, ctx.can_admin, ctx.is_host))
            .map(|(name, _)| format!("/{name}"))
            .collect()
    } else {
        let cmd = typed[0].to_ascii_lowercase();
        let args = &typed[1..];
        match (cmd.as_str(), args.len()) {
            ("help" | "?", 0) => COMPLETION_NAMES
                .iter()
                .filter(|(_, access)| has_access(*access, ctx.can_admin, ctx.is_host))
                .map(|(name, _)| (*name).to_owned())
                .collect(),
            ("tp" | "teleport", 0) if admin => {
                let mut v: Vec<String> =
                    ALL_PLAYERS_SELECTORS.iter().map(|s| (*s).to_owned()).collect();
                v.extend(everyone());
                v
            }
            ("tp" | "teleport", 0) => others(),
            ("tp" | "teleport", 1) if admin => everyone()
                .into_iter()
                .filter(|n| !n.trim_matches('"').eq_ignore_ascii_case(&args[0]))
                .collect(),
            ("kick", 0) if admin => others(),
            ("op" | "deop", 0) if ctx.is_host => others(),
            ("time", 0) if admin => vec!["set".to_owned()],
            ("time", 1) if admin && args[0].eq_ignore_ascii_case("set") => {
                TIME_PRESETS.iter().map(|(n, _)| (*n).to_owned()).collect()
            }
            ("weather", 0) if admin => {
                let mut v: Vec<String> = gottwoapples_game::weather_names::WEATHER_KEYWORDS
                    .iter()
                    .map(|(k, _)| (*k).to_owned())
                    .collect();
                v.push("reset".to_owned());
                v
            }
            _ => Vec::new(),
        }
    };
    Some((before.to_owned(), partial.to_owned(), candidates))
}

/// Case-insensitive longest common prefix, keeping the first string's casing.
fn common_prefix(items: &[String]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let mut len = first.chars().count();
    for other in &items[1..] {
        let shared = first
            .chars()
            .zip(other.chars())
            .take_while(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
            .count();
        len = len.min(shared);
    }
    first.chars().take(len).collect()
}

/// What pressing Tab did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabResult {
    /// The new chat box text.
    pub line: String,
    /// `"tp: Alex, Alexa"`-style list to show when several options match (first Tab only).
    pub options: Option<String>,
}

#[derive(Clone, Debug)]
struct TabCycle {
    prefix: String,
    options: Vec<String>,
    index: usize,
    last_line: String,
}

/// Minecraft-style Tab completion: completes a unique match, extends several matches to their
/// shared start and lists them, and cycles through them on repeated Tab presses.
#[derive(Clone, Debug, Default)]
pub struct TabCompleter {
    cycle: Option<TabCycle>,
}

impl TabCompleter {
    /// Forgets any cycle in progress (the chat box was closed or edited).
    pub fn reset(&mut self) {
        self.cycle = None;
    }

    /// Handles one Tab press on chat box text `line`. `None` means nothing to complete.
    pub fn tab(&mut self, line: &str, ctx: &CompletionCtx) -> Option<TabResult> {
        if let Some(c) = self.cycle.as_mut()
            && c.last_line == line
            && !c.options.is_empty()
        {
            c.index = c.index.wrapping_add(1) % c.options.len();
            let next = format!("{}{}", c.prefix, c.options[c.index]);
            if next.chars().count() > MAX_CHAT_INPUT_CHARS {
                return None;
            }
            c.last_line = next.clone();
            return Some(TabResult {
                line: next,
                options: None,
            });
        }
        self.cycle = None;

        let (prefix, partial, candidates) = completion_candidates(line, ctx)?;
        let key = partial.trim_start_matches('"').to_lowercase();
        let mut matches: Vec<String> = candidates
            .into_iter()
            .filter(|c| c.trim_start_matches('"').to_lowercase().starts_with(&key))
            .collect();
        matches.sort_by_key(|m| m.to_lowercase());
        matches.dedup_by_key(|m| m.to_lowercase());

        let fits = |s: &str| s.chars().count() <= MAX_CHAT_INPUT_CHARS;
        match matches.len() {
            0 => None,
            1 => {
                let out = format!("{prefix}{} ", matches[0]);
                fits(&out).then_some(TabResult {
                    line: out,
                    options: None,
                })
            }
            _ => {
                let shown = Some(matches.join(", "));
                let shared = common_prefix(&matches);
                let (out, index) = if shared.chars().count() > partial.chars().count() {
                    // If the shared start is itself an option, the next Tab moves past it.
                    let at = matches
                        .iter()
                        .position(|m| m.eq_ignore_ascii_case(&shared))
                        .unwrap_or(usize::MAX);
                    (format!("{prefix}{shared}"), at)
                } else {
                    (format!("{prefix}{}", matches[0]), 0)
                };
                if !fits(&out) {
                    return None;
                }
                self.cycle = Some(TabCycle {
                    prefix,
                    options: matches,
                    index,
                    last_line: out.clone(),
                });
                Some(TabResult {
                    line: out,
                    options: shown,
                })
            }
        }
    }
}

/// Most sent lines kept for Up/Down recall.
pub const MAX_HISTORY: usize = 50;

/// Minecraft-style sent-message history for the chat box: Up recalls older lines, Down newer
/// ones, and Down past the newest gives back what was being typed.
#[derive(Clone, Debug, Default)]
pub struct ChatHistory {
    /// Oldest first.
    lines: Vec<String>,
    /// Index into `lines` while browsing; `None` when editing a fresh line.
    pos: Option<usize>,
    /// What was typed before browsing started.
    draft: String,
}

impl ChatHistory {
    /// Records a sent line (commands and messages). Blank lines and repeats of the last line are
    /// skipped.
    pub fn record(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() || line == "/" {
            return;
        }
        if self.lines.last().map(String::as_str) != Some(line) {
            self.lines.push(line.to_owned());
            if self.lines.len() > MAX_HISTORY {
                self.lines.remove(0);
            }
        }
        self.reset();
    }

    /// Stops browsing (the chat box was opened, closed or sent).
    pub fn reset(&mut self) {
        self.pos = None;
        self.draft.clear();
    }

    /// Up: the next older line, or `None` if there is nothing older.
    pub fn older(&mut self, current: &str) -> Option<String> {
        let next = match self.pos {
            None if self.lines.is_empty() => return None,
            None => {
                self.draft = current.to_owned();
                self.lines.len() - 1
            }
            Some(0) => return None,
            Some(i) => i - 1,
        };
        self.pos = Some(next);
        Some(self.lines[next].clone())
    }

    /// Down: the next newer line, then the draft, or `None` when not browsing.
    pub fn newer(&mut self) -> Option<String> {
        let i = self.pos?;
        if i + 1 < self.lines.len() {
            self.pos = Some(i + 1);
            Some(self.lines[i + 1].clone())
        } else {
            self.pos = None;
            Some(std::mem::take(&mut self.draft))
        }
    }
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
    fn parse_command_handles_every_command_quotes_and_usage_errors() {
        use ChatCommand as C;
        assert_eq!(parse_command("hello everyone"), None);
        assert_eq!(parse_command("ratio 3/8 is fine"), None);
        assert_eq!(parse_command("  /help  "), Some(C::Help));
        assert_eq!(
            parse_command("/HELP Weather"),
            Some(C::HelpTopic {
                topic: "weather".into()
            })
        );
        assert_eq!(
            parse_command("/help /tp"),
            Some(C::HelpTopic { topic: "tp".into() })
        );
        assert_eq!(parse_command("/?"), Some(C::Help));
        assert_eq!(parse_command("/list"), Some(C::List));

        // /tp forms
        assert_eq!(parse_command("/tp"), Some(C::TeleportToWaypoint));
        assert_eq!(parse_command("/tp   "), Some(C::TeleportToWaypoint));
        assert_eq!(
            parse_command("/tp Alex"),
            Some(C::Teleport {
                target: "Alex".into()
            })
        );
        assert_eq!(
            parse_command("/TP \"Vice Driver\""),
            Some(C::Teleport {
                target: "Vice Driver".into()
            })
        );
        assert_eq!(
            parse_command("/teleport Lucia_VP"),
            Some(C::Teleport {
                target: "Lucia_VP".into()
            })
        );
        assert_eq!(
            parse_command("/tp Andy Tide"),
            Some(C::TeleportPlayer {
                player: "Andy".into(),
                target: "Tide".into()
            })
        );
        assert_eq!(
            parse_command("/tp \"Vice Driver\" Tide"),
            Some(C::TeleportPlayer {
                player: "Vice Driver".into(),
                target: "Tide".into()
            })
        );
        assert_eq!(
            parse_command("/tp @a"),
            Some(C::TeleportAll { target: None })
        );
        assert_eq!(
            parse_command("/tp @A Andy"),
            Some(C::TeleportAll {
                target: Some("Andy".into())
            })
        );
        assert!(matches!(
            parse_command("/tp Andy @a"),
            Some(C::UsageError { .. })
        ));
        // `all` and `*` work like `@a` (no `@` needed).
        for sel in ["all", "ALL", "*"] {
            assert_eq!(
                parse_command(&format!("/tp {sel}")),
                Some(C::TeleportAll { target: None }),
                "{sel}"
            );
            assert_eq!(
                parse_command(&format!("/tp {sel} Andy")),
                Some(C::TeleportAll {
                    target: Some("Andy".into())
                }),
                "{sel}"
            );
            assert!(matches!(
                parse_command(&format!("/tp Andy {sel}")),
                Some(C::UsageError { .. })
            ));
        }
        assert!(matches!(
            parse_command("/tp a b c"),
            Some(C::UsageError { .. })
        ));

        // op / deop / kick
        assert_eq!(
            parse_command("/op Andy"),
            Some(C::Op {
                target: "Andy".into()
            })
        );
        assert_eq!(
            parse_command("/deop Andy"),
            Some(C::Deop {
                target: "Andy".into()
            })
        );
        assert!(matches!(parse_command("/op"), Some(C::UsageError { .. })));
        assert_eq!(
            parse_command("/kick Bob being rude"),
            Some(C::Kick {
                target: "Bob".into(),
                reason: "being rude".into()
            })
        );
        assert_eq!(
            parse_command("/kick Bob"),
            Some(C::Kick {
                target: "Bob".into(),
                reason: String::new()
            })
        );
        assert!(matches!(parse_command("/kick"), Some(C::UsageError { .. })));

        // time
        assert_eq!(parse_command("/time"), Some(C::ShowTime));
        assert_eq!(
            parse_command("/time set night"),
            Some(C::SetTime {
                hour: 19,
                minute: 0
            })
        );
        assert_eq!(
            parse_command("/time set 6:45"),
            Some(C::SetTime {
                hour: 6,
                minute: 45
            })
        );
        assert_eq!(
            parse_command("/time noon"),
            Some(C::SetTime {
                hour: 12,
                minute: 0
            })
        );
        assert_eq!(
            parse_command("/time set 21"),
            Some(C::SetTime {
                hour: 21,
                minute: 0
            })
        );
        assert!(matches!(
            parse_command("/time set 25:00"),
            Some(C::UsageError { .. })
        ));
        assert!(matches!(
            parse_command("/time set dusk"),
            Some(C::UsageError { .. })
        ));

        // weather
        assert_eq!(parse_command("/weather"), Some(C::ShowWeather));
        assert_eq!(
            parse_command("/weather 44"),
            Some(C::SetWeather { weather: 44 })
        );
        assert_eq!(
            parse_command("/weather Thunder"),
            Some(C::SetWeatherNamed {
                name: "thunder".into()
            })
        );
        assert_eq!(
            parse_command("/weather am_shower_w"),
            Some(C::SetWeatherNamed {
                name: "am_shower_w".into()
            })
        );
        assert_eq!(
            parse_command("/weather reset"),
            Some(C::SetWeather { weather: -1 })
        );
        assert!(matches!(
            parse_command("/weather 5"),
            Some(C::UsageError { .. })
        ));
        let Some(C::UsageError { usage }) = parse_command("/weather heavy-rain!") else {
            panic!()
        };
        assert!(usage.contains("Tab"));

        assert_eq!(
            parse_command("/"),
            Some(C::UsageError {
                usage: "Type /help for available commands.".into()
            })
        );
        assert_eq!(
            parse_command("/fly"),
            Some(C::Unknown {
                command: "/fly".into()
            })
        );
    }

    #[test]
    fn help_for_each_command_explains_values_and_fits_the_chat_box() {
        // Every command name (and alias) has help; anything else doesn't.
        for (name, _) in COMPLETION_NAMES {
            assert!(command_help(name).is_some(), "/help {name}");
        }
        assert_eq!(command_help("/TP"), command_help("teleport"));
        assert!(command_help("fly").is_none());

        // Every weather keyword is listed once, so /help weather shows all of them.
        for (k, _) in gottwoapples_game::weather_names::WEATHER_KEYWORDS {
            let n = WEATHER_HELP_GROUPS.iter().filter(|(_, g)| g.contains(k)).count();
            assert_eq!(n, 1, "{k} must be in exactly one /help weather group");
        }
        let weather = command_help("weather").unwrap().join("\n");
        assert!(weather.contains("tropicalstorm") && weather.contains("reset"));
        let time = command_help("time").unwrap().join("\n");
        assert!(time.contains("night (19:00)") && time.contains("18:30"));

        // Each line survives the chat length cap, and each topic fits the chat box: at most
        // MAX_VISIBLE_LINES lines and 12 wrapped rows (layout's cap) at the 1080p 100% width.
        let atlas = gottwoapples_mp_ui::FontAtlas::default_for_platform();
        for scale in [1.0f32, 1.25, 1.333, 1.5, 2.0, 2.5] {
            // Chat box metrics from the UI layout (font 15.5 px, box 440 px, padding 12 px).
            let font_px = (15.5 * scale).round();
            let inner_w = (440.0 * scale).round() - (12.0 * scale).round() * 2.0;
            for (name, _) in COMPLETION_NAMES {
                let lines = command_help(name).unwrap();
                assert!(lines.len() <= MAX_VISIBLE_LINES, "/help {name}: {} lines", lines.len());
                let mut rows = 0;
                for line in &lines {
                    assert!(line.len() <= MAX_CHAT_BYTES, "/help {name} line too long: {line}");
                    assert_eq!(sanitize_message(line).as_deref(), Some(line.as_str()));
                    rows += atlas
                        .wrap_text(font_px, &format!("{SYSTEM_PREFIX} {line}"), inner_w)
                        .len();
                }
                assert!(rows <= 12, "/help {name} wraps to {rows} rows at x{scale}");
            }
        }

        clear();
        let now = Instant::now();
        push_command_help("kick", now);
        assert!(visible_lines(now, true)[0].contains("/kick <player> [reason]"));
        clear();
        push_command_help("/fly", now);
        assert_eq!(
            visible_lines(now, true),
            vec![format!("{SYSTEM_PREFIX} There's no /fly command. Type /help for the list.")]
        );
        clear();
    }

    #[test]
    fn help_lists_only_allowed_commands_and_player_list_marks_host_and_ops() {
        clear();
        let now = Instant::now();
        push_help_lines(now, false, false);
        let lines = visible_lines(now, true);
        let all = lines.join("\n");
        assert!(all.contains("/tp [player]"));
        assert!(!all.contains("/kick"));
        clear();
        push_help_lines(now, true, false);
        let all = visible_lines(now, true).join("\n");
        assert!(all.contains("/kick"));
        assert!(!all.contains("/deop"), "OPs can't give OP");
        clear();
        push_help_lines(now, true, true);
        let host_lines = visible_lines(now, true);
        assert_eq!(host_lines.len(), CHAT_COMMANDS.len());
        assert!(
            host_lines.len() <= MAX_VISIBLE_LINES,
            "the host's /help must fit on screen"
        );
        assert!(host_lines[0].contains("/help"));
        clear();

        let list = format_player_list(
            &[
                ("Andy".into(), false, true),
                ("Tide".into(), true, false),
                ("Lucia".into(), false, false),
            ],
            8,
        );
        assert_eq!(list, "Players (3/8): Tide (host), Andy (OP), Lucia");
    }

    fn ctx(can_admin: bool, is_host: bool) -> CompletionCtx {
        CompletionCtx {
            players: vec![
                "Tide".into(),
                "Andy".into(),
                "Alex".into(),
                "Alexa".into(),
                "Vice Driver".into(),
            ],
            local_name: "Andy".into(),
            can_admin,
            is_host,
        }
    }

    #[test]
    fn tab_completes_commands_names_and_keywords() {
        let mut tc = TabCompleter::default();
        let player = ctx(false, false);
        let admin = ctx(true, false);

        // Command names, filtered by permission.
        assert_eq!(tc.tab("/te", &player).unwrap().line, "/teleport ");
        tc.reset();
        assert_eq!(tc.tab("/k", &player), None, "players don't see /kick");
        assert_eq!(tc.tab("/k", &admin).unwrap().line, "/kick ");
        tc.reset();
        assert_eq!(tc.tab("/o", &admin), None, "only the host gets /op");
        assert_eq!(tc.tab("/o", &ctx(false, true)).unwrap().line, "/op ");
        tc.reset();

        // Player names: unique prefix, quoting names with spaces, and never yourself for players.
        assert_eq!(tc.tab("/tp Ti", &player).unwrap().line, "/tp Tide ");
        tc.reset();
        assert_eq!(
            tc.tab("/tp vi", &player).unwrap().line,
            "/tp \"Vice Driver\" "
        );
        tc.reset();
        assert_eq!(tc.tab("/tp An", &player), None);
        assert_eq!(tc.tab("/tp An", &admin).unwrap().line, "/tp Andy ");
        tc.reset();

        // @a only for host/OP; second /tp argument; keywords.
        assert_eq!(tc.tab("/tp @", &player), None);
        assert_eq!(tc.tab("/tp @", &admin).unwrap().line, "/tp @a ");
        tc.reset();
        assert_eq!(tc.tab("/tp all", &admin).unwrap().line, "/tp all ");
        tc.reset();
        assert_eq!(tc.tab("/tp *", &admin).unwrap().line, "/tp * ");
        tc.reset();
        assert_eq!(tc.tab("/tp all", &player), None, "all is host/OP only");
        tc.reset();
        assert_eq!(tc.tab("/tp Andy T", &admin).unwrap().line, "/tp Andy Tide ");
        tc.reset();
        assert_eq!(tc.tab("/time ", &admin).unwrap().line, "/time set ");
        tc.reset();
        assert_eq!(
            tc.tab("/time set ni", &admin).unwrap().line,
            "/time set night "
        );
        tc.reset();
        assert_eq!(
            tc.tab("/weather hurr", &admin).unwrap().line,
            "/weather hurricane "
        );
        tc.reset();
        assert_eq!(tc.tab("/help we", &player).unwrap().line, "/help weather ");
        tc.reset();
        assert_eq!(tc.tab("/help de", &player), None, "/deop is host only");
        tc.reset();
        let th = tc.tab("/weather thu", &admin).unwrap();
        assert_eq!(th.line, "/weather thunder", "shared start of thunder/thunderstorm");
        assert!(th.options.unwrap().contains("thunderstorm"));
        tc.reset();
        assert_eq!(
            tc.tab("hello", &admin),
            None,
            "plain chat is never completed"
        );
    }

    #[test]
    fn tab_extends_shared_prefix_lists_options_then_cycles() {
        let mut tc = TabCompleter::default();
        let player = ctx(false, false);
        // "Al" matches Alex and Alexa: the first Tab extends to the shared "Alex" and lists both.
        let first = tc.tab("/tp Al", &player).unwrap();
        assert_eq!(first.line, "/tp Alex");
        assert_eq!(first.options.as_deref(), Some("Alex, Alexa"));
        // Repeated Tab cycles through the options.
        assert_eq!(tc.tab("/tp Alex", &player).unwrap().line, "/tp Alexa");
        assert_eq!(tc.tab("/tp Alexa", &player).unwrap().line, "/tp Alex");
        // Editing the text starts over.
        let fresh = tc.tab("/tp Alexa", &player).unwrap();
        assert_eq!(fresh.line, "/tp Alexa ");

        // No shared extension possible: cycle starts on the first option straight away.
        let mut tc = TabCompleter::default();
        let r = tc.tab("/", &player).unwrap();
        assert_eq!(r.line, "/help");
        assert!(r.options.unwrap().contains("/list"));
        assert_eq!(tc.tab("/help", &player).unwrap().line, "/list");
    }

    #[test]
    fn history_walks_older_and_newer_and_restores_the_draft() {
        let mut h = ChatHistory::default();
        assert_eq!(h.older(""), None, "nothing sent yet");
        h.record("/tp Andy");
        h.record("hello");
        h.record("hello"); // repeat of the last line is kept once
        h.record("   ");
        h.record("/time set night");

        assert_eq!(h.newer(), None, "Down does nothing until Up was pressed");
        assert_eq!(h.older("/we").as_deref(), Some("/time set night"));
        assert_eq!(h.older("").as_deref(), Some("hello"));
        assert_eq!(h.older("").as_deref(), Some("/tp Andy"));
        assert_eq!(h.older(""), None, "stops at the oldest");
        assert_eq!(h.newer().as_deref(), Some("hello"));
        assert_eq!(h.newer().as_deref(), Some("/time set night"));
        assert_eq!(h.newer().as_deref(), Some("/we"), "back to what was being typed");
        assert_eq!(h.newer(), None);

        // Sending ends browsing; the next Up starts from the newest line again.
        h.older("");
        h.record("/list");
        assert_eq!(h.older("").as_deref(), Some("/list"));

        let mut big = ChatHistory::default();
        for i in 0..(MAX_HISTORY + 5) {
            big.record(&format!("msg {i}"));
        }
        let mut oldest = None;
        while let Some(l) = big.older("") {
            oldest = Some(l);
        }
        assert_eq!(oldest.as_deref(), Some("msg 5"), "only the last {MAX_HISTORY} are kept");
    }
}
