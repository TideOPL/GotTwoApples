// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-dependency external language pack loader (`<GotTwoApples>/languages/*.json`).
//!
//! Built-in English (`"en"`) short-circuits on a single relaxed `AtomicBool` load
//! (`0.00 ms` overhead, zero locks, zero heap allocations). Any installed JSON language
//! pack under `<GotTwoApples>/languages/*.json` can be switched live without restarting.
//!
//! Expected JSON format:
//! ```json
//! {
//!   "code": "pt-BR",
//!   "name": "Português (BR)",
//!   "strings": {
//!     "Main Menu": "Menu Principal",
//!     "Player Options": "Opções do Jogador"
//!   }
//! }
//! ```

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

/// Lock-free fast-path gate: when `true` (default `"en"`), `tr()` returns `Cow::Borrowed(key)`
/// without acquiring any lock or performing any hash lookup (`0.00 ms`).
static IS_ENGLISH: AtomicBool = AtomicBool::new(true);

#[derive(Clone, Debug)]
struct LanguagePack {
    code: String,
    name: String,
    strings: HashMap<String, String>,
    strings_ci: HashMap<String, String>,
}

#[derive(Debug)]
struct I18nState {
    active_code: String,
    active_idx: Option<usize>,
    packs: Vec<LanguagePack>,
}

impl Default for I18nState {
    fn default() -> Self {
        Self {
            active_code: "en".to_owned(),
            active_idx: None,
            packs: Vec::new(),
        }
    }
}

static STATE: OnceLock<RwLock<I18nState>> = OnceLock::new();

fn state_lock() -> &'static RwLock<I18nState> {
    STATE.get_or_init(|| RwLock::new(I18nState::default()))
}

/// Scans `<stuff_dir>/languages/*.json` and activates `active_code` (falling back to `"en"`).
pub fn init_languages(stuff_dir: &Path, active_code: &str) {
    let packs = scan_language_dir(&stuff_dir.join("languages"));
    let requested = active_code.trim();
    {
        let mut st = state_lock().write().unwrap_or_else(|e| e.into_inner());
        st.packs = packs;
        if requested.is_empty()
            || requested.eq_ignore_ascii_case("en")
            || requested.eq_ignore_ascii_case("english")
        {
            st.active_code = "en".to_owned();
            st.active_idx = None;
            IS_ENGLISH.store(true, Ordering::Release);
        } else if let Some(idx) = st
            .packs
            .iter()
            .position(|p| p.code.eq_ignore_ascii_case(requested))
        {
            st.active_code = st.packs[idx].code.clone();
            st.active_idx = Some(idx);
            IS_ENGLISH.store(false, Ordering::Release);
        } else {
            st.active_code = "en".to_owned();
            st.active_idx = None;
            IS_ENGLISH.store(true, Ordering::Release);
        }
    }
}

/// Re-scans `<stuff_dir>/languages/*.json` while preserving the active language code if still present.
/// Returns the number of loaded external language packs.
pub fn reload_languages(stuff_dir: &Path) -> usize {
    let prev = active_language();
    init_languages(stuff_dir, &prev);
    let st = state_lock().read().unwrap_or_else(|e| e.into_inner());
    st.packs.len()
}

/// Switches the active UI language (`"en"` = built-in English, `0.00 ms` atomic bypass).
/// Returns `true` if the language was found and activated, `false` otherwise.
pub fn set_language(code: &str) -> bool {
    let trimmed = code.trim();
    let mut st = state_lock().write().unwrap_or_else(|e| e.into_inner());
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("en")
        || trimmed.eq_ignore_ascii_case("english")
    {
        st.active_code = "en".to_owned();
        st.active_idx = None;
        IS_ENGLISH.store(true, Ordering::Release);
        return true;
    }
    if let Some(idx) = st
        .packs
        .iter()
        .position(|p| p.code.eq_ignore_ascii_case(trimmed))
    {
        st.active_code = st.packs[idx].code.clone();
        st.active_idx = Some(idx);
        IS_ENGLISH.store(false, Ordering::Release);
        return true;
    }
    false
}

/// Returns `true` when the built-in English `0.00 ms` fast path is active.
#[inline]
pub fn is_english() -> bool {
    IS_ENGLISH.load(Ordering::Relaxed)
}

/// Returns the active language code (e.g. `"en"`, `"pt-BR"`, `"fr-FR"`, `"es-ES"`).
pub fn active_language() -> String {
    if IS_ENGLISH.load(Ordering::Relaxed) {
        return "en".to_owned();
    }
    let st = state_lock().read().unwrap_or_else(|e| e.into_inner());
    st.active_code.clone()
}

/// Returns the display name of the active language (e.g. `"English"`, `"Português (BR)"`).
pub fn active_language_name() -> String {
    if IS_ENGLISH.load(Ordering::Relaxed) {
        return "English".to_owned();
    }
    let st = state_lock().read().unwrap_or_else(|e| e.into_inner());
    st.active_idx
        .and_then(|i| st.packs.get(i))
        .map_or_else(|| "English".to_owned(), |p| p.name.clone())
}

/// Returns all available languages as `(code, display_name)` pairs with built-in
/// `("en", "English")` always first, followed by loaded external packs sorted by code.
pub fn available_languages() -> Vec<(String, String)> {
    let st = state_lock().read().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::with_capacity(1 + st.packs.len());
    out.push(("en".to_owned(), "English".to_owned()));
    for p in &st.packs {
        out.push((p.code.clone(), p.name.clone()));
    }
    out
}

/// Translates a UI string key using the active language pack.
///
/// When English (`"en"`) is active, returns `Cow::Borrowed(key)` immediately via a single
/// relaxed `AtomicBool` load (`0.00 ms` overhead).
#[inline]
pub fn tr(key: &str) -> Cow<'_, str> {
    if IS_ENGLISH.load(Ordering::Relaxed) || key.is_empty() {
        return Cow::Borrowed(key);
    }
    tr_slow(key)
}

fn is_all_caps_phrase(s: &str) -> bool {
    let mut letters = 0usize;
    for ch in s.chars() {
        if ch.is_alphabetic() {
            if !ch.is_uppercase() {
                return false;
            }
            letters += 1;
        }
    }
    letters >= 2
}

fn lookup_in_pack(pack: &LanguagePack, key: &str) -> Option<String> {
    if let Some(exact) = pack.strings.get(key) {
        return Some(exact.clone());
    }
    let lower = key.to_lowercase();
    if let Some(ci) = pack.strings_ci.get(&lower) {
        return Some(if is_all_caps_phrase(key) {
            ci.to_uppercase()
        } else {
            ci.clone()
        });
    }
    None
}

fn tr_slow(key: &str) -> Cow<'_, str> {
    let st = state_lock().read().unwrap_or_else(|e| e.into_inner());
    let Some(pack) = st.active_idx.and_then(|i| st.packs.get(i)) else {
        return Cow::Borrowed(key);
    };

    // 1. Direct exact or case-insensitive lookup.
    if let Some(hit) = lookup_in_pack(pack, key) {
        return Cow::Owned(hit);
    }

    // 2. Classic section breaks formatted as `"--- Section Title ---"`.
    let trimmed = key.trim();
    if trimmed.starts_with('-') && trimmed.ends_with('-') {
        let inner = trimmed.trim_matches('-').trim();
        if !inner.is_empty()
            && let Some(hit) = lookup_in_pack(pack, inner)
        {
            return Cow::Owned(format!("--- {hit} ---"));
        }
    }

    // 3. Dynamic parenthesized counter suffixes, e.g. `"Saved Outfits (3)"` or `"Vehicles (327)"`.
    if key.ends_with(')')
        && let Some(idx) = key.rfind(" (")
    {
        let prefix = &key[..idx];
        let suffix = &key[idx..];
        let first_inner = suffix.as_bytes().get(2).copied().unwrap_or(0);
        if !prefix.is_empty()
            && (first_inner.is_ascii_digit() || first_inner == b'#' || first_inner == b'+')
            && let Some(hit) = lookup_in_pack(pack, prefix)
        {
            return Cow::Owned(format!("{hit}{suffix}"));
        }
    }

    Cow::Borrowed(key)
}

fn scan_language_dir(dir: &Path) -> Vec<LanguagePack> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut packs: Vec<LanguagePack> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_json = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"));
        if !is_json {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(pack) = parse_language_pack(&raw, stem) {
            // Keep built-in "en" reserved for the zero-overhead fast path and dedupe by code.
            if pack.code.eq_ignore_ascii_case("en")
                || pack.code.eq_ignore_ascii_case("english")
            {
                continue;
            }
            if let Some(existing) = packs
                .iter_mut()
                .find(|p| p.code.eq_ignore_ascii_case(&pack.code))
            {
                *existing = pack;
            } else {
                packs.push(pack);
            }
        }
    }
    packs.sort_by(|a, b| a.code.to_ascii_lowercase().cmp(&b.code.to_ascii_lowercase()));
    packs
}

// ============================================================================
// Self-contained zero-dependency UTF-8 JSON parser for language packs
// ============================================================================

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        // Strip optional UTF-8 BOM (Windows PowerShell `Set-Content -Encoding UTF8` writes it).
        let clean = src.strip_prefix('\u{FEFF}').unwrap_or(src);
        Self {
            bytes: clean.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn consume(&mut self, expected: u8) -> bool {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        if self.pos + 4 > self.bytes.len() {
            return None;
        }
        let mut val = 0u16;
        for i in 0..4 {
            let b = self.bytes[self.pos + i];
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return None,
            };
            val = (val << 4) | d;
        }
        self.pos += 4;
        Some(val)
    }

    fn parse_string(&mut self) -> Option<String> {
        if !self.consume(b'"') {
            return None;
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Some(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let u1 = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&u1) {
                            if self.bytes.get(self.pos) == Some(&b'\\')
                                && self.bytes.get(self.pos + 1) == Some(&b'u')
                            {
                                self.pos += 2;
                                let u2 = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&u2) {
                                    let cp = 0x10000
                                        + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                                    if let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                    }
                                }
                            }
                        } else if let Some(ch) = char::from_u32(u1 as u32) {
                            out.push(ch);
                        }
                    }
                    _ => return None,
                }
            } else {
                // Copy a contiguous run of raw UTF-8 bytes directly (valid UTF-8 since `bytes` came from `&str`).
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && self.bytes[self.pos] != b'"'
                    && self.bytes[self.pos] != b'\\'
                {
                    self.pos += 1;
                }
                let slice = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
                out.push_str(slice);
            }
        }
        None
    }

    fn skip_value(&mut self) -> Option<()> {
        match self.peek()? {
            b'"' => {
                let _ = self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    let _ = self.parse_string()?;
                    if !self.consume(b':') {
                        return None;
                    }
                    self.skip_value()?;
                    if self.consume(b',') {
                        continue;
                    }
                    if self.consume(b'}') {
                        return Some(());
                    }
                    return None;
                }
            }
            b'[' => {
                self.pos += 1;
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.skip_value()?;
                    if self.consume(b',') {
                        continue;
                    }
                    if self.consume(b']') {
                        return Some(());
                    }
                    return None;
                }
            }
            b't' => {
                if self.bytes[self.pos..].starts_with(b"true") {
                    self.pos += 4;
                    Some(())
                } else {
                    None
                }
            }
            b'f' => {
                if self.bytes[self.pos..].starts_with(b"false") {
                    self.pos += 5;
                    Some(())
                } else {
                    None
                }
            }
            b'n' => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Some(())
                } else {
                    None
                }
            }
            b'-' | b'0'..=b'9' => {
                while self.pos < self.bytes.len() {
                    match self.bytes[self.pos] {
                        b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9' => self.pos += 1,
                        _ => break,
                    }
                }
                Some(())
            }
            _ => None,
        }
    }

    fn parse_string_map(&mut self) -> Option<HashMap<String, String>> {
        if !self.consume(b'{') {
            return None;
        }
        let mut map = HashMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(map);
        }
        loop {
            let k = self.parse_string()?;
            if !self.consume(b':') {
                return None;
            }
            if self.peek() == Some(b'"') {
                let v = self.parse_string()?;
                if !k.is_empty() && !v.is_empty() {
                    map.insert(k, v);
                }
            } else {
                self.skip_value()?;
            }
            if self.consume(b',') {
                // Allow trailing comma gracefully before closing brace.
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Some(map);
                }
                continue;
            }
            if self.consume(b'}') {
                return Some(map);
            }
            return None;
        }
    }
}

fn parse_language_pack(src: &str, fallback_code: &str) -> Option<LanguagePack> {
    let mut p = JsonParser::new(src);
    if !p.consume(b'{') {
        return None;
    }
    let mut code = String::new();
    let mut name = String::new();
    let mut strings: HashMap<String, String> = HashMap::new();

    if p.peek() != Some(b'}') {
        loop {
            let key = p.parse_string()?;
            if !p.consume(b':') {
                return None;
            }
            match key.as_str() {
                "code" if p.peek() == Some(b'"') => {
                    code = p.parse_string()?.trim().to_owned();
                }
                "name" if p.peek() == Some(b'"') => {
                    name = p.parse_string()?.trim().to_owned();
                }
                "strings" if p.peek() == Some(b'{') => {
                    strings = p.parse_string_map()?;
                }
                _ => {
                    p.skip_value()?;
                }
            }
            if p.consume(b',') {
                if p.peek() == Some(b'}') {
                    break;
                }
                continue;
            }
            if p.consume(b'}') {
                break;
            }
            return None;
        }
    }

    if code.is_empty() {
        code = fallback_code.trim().to_owned();
    }
    if code.is_empty() {
        return None;
    }
    if name.is_empty() {
        name = code.clone();
    }

    let mut strings_ci = HashMap::with_capacity(strings.len());
    for (k, v) in &strings {
        strings_ci.entry(k.to_lowercase()).or_insert_with(|| v.clone());
    }

    Some(LanguagePack {
        code,
        name,
        strings,
        strings_ci,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TEST_GUARD: Mutex<()> = Mutex::new(());

    fn make_temp_stuff(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "menyoo_i18n_test_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("languages")).unwrap();
        dir
    }

    #[test]
    fn english_bypass_and_multilang_packs_roundtrip() {
        let _lock = TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let root = make_temp_stuff("roundtrip");
        let lang_dir = root.join("languages");

        // Write PT-BR with UTF-8 BOM + accents, FR-FR with \uXXXX escapes, ES-ES standard UTF-8,
        // plus a corrupt JSON file to prove graceful resilience.
        std::fs::write(
            lang_dir.join("pt-BR.json"),
            "\u{FEFF}{\n  \"code\": \"pt-BR\",\n  \"name\": \"Português (BR)\",\n  \"version\": 1,\n  \"strings\": {\n    \"Main Menu\": \"Menu Principal\",\n    \"Player Options\": \"Opções do Jogador\",\n    \"Core Features\": \"Recursos Principais\",\n    \"Saved Outfits\": \"Trajes Salvos\",\n    \"Select\": \"Selecionar\",\n    \"Back\": \"Voltar\"\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(
            lang_dir.join("fr-FR.json"),
            "{\n  \"code\": \"fr-FR\",\n  \"name\": \"Fran\\u00e7ais\",\n  \"strings\": {\n    \"Main Menu\": \"Menu Principal\",\n    \"Player Options\": \"Options du Joueur\",\n    \"Back\": \"Retour\"\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(
            lang_dir.join("es-ES.json"),
            "{\n  \"code\": \"es-ES\",\n  \"name\": \"Español\",\n  \"strings\": {\n    \"Main Menu\": \"Menú Principal\",\n    \"Player Options\": \"Opciones del Jugador\",\n    \"Back\": \"Volver\"\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(lang_dir.join("broken.json"), "{ invalid json !!!").unwrap();

        // 1. Default English: 0.00ms atomic bypass returns Cow::Borrowed!
        init_languages(&root, "en");
        assert!(is_english());
        assert_eq!(active_language(), "en");
        assert_eq!(active_language_name(), "English");
        assert!(matches!(tr("Player Options"), Cow::Borrowed("Player Options")));

        let avail = available_languages();
        assert_eq!(avail.len(), 4);
        assert_eq!(avail[0], ("en".to_owned(), "English".to_owned()));
        assert_eq!(avail[1], ("es-ES".to_owned(), "Español".to_owned()));
        assert_eq!(avail[2], ("fr-FR".to_owned(), "Français".to_owned()));
        assert_eq!(avail[3], ("pt-BR".to_owned(), "Português (BR)".to_owned()));

        // 2. Switch to PT-BR (case-insensitive code match) & verify exact, ALL-CAPS, breaks, counts, fallback.
        assert!(set_language("pt-br"));
        assert!(!is_english());
        assert_eq!(active_language(), "pt-BR");
        assert_eq!(active_language_name(), "Português (BR)");
        assert_eq!(tr("Player Options").as_ref(), "Opções do Jogador");
        assert_eq!(tr("PLAYER OPTIONS").as_ref(), "OPÇÕES DO JOGADOR");
        assert_eq!(tr("--- Core Features ---").as_ref(), "--- Recursos Principais ---");
        assert_eq!(tr("Saved Outfits (3)").as_ref(), "Trajes Salvos (3)");
        assert_eq!(tr("Select").as_ref(), "Selecionar");
        assert!(matches!(tr("Untranslated Model XYZ"), Cow::Borrowed("Untranslated Model XYZ")));

        // 3. Switch to FR-FR & ES-ES.
        assert!(set_language("fr-FR"));
        assert_eq!(tr("Player Options").as_ref(), "Options du Joueur");
        assert_eq!(tr("Back").as_ref(), "Retour");

        assert!(set_language("es-ES"));
        assert_eq!(tr("Main Menu").as_ref(), "Menú Principal");
        assert_eq!(tr("Player Options").as_ref(), "Opciones del Jugador");

        // 4. Unknown language rejected cleanly without altering active pack.
        assert!(!set_language("zz-ZZ"));
        assert_eq!(active_language(), "es-ES");

        // 5. Switch back to English -> 0.00ms bypass restored!
        assert!(set_language("en"));
        assert!(is_english());
        assert!(matches!(tr("Main Menu"), Cow::Borrowed("Main Menu")));

        let _ = std::fs::remove_dir_all(&root);
    }
}
