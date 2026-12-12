// SPDX-License-Identifier: GPL-3.0-or-later
//! 512 KiB `R8_UNORM` glyph atlas (`1024 × 512`, five size tiers) with `2×2` solid-white texel,
//! 14 / 18 / 24 / 32 / 44 px tiers, advance/kerning tables, and text measurement.
//!
//! On Windows, [`FontAtlas::bake_segoe_ui`] bakes real antialiased `Segoe UI`
//! glyphs once at init via Win32 GDI (`GetGlyphOutlineW` + `GetKerningPairsW`).
//! [`FontAtlas::builtin`] provides a deterministic pure-Rust fallback used on
//! non-Windows hosts and GPU-less unit tests.

use std::collections::HashMap;

use crate::quad::{ATLAS_BYTE_SIZE, ATLAS_HEIGHT, ATLAS_WIDTH, pack_uv_norm};

/// Small tier nominal pixel height (1080p HUD & menu items).
pub const FONT_SIZE_SMALL_PX: f32 = 14.0;
/// Large tier nominal pixel height (1080p headers).
pub const FONT_SIZE_LARGE_PX: f32 = 18.0;
/// Extra tiers baked so 1440p, 4K and enlarged UI text is drawn near its real size instead
/// of being stretched from 18 px.
pub const FONT_SIZE_XLARGE_PX: f32 = 24.0;
pub const FONT_SIZE_XXLARGE_PX: f32 = 32.0;
pub const FONT_SIZE_HUGE_PX: f32 = 44.0;

/// Number of baked size tiers.
pub const FONT_TIER_COUNT: usize = 5;

/// Upper `target_px` bound for each tier but the last (geometric midpoints between tiers, with
/// the original 16 px Small/Large split kept so 1080p text is unchanged).
const TIER_UPPER_PX: [f32; FONT_TIER_COUNT - 1] = [16.0, 20.8, 27.7, 37.5];

/// Common Latin-1 and typographic characters (beyond ASCII `0x20..=0x7E`) baked into the atlas.
/// Includes middle dot `·` (`U+00B7`) and em-dash `—` (`U+2014`) for `— ms · 1/8 · Host: Tide`.
pub const COMMON_LATIN1: &[char] = &[
    '·', '—', '¡', '£', '¥', '§', '©', '«', '®', '°', '±', '»', '¿', 'À', 'Á', 'Â', 'Ä', 'Å',
    'Æ', 'Ç', 'È', 'É', 'Ê', 'Ë', 'Ì', 'Í', 'Î', 'Ï', 'Ñ', 'Ò', 'Ó', 'Ô', 'Ö', 'Ø', 'Ù', 'Ú',
    'Û', 'Ü', 'ß', 'à', 'á', 'â', 'ä', 'å', 'æ', 'ç', 'è', 'é', 'ê', 'ë', 'ì', 'í', 'î', 'ï',
    'ñ', 'ò', 'ó', 'ô', 'ö', 'ø', 'ù', 'ú', 'û', 'ü', 'ÿ',
];

/// Returns the canonical glyph charset: printable ASCII `0x20..=0x7E` + [`COMMON_LATIN1`].
pub fn canonical_charset() -> Vec<char> {
    let mut chars = Vec::with_capacity(95 + COMMON_LATIN1.len());
    for code in 0x20u8..=0x7Eu8 {
        chars.push(code as char);
    }
    chars.extend_from_slice(COMMON_LATIN1);
    chars
}

/// Baked font size tier inside the shared glyph atlas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontTier {
    /// ~14 px em height.
    Small = 0,
    /// ~18 px em height.
    Large = 1,
    /// ~24 px em height (1440p body text).
    XLarge = 2,
    /// ~32 px em height (4K body text).
    XXLarge = 3,
    /// ~44 px em height (4K headers, enlarged UI).
    Huge = 4,
}

impl FontTier {
    /// Every tier, smallest first.
    pub const ALL: [FontTier; FONT_TIER_COUNT] =
        [Self::Small, Self::Large, Self::XLarge, Self::XXLarge, Self::Huge];

    #[inline]
    pub const fn nominal_px(self) -> f32 {
        match self {
            Self::Small => FONT_SIZE_SMALL_PX,
            Self::Large => FONT_SIZE_LARGE_PX,
            Self::XLarge => FONT_SIZE_XLARGE_PX,
            Self::XXLarge => FONT_SIZE_XXLARGE_PX,
            Self::Huge => FONT_SIZE_HUGE_PX,
        }
    }

    /// The tier whose baked size is closest to `px`.
    pub fn for_px(px: f32) -> Self {
        let i = TIER_UPPER_PX.iter().take_while(|&&upper| px > upper).count();
        Self::ALL[i]
    }

    /// Tiers to try when a glyph is missing from `self`: `self` first, then the nearest sizes
    /// (a larger one before a smaller one at the same distance).
    fn fallback_order(self) -> [FontTier; FONT_TIER_COUNT] {
        let p = self.index() as isize;
        let mut order = Self::ALL;
        order.sort_unstable_by_key(|t| ((t.index() as isize - p).abs(), std::cmp::Reverse(t.index())));
        order
    }

    /// Packing priority (lower is placed first): Small and the Large ASCII set are guaranteed;
    /// the bigger tiers and their Latin-1 extras fill the remaining room.
    fn bake_priority(self, ch: char) -> u8 {
        let core = ch.is_ascii() || ch == '·' || ch == '—';
        match self {
            Self::Small => 0,
            Self::Large if core => 0,
            Self::Large => 1,
            _ if core => 1,
            _ => 2,
        }
    }

    /// Fallback vertical metrics (the built-in font; GDI replaces them with real ones).
    fn default_metrics(self) -> TierMetrics {
        let n = self.nominal_px();
        let (ascent, descent, line_height) = match self {
            Self::Small => (11.0, 3.0, 16.0),
            Self::Large => (14.0, 4.0, 21.0),
            _ => ((n * 0.78).round(), (n * 0.22).round(), (n * 1.16).round()),
        };
        TierMetrics {
            nominal_px: n,
            ascent,
            descent,
            line_height,
        }
    }

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Metrics and atlas placement for a single baked glyph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphMetrics {
    /// Pixel position in the atlas (0 if empty bitmap such as space).
    pub atlas_x: u16,
    pub atlas_y: u16,
    /// Tight bitmap width/height in atlas texels (excluding 1 px transparent gutter).
    pub width: u16,
    pub height: u16,
    /// Horizontal bearing from pen x to bitmap left edge (pixels at tier nominal size).
    pub bearing_x: f32,
    /// Vertical offset from line top (baseline - ascent) to bitmap top edge.
    pub offset_y: f32,
    /// Horizontal cursor advance in pixels at tier nominal size.
    pub advance: f32,
}

impl GlyphMetrics {
    /// Packed `uv_min` for the glyph quad (`[u0, v0]` in `0..=65535`).
    #[inline]
    pub fn uv_min(&self, atlas_w: u32, atlas_h: u32) -> [u16; 2] {
        [
            pack_uv_norm(f32::from(self.atlas_x) / atlas_w as f32),
            pack_uv_norm(f32::from(self.atlas_y) / atlas_h as f32),
        ]
    }

    /// Packed `uv_max` expanded by `extra_texels` on +x/+y (1 texel for shader drop-shadow).
    #[inline]
    pub fn uv_max_padded(&self, atlas_w: u32, atlas_h: u32, extra_texels: f32) -> [u16; 2] {
        [
            pack_uv_norm((f32::from(self.atlas_x + self.width) + extra_texels) / atlas_w as f32),
            pack_uv_norm((f32::from(self.atlas_y + self.height) + extra_texels) / atlas_h as f32),
        ]
    }
}

/// Resolved glyph with scale factor to draw at an arbitrary requested pixel size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedGlyph {
    pub metrics: GlyphMetrics,
    /// Scale multiplier from `metrics` pixels to target screen pixels.
    pub scale: f32,
}

/// Vertical metrics for one baked tier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TierMetrics {
    pub nominal_px: f32,
    pub ascent: f32,
    pub descent: f32,
    pub line_height: f32,
}

/// Measured bounding box of a single-line string.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextExtent {
    pub width: f32,
    pub height: f32,
    pub ascent: f32,
    pub line_height: f32,
}

/// Single-texture `R8_UNORM` glyph atlas (see [`crate::quad::ATLAS_WIDTH`]) + metrics &
/// kerning tables for every [`FontTier`].
#[derive(Clone, Debug)]
pub struct FontAtlas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    white_uv: [u16; 2],
    tiers: [TierMetrics; FONT_TIER_COUNT],
    glyphs: [HashMap<char, GlyphMetrics>; FONT_TIER_COUNT],
    kerning: [HashMap<(char, char), f32>; FONT_TIER_COUNT],
}

impl FontAtlas {
    /// Returns the best atlas for the current platform: real GDI-baked `Segoe UI` on Windows
    /// (falling back to [`Self::builtin`] if GDI is unavailable), and [`Self::builtin`] elsewhere.
    pub fn default_for_platform() -> Self {
        #[cfg(windows)]
        {
            if let Some(atlas) = Self::bake_segoe_ui() {
                return atlas;
            }
        }
        Self::builtin()
    }

    /// Raw `R8_UNORM` atlas bytes (`width * height`).
    #[inline]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Normalized `[u, v]` pointing at the exact center `(1.0, 1.0)` of the `2×2` solid-white
    /// texel block at `(0, 0)..(2, 2)`, guaranteeing `1.0` coverage under linear filtering.
    #[inline]
    pub fn white_uv(&self) -> [u16; 2] {
        self.white_uv
    }

    #[inline]
    pub fn tier_metrics(&self, tier: FontTier) -> TierMetrics {
        self.tiers[tier.index()]
    }

    /// Direct lookup of a glyph baked in `tier`.
    #[inline]
    pub fn glyph_in_tier(&self, tier: FontTier, ch: char) -> Option<&GlyphMetrics> {
        self.glyphs[tier.index()].get(&ch)
    }

    /// Number of glyphs baked into `tier`.
    pub fn glyph_count(&self, tier: FontTier) -> usize {
        self.glyphs[tier.index()].len()
    }

    /// Selects the closest baked tier and relative scale factor for `target_px`.
    #[inline]
    pub fn choose_tier(&self, target_px: f32) -> (FontTier, f32) {
        let px = target_px.max(6.0);
        let tier = FontTier::for_px(px);
        (tier, px / self.tiers[tier.index()].nominal_px)
    }

    /// Resolves `ch` for `target_px`, falling back to the nearest other tier or `'?'` if absent.
    pub fn resolve_glyph(&self, target_px: f32, ch: char) -> Option<ResolvedGlyph> {
        let (primary, _) = self.choose_tier(target_px);
        let px = target_px.max(6.0);
        for tier in primary.fallback_order() {
            if let Some(&m) = self.glyphs[tier.index()].get(&ch) {
                return Some(ResolvedGlyph {
                    metrics: m,
                    scale: px / self.tiers[tier.index()].nominal_px,
                });
            }
        }
        if ch != '?' {
            return self.resolve_glyph(target_px, '?');
        }
        None
    }

    /// Kerning adjustment (in pixels at `target_px`) between `left` and `right`.
    pub fn kerning(&self, target_px: f32, left: char, right: char) -> f32 {
        let (primary, _) = self.choose_tier(target_px);
        let px = target_px.max(6.0);
        for tier in primary.fallback_order() {
            if let Some(&k) = self.kerning[tier.index()].get(&(left, right)) {
                return k * px / self.tiers[tier.index()].nominal_px;
            }
        }
        0.0
    }

    /// Measures a single-line string at `target_px` (including kerning).
    pub fn measure_text(&self, target_px: f32, text: &str) -> TextExtent {
        let (tier, scale) = self.choose_tier(target_px);
        let tm = self.tiers[tier.index()];
        let mut width = 0.0f32;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if let Some(p) = prev {
                width += self.kerning(target_px, p, ch);
            }
            if let Some(g) = self.resolve_glyph(target_px, ch) {
                width += g.metrics.advance * g.scale;
            }
            prev = Some(ch);
        }
        TextExtent {
            width: width.max(0.0),
            height: tm.line_height * scale,
            ascent: tm.ascent * scale,
            line_height: tm.line_height * scale,
        }
    }

    /// Word-wraps `text` into lines that fit within `max_width_px`.
    pub fn wrap_text(&self, target_px: f32, text: &str, max_width_px: f32) -> Vec<String> {
        if text.is_empty() {
            return Vec::new();
        }
        let limit = max_width_px.max(16.0);
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            if paragraph.is_empty() {
                lines.push(String::new());
                continue;
            }
            let mut current = String::new();
            for word in paragraph.split_whitespace() {
                if current.is_empty() {
                    if self.measure_text(target_px, word).width <= limit {
                        current.push_str(word);
                    } else {
                        // Hard-break an overlong token (e.g., long URL/address).
                        for ch in word.chars() {
                            let mut cand = current.clone();
                            cand.push(ch);
                            if !current.is_empty()
                                && self.measure_text(target_px, &cand).width > limit
                            {
                                lines.push(std::mem::take(&mut current));
                            }
                            current.push(ch);
                        }
                    }
                } else {
                    let mut cand = current.clone();
                    cand.push(' ');
                    cand.push_str(word);
                    if self.measure_text(target_px, &cand).width <= limit {
                        current = cand;
                    } else {
                        lines.push(std::mem::take(&mut current));
                        if self.measure_text(target_px, word).width <= limit {
                            current.push_str(word);
                        } else {
                            for ch in word.chars() {
                                let mut c2 = current.clone();
                                c2.push(ch);
                                if !current.is_empty()
                                    && self.measure_text(target_px, &c2).width > limit
                                {
                                    lines.push(std::mem::take(&mut current));
                                }
                                current.push(ch);
                            }
                        }
                    }
                }
            }
            if !current.is_empty() {
                lines.push(current);
            }
        }
        lines
    }

    /// Truncates `text` with `"..."` if its measured width exceeds `max_width_px`.
    pub fn truncate_to_width(&self, target_px: f32, text: &str, max_width_px: f32) -> String {
        if self.measure_text(target_px, text).width <= max_width_px {
            return text.to_string();
        }
        let ellipsis = "...";
        let ell_w = self.measure_text(target_px, ellipsis).width;
        if ell_w >= max_width_px {
            return String::new();
        }
        let mut out = String::new();
        for ch in text.chars() {
            let mut cand = out.clone();
            cand.push(ch);
            if self.measure_text(target_px, &cand).width + ell_w > max_width_px {
                break;
            }
            out.push(ch);
        }
        out.push_str(ellipsis);
        out
    }

    /// Deterministic pure-Rust bitmap font atlas with every [`FontTier`],
    /// `2×2` white texel at `(0, 0)`, ASCII + `·` + common Latin-1, and kerning pairs.
    pub fn builtin() -> Self {
        let chars = canonical_charset();
        let mut raw_glyphs = Vec::with_capacity(chars.len() * FONT_TIER_COUNT);
        let mut kerning: [HashMap<(char, char), f32>; FONT_TIER_COUNT] =
            std::array::from_fn(|_| HashMap::new());

        for tier in FontTier::ALL {
            for &ch in &chars {
                raw_glyphs.push(rasterize_builtin_glyph(tier, ch, tier.bake_priority(ch)));
            }
            let k = tier.nominal_px() / FONT_SIZE_SMALL_PX;
            for (l, r, k14) in BUILTIN_KERNING {
                kerning[tier.index()].insert((*l, *r), *k14 * k);
            }
        }

        pack_atlas(
            ATLAS_WIDTH,
            ATLAS_HEIGHT,
            FontTier::ALL.map(FontTier::default_metrics),
            raw_glyphs,
            kerning,
        )
    }

    /// Bakes real antialiased `Segoe UI` glyphs at every [`FontTier`] size ONCE via Win32 GDI
    /// into an `R8_UNORM` atlas with a `2×2` white texel at `(0, 0)` and TrueType kerning pairs.
    #[cfg(windows)]
    pub fn bake_segoe_ui() -> Option<Self> {
        gdi_bake::bake_font_family("Segoe UI")
    }
}

/// Intermediate rasterized glyph ready for atlas shelf packing.
struct RawGlyph {
    tier: FontTier,
    ch: char,
    priority: u8,
    width: u16,
    height: u16,
    bearing_x: f32,
    offset_y: f32,
    advance: f32,
    bitmap: Vec<u8>,
}

/// Packs rasterized glyphs into a single `atlas_w × atlas_h` `R8_UNORM` buffer with a
/// `2×2` opaque `0xFF` white block at `(0, 0)..(2, 2)` and 1 px transparent gutters.
fn pack_atlas(
    atlas_w: u32,
    atlas_h: u32,
    tiers: [TierMetrics; FONT_TIER_COUNT],
    mut items: Vec<RawGlyph>,
    kerning: [HashMap<(char, char), f32>; FONT_TIER_COUNT],
) -> FontAtlas {
    let mut pixels = vec![0u8; (atlas_w as usize) * (atlas_h as usize)];
    // 2×2 solid white block at (0, 0) for flat rectangles.
    for y in 0..2usize {
        for x in 0..2usize {
            pixels[y * (atlas_w as usize) + x] = 0xFF;
        }
    }
    let white_uv = [
        pack_uv_norm(1.0 / atlas_w as f32),
        pack_uv_norm(1.0 / atlas_h as f32),
    ];

    // Sort by priority ascending, then height descending (optimal shelf packing density),
    // then width descending and char for determinism.
    items.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| a.tier.index().cmp(&b.tier.index()))
            .then_with(|| a.ch.cmp(&b.ch))
    });

    let mut glyphs: [HashMap<char, GlyphMetrics>; FONT_TIER_COUNT] =
        std::array::from_fn(|_| HashMap::new());

    // Shelf packer: track open shelves `(y, height, cursor_x)` so shorter glyphs reuse
    // remaining horizontal room on earlier shelves before opening new rows.
    struct Shelf {
        y: u32,
        height: u32,
        cursor_x: u32,
    }
    let mut shelves: Vec<Shelf> = Vec::new();
    // Reserve top-left 3×3 (2×2 white texel + 1 px gutter) on the first shelf by starting x=3 at y=1.
    let mut next_y: u32 = 1;

    for g in items {
        if g.width == 0 || g.height == 0 {
            glyphs[g.tier.index()].insert(
                g.ch,
                GlyphMetrics {
                    atlas_x: 0,
                    atlas_y: 0,
                    width: 0,
                    height: 0,
                    bearing_x: g.bearing_x,
                    offset_y: g.offset_y,
                    advance: g.advance,
                },
            );
            continue;
        }

        let gw = u32::from(g.width);
        let gh = u32::from(g.height);
        // Leave 1 px transparent gutter on right and bottom so shadow/linear taps never bleed.
        let need_w = gw + 1;
        let need_h = gh + 1;

        // Try best-fit existing shelf first.
        let mut placed: Option<(u32, u32)> = None;
        let mut best_idx: Option<usize> = None;
        let mut best_waste = u32::MAX;
        for (idx, shelf) in shelves.iter().enumerate() {
            if gh <= shelf.height && shelf.cursor_x + need_w <= atlas_w {
                let waste = shelf.height - gh;
                if waste < best_waste {
                    best_waste = waste;
                    best_idx = Some(idx);
                }
            }
        }
        if let Some(idx) = best_idx {
            let shelf = &mut shelves[idx];
            let px = shelf.cursor_x;
            let py = shelf.y;
            shelf.cursor_x += need_w;
            placed = Some((px, py));
        } else if next_y + need_h <= atlas_h {
            let start_x = if next_y < 3 { 3 } else { 1 };
            if start_x + need_w <= atlas_w {
                let py = next_y;
                next_y += need_h;
                shelves.push(Shelf {
                    y: py,
                    height: gh,
                    cursor_x: start_x + need_w,
                });
                placed = Some((start_x, py));
            }
        }

        if let Some((ax, ay)) = placed {
            for row in 0..gh as usize {
                let dst = (ay as usize + row) * (atlas_w as usize) + (ax as usize);
                let src = row * (gw as usize);
                pixels[dst..dst + (gw as usize)].copy_from_slice(&g.bitmap[src..src + (gw as usize)]);
            }
            glyphs[g.tier.index()].insert(
                g.ch,
                GlyphMetrics {
                    atlas_x: ax as u16,
                    atlas_y: ay as u16,
                    width: g.width,
                    height: g.height,
                    bearing_x: g.bearing_x,
                    offset_y: g.offset_y,
                    advance: g.advance,
                },
            );
        }
        // If a low-priority glyph runs out of atlas space, `resolve_glyph` falls back to the
        // nearest tier that has it (Small always does).
    }

    debug_assert_eq!(pixels.len(), ATLAS_BYTE_SIZE);
    FontAtlas {
        width: atlas_w,
        height: atlas_h,
        pixels,
        white_uv,
        tiers,
        glyphs,
        kerning,
    }
}

/// Classic Latin kerning pairs at 14 px nominal size.
const BUILTIN_KERNING: &[(char, char, f32)] = &[
    ('A', 'V', -1.0),
    ('A', 'W', -0.8),
    ('A', 'Y', -1.0),
    ('A', 'T', -0.8),
    ('F', '.', -1.0),
    ('F', ',', -1.0),
    ('L', 'T', -0.8),
    ('L', 'V', -0.8),
    ('L', 'Y', -1.0),
    ('P', '.', -1.0),
    ('P', ',', -1.0),
    ('P', 'A', -0.8),
    ('T', 'a', -0.7),
    ('T', 'e', -0.7),
    ('T', 'o', -0.8),
    ('T', 'r', -0.5),
    ('T', 'y', -0.6),
    ('V', 'A', -1.0),
    ('V', 'a', -0.8),
    ('V', 'e', -0.7),
    ('V', 'o', -0.7),
    ('W', 'a', -0.6),
    ('W', 'e', -0.6),
    ('W', 'o', -0.6),
    ('Y', 'a', -0.8),
    ('Y', 'e', -0.8),
    ('Y', 'o', -0.8),
    ('f', '.', -0.5),
    ('r', ',', -0.6),
    ('r', '.', -0.6),
];

// ---------------------------------------------------------------------------
// Built-in pure-Rust proportional 5×7 -> 14px/18px bitmap rasterizer
// ---------------------------------------------------------------------------

fn rasterize_builtin_glyph(tier: FontTier, ch: char, priority: u8) -> RawGlyph {
    if ch == ' ' {
        let adv = match tier {
            FontTier::Small => 4.0,
            FontTier::Large => 5.0,
            _ => (tier.nominal_px() * 0.28).round(),
        };
        return RawGlyph {
            tier,
            ch,
            priority,
            width: 0,
            height: 0,
            bearing_x: 0.0,
            offset_y: 0.0,
            advance: adv,
            bitmap: Vec::new(),
        };
    }

    let (base_rows, accent) = glyph_5x7_with_accent(ch);
    // Combine 5×7 base + optional 2-row diacritic above into a 5×9 grid.
    let mut grid = [0u8; 9];
    let has_top_accent = accent != Accent::None && accent != Accent::Cedilla;
    let base_top = if has_top_accent { 2 } else { 1 };
    for (i, &r) in base_rows.iter().enumerate() {
        if base_top + i < 9 {
            grid[base_top + i] = r;
        }
    }
    match accent {
        Accent::None => {}
        Accent::Grave => {
            grid[0] |= 0b01000;
            grid[1] |= 0b00100;
        }
        Accent::Acute => {
            grid[0] |= 0b00010;
            grid[1] |= 0b00100;
        }
        Accent::Circumflex => {
            grid[0] |= 0b00100;
            grid[1] |= 0b01010;
        }
        Accent::Tilde => {
            grid[0] |= 0b01101;
            grid[1] |= 0b10010;
        }
        Accent::Diaeresis => {
            grid[0] |= 0b01010;
        }
        Accent::Ring => {
            grid[0] |= 0b00100;
            grid[1] |= 0b01010;
        }
        Accent::Cedilla => {
            grid[8] |= 0b00110;
        }
    }

    // Trim tight bounding box in the 5×9 source grid.
    let mut min_x = 5usize;
    let mut max_x = 0usize;
    let mut min_y = 9usize;
    let mut max_y = 0usize;
    for (y, &row) in grid.iter().enumerate() {
        if row != 0 {
            min_y = min_y.min(y);
            max_y = max_y.max(y + 1);
            for x in 0..5 {
                if (row >> (4 - x)) & 1 != 0 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x + 1);
                }
            }
        }
    }

    if min_x >= max_x || min_y >= max_y {
        return RawGlyph {
            tier,
            ch,
            priority,
            width: 0,
            height: 0,
            bearing_x: 0.0,
            offset_y: 0.0,
            advance: 4.0,
            bitmap: Vec::new(),
        };
    }

    let src_w = max_x - min_x;
    let src_h = max_y - min_y;

    // Resample the 5×9 grid to the tier's size (14 px ~1.35x, 18 px ~1.72x, larger tiers
    // proportionally).
    let scale = match tier {
        FontTier::Small => 1.35f32,
        FontTier::Large => 1.72f32,
        _ => tier.nominal_px() / 10.45,
    };
    let dst_w = ((src_w as f32 * scale).ceil() as usize).max(1);
    let dst_h = ((src_h as f32 * scale).ceil() as usize).max(1);
    let mut bitmap = vec![0u8; dst_w * dst_h];

    for dy in 0..dst_h {
        let sy = (dy as f32 + 0.5) / scale + min_y as f32 - 0.5;
        for dx in 0..dst_w {
            let sx = (dx as f32 + 0.5) / scale + min_x as f32 - 0.5;
            // Bilinear coverage sample from the 5×9 grid.
            let x0 = sx.floor() as isize;
            let y0 = sy.floor() as isize;
            let fx = sx - x0 as f32;
            let fy = sy - y0 as f32;
            let sample = |ix: isize, iy: isize| -> f32 {
                if (0..5).contains(&ix) && (0..9).contains(&iy) {
                    if ((grid[iy as usize] >> (4 - ix as usize)) & 1) != 0 {
                        1.0
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            };
            let v = sample(x0, y0) * (1.0 - fx) * (1.0 - fy)
                + sample(x0 + 1, y0) * fx * (1.0 - fy)
                + sample(x0, y0 + 1) * (1.0 - fx) * fy
                + sample(x0 + 1, y0 + 1) * fx * fy;
            // Slight contrast boost so small UI text stays sharp.
            let boosted = ((v - 0.15) * 1.35).clamp(0.0, 1.0);
            bitmap[dy * dst_w + dx] = (boosted * 255.0).round() as u8;
        }
    }

    let pad_x = match tier {
        FontTier::Small => 1.5,
        FontTier::Large => 2.0,
        _ => (tier.nominal_px() / 9.0).round(),
    };
    let descender_shift = match ch {
        'g' | 'j' | 'p' | 'q' | 'y' | ',' | ';' | 'ÿ' => 1.5 * scale,
        _ => 0.0,
    };
    let offset_y = (min_y as f32 * scale) + descender_shift;

    RawGlyph {
        tier,
        ch,
        priority,
        width: dst_w as u16,
        height: dst_h as u16,
        bearing_x: 0.5,
        offset_y,
        advance: dst_w as f32 + pad_x,
        bitmap,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Accent {
    None,
    Grave,
    Acute,
    Circumflex,
    Tilde,
    Diaeresis,
    Ring,
    Cedilla,
}

fn glyph_5x7_with_accent(ch: char) -> ([u8; 7], Accent) {
    match ch {
        'À' => (ascii_5x7('A'), Accent::Grave),
        'Á' => (ascii_5x7('A'), Accent::Acute),
        'Â' => (ascii_5x7('A'), Accent::Circumflex),
        'Ä' => (ascii_5x7('A'), Accent::Diaeresis),
        'Å' => (ascii_5x7('A'), Accent::Ring),
        'Ç' => (ascii_5x7('C'), Accent::Cedilla),
        'È' => (ascii_5x7('E'), Accent::Grave),
        'É' => (ascii_5x7('E'), Accent::Acute),
        'Ê' => (ascii_5x7('E'), Accent::Circumflex),
        'Ë' => (ascii_5x7('E'), Accent::Diaeresis),
        'Ì' => (ascii_5x7('I'), Accent::Grave),
        'Í' => (ascii_5x7('I'), Accent::Acute),
        'Î' => (ascii_5x7('I'), Accent::Circumflex),
        'Ï' => (ascii_5x7('I'), Accent::Diaeresis),
        'Ñ' => (ascii_5x7('N'), Accent::Tilde),
        'Ò' => (ascii_5x7('O'), Accent::Grave),
        'Ó' => (ascii_5x7('O'), Accent::Acute),
        'Ô' => (ascii_5x7('O'), Accent::Circumflex),
        'Ö' => (ascii_5x7('O'), Accent::Diaeresis),
        'Ù' => (ascii_5x7('U'), Accent::Grave),
        'Ú' => (ascii_5x7('U'), Accent::Acute),
        'Û' => (ascii_5x7('U'), Accent::Circumflex),
        'Ü' => (ascii_5x7('U'), Accent::Diaeresis),
        'à' => (ascii_5x7('a'), Accent::Grave),
        'á' => (ascii_5x7('a'), Accent::Acute),
        'â' => (ascii_5x7('a'), Accent::Circumflex),
        'ä' => (ascii_5x7('a'), Accent::Diaeresis),
        'å' => (ascii_5x7('a'), Accent::Ring),
        'ç' => (ascii_5x7('c'), Accent::Cedilla),
        'è' => (ascii_5x7('e'), Accent::Grave),
        'é' => (ascii_5x7('e'), Accent::Acute),
        'ê' => (ascii_5x7('e'), Accent::Circumflex),
        'ë' => (ascii_5x7('e'), Accent::Diaeresis),
        'ì' => (ascii_5x7('i'), Accent::Grave),
        'í' => (ascii_5x7('i'), Accent::Acute),
        'î' => (ascii_5x7('i'), Accent::Circumflex),
        'ï' => (ascii_5x7('i'), Accent::Diaeresis),
        'ñ' => (ascii_5x7('n'), Accent::Tilde),
        'ò' => (ascii_5x7('o'), Accent::Grave),
        'ó' => (ascii_5x7('o'), Accent::Acute),
        'ô' => (ascii_5x7('o'), Accent::Circumflex),
        'ö' => (ascii_5x7('o'), Accent::Diaeresis),
        'ù' => (ascii_5x7('u'), Accent::Grave),
        'ú' => (ascii_5x7('u'), Accent::Acute),
        'û' => (ascii_5x7('u'), Accent::Circumflex),
        'ü' => (ascii_5x7('u'), Accent::Diaeresis),
        'ÿ' => (ascii_5x7('y'), Accent::Diaeresis),
        '·' => ([0, 0, 0, 0b00100, 0, 0, 0], Accent::None),
        '—' => ([0, 0, 0, 0b11111, 0, 0, 0], Accent::None),
        '°' => ([0b01100, 0b10010, 0b01100, 0, 0, 0, 0], Accent::None),
        '±' => (
            [0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0, 0b11111],
            Accent::None,
        ),
        '«' => (
            [0, 0b01001, 0b10010, 0b01001, 0, 0, 0],
            Accent::None,
        ),
        '»' => (
            [0, 0b10010, 0b01001, 0b10010, 0, 0, 0],
            Accent::None,
        ),
        '¡' => ([0b00100, 0, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100], Accent::None),
        '¿' => ([0b00100, 0, 0b00100, 0b01000, 0b10000, 0b10001, 0b01110], Accent::None),
        '£' => ([0b00110, 0b01001, 0b01000, 0b11110, 0b01000, 0b01000, 0b11111], Accent::None),
        '¥' => ([0b10001, 0b01010, 0b11111, 0b00100, 0b11111, 0b00100, 0b00100], Accent::None),
        '§' => ([0b01110, 0b10000, 0b01110, 0b10001, 0b01110, 0b00001, 0b01110], Accent::None),
        '©' => ([0b01110, 0b10001, 0b10111, 0b10100, 0b10111, 0b10001, 0b01110], Accent::None),
        '®' => ([0b01110, 0b10001, 0b10110, 0b10101, 0b10110, 0b10001, 0b01110], Accent::None),
        'Æ' => ([0b01111, 0b10100, 0b10100, 0b11110, 0b10100, 0b10100, 0b10111], Accent::None),
        'æ' => ([0, 0, 0b01110, 0b00101, 0b01111, 0b10100, 0b01111], Accent::None),
        'Ø' => ([0b01111, 0b10011, 0b10101, 0b10101, 0b11001, 0b10001, 0b11110], Accent::None),
        'ø' => ([0, 0, 0b01111, 0b10011, 0b10101, 0b11001, 0b11110], Accent::None),
        'ß' => ([0b01110, 0b10001, 0b10010, 0b10110, 0b10001, 0b10001, 0b10110], Accent::None),
        other => (ascii_5x7(other), Accent::None),
    }
}

fn ascii_5x7(ch: char) -> [u8; 7] {
    match ch {
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        '"' => [0b01010, 0b01010, 0b01010, 0, 0, 0, 0],
        '#' => [0b01010, 0b11111, 0b01010, 0b01010, 0b11111, 0b01010, 0],
        '$' => [0b00100, 0b01111, 0b10100, 0b01110, 0b00101, 0b11110, 0b00100],
        '%' => [0b11001, 0b11010, 0b00100, 0b01000, 0b10011, 0b00011, 0],
        '&' => [0b01100, 0b10010, 0b10100, 0b01000, 0b10101, 0b10010, 0b01101],
        '\'' => [0b00100, 0b00100, 0b01000, 0, 0, 0, 0],
        '(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        ')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        '*' => [0, 0b00100, 0b10101, 0b01110, 0b10101, 0b00100, 0],
        '+' => [0, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0],
        ',' => [0, 0, 0, 0, 0, 0b00100, 0b01000],
        '-' => [0, 0, 0, 0b11111, 0, 0, 0],
        '.' => [0, 0, 0, 0, 0, 0b00100, 0b00100],
        '/' => [0b00001, 0b00010, 0b00100, 0b00100, 0b01000, 0b10000, 0],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        ':' => [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0],
        ';' => [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0b01000],
        '<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        '=' => [0, 0, 0b11111, 0, 0b11111, 0, 0],
        '>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        '?' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0, 0b00100],
        '@' => [0b01110, 0b10001, 0b10111, 0b10101, 0b10110, 0b10000, 0b01110],
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '[' => [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110],
        '\\' => [0b10000, 0b01000, 0b00100, 0b00100, 0b00010, 0b00001, 0],
        ']' => [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110],
        '^' => [0b00100, 0b01010, 0b10001, 0, 0, 0, 0],
        '_' => [0, 0, 0, 0, 0, 0, 0b11111],
        '`' => [0b01000, 0b00100, 0, 0, 0, 0, 0],
        'a' => [0, 0, 0b01110, 0b00001, 0b01111, 0b10001, 0b01111],
        'b' => [0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b11110],
        'c' => [0, 0, 0b01110, 0b10000, 0b10000, 0b10001, 0b01110],
        'd' => [0b00001, 0b00001, 0b01111, 0b10001, 0b10001, 0b10001, 0b01111],
        'e' => [0, 0, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110],
        'f' => [0b00110, 0b01001, 0b01000, 0b11100, 0b01000, 0b01000, 0b01000],
        'g' => [0, 0, 0b01111, 0b10001, 0b01111, 0b00001, 0b01110],
        'h' => [0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b10001],
        'i' => [0b00100, 0, 0b01100, 0b00100, 0b00100, 0b00100, 0b01110],
        'j' => [0b00010, 0, 0b00110, 0b00010, 0b00010, 0b10010, 0b01100],
        'k' => [0b10000, 0b10000, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010],
        'l' => [0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'm' => [0, 0, 0b11010, 0b10101, 0b10101, 0b10001, 0b10001],
        'n' => [0, 0, 0b11110, 0b10001, 0b10001, 0b10001, 0b10001],
        'o' => [0, 0, 0b01110, 0b10001, 0b10001, 0b10001, 0b01110],
        'p' => [0, 0, 0b11110, 0b10001, 0b11110, 0b10000, 0b10000],
        'q' => [0, 0, 0b01111, 0b10001, 0b01111, 0b00001, 0b00001],
        'r' => [0, 0, 0b10110, 0b11001, 0b10000, 0b10000, 0b10000],
        's' => [0, 0, 0b01111, 0b10000, 0b01110, 0b00001, 0b11110],
        't' => [0b01000, 0b01000, 0b11100, 0b01000, 0b01000, 0b01001, 0b00110],
        'u' => [0, 0, 0b10001, 0b10001, 0b10001, 0b10011, 0b01101],
        'v' => [0, 0, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'w' => [0, 0, 0b10001, 0b10001, 0b10101, 0b10101, 0b01010],
        'x' => [0, 0, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001],
        'y' => [0, 0, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110],
        'z' => [0, 0, 0b11111, 0b00010, 0b00100, 0b01000, 0b11111],
        '{' => [0b00010, 0b00100, 0b00100, 0b01000, 0b00100, 0b00100, 0b00010],
        '|' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        '}' => [0b01000, 0b00100, 0b00100, 0b00010, 0b00100, 0b00100, 0b01000],
        '~' => [0, 0, 0b01001, 0b10110, 0, 0, 0],
        _ => [0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111],
    }
}

// ---------------------------------------------------------------------------
// Windows one-time GDI Segoe UI baker (`GetGlyphOutlineW` + `GetKerningPairsW`)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod gdi_bake {
    use std::collections::{HashMap, HashSet};

    use windows::Win32::Graphics::Gdi::{
        ANTIALIASED_QUALITY, CreateCompatibleDC, CreateFontW, DeleteDC, DeleteObject, FIXED,
        FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_NORMAL,
        GGO_GRAY8_BITMAP, GGO_METRICS, GLYPHMETRICS, GetGlyphOutlineW, GetKerningPairsW,
        GetTextMetricsW, HFONT, HGDIOBJ, KERNINGPAIR, MAT2, SelectObject, TEXTMETRICW,
    };
    use windows::core::PCWSTR;

    use super::{
        FONT_TIER_COUNT, FontAtlas, FontTier, RawGlyph, TierMetrics, canonical_charset,
        pack_atlas,
    };
    use crate::quad::{ATLAS_HEIGHT, ATLAS_WIDTH};

    const GDI_ERROR: u32 = u32::MAX;

    fn identity_mat2() -> MAT2 {
        MAT2 {
            eM11: FIXED { fract: 0, value: 1 },
            eM12: FIXED { fract: 0, value: 0 },
            eM21: FIXED { fract: 0, value: 0 },
            eM22: FIXED { fract: 0, value: 1 },
        }
    }

    pub fn bake_font_family(face_name: &str) -> Option<FontAtlas> {
        let wide: Vec<u16> = face_name.encode_utf16().chain(std::iter::once(0)).collect();
        let chars = canonical_charset();
        let char_set: HashSet<char> = chars.iter().copied().collect();

        // SAFETY: self-contained Win32 GDI calls with guaranteed cleanup of HDC/HFONT.
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.is_invalid() {
                return None;
            }

            let mut raw_glyphs = Vec::with_capacity(chars.len() * FONT_TIER_COUNT);
            let mut tier_metrics: [TierMetrics; FONT_TIER_COUNT] =
                FontTier::ALL.map(FontTier::default_metrics);
            let mut kerning: [HashMap<(char, char), f32>; FONT_TIER_COUNT] =
                std::array::from_fn(|_| HashMap::new());
            let mat = identity_mat2();

            for tier in FontTier::ALL {
                let px_h = tier.nominal_px().round() as i32;
                let hfont: HFONT = CreateFontW(
                    -px_h,
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    FONT_CHARSET(0),
                    FONT_OUTPUT_PRECISION(0),
                    FONT_CLIP_PRECISION(0),
                    FONT_QUALITY(ANTIALIASED_QUALITY.0),
                    0,
                    PCWSTR(wide.as_ptr()),
                );
                if hfont.is_invalid() {
                    let _ = DeleteDC(hdc);
                    return None;
                }
                let prev = SelectObject(hdc, HGDIOBJ(hfont.0));

                let mut tm = TEXTMETRICW::default();
                if GetTextMetricsW(hdc, &mut tm).as_bool() {
                    tier_metrics[tier.index()] = TierMetrics {
                        nominal_px: tier.nominal_px(),
                        ascent: tm.tmAscent as f32,
                        descent: tm.tmDescent as f32,
                        line_height: (tm.tmHeight + tm.tmExternalLeading) as f32,
                    };
                }
                let ascent = tier_metrics[tier.index()].ascent;

                // Kerning pairs for baked characters.
                let kp_count = GetKerningPairsW(hdc, None);
                if kp_count > 0 {
                    let mut pairs = vec![KERNINGPAIR::default(); kp_count as usize];
                    let got = GetKerningPairsW(hdc, Some(&mut pairs));
                    for kp in pairs.iter().take(got as usize) {
                        if kp.iKernAmount != 0
                            && let (Some(l), Some(r)) = (
                                char::from_u32(u32::from(kp.wFirst)),
                                char::from_u32(u32::from(kp.wSecond)),
                            )
                            && char_set.contains(&l)
                            && char_set.contains(&r)
                        {
                            kerning[tier.index()].insert((l, r), kp.iKernAmount as f32);
                        }
                    }
                }

                for &ch in &chars {
                    let prio = tier.bake_priority(ch);

                    let mut gm = GLYPHMETRICS::default();
                    let bytes_needed =
                        GetGlyphOutlineW(hdc, ch as u32, GGO_GRAY8_BITMAP, &mut gm, 0, None, &mat);
                    if bytes_needed == GDI_ERROR {
                        // Fallback metrics query (e.g., space or non-outline glyph).
                        let m_res =
                            GetGlyphOutlineW(hdc, ch as u32, GGO_METRICS, &mut gm, 0, None, &mat);
                        let adv = if m_res != GDI_ERROR {
                            f32::from(gm.gmCellIncX)
                        } else {
                            (tier.nominal_px() * 0.35).round()
                        };
                        raw_glyphs.push(RawGlyph {
                            tier,
                            ch,
                            priority: prio,
                            width: 0,
                            height: 0,
                            bearing_x: 0.0,
                            offset_y: 0.0,
                            advance: adv,
                            bitmap: Vec::new(),
                        });
                        continue;
                    }

                    if bytes_needed == 0 || gm.gmBlackBoxX == 0 || gm.gmBlackBoxY == 0 {
                        raw_glyphs.push(RawGlyph {
                            tier,
                            ch,
                            priority: prio,
                            width: 0,
                            height: 0,
                            bearing_x: 0.0,
                            offset_y: 0.0,
                            advance: f32::from(gm.gmCellIncX),
                            bitmap: Vec::new(),
                        });
                        continue;
                    }

                    let mut buf = vec![0u8; bytes_needed as usize];
                    let res = GetGlyphOutlineW(
                        hdc,
                        ch as u32,
                        GGO_GRAY8_BITMAP,
                        &mut gm,
                        bytes_needed,
                        Some(buf.as_mut_ptr().cast()),
                        &mat,
                    );
                    if res == GDI_ERROR {
                        continue;
                    }

                    let bw = gm.gmBlackBoxX as usize;
                    let bh = gm.gmBlackBoxY as usize;
                    let pitch = (bw + 3) & !3;
                    let mut packed = vec![0u8; bw * bh];
                    for y in 0..bh {
                        for x in 0..bw {
                            let level = buf.get(y * pitch + x).copied().unwrap_or(0).min(64);
                            packed[y * bw + x] = ((u16::from(level) * 255 + 32) / 64) as u8;
                        }
                    }

                    raw_glyphs.push(RawGlyph {
                        tier,
                        ch,
                        priority: prio,
                        width: bw as u16,
                        height: bh as u16,
                        bearing_x: gm.gmptGlyphOrigin.x as f32,
                        offset_y: ascent - gm.gmptGlyphOrigin.y as f32,
                        advance: f32::from(gm.gmCellIncX),
                        bitmap: packed,
                    });
                }

                SelectObject(hdc, prev);
                let _ = DeleteObject(HGDIOBJ(hfont.0));
            }

            let _ = DeleteDC(hdc);

            Some(pack_atlas(
                ATLAS_WIDTH,
                ATLAS_HEIGHT,
                tier_metrics,
                raw_glyphs,
                kerning,
            ))
        }
    }
}
