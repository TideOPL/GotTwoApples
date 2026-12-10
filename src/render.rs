// SPDX-License-Identifier: GPL-3.0-or-later
//! Pixel-faithful GotTwoApples — Native DirectX 12 Overlay for GTA 1080p premultiplied-BGRA UI renderer.
//!
//! Geometry, proportions, gradients, rank-globe toggle indicators, footer chevrons,
//! color swatch previews, feed notifications, and instructional buttons follow
//! MAFINS's original `Menu.cpp` (GPL-3.0), enhanced with crisp anti-aliased GDI
//! typography, smooth Pricedown-style outlining, animated `MP_MENU_GLARE` sheen,
//! and "NATIVE DIRECTX 12 FOR GTA" visual styling.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, AddFontResourceExW, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DT_LEFT, DT_NOCLIP,
    DT_NOPREFIX, DT_SINGLELINE, DeleteDC, DeleteObject, DrawTextW, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY, FR_PRIVATE, FW_HEAVY, FW_NORMAL,
    FW_SEMIBOLD, GetTextExtentPoint32W, GetTextFaceW, HBITMAP, HDC, HFONT, HGDIOBJ, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::core::PCWSTR;

use super::config::{MenuFont, Rgba};
use super::menu::{
    Action, ItemRight, MENU_BETOP, MENU_MAXOP, MENU_SCROLLOP, MenuItem, MenyooState, SubmenuId,
    TextPromptKind,
};
use super::postfx::{PostFxParams, apply_cpu_postfx};
use super::previews::{PREVIEW_H, PREVIEW_W, PreviewCache, PreviewSpec};

pub const CANVAS_W: usize = 1920;
pub const CANVAS_H: usize = 1080;

const TEXT_SCRATCH_W: usize = 1600;
const TEXT_SCRATCH_H: usize = 256;

/// Resolves a live swapchain `(w, h)` to a safe native-resolution overlay backing size.
/// Standard displays (`1280x720`, `1920x1080`, `2560x1440`, `3440x1440`, `3840x2160`) pass
/// through 1:1 with zero upscaling blur; invalid or extreme sizes clamp safely preserving aspect.
pub fn resolve_target_canvas_size(w: u32, h: u32) -> (usize, usize) {
    if w < 320 || h < 200 {
        return (CANVAS_W, CANVAS_H);
    }
    let mut fw = w as f64;
    let mut fh = h as f64;
    const MAX_W: f64 = 5120.0;
    const MAX_H: f64 = 2160.0;
    if fw > MAX_W || fh > MAX_H {
        let s = (MAX_W / fw).min(MAX_H / fh);
        fw = (fw * s).round();
        fh = (fh * s).round();
    }
    let out_w = (fw as usize).clamp(640, 5120);
    let out_h = (fh as usize).clamp(360, 2160);
    (out_w, out_h)
}

/// Premultiplied BGRA pixel packed as `0xAA_RR_GG_BB` (little-endian `[B, G, R, A]`).
#[inline(always)]
fn pack_premul(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let af = u32::from(a);
    let pr = (u32::from(r) * af + 127) / 255;
    let pg = (u32::from(g) * af + 127) / 255;
    let pb = (u32::from(b) * af + 127) / 255;
    (af << 24) | (pr << 16) | (pg << 8) | pb
}

#[inline(always)]
fn blend_premul(dst: u32, r: u8, g: u8, b: u8, a: u8) -> u32 {
    if a == 0 {
        return dst;
    }
    if a == 255 || dst == 0 {
        return pack_premul(r, g, b, a);
    }
    let sa = u32::from(a);
    let inv = 255 - sa;
    let sr = (u32::from(r) * sa + 127) / 255;
    let sg = (u32::from(g) * sa + 127) / 255;
    let sb = (u32::from(b) * sa + 127) / 255;

    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let oa = (sa + (da * inv + 127) / 255).min(255);
    let or = (sr + (dr * inv + 127) / 255).min(255);
    let og = (sg + (dg * inv + 127) / 255).min(255);
    let ob = (sb + (db * inv + 127) / 255).min(255);
    (oa << 24) | (or << 16) | (og << 8) | ob
}

/// One candidate face for a GTA font slot.
struct FaceChoice {
    face: &'static str,
    weight: i32,
    italic: u32,
    /// Size multiplier that makes this face match the stand-in face's visual size.
    scale: f32,
}

/// Candidate faces per GTA font slot, real GotTwoApples faces first. The last entry is a stock
/// Windows 10/11 face and is always used when nothing earlier is installed.
fn face_chain(style: MenuFont, bold: bool) -> Vec<FaceChoice> {
    let normal = FW_NORMAL.0 as i32;
    let semibold = FW_SEMIBOLD.0 as i32;
    let body = if bold { semibold } else { normal };
    let fc = |face, weight, italic, scale| FaceChoice { face, weight, italic, scale };
    match style {
        // GTA font 7: Pricedown (GotTwoApples titles). Pricedown's caps are shorter than Impact's.
        MenuFont::Pricedown => vec![
            fc("Pricedown Bl", normal, 0, 1.16),
            fc("Pricedown", normal, 0, 1.16),
            fc("Impact", FW_HEAVY.0 as i32, 0, 1.0),
        ],
        // GTA font 4: Chalet Comprime Cologne (GotTwoApples option rows).
        MenuFont::Impact => vec![
            fc("Chalet Comprime Cologne", body, 0, 1.0),
            fc("Chalet Comprime", body, 0, 1.0),
            fc("ChaletComprime-CologneSixty", body, 0, 1.0),
            fc("Bahnschrift SemiCondensed", body, 0, 1.0),
        ],
        // GTA font 1: HouseScript (GotTwoApples section breaks).
        MenuFont::Italic => vec![
            fc("HouseScript", normal, 0, 1.0),
            fc("House Script", normal, 0, 1.0),
            fc("Segoe Script", normal, 1, 1.0),
        ],
        MenuFont::Caps => vec![fc("Bahnschrift SemiCondensed", semibold, 0, 1.0)],
        // GTA font 0: Chalet London (values, option count, instructional buttons).
        MenuFont::Arial => vec![
            fc("Chalet London", body, 0, 1.0),
            fc("Chalet-LondonNineteenSixty", body, 0, 1.0),
            fc("Segoe UI", body, 0, 1.0),
        ],
    }
}

fn create_gdi_font(face: &str, px_h: i32, weight: i32, italic: u32) -> HFONT {
    let wide: Vec<u16> = face.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: creating a Win32 logical font from a NUL-terminated UTF-16 face name.
    unsafe {
        CreateFontW(
            -px_h,
            0,
            0,
            0,
            weight,
            italic,
            0,
            0,
            FONT_CHARSET(0),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(ANTIALIASED_QUALITY.0),
            0,
            PCWSTR(wide.as_ptr()),
        )
    }
}

/// Registers every `.ttf` / `.otf` in `GotTwoApples/Fonts/` as a process-private GDI font,
/// so dropping in Pricedown (or other GTA font files you own) gives the exact GotTwoApples look.
/// Runs once per process; returns how many font files were registered.
pub fn register_private_fonts(stuff_dir: &std::path::Path) -> usize {
    static REGISTERED: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *REGISTERED.get_or_init(|| {
        let Ok(entries) = std::fs::read_dir(stuff_dir.join("Fonts")) else {
            return 0;
        };
        let mut count = 0;
        for path in entries.flatten().map(|e| e.path()) {
            let is_font = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("ttf") || e.eq_ignore_ascii_case("otf"));
            if !is_font {
                continue;
            }
            let wide: Vec<u16> = path
                .as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: registering a font file privately for this process only.
            if unsafe { AddFontResourceExW(PCWSTR(wide.as_ptr()), FR_PRIVATE, None) } > 0 {
                count += 1;
            }
        }
        count
    })
}

const MAX_MEASURE_CACHE: usize = 1024;
const MAX_GLYPH_CACHE: usize = 256;

#[inline]
fn fnv1a_text_key(style: u8, px_h: i32, bold: bool, outline_rad: i32, text: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mix = |h: &mut u64, b: u8| {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(&mut h, style);
    for b in px_h.to_le_bytes() {
        mix(&mut h, b);
    }
    mix(&mut h, u8::from(bold));
    for b in outline_rad.to_le_bytes() {
        mix(&mut h, b);
    }
    for &b in text.as_bytes() {
        mix(&mut h, b);
    }
    h
}

struct CachedMeasure {
    text: String,
    style: u8,
    px_h: i32,
    bold: bool,
    w: i32,
    h: i32,
    last_use: u64,
}

struct CachedGlyphRun {
    text: String,
    style: u8,
    px_h: i32,
    bold: bool,
    outline_rad: i32,
    bw: usize,
    bh: usize,
    pad: i32,
    advance_x: i32,
    mask: Vec<u8>,
    outline: Vec<u8>,
    last_use: u64,
}

/// Reusable Win32 GDI anti-aliased text rasterizer into a black scratch DIB,
/// backed by bounded LRU caches so unchanged menu strings require zero GDI syscalls.
struct TextRasterizer {
    hdc: HDC,
    hbmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u32,
    fonts: HashMap<(u8, i32, bool), HFONT>,
    mask: Vec<u8>,
    outline: Vec<u8>,
    measure_cache: HashMap<u64, CachedMeasure>,
    glyph_cache: HashMap<u64, CachedGlyphRun>,
    use_seq: u64,
    scale_x: f32,
    scale_y: f32,
    scale: f32,
    #[cfg(test)]
    glyph_cache_hits: u64,
    #[cfg(test)]
    glyph_cache_misses: u64,
}

// SAFETY: accessed only under the renderer's single mutex.
unsafe impl Send for TextRasterizer {}

impl Drop for TextRasterizer {
    fn drop(&mut self) {
        // SAFETY: freeing GDI resources owned by this struct.
        unsafe {
            for (_, f) in self.fonts.drain() {
                let _ = DeleteObject(f.into());
            }
            if !self.hdc.is_invalid() {
                if !self.old_bmp.is_invalid() {
                    SelectObject(self.hdc, self.old_bmp);
                }
                if !self.hbmp.is_invalid() {
                    let _ = DeleteObject(self.hbmp.into());
                }
                let _ = DeleteDC(self.hdc);
            }
        }
    }
}

impl TextRasterizer {
    fn new() -> Self {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: TEXT_SCRATCH_W as i32,
                biHeight: -(TEXT_SCRATCH_H as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: creating a private offscreen memory DC + 32-bit DIB section.
        let (hdc, hbmp, old_bmp) = unsafe {
            let hdc = CreateCompatibleDC(None);
            let hbmp = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .unwrap_or_default();
            let old_bmp = if !hdc.is_invalid() && !hbmp.is_invalid() {
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(0x00FF_FFFF));
                SelectObject(hdc, hbmp.into())
            } else {
                HGDIOBJ::default()
            };
            (hdc, hbmp, old_bmp)
        };
        Self {
            hdc,
            hbmp,
            old_bmp,
            bits: bits.cast::<u32>(),
            fonts: HashMap::new(),
            mask: vec![0u8; TEXT_SCRATCH_W * TEXT_SCRATCH_H],
            outline: vec![0u8; TEXT_SCRATCH_W * TEXT_SCRATCH_H],
            measure_cache: HashMap::with_capacity(256),
            glyph_cache: HashMap::with_capacity(128),
            use_seq: 0,
            scale_x: 1.0,
            scale_y: 1.0,
            scale: 1.0,
            #[cfg(test)]
            glyph_cache_hits: 0,
            #[cfg(test)]
            glyph_cache_misses: 0,
        }
    }

    fn set_scale(&mut self, scale_x: f32, scale_y: f32, scale: f32) {
        if (self.scale_x - scale_x).abs() > 1e-4
            || (self.scale_y - scale_y).abs() > 1e-4
            || (self.scale - scale).abs() > 1e-4
        {
            self.scale_x = scale_x;
            self.scale_y = scale_y;
            self.scale = scale;
            self.clear_cache();
        }
    }

    fn clear_cache(&mut self) {
        self.measure_cache.clear();
        self.glyph_cache.clear();
    }

    fn evict_measure_cache_if_full(&mut self) {
        if self.measure_cache.len() < MAX_MEASURE_CACHE {
            return;
        }
        let mut ages: Vec<(u64, u64)> = self
            .measure_cache
            .iter()
            .map(|(&k, v)| (v.last_use, k))
            .collect();
        ages.sort_unstable_by_key(|&(age, _)| age);
        let drop_n = (MAX_MEASURE_CACHE / 4).min(ages.len());
        for &(_, k) in &ages[..drop_n] {
            self.measure_cache.remove(&k);
        }
    }

    fn evict_glyph_cache_if_full(&mut self) {
        if self.glyph_cache.len() < MAX_GLYPH_CACHE {
            return;
        }
        let mut ages: Vec<(u64, u64)> = self
            .glyph_cache
            .iter()
            .map(|(&k, v)| (v.last_use, k))
            .collect();
        ages.sort_unstable_by_key(|&(age, _)| age);
        let drop_n = (MAX_GLYPH_CACHE / 4).min(ages.len());
        for &(_, k) in &ages[..drop_n] {
            self.glyph_cache.remove(&k);
        }
    }

    /// Resolves a GTA font slot to a GDI font: the real GotTwoApples/GTA face when it is installed
    /// (system-wide or dropped into `GotTwoApples/Fonts/`), else the closest stock Windows face.
    /// `px_h` is in stand-in units; a real face applies its own `scale` so sizes stay matched.
    fn font(&mut self, style: MenuFont, px_h: i32, bold: bool) -> HFONT {
        let key = (style as u8, px_h, bold);
        if let Some(&f) = self.fonts.get(&key) {
            return f;
        }
        let chain = face_chain(style, bold);
        let mut chosen = HFONT::default();
        for (i, choice) in chain.iter().enumerate() {
            let px = ((px_h as f32) * choice.scale).round().max(1.0) as i32;
            let hfont = create_gdi_font(choice.face, px, choice.weight, choice.italic);
            if i + 1 == chain.len() || self.face_matches(hfont, choice.face) {
                chosen = hfont;
                break;
            }
            // SAFETY: discarding a font we just created and never selected for drawing.
            unsafe {
                let _ = DeleteObject(hfont.into());
            }
        }
        self.fonts.insert(key, chosen);
        chosen
    }

    /// True when GDI actually realised `want` (not a silent substitute face).
    fn face_matches(&self, f: HFONT, want: &str) -> bool {
        if self.hdc.is_invalid() || f.is_invalid() {
            return false;
        }
        let mut buf = [0u16; 64];
        // SAFETY: temporarily selecting a font into our private DC to read its realised face.
        let n = unsafe {
            let old = SelectObject(self.hdc, f.into());
            let n = GetTextFaceW(self.hdc, Some(&mut buf));
            SelectObject(self.hdc, old);
            n
        };
        if n <= 0 {
            return false;
        }
        let got = String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]);
        got.trim_end_matches('\0').eq_ignore_ascii_case(want)
    }

    fn measure(&mut self, text: &str, style: MenuFont, px_h: i32, bold: bool) -> (i32, i32) {
        if self.hdc.is_invalid() || text.is_empty() {
            return (0, px_h);
        }
        let style_id = style as u8;
        let key = fnv1a_text_key(style_id, px_h, bold, 0, text);
        self.use_seq = self.use_seq.wrapping_add(1);
        let seq = self.use_seq;
        if let Some(hit) = self.measure_cache.get_mut(&key)
            && hit.style == style_id
            && hit.px_h == px_h
            && hit.bold == bold
            && hit.text == text
        {
            hit.last_use = seq;
            return (hit.w, hit.h);
        }

        let phys_h = ((px_h as f32) * self.scale).round().max(1.0) as i32;
        let f = self.font(style, phys_h, bold);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE::default();
        // SAFETY: measuring text into stack `SIZE` using our private memory DC.
        unsafe {
            let old = SelectObject(self.hdc, f.into());
            let _ = GetTextExtentPoint32W(self.hdc, &wide, &mut sz);
            SelectObject(self.hdc, old);
        }
        let (w, h) = if (self.scale - 1.0).abs() < 1e-4 && (self.scale_x - 1.0).abs() < 1e-4 {
            (sz.cx, sz.cy.max(px_h))
        } else {
            (
                ((sz.cx as f32) / self.scale_x).ceil() as i32,
                ((sz.cy.max(phys_h) as f32) / self.scale_y).ceil() as i32,
            )
        };
        if text.len() <= 160 {
            self.evict_measure_cache_if_full();
            self.measure_cache.insert(
                key,
                CachedMeasure {
                    text: text.to_owned(),
                    style: style_id,
                    px_h,
                    bold,
                    w,
                    h,
                    last_use: seq,
                },
            );
        }
        (w, h)
    }

    #[allow(clippy::too_many_arguments)]
    fn composite_cached_run(
        canvas: &mut Canvas,
        run: &CachedGlyphRun,
        phys_x: i32,
        phys_y: i32,
        color: Rgba,
        outline_col: Option<Rgba>,
    ) {
        let ox = phys_x - run.pad;
        let oy = phys_y - run.pad;
        let bw = run.bw;
        let bh = run.bh;
        let cw = canvas.width;
        let ch = canvas.height;
        canvas.mark_dirty(ox, oy, ox + bw as i32, oy + bh as i32);

        if let Some(oc) = outline_col
            && !run.outline.is_empty()
        {
            let oca = u32::from(oc.a);
            for row in 0..bh {
                let py = oy + row as i32;
                if py < 0 || py >= ch as i32 {
                    continue;
                }
                let row_off = row * bw;
                let dst_row = py as usize * cw;
                for col in 0..bw {
                    let m = run.outline[row_off + col];
                    if m == 0 {
                        continue;
                    }
                    let px = ox + col as i32;
                    if px < 0 || px >= cw as i32 {
                        continue;
                    }
                    let a = ((oca * u32::from(m) + 127) / 255) as u8;
                    let idx = dst_row + px as usize;
                    canvas.pixels[idx] = blend_premul(canvas.pixels[idx], oc.r, oc.g, oc.b, a);
                }
            }
        }

        let ca = u32::from(color.a);
        for row in 0..bh {
            let py = oy + row as i32;
            if py < 0 || py >= ch as i32 {
                continue;
            }
            let row_off = row * bw;
            let dst_row = py as usize * cw;
            for col in 0..bw {
                let m = run.mask[row_off + col];
                if m == 0 {
                    continue;
                }
                let px = ox + col as i32;
                if px < 0 || px >= cw as i32 {
                    continue;
                }
                let a = ((ca * u32::from(m) + 127) / 255) as u8;
                let idx = dst_row + px as usize;
                canvas.pixels[idx] = blend_premul(canvas.pixels[idx], color.r, color.g, color.b, a);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        x: i32,
        y: i32,
        style: MenuFont,
        px_h: i32,
        bold: bool,
        color: Rgba,
        outline: Option<(Rgba, i32)>,
    ) -> i32 {
        if self.hdc.is_invalid() || self.bits.is_null() || text.is_empty() || color.a == 0 {
            return 0;
        }
        let phys_x = canvas.px_x(x);
        let phys_y = canvas.px_y(y);
        let phys_h = ((px_h as f32) * self.scale).round().max(1.0) as i32;
        let style_id = style as u8;
        let outline_rad = outline.map_or(0, |(_, r)| {
            if r > 0 {
                ((r as f32) * self.scale).round().max(1.0) as i32
            } else {
                0
            }
        });
        let outline_col = outline.map(|(oc, _)| oc);
        let key = fnv1a_text_key(style_id, phys_h, bold, outline_rad, text);
        self.use_seq = self.use_seq.wrapping_add(1);
        let seq = self.use_seq;

        if let Some(hit) = self.glyph_cache.get_mut(&key)
            && hit.style == style_id
            && hit.px_h == phys_h
            && hit.bold == bold
            && hit.outline_rad == outline_rad
            && hit.text == text
        {
            hit.last_use = seq;
            #[cfg(test)]
            {
                self.glyph_cache_hits += 1;
            }
            let adv = hit.advance_x;
            Self::composite_cached_run(canvas, hit, phys_x, phys_y, color, outline_col);
            return adv;
        }

        #[cfg(test)]
        {
            self.glyph_cache_misses += 1;
        }
        let pad = if outline_rad > 0 { outline_rad + 2 } else { 2 };
        let f = self.font(style, phys_h, bold);
        let display: String = if matches!(style, MenuFont::Caps) {
            text.to_uppercase()
        } else {
            text.to_owned()
        };
        let mut wide: Vec<u16> = display.encode_utf16().collect();

        let mut sz = SIZE::default();
        // SAFETY: private offscreen DC and DIB section sized `TEXT_SCRATCH_W x TEXT_SCRATCH_H`.
        let (bw, bh) = unsafe {
            let old = SelectObject(self.hdc, f.into());
            let _ = GetTextExtentPoint32W(self.hdc, &wide, &mut sz);
            let bw = ((sz.cx + pad * 2 + 8) as usize).min(TEXT_SCRATCH_W);
            let bh = ((sz.cy + pad * 2 + 6) as usize).min(TEXT_SCRATCH_H);
            // Clear only the active bounding rows of our scratch DIB.
            for row in 0..bh {
                std::ptr::write_bytes(self.bits.add(row * TEXT_SCRATCH_W), 0, bw);
            }
            let mut rc = RECT {
                left: pad,
                top: pad,
                right: bw as i32,
                bottom: bh as i32,
            };
            SetTextColor(self.hdc, COLORREF(0x00FF_FFFF));
            DrawTextW(
                self.hdc,
                &mut wide,
                &mut rc,
                DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_NOCLIP,
            );
            SelectObject(self.hdc, old);
            (bw, bh)
        };
        let logical_adv = if (self.scale_x - 1.0).abs() < 1e-4 {
            sz.cx
        } else {
            ((sz.cx as f32) / self.scale_x).round() as i32
        };

        // Extract clean 0..255 anti-aliased luminance coverage mask.
        for row in 0..bh {
            let src_off = row * TEXT_SCRATCH_W;
            for col in 0..bw {
                // SAFETY: within `TEXT_SCRATCH_W * TEXT_SCRATCH_H`.
                let px = unsafe { *self.bits.add(src_off + col) };
                let r = ((px >> 16) & 0xFF) as u8;
                let g = ((px >> 8) & 0xFF) as u8;
                let b = (px & 0xFF) as u8;
                self.mask[src_off + col] = r.max(g).max(b);
            }
        }

        // Optional silky anti-aliased dark outline (`SET_TEXT_OUTLINE()` for Pricedown titles!).
        let has_outline = outline_rad > 0 && outline_col.is_some();
        if has_outline {
            let rad = outline_rad;
            let r2 = rad * rad + 1;
            for row in 0..bh {
                let row_off = row * TEXT_SCRATCH_W;
                let y0 = row.saturating_sub(rad as usize);
                let y1 = (row + rad as usize).min(bh - 1);
                for col in 0..bw {
                    let mut best = 0u8;
                    let x0 = col.saturating_sub(rad as usize);
                    let x1 = (col + rad as usize).min(bw - 1);
                    for sy in y0..=y1 {
                        let dy = sy as i32 - row as i32;
                        let sy_off = sy * TEXT_SCRATCH_W;
                        for sx in x0..=x1 {
                            let dx = sx as i32 - col as i32;
                            if dx * dx + dy * dy <= r2 {
                                let v = self.mask[sy_off + sx];
                                if v > best {
                                    best = v;
                                    if best == 255 {
                                        break;
                                    }
                                }
                            }
                        }
                        if best == 255 {
                            break;
                        }
                    }
                    self.outline[row_off + col] = best;
                }
            }
        }

        // Pack tight `bw * bh` alpha buffers and cache for zero-GDI subsequent frames.
        if text.len() <= 160 && bw * bh <= 262_144 {
            let mut packed_mask = vec![0u8; bw * bh];
            for row in 0..bh {
                let src_off = row * TEXT_SCRATCH_W;
                packed_mask[row * bw..(row + 1) * bw]
                    .copy_from_slice(&self.mask[src_off..src_off + bw]);
            }
            let packed_outline = if has_outline {
                let mut po = vec![0u8; bw * bh];
                for row in 0..bh {
                    let src_off = row * TEXT_SCRATCH_W;
                    po[row * bw..(row + 1) * bw]
                        .copy_from_slice(&self.outline[src_off..src_off + bw]);
                }
                po
            } else {
                Vec::new()
            };
            self.evict_glyph_cache_if_full();
            let run = CachedGlyphRun {
                text: text.to_owned(),
                style: style_id,
                px_h: phys_h,
                bold,
                outline_rad,
                bw,
                bh,
                pad,
                advance_x: logical_adv,
                mask: packed_mask,
                outline: packed_outline,
                last_use: seq,
            };
            Self::composite_cached_run(canvas, &run, phys_x, phys_y, color, outline_col);
            self.glyph_cache.insert(key, run);
            return logical_adv;
        }

        let cw = canvas.width;
        let ch = canvas.height;
        let ox = phys_x - pad;
        let oy = phys_y - pad;
        canvas.mark_dirty(ox, oy, ox + bw as i32, oy + bh as i32);

        if let Some(oc) = outline_col
            && has_outline
        {
            for row in 0..bh {
                let py = oy + row as i32;
                if py < 0 || py >= ch as i32 {
                    continue;
                }
                let row_off = row * TEXT_SCRATCH_W;
                let dst_row = py as usize * cw;
                for col in 0..bw {
                    let m = self.outline[row_off + col];
                    if m == 0 {
                        continue;
                    }
                    let px = ox + col as i32;
                    if px < 0 || px >= cw as i32 {
                        continue;
                    }
                    let a = ((u32::from(oc.a) * u32::from(m) + 127) / 255) as u8;
                    let idx = dst_row + px as usize;
                    canvas.pixels[idx] = blend_premul(canvas.pixels[idx], oc.r, oc.g, oc.b, a);
                }
            }
        }

        // Composite main anti-aliased glyph coverage.
        for row in 0..bh {
            let py = oy + row as i32;
            if py < 0 || py >= ch as i32 {
                continue;
            }
            let row_off = row * TEXT_SCRATCH_W;
            let dst_row = py as usize * cw;
            for col in 0..bw {
                let m = self.mask[row_off + col];
                if m == 0 {
                    continue;
                }
                let px = ox + col as i32;
                if px < 0 || px >= cw as i32 {
                    continue;
                }
                let a = ((u32::from(color.a) * u32::from(m) + 127) / 255) as u8;
                let idx = dst_row + px as usize;
                canvas.pixels[idx] = blend_premul(canvas.pixels[idx], color.r, color.g, color.b, a);
            }
        }

        logical_adv
    }
}

type ShadowCacheKey = (i32, i32, u32, i32, i32, u32, u8);

struct CachedShadowMask {
    key: ShadowCacheKey,
    /// Relative `(px - x, py - y, alpha)` exterior shadow fringe pixels.
    pixels: Vec<(i16, i16, u8)>,
}

const MAX_SHADOW_CACHE: usize = 4;


#[inline]
fn union_rects(a: Option<[usize; 4]>, b: Option<[usize; 4]>) -> Option<[usize; 4]> {
    match (a, b) {
        (Some([ax0, ay0, ax1, ay1]), Some([bx0, by0, bx1, by1])) => {
            Some([ax0.min(bx0), ay0.min(by0), ax1.max(bx1), ay1.max(by1)])
        }
        (Some(r), None) | (None, Some(r)) => Some(r),
        (None, None) => None,
    }
}

/// Premultiplied-BGRA drawing surface with logical `1920x1080` coordinates mapped directly
/// onto a native-resolution physical pixel buffer (`width x height`) and exact dirty-rect tracking.
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    scale_x: f32,
    scale_y: f32,
    scale: f32,
    pub pixels: Vec<u32>,
    dirty_rect: Option<[usize; 4]>,
    shadow_cache: Vec<CachedShadowMask>,
}

impl Canvas {
    pub fn new() -> Self {
        Self::new_sized(CANVAS_W, CANVAS_H)
    }

    pub fn new_sized(width: usize, height: usize) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let sx = w as f32 / CANVAS_W as f32;
        let sy = h as f32 / CANVAS_H as f32;
        Self {
            width: w,
            height: h,
            scale_x: sx,
            scale_y: sy,
            scale: sx.min(sy),
            pixels: vec![0u32; w * h],
            dirty_rect: None,
            shadow_cache: Vec::with_capacity(MAX_SHADOW_CACHE),
        }
    }

    /// Resizes the physical backing buffer if `(width, height)` changed. Returns `true` if resized.
    pub fn resize(&mut self, width: usize, height: usize) -> bool {
        let w = width.max(1);
        let h = height.max(1);
        if self.width == w && self.height == h {
            return false;
        }
        self.width = w;
        self.height = h;
        self.scale_x = w as f32 / CANVAS_W as f32;
        self.scale_y = h as f32 / CANVAS_H as f32;
        self.scale = self.scale_x.min(self.scale_y);
        self.pixels = vec![0u32; w * h];
        self.dirty_rect = None;
        self.shadow_cache.clear();
        true
    }

    #[inline(always)]
    fn px_x(&self, x: i32) -> i32 {
        (x as f32 * self.scale_x).round() as i32
    }

    #[inline(always)]
    fn px_y(&self, y: i32) -> i32 {
        (y as f32 * self.scale_y).round() as i32
    }

    #[inline(always)]
    fn px_xf(&self, x: f32) -> f32 {
        x * self.scale_x
    }

    #[inline(always)]
    fn px_yf(&self, y: f32) -> f32 {
        y * self.scale_y
    }

    /// Maps logical `(x, y, w, h)` by snapping both edges independently so adjacent panels/rows
    /// meet seamlessly with zero 1-pixel gaps at fractional resolutions (e.g. 1440p `4/3` scale).
    #[inline(always)]
    fn px_rect(&self, x: i32, y: i32, w: i32, h: i32) -> (i32, i32, i32, i32) {
        let rx0 = self.px_x(x);
        let ry0 = self.px_y(y);
        let mut rx1 = self.px_x(x + w);
        let mut ry1 = self.px_y(y + h);
        if w > 0 && rx1 <= rx0 {
            rx1 = rx0 + 1;
        }
        if h > 0 && ry1 <= ry0 {
            ry1 = ry0 + 1;
        }
        (rx0, ry0, rx1 - rx0, ry1 - ry0)
    }

    pub fn clear(&mut self) {
        self.pixels.fill(0);
        self.dirty_rect = None;
    }

    /// Clears only `[x0, y0, x1, y1]` (half-open physical pixels) to transparent black.
    pub fn clear_rect(&mut self, [x0, y0, x1, y1]: [usize; 4]) {
        let cw = self.width;
        let ch = self.height;
        let x0 = x0.min(cw);
        let y0 = y0.min(ch);
        let x1 = x1.min(cw);
        let y1 = y1.min(ch);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        if x0 == 0 && x1 == cw {
            self.pixels[y0 * cw..y1 * cw].fill(0);
        } else {
            for py in y0..y1 {
                let row = py * cw;
                self.pixels[row + x0..row + x1].fill(0);
            }
        }
    }

    /// Expands this frame's dirty bounding rectangle by half-open physical `[x0, y0, x1, y1]`.
    #[inline]
    pub fn mark_dirty(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        let cx0 = x0.clamp(0, self.width as i32) as usize;
        let cy0 = y0.clamp(0, self.height as i32) as usize;
        let cx1 = x1.clamp(0, self.width as i32) as usize;
        let cy1 = y1.clamp(0, self.height as i32) as usize;
        if cx0 >= cx1 || cy0 >= cy1 {
            return;
        }
        self.dirty_rect = Some(match self.dirty_rect {
            Some([ax0, ay0, ax1, ay1]) => [ax0.min(cx0), ay0.min(cy0), ax1.max(cx1), ay1.max(cy1)],
            None => [cx0, cy0, cx1, cy1],
        });
    }

    #[inline(always)]
    fn blend_px(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || a == 0 {
            return;
        }
        let idx = y as usize * self.width + x as usize;
        self.pixels[idx] = blend_premul(self.pixels[idx], r, g, b, a);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgba) {
        if c.a == 0 || w <= 0 || h <= 0 {
            return;
        }
        let (px, py, pw, ph) = self.px_rect(x, y, w, h);
        let cw = self.width;
        let x0 = px.max(0).min(cw as i32) as usize;
        let y0 = py.max(0).min(self.height as i32) as usize;
        let x1 = (px + pw).clamp(0, cw as i32) as usize;
        let y1 = (py + ph).clamp(0, self.height as i32) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.mark_dirty(x0 as i32, y0 as i32, x1 as i32, y1 as i32);
        let premul = pack_premul(c.r, c.g, c.b, c.a);
        for row_y in y0..y1 {
            let row = &mut self.pixels[row_y * cw + x0..row_y * cw + x1];
            if c.a == 255 {
                row.fill(premul);
            } else {
                for px_val in row {
                    *px_val = if *px_val == 0 {
                        premul
                    } else {
                        blend_premul(*px_val, c.r, c.g, c.b, c.a)
                    };
                }
            }
        }
    }

    /// Fast clipped opaque blit of a logical `w x h` `0xFF_RR_GG_BB` image into the canvas
    /// (1:1 copy at 1080p; smooth bilinear resample into the scaled physical rect at HiDPI).
    pub fn blit_argb_opaque(&mut self, x: i32, y: i32, w: usize, h: usize, src: &[u32]) {
        if w == 0 || h == 0 || src.len() < w * h {
            return;
        }
        let (dx0, dy0, dw, dh) = self.px_rect(x, y, w as i32, h as i32);
        if dw <= 0 || dh <= 0 {
            return;
        }
        let cw = self.width;
        let ch = self.height;
        self.mark_dirty(dx0, dy0, dx0 + dw, dy0 + dh);
        if dw as usize == w && dh as usize == h {
            for sy in 0..h {
                let dy = dy0 + sy as i32;
                if dy < 0 || dy >= ch as i32 {
                    continue;
                }
                let src_row = sy * w;
                let dst_row = dy as usize * cw;
                for sx in 0..w {
                    let dx = dx0 + sx as i32;
                    if dx < 0 || dx >= cw as i32 {
                        continue;
                    }
                    self.pixels[dst_row + dx as usize] = src[src_row + sx] | 0xFF00_0000;
                }
            }
            return;
        }
        let dw_u = dw as usize;
        let dh_u = dh as usize;
        let sx_step = w as f32 / dw_u as f32;
        let sy_step = h as f32 / dh_u as f32;
        for ry in 0..dh_u {
            let dy = dy0 + ry as i32;
            if dy < 0 || dy >= ch as i32 {
                continue;
            }
            let fy = (ry as f32 + 0.5) * sy_step - 0.5;
            let sy0 = (fy.floor() as isize).clamp(0, h as isize - 1) as usize;
            let sy1 = (sy0 + 1).min(h - 1);
            let wy = (fy - fy.floor()).clamp(0.0, 1.0);
            let dst_row = dy as usize * cw;
            for rx in 0..dw_u {
                let dx = dx0 + rx as i32;
                if dx < 0 || dx >= cw as i32 {
                    continue;
                }
                let fx = (rx as f32 + 0.5) * sx_step - 0.5;
                let sx0 = (fx.floor() as isize).clamp(0, w as isize - 1) as usize;
                let sx1 = (sx0 + 1).min(w - 1);
                let wx = (fx - fx.floor()).clamp(0.0, 1.0);
                self.pixels[dst_row + dx as usize] =
                    sample_argb_bilinear(src, w, sx0, sy0, sx1, sy1, wx, wy) | 0xFF00_0000;
            }
        }
    }

    /// GTA `CommonMenu` / `Gradient_Nav` clean vertical shading (1:1 GTA V sprite profile).
    pub fn fill_gradient_nav(&mut self, x: i32, y: i32, w: i32, h: i32, base: Rgba, gradients: bool) {
        if !gradients {
            self.fill_rect(x, y, w, h, base);
            return;
        }
        let (px, py, pw, ph) = self.px_rect(x, y, w, h);
        let cw = self.width;
        let x0 = px.max(0).min(cw as i32) as usize;
        let y0 = py.max(0).min(self.height as i32) as usize;
        let x1 = (px + pw).clamp(0, cw as i32) as usize;
        let y1 = (py + ph).clamp(0, self.height as i32) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.mark_dirty(x0 as i32, y0 as i32, x1 as i32, y1 as i32);
        let hf = ph.max(1) as f32;
        for row_y in y0..y1 {
            let t = ((row_y as i32 - py) as f32 / hf).clamp(0.0, 1.0);
            // CommonMenu/Gradient_Nav reads almost flat in-game: a gentle 1.00x -> 0.86x falloff.
            let mul = 1.0 - 0.14 * t;
            let r = (f32::from(base.r) * mul).clamp(0.0, 255.0) as u8;
            let g = (f32::from(base.g) * mul).clamp(0.0, 255.0) as u8;
            let b = (f32::from(base.b) * mul).clamp(0.0, 255.0) as u8;
            let row = &mut self.pixels[row_y * cw + x0..row_y * cw + x1];
            for px_val in row {
                *px_val = blend_premul(*px_val, r, g, b, base.a);
            }
        }
    }

    /// GTA `CommonMenu` / `Gradient_Bgd` dark translucent gradient (`Menu.cpp` line 439).
    pub fn fill_gradient_bg(&mut self, x: i32, y: i32, w: i32, h: i32, base: Rgba, gradients: bool) {
        if !gradients || base.r >= 20 || base.g >= 20 || base.b >= 20 {
            self.fill_rect(x, y, w, h, base);
            return;
        }
        let (px, py, pw, ph) = self.px_rect(x, y, w, h);
        let cw = self.width;
        let x0 = px.max(0).min(cw as i32) as usize;
        let y0 = py.max(0).min(self.height as i32) as usize;
        let x1 = (px + pw).clamp(0, cw as i32) as usize;
        let y1 = (py + ph).clamp(0, self.height as i32) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.mark_dirty(x0 as i32, y0 as i32, x1 as i32, y1 as i32);
        let hf = ph.max(1) as f32;
        for row_y in y0..y1 {
            let t = ((row_y as i32 - py) as f32 / hf).clamp(0.0, 1.0);
            // CommonMenu/Gradient_Bgd carries its own alpha: the world stays clearly visible
            // through the list in real GotTwoApples (~70% at the top easing to ~60% at the bottom).
            let a = (f32::from(base.a) * (0.90 - 0.14 * t)).clamp(0.0, 255.0) as u8;
            let row = &mut self.pixels[row_y * cw + x0..row_y * cw + x1];
            for px_val in row {
                *px_val = blend_premul(*px_val, 0, 0, 0, a);
            }
        }
    }

    /// Scaleform `MP_MENU_GLARE` as seen on GotTwoApples's titlebox: a large wireframe globe
    /// (rim, equator, two latitudes, curved meridians) in thick translucent darker strokes,
    /// sitting right of centre and clipped by the box, under a soft diagonal sheen.
    /// The meridians turn slowly (in-game they follow the camera heading).
    pub fn draw_titlebox_glare(&mut self, x: i32, y: i32, w: i32, h: i32, phase: f32) {
        let (x, y, w, h) = self.px_rect(x, y, w, h);
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.width as i32);
        let y1 = (y + h).min(self.height as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.mark_dirty(x0, y0, x1, y1);
        let wf = w.max(1) as f32;
        let hf = h.max(1) as f32;

        let gx = x as f32 + wf * 0.80;
        let gy = y as f32 + hf * 0.47;
        let gr = hf * 0.64;
        let half_stroke = (hf * 0.026).max(1.2 * self.scale);
        let max_r = gr + half_stroke + 1.0;
        let max_r_sq = max_r * max_r;
        let spin = (phase / 0.15).floor() * 0.15 * 0.25;
        // Visible meridian offsets (front hemisphere only), 60 degrees apart.
        let mut meridians = [0.0f32; 6];
        let mut m_len = 0usize;
        for k in 0..6 {
            let lon = spin + k as f32 * std::f32::consts::FRAC_PI_3;
            if lon.cos() > 0.0 {
                meridians[m_len] = lon.sin();
                m_len += 1;
            }
        }
        let meridians = &meridians[..m_len];

        for py in y0..y1 {
            let v = (py - y) as f32 / hf;
            let top = (1.0 - v).powi(3) * 0.10;
            let dy = py as f32 + 0.5 - gy;
            let dy_sq = dy * dy;
            let chord = (gr * gr - dy_sq).max(0.0).sqrt();
            for px in x0..x1 {
                let u = (px - x) as f32 / wf;

                // Soft sheen: brighter upper band plus a broad diagonal highlight.
                let diag = u * 0.8 + v * 0.6 - 0.55;
                let sheen = if diag.abs() < 0.85 {
                    (-diag * diag * 7.0).exp() * 0.08
                } else {
                    0.0
                };
                let light = top + sheen;
                if light > 0.01 {
                    self.blend_px(px, py, 255, 255, 255, (light * 255.0) as u8);
                }

                // Wireframe globe strokes (distance-to-line coverage, anti-aliased).
                let dx = px as f32 + 0.5 - gx;
                let d_sq = dx * dx + dy_sq;
                if d_sq > max_r_sq {
                    continue;
                }
                let d = d_sq.sqrt();
                let mut dist = (d - gr).abs();
                if d < gr {
                    dist = dist.min(dy.abs()); // equator
                    dist = dist.min((dy.abs() - gr * 0.5).abs()); // latitudes
                    for &s in meridians {
                        dist = dist.min((dx - s * chord).abs());
                    }
                }
                let cov = (half_stroke + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, 0, 0, 0, (cov * 34.0) as u8);
                }
            }
        }
    }

    /// Anti-aliased filled circle (for GotTwoApples's iconic green/red rank-globe toggle & Gamepad buttons).
    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: Rgba) {
        let cx = self.px_xf(cx);
        let cy = self.px_yf(cy);
        let radius = radius * self.scale;
        let x0 = (cx - radius - 1.5).floor() as i32;
        let y0 = (cy - radius - 1.5).floor() as i32;
        let x1 = (cx + radius + 1.5).ceil() as i32;
        let y1 = (cy + radius + 1.5).ceil() as i32;
        self.mark_dirty(x0, y0, x1 + 1, y1 + 1);
        for py in y0..=y1 {
            for px in x0..=x1 {
                let d = ((px as f32 + 0.5 - cx).hypot(py as f32 + 0.5 - cy)) - radius;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let a = (f32::from(color.a) * cov) as u8;
                    self.blend_px(px, py, color.r, color.g, color.b, a);
                }
            }
        }
    }

    /// GotTwoApples's `mprankbadge / rankglobe_21x21_colour` ON (green) / OFF (red) toggle globe.
    /// Colours from `Menu.cpp` lines 1304 & 1314: ON=(102,255,102,250), OFF=(255,102,102,250).
    /// The square 21x21 texture is stretched into GotTwoApples's 0.022 x 0.030 sprite box, so the
    /// globe reads as a slightly wide oval: a solid tinted disc with darker grid lines.
    pub fn draw_rank_globe(&mut self, cx: f32, cy: f32, radius: f32, on: bool) {
        let cx = self.px_xf(cx);
        let cy = self.px_yf(cy);
        let sc = self.scale;
        let (r, g, b): (u8, u8, u8) = if on { (102, 255, 102) } else { (255, 102, 102) };
        let (lr, lg, lb) = (
            (f32::from(r) * 0.58) as u8,
            (f32::from(g) * 0.58) as u8,
            (f32::from(b) * 0.58) as u8,
        );
        let ry = radius * sc;
        let rx = radius * 1.3 * sc;
        let half_line = 0.85f32 * sc; // physical px
        let x0 = (cx - rx - 1.5).floor() as i32;
        let y0 = (cy - ry - 1.5).floor() as i32;
        let x1 = (cx + rx + 1.5).ceil() as i32;
        let y1 = (cy + ry + 1.5).ceil() as i32;
        self.mark_dirty(x0, y0, x1 + 1, y1 + 1);
        for py in y0..=y1 {
            for px in x0..=x1 {
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let nx = dx / rx;
                let ny = dy / ry;
                let n = nx.hypot(ny);
                // Approximate pixel distance to the oval edge for anti-aliasing.
                let edge_px = (1.0 - n) * ry;
                let cov = (edge_px + 0.5).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                self.blend_px(px, py, r, g, b, (250.0 * cov) as u8);

                // Grid: rim, equator, two latitudes, centre meridian, two curved meridians.
                let half_w = (1.0 - ny * ny).max(0.0).sqrt();
                let mut d = edge_px.abs();
                d = d.min(dy.abs());
                d = d.min((dy.abs() - ry * 0.5).abs());
                d = d.min(dx.abs());
                d = d.min((dx.abs() - rx * 0.55 * half_w).abs());
                let line = (half_line + 0.5 - d).clamp(0.0, 1.0) * cov;
                if line > 0.0 {
                    self.blend_px(px, py, lr, lg, lb, (235.0 * line) as u8);
                }
            }
        }
    }

    /// Analytical vector PlayStation (DualSense / DualShock) face-button badge centered on `(cx, cy)`.
    /// Renders a dark circular cap with subtle rim + anti-aliased SDF Cross/Circle/Square/Triangle glyph
    /// (zero font dependency, razor-sharp at 1080p, 1440p & 4K).
    pub(crate) fn draw_ps_button(&mut self, cx: f32, cy: f32, kind: PsGlyph) {
        let cx = self.px_xf(cx);
        let cy = self.px_yf(cy);
        let sc = self.scale;
        const CAP_R: f32 = 11.0;
        let cap_r_phys = CAP_R * sc;
        let x0 = (cx - cap_r_phys - 2.0).floor() as i32;
        let y0 = (cy - cap_r_phys - 2.0).floor() as i32;
        let x1 = (cx + cap_r_phys + 2.0).ceil() as i32;
        let y1 = (cy + cap_r_phys + 2.0).ceil() as i32;
        self.mark_dirty(x0, y0, x1 + 1, y1 + 1);

        let (ir, ig, ib) = match kind {
            PsGlyph::Cross => (112u8, 178u8, 255u8),    // PlayStation Blue Cross
            PsGlyph::Circle => (255u8, 102u8, 102u8),   // PlayStation Coral/Red Circle
            PsGlyph::Square => (236u8, 130u8, 212u8),   // PlayStation Pink Square
            PsGlyph::Triangle => (74u8, 222u8, 165u8),  // PlayStation Mint Triangle
        };

        let inv_sc = 1.0 / sc;
        for py in y0..=y1 {
            for px in x0..=x1 {
                let lx_p = (px as f32 + 0.5) - cx;
                let ly_p = (py as f32 + 0.5) - cy;
                let dist_c = lx_p.hypot(ly_p);
                let cap_cov = (cap_r_phys + 0.5 - dist_c).clamp(0.0, 1.0);
                if cap_cov <= 0.0 {
                    continue;
                }
                // Dark obsidian DualSense cap with crisp subtle rim highlight.
                self.blend_px(px, py, 20, 25, 38, (246.0 * cap_cov) as u8);
                let rim_cov = (0.95 * sc - (dist_c - (cap_r_phys - 0.85 * sc)).abs())
                    .clamp(0.0, 1.0)
                    * cap_cov;
                if rim_cov > 0.0 {
                    self.blend_px(px, py, 226, 232, 240, (92.0 * rim_cov) as u8);
                }

                let lx = lx_p * inv_sc;
                let ly = ly_p * inv_sc;
                let sd = match kind {
                    PsGlyph::Cross => {
                        let d1 = sd_seg(lx, ly, -4.3, -4.3, 4.3, 4.3, 1.15);
                        let d2 = sd_seg(lx, ly, -4.3, 4.3, 4.3, -4.3, 1.15);
                        d1.min(d2)
                    }
                    PsGlyph::Circle => sd_ring(lx, ly, 0.0, 0.0, 4.55, 1.12),
                    PsGlyph::Square => {
                        let outer = sd_round_box(lx, ly, 0.0, 0.0, 4.35, 4.35, 0.55);
                        let inner = sd_round_box(lx, ly, 0.0, 0.0, 2.55, 2.55, 0.25);
                        outer.max(-inner)
                    }
                    PsGlyph::Triangle => {
                        let a = (0.0f32, -4.8f32);
                        let b = (-4.6f32, 3.5f32);
                        let c = (4.6f32, 3.5f32);
                        sd_seg(lx, ly, a.0, a.1, b.0, b.1, 1.05)
                            .min(sd_seg(lx, ly, b.0, b.1, c.0, c.1, 1.05))
                            .min(sd_seg(lx, ly, c.0, c.1, a.0, a.1, 1.05))
                    }
                } * sc;
                let ink_cov = (0.5 - sd).clamp(0.0, 1.0) * cap_cov;
                if ink_cov > 0.0 {
                    self.blend_px(px, py, ir, ig, ib, (255.0 * ink_cov) as u8);
                }
            }
        }
    }

    /// `CommonMenu/shop_arrows_upANDdown`: a flat outline `^` over a `v`, centred on `(cx, cy)`.
    pub fn draw_scroll_arrows(&mut self, cx: f32, cy: f32, c: Rgba) {
        const HALF_W: f32 = 8.0;
        const HALF_H: f32 = 2.6;
        const OFFSET: f32 = 5.0;
        const STROKE: f32 = 2.2;
        for (mid, tip_dir) in [(cy - OFFSET, -1.0f32), (cy + OFFSET, 1.0)] {
            let tip = mid + tip_dir * HALF_H;
            let base = mid - tip_dir * HALF_H;
            self.draw_line(cx - HALF_W, base, cx, tip, STROKE, c);
            self.draw_line(cx, tip, cx + HALF_W, base, STROKE, c);
        }
    }

    /// Anti-aliased solid filled triangle (exact `CommonMenu/arrowleft`, `arrowright`, `shop_arrows_upANDdown`).
    pub fn fill_triangle(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), c: Rgba) {
        if c.a == 0 {
            return;
        }
        let p0 = (self.px_xf(p0.0), self.px_yf(p0.1));
        let p1 = (self.px_xf(p1.0), self.px_yf(p1.1));
        let p2 = (self.px_xf(p2.0), self.px_yf(p2.1));
        let min_x = p0.0.min(p1.0).min(p2.0).floor() as i32 - 1;
        let max_x = p0.0.max(p1.0).max(p2.0).ceil() as i32 + 1;
        let min_y = p0.1.min(p1.1).min(p2.1).floor() as i32 - 1;
        let max_y = p0.1.max(p1.1).max(p2.1).ceil() as i32 + 1;
        let area = (p1.0 - p0.0) * (p2.1 - p0.1) - (p2.0 - p0.0) * (p1.1 - p0.1);
        if area.abs() < 1e-4 {
            return;
        }
        self.mark_dirty(min_x, min_y, max_x + 1, max_y + 1);
        let sign = if area > 0.0 { 1.0 } else { -1.0 };
        let edge_dist = |a: (f32, f32), b: (f32, f32), x: f32, y: f32| -> f32 {
            let ex = b.0 - a.0;
            let ey = b.1 - a.1;
            let len = ex.hypot(ey).max(1e-4);
            ((x - a.0) * ey - (y - a.1) * ex) * (-sign) / len
        };
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                let d0 = edge_dist(p0, p1, fx, fy);
                let d1 = edge_dist(p1, p2, fx, fy);
                let d2 = edge_dist(p2, p0, fx, fy);
                let d = d0.min(d1).min(d2);
                let cov = (d + 0.5).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, c.r, c.g, c.b, (f32::from(c.a) * cov) as u8);
                }
            }
        }
    }

    /// Crisp checkmark (`TICKOL::TICK`) drawn with thick anti-aliased segments.
    pub fn draw_tick(&mut self, cx: f32, cy: f32, size: f32, c: Rgba) {
        self.draw_line(cx - size * 0.55, cy + size * 0.05, cx - size * 0.12, cy + size * 0.48, 2.5, c);
        self.draw_line(cx - size * 0.12, cy + size * 0.48, cx + size * 0.60, cy - size * 0.42, 2.5, c);
    }

    /// Anti-aliased 5-point star glyph for the Favorites category and starred menu options.
    pub fn draw_star(&mut self, cx: f32, cy: f32, outer_r: f32, c: Rgba) {
        let cx = self.px_xf(cx);
        let cy = self.px_yf(cy);
        let outer_r = outer_r * self.scale;
        let inner_r = outer_r * 0.42;
        let min_x = (cx - outer_r - 1.5).floor() as i32;
        let max_x = (cx + outer_r + 1.5).ceil() as i32;
        let min_y = (cy - outer_r - 1.5).floor() as i32;
        let max_y = (cy + outer_r + 1.5).ceil() as i32;
        self.mark_dirty(min_x, min_y, max_x + 1, max_y + 1);
        let mut pts = [(0.0f32, 0.0f32); 10];
        for (i, slot) in pts.iter_mut().enumerate() {
            let ang = -std::f32::consts::FRAC_PI_2 + (i as f32) * std::f32::consts::PI / 5.0;
            let r = if i % 2 == 0 { outer_r } else { inner_r };
            *slot = (cx + r * ang.cos(), cy + r * ang.sin());
        }
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                let mut best = f32::MAX;
                for k in 0..5 {
                    let tip = pts[k * 2];
                    let left = pts[(k * 2 + 9) % 10];
                    let right = pts[(k * 2 + 1) % 10];
                    best = best.min(sd_tri(fx, fy, tip, right, (cx, cy)));
                    best = best.min(sd_tri(fx, fy, tip, (cx, cy), left));
                }
                let cov = (0.5 - best).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, c.r, c.g, c.b, (f32::from(c.a) * cov) as u8);
                }
            }
        }
    }

    pub fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, c: Rgba) {
        let x0 = self.px_xf(x0);
        let y0 = self.px_yf(y0);
        let x1 = self.px_xf(x1);
        let y1 = self.px_yf(y1);
        let thickness = (thickness * self.scale).max(1.0);
        let half = thickness * 0.5;
        let min_x = (x0.min(x1) - half - 1.5).floor() as i32;
        let max_x = (x0.max(x1) + half + 1.5).ceil() as i32;
        let min_y = (y0.min(y1) - half - 1.5).floor() as i32;
        let max_y = (y0.max(y1) + half + 1.5).ceil() as i32;
        self.mark_dirty(min_x, min_y, max_x + 1, max_y + 1);
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len2 = (dx * dx + dy * dy).max(1e-4);
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                let t = (((fx - x0) * dx + (fy - y0) * dy) / len2).clamp(0.0, 1.0);
                let dist = (fx - (x0 + t * dx)).hypot(fy - (y0 + t * dy));
                let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, c.r, c.g, c.b, (f32::from(c.a) * cov) as u8);
                }
            }
        }
    }

    /// Solid `CommonMenu` arrow triangle (dir: 0=up, 1=down, 2=left, 3=right).
    pub fn draw_chevron(&mut self, cx: f32, cy: f32, size: f32, dir: u8, c: Rgba) {
        match dir {
            0 => self.fill_triangle(
                (cx, cy - size * 0.55),
                (cx - size * 0.95, cy + size * 0.45),
                (cx + size * 0.95, cy + size * 0.45),
                c,
            ),
            1 => self.fill_triangle(
                (cx, cy + size * 0.55),
                (cx - size * 0.95, cy - size * 0.45),
                (cx + size * 0.95, cy - size * 0.45),
                c,
            ),
            2 => self.fill_triangle(
                (cx - size * 0.55, cy),
                (cx + size * 0.50, cy - size * 0.85),
                (cx + size * 0.50, cy + size * 0.85),
                c,
            ),
            _ => self.fill_triangle(
                (cx + size * 0.55, cy),
                (cx - size * 0.50, cy - size * 0.85),
                (cx - size * 0.50, cy + size * 0.85),
                c,
            ),
        }
    }

    /// Anti-aliased SDF rounded rectangle with equal corner radius `r`.
    pub fn fill_rounded_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: f32, c: Rgba) {
        self.fill_rounded_rect_corners(x, y, w, h, r, r, r, r, c);
    }

    /// Anti-aliased SDF rounded rectangle with independent corner radii `(tl, tr, br, bl)`.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect_corners(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        tl: f32,
        tr: f32,
        br: f32,
        bl: f32,
        c: Rgba,
    ) {
        if c.a == 0 || w <= 0 || h <= 0 {
            return;
        }
        let (x, y, w, h) = self.px_rect(x, y, w, h);
        let sc = self.scale;
        let max_r = (w.min(h) as f32) * 0.5;
        let tl = (tl * sc).clamp(0.0, max_r);
        let tr = (tr * sc).clamp(0.0, max_r);
        let br = (br * sc).clamp(0.0, max_r);
        let bl = (bl * sc).clamp(0.0, max_r);

        let cw = self.width;
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(cw as i32);
        let y1 = (y + h).min(self.height as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.mark_dirty(x0, y0, x1, y1);

        let top_band = y + tl.max(tr).ceil() as i32 + 1;
        let bot_band = (y + h) - bl.max(br).ceil() as i32 - 1;
        let fx = x as f32;
        let fy = y as f32;
        let fw = w as f32;
        let fh = h as f32;
        let premul = pack_premul(c.r, c.g, c.b, c.a);

        for py in y0..y1 {
            if py >= top_band && py < bot_band {
                let row = &mut self.pixels[py as usize * cw + x0 as usize..py as usize * cw + x1 as usize];
                if c.a == 255 {
                    row.fill(premul);
                } else {
                    for px_val in row {
                        *px_val = if *px_val == 0 {
                            premul
                        } else {
                            blend_premul(*px_val, c.r, c.g, c.b, c.a)
                        };
                    }
                }
                continue;
            }
            let pfy = py as f32 + 0.5;
            let row_off = py as usize * cw;
            for px in x0..x1 {
                let sdf = rounded_box_sdf(px as f32 + 0.5, pfy, fx, fy, fw, fh, tl, tr, br, bl);
                let cov = (0.5 - sdf).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let a = (f32::from(c.a) * cov + 0.5) as u8;
                let idx = row_off + px as usize;
                self.pixels[idx] = blend_premul(self.pixels[idx], c.r, c.g, c.b, a);
            }
        }
    }

    /// Smooth vertical or diagonal gradient clipped to an anti-aliased SDF rounded rectangle.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_gradient(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        tl: f32,
        tr: f32,
        br: f32,
        bl: f32,
        c0: Rgba,
        c1: Rgba,
        diagonal: bool,
    ) {
        if (c0.a == 0 && c1.a == 0) || w <= 0 || h <= 0 {
            return;
        }
        let (x, y, w, h) = self.px_rect(x, y, w, h);
        let sc = self.scale;
        let max_r = (w.min(h) as f32) * 0.5;
        let tl = (tl * sc).clamp(0.0, max_r);
        let tr = (tr * sc).clamp(0.0, max_r);
        let br = (br * sc).clamp(0.0, max_r);
        let bl = (bl * sc).clamp(0.0, max_r);

        let cw = self.width;
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(cw as i32);
        let y1 = (y + h).min(self.height as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.mark_dirty(x0, y0, x1, y1);

        let fx = x as f32;
        let fy = y as f32;
        let fw = w as f32;
        let fh = h as f32;
        let top_band = y + tl.max(tr).ceil() as i32 + 1;
        let bot_band = (y + h) - bl.max(br).ceil() as i32 - 1;

        for py in y0..y1 {
            let pfy = py as f32 + 0.5;
            let v = ((pfy - fy) / fh).clamp(0.0, 1.0);
            let row_off = py as usize * cw;
            let interior_row = py >= top_band && py < bot_band;
            for px in x0..x1 {
                let cov = if interior_row {
                    1.0
                } else {
                    let sdf = rounded_box_sdf(px as f32 + 0.5, pfy, fx, fy, fw, fh, tl, tr, br, bl);
                    (0.5 - sdf).clamp(0.0, 1.0)
                };
                if cov <= 0.0 {
                    continue;
                }
                let t = if diagonal {
                    let u = ((px as f32 + 0.5 - fx) / fw).clamp(0.0, 1.0);
                    (u * 0.36 + v * 0.64).clamp(0.0, 1.0)
                } else {
                    v
                };
                let r = lerp_u8(c0.r, c1.r, t);
                let g = lerp_u8(c0.g, c1.g, t);
                let b = lerp_u8(c0.b, c1.b, t);
                let base_a = lerp_u8(c0.a, c1.a, t);
                let a = (f32::from(base_a) * cov + 0.5) as u8;
                let idx = row_off + px as usize;
                self.pixels[idx] = blend_premul(self.pixels[idx], r, g, b, a);
            }
        }
    }

    /// Anti-aliased SDF rounded border stroke inset inside `(x, y, w, h)`.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        tl: f32,
        tr: f32,
        br: f32,
        bl: f32,
        thickness: f32,
        c: Rgba,
    ) {
        if c.a == 0 || w <= 0 || h <= 0 || thickness <= 0.0 {
            return;
        }
        let (x, y, w, h) = self.px_rect(x, y, w, h);
        let sc = self.scale;
        let thickness = (thickness * sc).max(1.0);
        let max_r = (w.min(h) as f32) * 0.5;
        let tl = (tl * sc).clamp(0.0, max_r);
        let tr = (tr * sc).clamp(0.0, max_r);
        let br = (br * sc).clamp(0.0, max_r);
        let bl = (bl * sc).clamp(0.0, max_r);

        let cw = self.width;
        let x0 = (x - 1).max(0);
        let y0 = (y - 1).max(0);
        let x1 = (x + w + 1).min(cw as i32);
        let y1 = (y + h + 1).min(self.height as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.mark_dirty(x0, y0, x1, y1);

        let fx = x as f32;
        let fy = y as f32;
        let fw = w as f32;
        let fh = h as f32;
        let half_t = thickness * 0.5;
        let inset_skip_y0 = y + tl.max(tr).ceil() as i32 + thickness.ceil() as i32 + 2;
        let inset_skip_y1 = (y + h) - bl.max(br).ceil() as i32 - thickness.ceil() as i32 - 2;
        let skip_x0 = x + thickness.ceil() as i32 + 2;
        let skip_x1 = (x + w) - thickness.ceil() as i32 - 2;

        for py in y0..y1 {
            let pfy = py as f32 + 0.5;
            let row_off = py as usize * cw;
            let can_skip_mid = py >= inset_skip_y0 && py < inset_skip_y1 && skip_x0 < skip_x1;
            let mut px = x0;
            while px < x1 {
                if can_skip_mid && px == skip_x0 {
                    px = skip_x1;
                    continue;
                }
                let sdf = rounded_box_sdf(px as f32 + 0.5, pfy, fx, fy, fw, fh, tl, tr, br, bl);
                let ring = (sdf + half_t).abs() - half_t;
                let cov = (0.5 - ring).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let a = (f32::from(c.a) * cov + 0.5) as u8;
                    let idx = row_off + px as usize;
                    self.pixels[idx] = blend_premul(self.pixels[idx], c.r, c.g, c.b, a);
                }
                px += 1;
            }
        }
    }

    /// Soft ambient Gaussian-like drop shadow behind a rounded card (only shades exterior fringe).
    /// Caches up to 4 precomputed card-shadow masks so repeated frames skip SDF `hypot()` math.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_soft_shadow(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        r: f32,
        dx: i32,
        dy: i32,
        blur: f32,
        max_alpha: u8,
    ) {
        if max_alpha == 0 || w <= 0 || h <= 0 || blur <= 0.5 {
            return;
        }
        let (x, y, w, h) = self.px_rect(x, y, w, h);
        let sc = self.scale;
        let r = r * sc;
        let dx = (dx as f32 * self.scale_x).round() as i32;
        let dy = (dy as f32 * self.scale_y).round() as i32;
        let blur = blur * sc;
        let sx = x + dx;
        let sy = y + dy;
        let pad = blur.ceil() as i32 + 2;
        let cw = self.width;
        let ch = self.height;
        let x0 = (sx - pad).max(0);
        let y0 = (sy - pad).max(0);
        let x1 = (sx + w + pad).min(cw as i32);
        let y1 = (sy + h + pad).min(ch as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.mark_dirty(x0, y0, x1, y1);

        let rc = r.clamp(0.0, (w.min(h) as f32) * 0.5);
        let key: ShadowCacheKey = (w, h, rc.to_bits(), dx, dy, blur.to_bits(), max_alpha);
        if let Some(pos) = self.shadow_cache.iter().position(|c| c.key == key) {
            let last = self.shadow_cache.len() - 1;
            if pos != last {
                self.shadow_cache.swap(pos, last);
            }
            let cached_len = self.shadow_cache[last].pixels.len();
            for i in 0..cached_len {
                let (rx, ry, a) = self.shadow_cache[last].pixels[i];
                let px = x + i32::from(rx);
                let py = y + i32::from(ry);
                if px >= 0 && py >= 0 && px < cw as i32 && py < ch as i32 {
                    let idx = py as usize * cw + px as usize;
                    self.pixels[idx] = blend_premul(self.pixels[idx], 0, 0, 0, a);
                }
            }
            return;
        }

        // Compute shadow mask once in card-local physical coordinates `(0, 0, w, h)` and cache it.
        let fx = dx as f32;
        let fy = dy as f32;
        let fw = w as f32;
        let fh = h as f32;
        let card_in_x0 = rc.ceil() as i32 + 2;
        let card_in_x1 = w - rc.ceil() as i32 - 2;
        let card_in_y0 = rc.ceil() as i32 + 2;
        let card_in_y1 = h - rc.ceil() as i32 - 2;
        let lx0 = dx - pad;
        let ly0 = dy - pad;
        let lx1 = dx + w + pad;
        let ly1 = dy + h + pad;

        let mut cached = Vec::with_capacity(((w + h) * pad * 2).max(256) as usize);
        for ry in ly0..ly1 {
            let pfy = ry as f32 + 0.5;
            let py = y + ry;
            let py_ok = py >= 0 && py < ch as i32;
            let row_off = if py_ok { py as usize * cw } else { 0 };
            let skip_row = ry >= card_in_y0 && ry < card_in_y1 && card_in_x0 < card_in_x1;
            let mut rx = lx0;
            while rx < lx1 {
                if skip_row && rx == card_in_x0 {
                    rx = card_in_x1;
                    continue;
                }
                let sdf = rounded_box_sdf(rx as f32 + 0.5, pfy, fx, fy, fw, fh, rc, rc, rc, rc);
                if sdf < blur {
                    let t = (sdf.max(0.0)) / blur;
                    let falloff = (1.0 - t) * (1.0 - t);
                    let a = (f32::from(max_alpha) * falloff * 0.85) as u8;
                    if a > 0 {
                        if let (Ok(rx16), Ok(ry16)) = (i16::try_from(rx), i16::try_from(ry)) {
                            cached.push((rx16, ry16, a));
                        }
                        if py_ok {
                            let px = x + rx;
                            if px >= 0 && px < cw as i32 {
                                let idx = row_off + px as usize;
                                self.pixels[idx] = blend_premul(self.pixels[idx], 0, 0, 0, a);
                            }
                        }
                    }
                }
                rx += 1;
            }
        }
        if self.shadow_cache.len() >= MAX_SHADOW_CACHE {
            self.shadow_cache.remove(0);
        }
        self.shadow_cache.push(CachedShadowMask { key, pixels: cached });
    }

    /// Rounded-corner opaque blit for 320x180 preview card PNG artwork (bilinearly resampled at HiDPI).
    pub fn blit_argb_rounded(&mut self, x: i32, y: i32, w: usize, h: usize, r: f32, src: &[u32]) {
        if w == 0 || h == 0 || src.len() < w * h {
            return;
        }
        let (dx0, dy0, dw, dh) = self.px_rect(x, y, w as i32, h as i32);
        if dw <= 0 || dh <= 0 {
            return;
        }
        let cw = self.width;
        let ch = self.height;
        self.mark_dirty(dx0, dy0, dx0 + dw, dy0 + dh);
        let dw_u = dw as usize;
        let dh_u = dh as usize;
        let fx = dx0 as f32;
        let fy = dy0 as f32;
        let fw = dw_u as f32;
        let fh = dh_u as f32;
        let rc = (r * self.scale).clamp(0.0, fw.min(fh) * 0.5);
        let rc_i = rc.ceil() as usize + 1;
        let same_size = dw_u == w && dh_u == h;
        let sx_step = w as f32 / dw_u as f32;
        let sy_step = h as f32 / dh_u as f32;

        for ry in 0..dh_u {
            let dy = dy0 + ry as i32;
            if dy < 0 || dy >= ch as i32 {
                continue;
            }
            let dst_row = dy as usize * cw;
            let corner_row = ry < rc_i || ry + rc_i >= dh_u;
            let pfy = dy as f32 + 0.5;
            let (sy0, sy1, wy) = if same_size {
                (ry, ry, 0.0)
            } else {
                let fy_s = (ry as f32 + 0.5) * sy_step - 0.5;
                let s0 = (fy_s.floor() as isize).clamp(0, h as isize - 1) as usize;
                (s0, (s0 + 1).min(h - 1), (fy_s - fy_s.floor()).clamp(0.0, 1.0))
            };
            let src_row = sy0 * w;
            for rx in 0..dw_u {
                let dx = dx0 + rx as i32;
                if dx < 0 || dx >= cw as i32 {
                    continue;
                }
                let px = if same_size {
                    src[src_row + rx]
                } else {
                    let fx_s = (rx as f32 + 0.5) * sx_step - 0.5;
                    let sx0 = (fx_s.floor() as isize).clamp(0, w as isize - 1) as usize;
                    let sx1 = (sx0 + 1).min(w - 1);
                    let wx = (fx_s - fx_s.floor()).clamp(0.0, 1.0);
                    sample_argb_bilinear(src, w, sx0, sy0, sx1, sy1, wx, wy)
                };
                if !corner_row || (rx >= rc_i && rx + rc_i < dw_u) {
                    self.pixels[dst_row + dx as usize] = px | 0xFF00_0000;
                } else {
                    let sdf = rounded_box_sdf(dx as f32 + 0.5, pfy, fx, fy, fw, fh, rc, rc, rc, rc);
                    let cov = (0.5 - sdf).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let pr = ((px >> 16) & 0xFF) as u8;
                        let pg = ((px >> 8) & 0xFF) as u8;
                        let pb = (px & 0xFF) as u8;
                        let a = (255.0 * cov + 0.5) as u8;
                        let idx = dst_row + dx as usize;
                        self.pixels[idx] = blend_premul(self.pixels[idx], pr, pg, pb, a);
                    }
                }
            }
        }
    }

    /// Blits a square `size x size` physical alpha-coverage mask tinted with `c` centered at logical `(cx, cy)`.
    pub fn blit_alpha_mask(&mut self, cx: i32, cy: i32, size: usize, mask: &[u8], c: Rgba) {
        if c.a == 0 || size == 0 || mask.len() < size * size {
            return;
        }
        let pcx = self.px_x(cx);
        let pcy = self.px_y(cy);
        let ox = pcx - (size as i32) / 2;
        let oy = pcy - (size as i32) / 2;
        let cw = self.width as i32;
        let ch = self.height as i32;
        self.mark_dirty(ox, oy, ox + size as i32, oy + size as i32);
        let ca = u32::from(c.a);
        for sy in 0..size {
            let py = oy + sy as i32;
            if py < 0 || py >= ch {
                continue;
            }
            let row_off = sy * size;
            for sx in 0..size {
                let m = mask[row_off + sx];
                if m == 0 {
                    continue;
                }
                let px = ox + sx as i32;
                if px < 0 || px >= cw {
                    continue;
                }
                let a = ((u32::from(m) * ca + 127) / 255) as u8;
                if a > 0 {
                    self.blend_px(px, py, c.r, c.g, c.b, a);
                }
            }
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_argb_bilinear(
    src: &[u32],
    w: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    wx: f32,
    wy: f32,
) -> u32 {
    let p00 = src[y0 * w + x0];
    let p10 = src[y0 * w + x1];
    let p01 = src[y1 * w + x0];
    let p11 = src[y1 * w + x1];
    let ch = |shift: u32| -> u32 {
        let c00 = ((p00 >> shift) & 0xFF) as f32;
        let c10 = ((p10 >> shift) & 0xFF) as f32;
        let c01 = ((p01 >> shift) & 0xFF) as f32;
        let c11 = ((p11 >> shift) & 0xFF) as f32;
        let top = c00 + (c10 - c00) * wx;
        let bot = c01 + (c11 - c01) * wx;
        ((top + (bot - top) * wy + 0.5).clamp(0.0, 255.0)) as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Exact Inigo Quilez SDF for a rounded rectangle with independent corner radii `(tl, tr, br, bl)`.
#[inline(always)]
fn rounded_box_sdf(
    px: f32,
    py: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    tl: f32,
    tr: f32,
    br: f32,
    bl: f32,
) -> f32 {
    let hx = w * 0.5;
    let hy = h * 0.5;
    let rx = px - (x + hx);
    let ry = py - (y + hy);
    let r = if rx < 0.0 {
        if ry < 0.0 { tl } else { bl }
    } else if ry < 0.0 {
        tr
    } else {
        br
    };
    let qx = rx.abs() - hx + r;
    let qy = ry.abs() - hy + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline(always)]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t + 0.5).clamp(0.0, 255.0) as u8
}

#[inline(always)]
fn color_luma(c: Rgba) -> f32 {
    0.299 * f32::from(c.r) + 0.587 * f32::from(c.g) + 0.114 * f32::from(c.b)
}

#[inline(always)]
fn mix_rgba(a: Rgba, b: Rgba, t: f32, alpha: u8) -> Rgba {
    Rgba::new(
        lerp_u8(a.r, b.r, t),
        lerp_u8(a.g, b.g, t),
        lerp_u8(a.b, b.b, t),
        alpha,
    )
}

/// Palette for the modern menu and the cards that share its look (toasts, previews, prompts).
///
/// Deliberately neutral: near-black surfaces, off-white text, a light selection bar, and a
/// single accent colour taken from the theme's `accent` (or its title colour). Themes change
/// the accent, not the whole surface, so nothing turns into neon.
#[derive(Clone, Copy, Debug)]
struct ModernPalette {
    head_top: Rgba,
    head_bot: Rgba,
    foot_top: Rgba,
    foot_bot: Rgba,
    foot_text: Rgba,
    body_bg: Rgba,
    /// Hairline around cards.
    border: Rgba,
    sel_bg: Rgba,
    sel_text: Rgba,
    row_text: Rgba,
    row_muted: Rgba,
    break_text: Rgba,
    break_line: Rgba,
    /// The one accent colour (top strip, checkboxes, eyebrow text).
    accent: Rgba,
    /// Accent tuned for text on the dark header.
    accent_text: Rgba,
    /// Readable colour on top of `accent` (checkbox ticks).
    on_accent: Rgba,
    title_text: Rgba,
}

fn derive_modern_palette(cfg: &super::config::MenyooConfig) -> ModernPalette {
    // Accent: the theme's accent, unless it is too dark or too grey to read as a colour, in
    // which case the title-box colour is tried, then a calm default blue.
    let chroma = |c: Rgba| i32::from(c.r.max(c.g).max(c.b)) - i32::from(c.r.min(c.g).min(c.b));
    let usable = |c: Rgba| chroma(c) > 40 && color_luma(c) > 60.0;
    let base = if usable(cfg.accent) {
        cfg.accent
    } else if usable(cfg.titlebox) {
        cfg.titlebox
    } else {
        Rgba::new(93, 182, 229, 255)
    };
    // Take the edge off fully saturated theme colours (pure cyan, magenta...).
    let accent = mix_rgba(base, Rgba::new(150, 150, 150, 255), 0.18, 255);
    let accent_text = mix_rgba(accent, Rgba::new(255, 255, 255, 255), 0.15, 255);
    let on_accent = if color_luma(accent) > 140.0 {
        Rgba::new(12, 13, 15, 255)
    } else {
        Rgba::new(250, 250, 250, 255)
    };

    let head = Rgba::new(9, 10, 12, 242);
    let body_bg = Rgba::new(16, 17, 20, 230);

    // Option text: keep a deliberately coloured text theme, otherwise a soft off-white.
    let opt_chroma = chroma(cfg.optiontext);
    let row_text = if opt_chroma < 20 && cfg.optiontext.r > 200 {
        Rgba::new(226, 227, 230, 250)
    } else {
        cfg.optiontext
    };
    let title_text = if chroma(cfg.titletext) < 20 {
        Rgba::new(246, 246, 247, 255)
    } else {
        cfg.titletext
    };

    ModernPalette {
        head_top: head,
        head_bot: head,
        foot_top: head,
        foot_bot: head,
        foot_text: Rgba::new(138, 141, 148, 245),
        body_bg,
        border: Rgba::new(255, 255, 255, 20),
        sel_bg: Rgba::new(238, 239, 241, 252),
        sel_text: Rgba::new(12, 13, 15, 255),
        row_text,
        row_muted: Rgba::new(150, 153, 160, 235),
        break_text: Rgba::new(118, 122, 130, 240),
        break_line: Rgba::new(255, 255, 255, 16),
        accent,
        accent_text,
        on_accent,
        title_text,
    }
}

/// Version badge shown in the top-right corner of the menu header (e.g. `V1.1.0`).
pub const TRAINER_VERSION_TAG: &str = concat!("V", env!("CARGO_PKG_VERSION"));

/// Square raster dimension (`18x18`, `15px` optical glyph + `1.5px` AA margin) for Modern UI mini-icons.
const ICON_SZ: usize = 18;

/// Analytical vector PlayStation face-button glyph variants (rendered inside `draw_ps_button`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum PsGlyph {
    Cross,
    Circle,
    Square,
    Triangle,
}

/// Resolves whether the overlay should render PlayStation (PS5/PS4) controller glyphs
/// (`1` = forced Xbox, `2` = forced PlayStation, `0`/Auto = follow live `BRIDGE.pad_kind`).
#[inline]
fn state_use_playstation_glyphs(state: &MenyooState) -> bool {
    match state.cfg.controller_glyphs {
        1 => false,
        2 => true,
        _ => super::menu::BRIDGE
            .pad_kind
            .load(std::sync::atomic::Ordering::Relaxed)
            == 1,
    }
}

/// Built-in 100% original cleanroom vector/SDF icons for Modern Revamp mode.
/// Users can optionally drop custom monochrome/transparent PNG overrides at
/// `<stuff_dir>/icons/<slot>.png` without bundling any external assets in git or releases.
///
/// Menu rows no longer carry icons (only the search prompt draws one), so most slots are
/// unused for now; they are kept so existing icon packs and the SDF set stay intact.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MenuIcon {
    Player,
    Players,
    Vehicle,
    Weapon,
    Teleport,
    Wardrobe,
    Spooner,
    Weather,
    Time,
    Water,
    Zombie,
    Search,
    Settings,
    Vision,
    Anims,
    Stats,
    Missions,
    Plugins,
    Inventory,
    Garage,
    Cinema,
    Bookmark,
    Misc,
}

impl MenuIcon {
    #[cfg(test)]
    const ALL: [Self; 23] = [
        Self::Player,
        Self::Players,
        Self::Vehicle,
        Self::Weapon,
        Self::Teleport,
        Self::Wardrobe,
        Self::Spooner,
        Self::Weather,
        Self::Time,
        Self::Water,
        Self::Zombie,
        Self::Search,
        Self::Settings,
        Self::Vision,
        Self::Anims,
        Self::Stats,
        Self::Missions,
        Self::Plugins,
        Self::Inventory,
        Self::Garage,
        Self::Cinema,
        Self::Bookmark,
        Self::Misc,
    ];

    const fn slot_name(self) -> &'static str {
        match self {
            Self::Player => "player",
            Self::Players => "peds",
            Self::Vehicle => "vehicle",
            Self::Weapon => "weapons",
            Self::Teleport => "teleport",
            Self::Wardrobe => "wardrobe",
            Self::Spooner => "spooner",
            Self::Weather => "world",
            Self::Time => "time",
            Self::Water => "water",
            Self::Zombie => "zombie",
            Self::Search => "search",
            Self::Settings => "settings",
            Self::Vision => "vision",
            Self::Anims => "anims",
            Self::Stats => "stats",
            Self::Missions => "missions",
            Self::Plugins => "plugins",
            Self::Inventory => "inventory",
            Self::Garage => "garage",
            Self::Cinema => "cinema",
            Self::Bookmark => "bookmark",
            Self::Misc => "misc",
        }
    }
}

#[inline(always)]
fn sd_circle(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> f32 {
    (x - cx).hypot(y - cy) - r
}

#[inline(always)]
fn sd_ring(x: f32, y: f32, cx: f32, cy: f32, r: f32, half_t: f32) -> f32 {
    ((x - cx).hypot(y - cy) - r).abs() - half_t
}

#[inline(always)]
fn sd_seg(x: f32, y: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    let pax = x - ax;
    let pay = y - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay).max(1e-5)).clamp(0.0, 1.0);
    (pax - bax * h).hypot(pay - bay * h) - r
}

#[inline(always)]
fn sd_round_box(x: f32, y: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (x - cx).abs() - hx + r;
    let qy = (y - cy).abs() - hy + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline(always)]
fn sd_ellipse(x: f32, y: f32, cx: f32, cy: f32, rx: f32, ry: f32) -> f32 {
    (((x - cx) / rx).hypot((y - cy) / ry) - 1.0) * rx.min(ry)
}

#[inline(always)]
fn sd_tri(x: f32, y: f32, a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    let e0 = (b.0 - a.0, b.1 - a.1);
    let e1 = (c.0 - b.0, c.1 - b.1);
    let e2 = (a.0 - c.0, a.1 - c.1);
    let v0 = (x - a.0, y - a.1);
    let v1 = (x - b.0, y - b.1);
    let v2 = (x - c.0, y - c.1);
    let p = |v: (f32, f32), e: (f32, f32)| -> f32 {
        let t = ((v.0 * e.0 + v.1 * e.1) / (e.0 * e.0 + e.1 * e.1).max(1e-5)).clamp(0.0, 1.0);
        let dx = v.0 - e.0 * t;
        let dy = v.1 - e.1 * t;
        dx * dx + dy * dy
    };
    let s = (e0.0 * e2.1 - e0.1 * e2.0).signum();
    let d0 = p(v0, e0);
    let d1 = p(v1, e1);
    let d2 = p(v2, e2);
    let c0 = s * (v0.0 * e0.1 - v0.1 * e0.0);
    let c1 = s * (v1.0 * e1.1 - v1.1 * e1.0);
    let c2 = s * (v2.0 * e2.1 - v2.1 * e2.0);
    let dist = d0.min(d1).min(d2).sqrt();
    if c0 >= 0.0 && c1 >= 0.0 && c2 >= 0.0 {
        -dist
    } else {
        dist
    }
}

/// Evaluates the signed distance (pixels; `< 0` inside) for our built-in geometric icon at `(x, y)`.
fn eval_icon_sdf(icon: MenuIcon, x: f32, y: f32) -> f32 {
    match icon {
        MenuIcon::Player => {
            let head = sd_circle(x, y, 0.0, -3.5, 2.45);
            let body = sd_ellipse(x, y, 0.0, 4.9, 5.2, 4.4).max(y - 5.9);
            head.min(body)
        }
        MenuIcon::Players => {
            let h1 = sd_circle(x, y, -1.5, -3.1, 2.05);
            let b1 = sd_ellipse(x, y, -1.5, 4.8, 4.1, 3.7).max(y - 5.9);
            let front = h1.min(b1);
            let h2 = sd_circle(x, y, 3.2, -2.3, 1.65);
            let b2 = sd_ellipse(x, y, 3.3, 4.7, 3.1, 3.0).max(y - 5.6);
            let back = h2.min(b2).max(-(front - 0.85));
            front.min(back)
        }
        MenuIcon::Vehicle => {
            let lower = sd_round_box(x, y, 0.0, 1.25, 6.2, 1.65, 1.0);
            let cabin = sd_round_box(x, y, -0.35, -1.3, 3.55, 1.65, 1.35);
            let win = sd_round_box(x, y, -0.35, -1.1, 2.25, 0.85, 0.55);
            let arch_l = sd_circle(x, y, -3.5, 3.15, 2.15);
            let arch_r = sd_circle(x, y, 3.5, 3.15, 2.15);
            let shell = lower.min(cabin).max(-win).max(-arch_l).max(-arch_r);
            let wl = sd_ring(x, y, -3.5, 3.15, 1.25, 0.65);
            let wr = sd_ring(x, y, 3.5, 3.15, 1.25, 0.65);
            shell.min(wl).min(wr)
        }
        MenuIcon::Weapon => {
            let ring = sd_ring(x, y, 0.0, 0.0, 4.25, 0.72);
            let t0 = sd_seg(x, y, 0.0, -6.5, 0.0, -2.55, 0.72);
            let t1 = sd_seg(x, y, 0.0, 2.55, 0.0, 6.5, 0.72);
            let t2 = sd_seg(x, y, -6.5, 0.0, -2.55, 0.0, 0.72);
            let t3 = sd_seg(x, y, 2.55, 0.0, 6.5, 0.0, 0.72);
            let dot = sd_circle(x, y, 0.0, 0.0, 1.05);
            ring.min(t0).min(t1).min(t2).min(t3).min(dot)
        }
        MenuIcon::Teleport => {
            let head = sd_circle(x, y, 0.0, -1.85, 4.35);
            let tip = sd_tri(x, y, (-3.85, -0.25), (3.85, -0.25), (0.0, 6.35)) - 0.3;
            let hole = sd_circle(x, y, 0.0, -1.85, 1.75);
            head.min(tip).max(-hole)
        }
        MenuIcon::Wardrobe => {
            let hook_ring = sd_ring(x, y, 0.0, -4.0, 1.55, 0.70);
            let hook_open = hook_ring.max(if x < -0.25 && y > -3.55 { 2.0 } else { -10.0 });
            let stem = sd_seg(x, y, 0.0, -2.45, 0.0, -1.0, 0.70);
            let sl = sd_seg(x, y, 0.0, -1.1, -6.0, 3.6, 0.74);
            let sr = sd_seg(x, y, 0.0, -1.1, 6.0, 3.6, 0.74);
            let sb = sd_seg(x, y, -6.0, 3.6, 6.0, 3.6, 0.74);
            hook_open.min(stem).min(sl).min(sr).min(sb)
        }
        MenuIcon::Spooner => {
            let top = (0.0, -6.15);
            let tr = (5.35, -3.05);
            let br = (5.35, 3.05);
            let bot = (0.0, 6.15);
            let bl = (-5.35, 3.05);
            let tl = (-5.35, -3.05);
            let c = (0.0, 0.0);
            let r = 0.68;
            let mut d = sd_seg(x, y, top.0, top.1, tr.0, tr.1, r);
            for (a, b) in [
                (tr, br),
                (br, bot),
                (bot, bl),
                (bl, tl),
                (tl, top),
                (c, tl),
                (c, tr),
                (c, bot),
            ] {
                d = d.min(sd_seg(x, y, a.0, a.1, b.0, b.1, r));
            }
            d
        }
        MenuIcon::Weather => {
            let mut d = sd_circle(x, y, 0.0, 0.0, 2.75);
            for k in 0..8 {
                let ang = (k as f32) * std::f32::consts::FRAC_PI_4;
                let (s, c) = ang.sin_cos();
                d = d.min(sd_seg(x, y, c * 4.45, s * 4.45, c * 6.3, s * 6.3, 0.68));
            }
            d
        }
        MenuIcon::Time => {
            let rim = sd_ring(x, y, 0.0, 0.0, 5.55, 0.76);
            let hub = sd_circle(x, y, 0.0, 0.0, 0.85);
            let min_h = sd_seg(x, y, 0.0, 0.0, 0.0, -3.4, 0.70);
            let hr_h = sd_seg(x, y, 0.0, 0.0, 2.75, 1.5, 0.70);
            rim.min(hub).min(min_h).min(hr_h)
        }
        MenuIcon::Water => {
            let mut d = 100.0f32;
            let pts: [(f32, f32); 7] = [
                (-6.0, 0.4),
                (-4.0, -1.2),
                (-2.0, 0.4),
                (0.0, 1.3),
                (2.0, 0.4),
                (4.0, -1.2),
                (6.0, 0.4),
            ];
            for row_y in [-2.3f32, 2.3f32] {
                for w in pts.windows(2) {
                    d = d.min(sd_seg(
                        x,
                        y,
                        w[0].0,
                        w[0].1 + row_y,
                        w[1].0,
                        w[1].1 + row_y,
                        0.80,
                    ));
                }
            }
            d
        }
        MenuIcon::Zombie => {
            let cran = sd_circle(x, y, 0.0, -1.4, 4.75);
            let jaw = sd_round_box(x, y, 0.0, 3.65, 2.75, 1.85, 0.85);
            let eye_l = sd_circle(x, y, -1.9, -0.8, 1.32);
            let eye_r = sd_circle(x, y, 1.9, -0.8, 1.32);
            let nose = sd_circle(x, y, 0.0, 1.35, 0.70);
            let t0 = sd_seg(x, y, -0.95, 3.85, -0.95, 5.9, 0.40);
            let t1 = sd_seg(x, y, 0.95, 3.85, 0.95, 5.9, 0.40);
            cran.min(jaw)
                .max(-eye_l)
                .max(-eye_r)
                .max(-nose)
                .max(-t0)
                .max(-t1)
        }
        MenuIcon::Search => {
            let lens = sd_ring(x, y, -1.35, -1.35, 3.75, 0.82);
            let handle = sd_seg(x, y, 1.55, 1.55, 5.65, 5.65, 0.98);
            lens.min(handle)
        }
        MenuIcon::Settings => {
            let mut d = sd_circle(x, y, 0.0, 0.0, 4.15);
            for k in 0..8 {
                let ang = (k as f32) * std::f32::consts::FRAC_PI_4;
                let (s, c) = ang.sin_cos();
                d = d.min(sd_seg(x, y, c * 3.4, s * 3.4, c * 5.45, s * 5.45, 1.05));
            }
            d.max(-sd_circle(x, y, 0.0, 0.0, 2.0))
        }
        MenuIcon::Vision => {
            let top_c = sd_circle(x, y, 0.0, 5.6, 8.5);
            let bot_c = sd_circle(x, y, 0.0, -5.6, 8.5);
            let outline = top_c.max(bot_c).abs() - 0.76;
            let pupil = sd_circle(x, y, 0.0, 0.0, 2.05);
            outline.min(pupil)
        }
        MenuIcon::Anims => {
            let head = sd_circle(x, y, 1.55, -4.6, 1.5);
            let torso = sd_seg(x, y, 1.0, -2.4, -0.5, 1.35, 0.88);
            let arm_f = sd_seg(x, y, 0.8, -1.55, 4.3, -0.35, 0.70);
            let arm_b = sd_seg(x, y, 0.6, -1.55, -3.5, -0.35, 0.70);
            let leg_f = sd_seg(x, y, -0.4, 1.35, 3.65, 5.45, 0.76);
            let leg_b = sd_seg(x, y, -0.5, 1.35, -4.25, 5.05, 0.76);
            head.min(torso).min(arm_f).min(arm_b).min(leg_f).min(leg_b)
        }
        MenuIcon::Stats => {
            let b0 = sd_round_box(x, y, -4.15, 2.55, 1.22, 2.75, 0.55);
            let b1 = sd_round_box(x, y, 0.0, -0.15, 1.22, 5.45, 0.55);
            let b2 = sd_round_box(x, y, 4.15, 1.15, 1.22, 4.15, 0.55);
            b0.min(b1).min(b2)
        }
        MenuIcon::Missions => {
            let mut d = 100.0f32;
            let r_out = 6.2f32;
            let r_in = 2.55f32;
            for k in 0..5 {
                let a0 = -std::f32::consts::FRAC_PI_2 + (k as f32) * std::f32::consts::TAU / 5.0;
                let a1 = a0 + std::f32::consts::TAU / 10.0;
                let a2 = a0 - std::f32::consts::TAU / 10.0;
                let tip = (a0.cos() * r_out, a0.sin() * r_out);
                let r_pt = (a1.cos() * r_in, a1.sin() * r_in);
                let l_pt = (a2.cos() * r_in, a2.sin() * r_in);
                d = d.min(sd_tri(x, y, (0.0, 0.0), l_pt, tip));
                d = d.min(sd_tri(x, y, (0.0, 0.0), tip, r_pt));
            }
            d
        }
        MenuIcon::Plugins => {
            let p_l = sd_seg(x, y, -2.1, -5.6, -2.1, -2.1, 0.72);
            let p_r = sd_seg(x, y, 2.1, -5.6, 2.1, -2.1, 0.72);
            let body = sd_round_box(x, y, 0.0, -0.1, 3.65, 2.35, 1.15);
            let cord = sd_seg(x, y, 0.0, 2.2, 0.0, 5.7, 0.85);
            p_l.min(p_r).min(body).min(cord)
        }
        MenuIcon::Inventory => {
            // Crisp cleanroom supply satchel / pack with top handle, flap crease, and clasp.
            let body = sd_round_box(x, y, 0.0, 1.15, 5.1, 4.15, 1.25);
            let handle_out = sd_round_box(x, y, 0.0, -3.55, 2.55, 1.55, 0.95);
            let handle_in = sd_round_box(x, y, 0.0, -3.25, 1.35, 0.95, 0.45);
            let handle = handle_out.max(-handle_in);
            let seam = sd_seg(x, y, -4.6, -0.35, 4.6, -0.35, 0.42);
            let buckle = sd_round_box(x, y, 0.0, -0.15, 1.15, 1.05, 0.35);
            body.min(handle).max(-seam).min(buckle)
        }
        MenuIcon::Garage => {
            // Clean gable roofline + garage frame + horizontal roller door slats.
            let roof_l = sd_seg(x, y, -6.1, -1.1, 0.0, -5.6, 0.92);
            let roof_r = sd_seg(x, y, 0.0, -5.6, 6.1, -1.1, 0.92);
            let walls = sd_round_box(x, y, 0.0, 2.15, 4.75, 3.45, 0.65);
            let bay = sd_round_box(x, y, 0.0, 2.65, 3.25, 2.75, 0.35);
            let slat1 = sd_seg(x, y, -2.75, 1.35, 2.75, 1.35, 0.46);
            let slat2 = sd_seg(x, y, -2.75, 3.15, 2.75, 3.15, 0.46);
            let slat3 = sd_seg(x, y, -2.75, 4.85, 2.75, 4.85, 0.46);
            roof_l
                .min(roof_r)
                .min(walls.max(-bay))
                .min(slat1)
                .min(slat2)
                .min(slat3)
        }
        MenuIcon::Cinema => {
            // Classic twin-reel cinema camera body + forward lens cone.
            let reel_l = sd_ring(x, y, -2.7, -3.3, 1.85, 0.68);
            let reel_r = sd_ring(x, y, 1.3, -3.3, 1.85, 0.68);
            let body = sd_round_box(x, y, -0.8, 1.65, 3.95, 2.85, 0.85);
            let lens = sd_tri(x, y, (2.6, 1.65), (6.1, -0.7), (6.1, 4.0));
            reel_l.min(reel_r).min(body).min(lens)
        }
        MenuIcon::Bookmark => {
            // Crisp vertical ribbon bookmark with clean bottom chevron cutout.
            let body = sd_round_box(x, y, 0.0, -0.2, 3.85, 5.45, 0.95);
            let notch = sd_tri(x, y, (0.0, 1.75), (-4.1, 6.1), (4.1, 6.1));
            body.max(-notch)
        }
        MenuIcon::Misc => {
            let l0 = sd_seg(x, y, -5.6, -4.0, 5.6, -4.0, 0.58);
            let l1 = sd_seg(x, y, -5.6, 0.0, 5.6, 0.0, 0.58);
            let l2 = sd_seg(x, y, -5.6, 4.0, 5.6, 4.0, 0.58);
            let k0 = sd_circle(x, y, -2.2, -4.0, 1.45);
            let k1 = sd_circle(x, y, 2.4, 0.0, 1.45);
            let k2 = sd_circle(x, y, -0.9, 4.0, 1.45);
            l0.min(l1).min(l2).min(k0).min(k1).min(k2)
        }
    }
}

/// Rasterizes a built-in geometric icon into a crisp `sz x sz` analytical-SDF alpha mask.
fn render_sdf_icon_sized(icon: MenuIcon, sz: usize) -> Vec<u8> {
    let mut mask = vec![0u8; sz * sz];
    if sz == 0 {
        return mask;
    }
    let half = (sz as f32) * 0.5;
    let scale = (sz as f32) / (ICON_SZ as f32);
    let inv_scale = 1.0 / scale;
    for py in 0..sz {
        let y = (py as f32 + 0.5 - half) * inv_scale;
        for px in 0..sz {
            let x = (px as f32 + 0.5 - half) * inv_scale;
            let d = eval_icon_sdf(icon, x, y) * scale;
            let cov = (0.55 - d).clamp(0.0, 1.0);
            mask[py * sz + px] = (cov * 255.0 + 0.5) as u8;
        }
    }
    mask
}

/// Rasterizes a built-in geometric icon into a crisp `18x18` analytical-SDF alpha mask.
#[cfg(test)]
fn render_sdf_icon(icon: MenuIcon) -> [u8; ICON_SZ * ICON_SZ] {
    let v = render_sdf_icon_sized(icon, ICON_SZ);
    let mut mask = [0u8; ICON_SZ * ICON_SZ];
    mask.copy_from_slice(&v);
    mask
}

/// Decodes an optional user-provided 8-bit PNG icon (`<stuff_dir>/icons/<slot>.png`)
/// into a bilinearly resampled `sz x sz` alpha mask with a clean AA margin.
fn load_user_icon_png_sized(path: &Path, sz: usize) -> Option<Vec<u8>> {
    if sz < 4 {
        return None;
    }
    let data = std::fs::read(path).ok()?;
    if data.len() < 33 || &data[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut pos = 8usize;
    let mut src_w = 0usize;
    let mut src_h = 0usize;
    let mut bit_depth = 0u8;
    let mut color_type = 0u8;
    let mut idat = Vec::new();
    while pos + 12 <= data.len() {
        let len = u32::from_be_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
        let kind = &data[pos + 4..pos + 8];
        let payload_start = pos + 8;
        let payload_end = payload_start.checked_add(len)?;
        if payload_end + 4 > data.len() {
            break;
        }
        let payload = &data[payload_start..payload_end];
        match kind {
            b"IHDR" if payload.len() >= 13 => {
                src_w = u32::from_be_bytes(payload[0..4].try_into().ok()?) as usize;
                src_h = u32::from_be_bytes(payload[4..8].try_into().ok()?) as usize;
                bit_depth = payload[8];
                color_type = payload[9];
            }
            b"IDAT" => idat.extend_from_slice(payload),
            b"IEND" => break,
            _ => {}
        }
        pos = payload_end + 4;
    }
    let bpp = match color_type {
        0 => 1usize, // Gray
        2 => 3usize, // RGB
        4 => 2usize, // GrayA
        6 => 4usize, // RGBA
        _ => return None,
    };
    if src_w == 0 || src_h == 0 || src_w > 1024 || src_h > 1024 || bit_depth != 8 {
        return None;
    }
    let stride = src_w.checked_mul(bpp)?;
    let expected = (stride + 1).checked_mul(src_h)?;
    let mut raw = vec![0u8; expected];
    let mut inflate = zlib_rs::Inflate::new(true, 15);
    let mut in_pos = 0usize;
    let mut out_pos = 0usize;
    loop {
        match inflate.decompress(
            &idat[in_pos..],
            &mut raw[out_pos..],
            zlib_rs::InflateFlush::NoFlush,
        ) {
            Ok(zlib_rs::Status::StreamEnd) => {
                out_pos = inflate.total_out() as usize;
                break;
            }
            Ok(zlib_rs::Status::Ok) => {
                let ni = inflate.total_in() as usize;
                let no = inflate.total_out() as usize;
                if ni == in_pos && no == out_pos {
                    return None;
                }
                in_pos = ni;
                out_pos = no;
            }
            _ => return None,
        }
    }
    if out_pos < expected {
        return None;
    }

    let mut pixels = vec![0u8; src_h * stride];
    for y in 0..src_h {
        let f = raw[y * (stride + 1)];
        let src_row = &raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)];
        let row_off = y * stride;
        for i in 0..stride {
            let x = src_row[i];
            let a = if i >= bpp { pixels[row_off + i - bpp] } else { 0 };
            let b = if y > 0 { pixels[row_off - stride + i] } else { 0 };
            let c = if y > 0 && i >= bpp {
                pixels[row_off - stride + i - bpp]
            } else {
                0
            };
            let recon = match f {
                0 => x,
                1 => x.wrapping_add(a),
                2 => x.wrapping_add(b),
                3 => x.wrapping_add(((u16::from(a) + u16::from(b)) / 2) as u8),
                4 => {
                    let p = i32::from(a) + i32::from(b) - i32::from(c);
                    let pa = (p - i32::from(a)).abs();
                    let pb = (p - i32::from(b)).abs();
                    let pc = (p - i32::from(c)).abs();
                    let pr = if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    };
                    x.wrapping_add(pr)
                }
                _ => return None,
            };
            pixels[row_off + i] = recon;
        }
    }

    // Extract single-channel coverage (alpha if transparent PNG, else luminance).
    let has_alpha_var = (color_type == 4 || color_type == 6)
        && (0..src_w * src_h).any(|i| pixels[i * bpp + (bpp - 1)] < 250);
    let mut src_mask = vec![0u8; src_w * src_h];
    for i in 0..src_w * src_h {
        let off = i * bpp;
        src_mask[i] = if has_alpha_var {
            pixels[off + (bpp - 1)]
        } else if color_type == 0 || color_type == 4 {
            pixels[off]
        } else {
            ((u32::from(pixels[off]) * 77
                + u32::from(pixels[off + 1]) * 150
                + u32::from(pixels[off + 2]) * 29)
                >> 8) as u8
        };
    }

    // Bilinearly resample into inner box of the `sz x sz` icon mask with AA margin.
    let mut out = vec![0u8; sz * sz];
    let margin = ((sz as f32 / ICON_SZ as f32).round() as usize).clamp(1, (sz / 4).max(1));
    let inner = sz.saturating_sub(margin * 2).max(1);
    let sx_scale = src_w as f32 / inner as f32;
    let sy_scale = src_h as f32 / inner as f32;
    for y in 0..inner {
        let fy = (y as f32 + 0.5) * sy_scale - 0.5;
        let y0 = (fy.floor() as isize).clamp(0, src_h as isize - 1) as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        let wy = (fy - fy.floor()).clamp(0.0, 1.0);
        for x in 0..inner {
            let fx = (x as f32 + 0.5) * sx_scale - 0.5;
            let x0 = (fx.floor() as isize).clamp(0, src_w as isize - 1) as usize;
            let x1 = (x0 + 1).min(src_w - 1);
            let wx = (fx - fx.floor()).clamp(0.0, 1.0);
            let m00 = f32::from(src_mask[y0 * src_w + x0]);
            let m10 = f32::from(src_mask[y0 * src_w + x1]);
            let m01 = f32::from(src_mask[y1 * src_w + x0]);
            let m11 = f32::from(src_mask[y1 * src_w + x1]);
            let top = m00 + (m10 - m00) * wx;
            let bot = m01 + (m11 - m01) * wx;
            out[(y + margin) * sz + (x + margin)] =
                (top + (bot - top) * wy + 0.5).clamp(0.0, 255.0) as u8;
        }
    }
    Some(out)
}

/// Lazily caches resolution-scaled alpha masks: checks optional `<stuff_dir>/icons/<slot>.png`
/// once per slot and falls back to the 100% built-in cleanroom SDF vector glyphs (zero per-frame I/O).
struct IconPackCache {
    phys_size: usize,
    masks: HashMap<MenuIcon, Vec<u8>>,
}

impl Default for IconPackCache {
    fn default() -> Self {
        Self {
            phys_size: ICON_SZ,
            masks: HashMap::new(),
        }
    }
}

impl IconPackCache {
    fn clear(&mut self) {
        self.masks.clear();
    }

    fn set_scale(&mut self, scale: f32) {
        let next = (ICON_SZ as f32 * scale.max(0.25)).round().clamp(12.0, 48.0) as usize;
        if next != self.phys_size {
            self.phys_size = next;
            self.masks.clear();
        }
    }

    fn resolve(&mut self, stuff_dir: &Path, icon: MenuIcon) -> (usize, &[u8]) {
        let sz = self.phys_size;
        let mask = self.masks.entry(icon).or_insert_with(|| {
            let custom = stuff_dir
                .join("icons")
                .join(format!("{}.png", icon.slot_name()));
            if custom.is_file()
                && let Some(mask) = load_user_icon_png_sized(&custom, sz)
            {
                return mask;
            }
            render_sdf_icon_sized(icon, sz)
        });
        (sz, mask.as_slice())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ModernCardCacheKey {
    phys_w: usize,
    phys_h: usize,
    menu_x: i32,
    header_y: i32,
    menu_w: i32,
    card_h: i32,
    banner_h: i32,
    footer_h: i32,
    gradients: bool,
    body_bg: Rgba,
    head_top: Rgba,
    head_bot: Rgba,
    foot_top: Rgba,
    foot_bot: Rgba,
    border: Rgba,
}

struct CachedModernCard {
    key: ModernCardCacheKey,
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    pixels: Vec<u32>,
}

pub struct MenyooRenderer {
    pub canvas: Canvas,
    text: TextRasterizer,
    previews: PreviewCache,
    icons: IconPackCache,
    modern_card_cache: Option<CachedModernCard>,
    coop_hud: CoopServerHudCache,
    traffic_debug_hud: TrafficDebugHudCache,
    prev_dirty_rect: Option<[usize; 4]>,
    last_upload_rect: Option<[usize; 4]>,
}

impl MenyooRenderer {
    pub fn new() -> Self {
        // Must run before the first font is created (fonts are cached per size).
        register_private_fonts(&super::config::resolve_stuff_dir());
        Self {
            canvas: Canvas::new(),
            text: TextRasterizer::new(),
            previews: PreviewCache::default(),
            icons: IconPackCache::default(),
            modern_card_cache: None,
            coop_hud: CoopServerHudCache::default(),
            traffic_debug_hud: TrafficDebugHudCache::default(),
            prev_dirty_rect: None,
            last_upload_rect: None,
        }
    }

    pub fn clear_preview_cache(&mut self) {
        self.previews.clear();
        self.icons.clear();
        self.text.clear_cache();
        self.canvas.shadow_cache.clear();
        self.modern_card_cache = None;
    }

    /// Updates the physical overlay canvas resolution to match the live DX12 swapchain
    /// backbuffer (1:1 at 1080p, 1440p, 4K, ultrawide, etc.) while keeping logical
    /// `1920x1080` layout coordinates unchanged. Returns `true` if the backing size changed.
    pub fn set_output_size(&mut self, w: u32, h: u32) -> bool {
        let (tw, th) = resolve_target_canvas_size(w, h);
        if self.canvas.resize(tw, th) {
            self.text
                .set_scale(self.canvas.scale_x, self.canvas.scale_y, self.canvas.scale);
            self.icons.set_scale(self.canvas.scale);
            self.modern_card_cache = None;
            self.prev_dirty_rect = None;
            self.last_upload_rect = None;
            true
        } else {
            false
        }
    }

    /// Bounding rectangle `[x0, y0, x1, y1]` (half-open pixels) covering every pixel
    /// modified by the most recent `render()` call (`union(prev_dirty_rect, curr_dirty_rect)`),
    /// for tight D3D12 partial `CopyTextureRegion` uploads in `gpu::record_overlay_rect`.
    pub fn last_upload_rect(&self) -> Option<[usize; 4]> {
        self.last_upload_rect
    }

    /// Renders the complete GotTwoApples (Revamped for GTA) frame into `self.canvas`.
    pub fn render(&mut self, state: &MenyooState) {
        if super::gpu::take_preview_cache_stale() {
            self.previews.clear();
            self.icons.clear();
        }
        let prev_rect = self.prev_dirty_rect;
        if let Some(r) = prev_rect {
            self.canvas.clear_rect(r);
        }
        self.canvas.dirty_rect = None;
        let now = Instant::now();
        let phase = now.duration_since(state.start_time).as_secs_f32();

        // Note: Vision Hax & Color Grading run as a true fullscreen HLSL pixel shader
        // (`over::record_postfx`) on the live game texture — zero CPU tint rectangle needed!

        // 1. Live Cinematic 2.39:1 letterbox bars.
        if state.cfg.cinematic_bars {
            let bar_h = 128;
            self.canvas.fill_rect(0, 0, CANVAS_W as i32, bar_h, Rgba::new(0, 0, 0, 255));
            self.canvas.fill_rect(0, CANVAS_H as i32 - bar_h, CANVAS_W as i32, bar_h, Rgba::new(0, 0, 0, 255));
        }

        // 3. Live Custom Crosshair reticle.
        if state.cfg.crosshair_style != 0 {
            self.draw_crosshair(state.cfg.crosshair_style, state.cfg.accent);
        }

        // 3. Live Top-Right HUD overlays (GotTwoApples FPS Counter, Telemetry Bar, Clock, Analogue Watch).
        let top_right_bottom = self.draw_top_right_hud(state);

        // 3b. Live Top-Center Compass Heading Strip.
        if state.cfg.display_compass {
            self.draw_compass(state);
        }

        // 3c. Live Bottom-Right Classic GotTwoApples Digital Speedometer (MPH / KPH).
        if state.cfg.display_speedo {
            self.draw_speedometer(state);
        }

        // 3d. Subtle FiveM-style Top-Left Co-Op Server Info HUD (0.00 ms atomic bypass when offline).
        self.draw_coop_server_hud(state, now);

        // 3e. Compact Co-Op Traffic Debug Overlay (~4x/s, zero-alloc steady frames; 0.00 ms when off).
        self.draw_traffic_debug_hud(state, now, top_right_bottom);

        // 4. Main GotTwoApples Menu panel (exact MAFINS `Menu.cpp` geometry!).
        if state.is_open {
            self.draw_menu_panel(state, phase);
            if state.cfg.show_instructional {
                self.draw_instructional_buttons(state);
            }
        }

        // 4b. Optional hilarious Session Status Counter badge!

        // 4c. Live Object Spooner HUD Card when Spooner Mode is active!
        if state.spooner_mode && state.spooner_box {
            self.draw_spooner_hud(state);
        }

        // 4d. Plugin SDK v2 custom 2D HUD overlay queue (0.00 ms atomic bypass when empty!).
        if super::plugins::has_plugin_draw_cmds() {
            self.draw_plugin_overlay_cmds();
        }

        // 4e. Experimental IPv6/UDP P2P Co-Op floating 3D peer nametag pills (0.00 ms when idle).
        if super::coop::should_draw_nametags() {
            self.draw_coop_nametags(&state.cfg);
        }

        // 4f. Optional 3D markers for listed-but-not-spawned shared traffic cars (0.00 ms when off).
        if state.coop_traffic_debug_markers && super::coop::is_active() {
            self.draw_traffic_missing_markers();
        }

        // 5. In-Menu Keyboard Search / Text Input Modal (on top of menu!).
        if let Some(ref prompt) = state.text_prompt {
            self.draw_text_prompt(prompt, &state.cfg, &state.stuff_dir, phase);
        }

        // 6. Classic GTA Bottom-Left Feed Notifications (`PrintBottomLeft`).
        if !state.toasts.is_empty() {
            self.draw_toasts(state, now);
        }

        let curr_rect = self.canvas.dirty_rect;
        self.last_upload_rect = union_rects(prev_rect, curr_rect);
        self.prev_dirty_rect = curr_rect;
    }

    fn draw_menu_panel(&mut self, state: &MenyooState, phase: f32) {
        if state.cfg.modern_ui {
            self.draw_menu_panel_modern(state, phase);
            return;
        }
        let cfg = &state.cfg;
        let items = state.build_items();
        let total = items.len();
        let visible_rows = total.min(MENU_MAXOP);

        // Exact 1:1 MAFINS `Menu.cpp` normalized geometry mapped to 1920x1080:
        // width = 0.20 (384px), center_x = 0.16 (left_x = 0.06 = 115px),
        // options top = 0.159 (172px), row_h = 0.035 (38px), footer_h = 0.0345 (37px).
        let menu_w = 384i32;
        let menu_x = ((0.06 + cfg.menu_pos_x) * CANVAS_W as f32).round() as i32;
        let list_y = ((0.159 + cfg.menu_pos_y) * CANVAS_H as f32).round() as i32;
        let banner_h = 90i32; // 0.083 * 1080 = 89.64px
        let lower_stripe_h = 22i32; // 0.020 * 1080 = 21.6px (shop-banner menus only!)
        let row_h = 38i32; // 0.035 * 1080 = 37.8px
        let footer_h = 37i32; // 0.0345 * 1080 = 37.26px

        // Exact `Menu.cpp` lines 374-425 shop-banner rule (`titletext_ALPHA_DIS_TEMP`):
        // ONLY shop submenus (Weapon Options, Vehicle Spawner, GotTwoApples Customs) draw a
        // graphic banner ABOVE a 22px `titlebox`-colored lower stripe; ALL other menus
        // draw one clean 90px `Gradient_Nav` titlebox flush against the options list!
        let shop_banner = if cfg.category_banners && !cfg.rainbow_mode {
            match state.current_sub {
                SubmenuId::WeaponOptions | SubmenuId::WeaponAttachments => Some(1u8), // shopui_title_gunclub (AMMU-NATION)
                SubmenuId::VehicleCustoms
                | SubmenuId::VehicleLscMods
                | SubmenuId::VehicleExtras
                | SubmenuId::VehicleDoors
                | SubmenuId::SavedVehicles
                | SubmenuId::VehicleTechSystems => {
                    Some(2u8)
                } // shopui_title_carmod (MENYOO CUSTOMS)
                SubmenuId::VehicleSpawner => Some(3u8),        // shopui_title_carmod2 (GARAGE)
                _ => None,
            }
        } else {
            None
        };

        let raw_title = state.current_title();
        let title = crate::i18n::tr(&raw_title);
        let header_y = if let Some(kind) = shop_banner {
            // Shop artwork sits at y_center = 0.0989 (top = list_y - 112, h = 90)
            let shop_y = list_y - banner_h - lower_stripe_h;
            self.draw_category_banner_art(menu_x, shop_y, menu_w, banner_h, kind);
            // Exact `Menu.cpp` line 421: 22px lower stripe in `titlebox` color (`Gradient_Nav`)
            let stripe_y = list_y - lower_stripe_h;
            self.canvas.fill_gradient_nav(
                menu_x,
                stripe_y,
                menu_w,
                lower_stripe_h,
                cfg.titlebox,
                cfg.gradients,
            );
            // `Menu.cpp` line 1136: small centered title in the lower stripe. GotTwoApples calls
            // `setupdraw(font_title, 0.26, centred, !right, outline = false, ...)`, so no outline here.
            let (tw, th) = self.text.measure(&title, cfg.font_title, 16, true);
            self.text.draw(
                &mut self.canvas,
                &title,
                menu_x + (menu_w - tw) / 2,
                stripe_y + (lower_stripe_h - th) / 2,
                cfg.font_title,
                16,
                true,
                cfg.titletext,
                None,
            );
            let (vw, _) = self.text.measure(TRAINER_VERSION_TAG, MenuFont::Caps, 13, true);
            self.text.draw(
                &mut self.canvas,
                TRAINER_VERSION_TAG,
                menu_x + menu_w - 10 - vw,
                shop_y + 8,
                MenuFont::Caps,
                13,
                true,
                Rgba::new(245, 246, 248, 245),
                Some((Rgba::new(0, 0, 0, 210), 1)),
            );
            shop_y
        } else {
            // Exact `Menu.cpp` line 410: clean 384x90 `Gradient_Nav` titlebox flush on `list_y`!
            let hy = list_y - banner_h;
            self.canvas.fill_gradient_nav(
                menu_x,
                hy,
                menu_w,
                banner_h,
                cfg.titlebox,
                cfg.gradients,
            );
            if cfg.titlebox_globe {
                self.canvas
                    .draw_titlebox_glare(menu_x, hy, menu_w, banner_h, phase);
            }
            // `AddTitle` (`Menu.cpp` lines 1141-1173): Pricedown, scale 0.75 / 0.62 / 0.51 by
            // title length, thin black `SET_TEXT_OUTLINE()` when the title colour is white.
            // Sizes are in Impact units; real Pricedown is scaled up to the same cap height.
            let title_chars = title.chars().count();
            let title_px = if title_chars < 15 {
                41
            } else if title_chars < 19 {
                34
            } else if title_chars < 23 {
                28
            } else {
                23
            };
            let (tw, th) = self.text.measure(&title, cfg.font_title, title_px, true);
            let tx = if cfg.centre_title {
                menu_x + (menu_w - tw) / 2
            } else {
                menu_x + 12
            };
            // GotTwoApples anchors the title a little below the box's middle (`y = 0.1 + offset`).
            let ty = hy + (banner_h - th) / 2 + 3;
            let outline = if cfg.titletext.r > 240 && cfg.titletext.g > 240 && cfg.titletext.b > 240 {
                Some((Rgba::new(0, 0, 0, 235), if title_px >= 34 { 2 } else { 1 }))
            } else {
                None
            };
            self.text.draw(
                &mut self.canvas,
                &title,
                tx,
                ty,
                cfg.font_title,
                title_px,
                true,
                cfg.titletext,
                outline,
            );
            let (vw, _) = self.text.measure(TRAINER_VERSION_TAG, MenuFont::Caps, 13, true);
            let ver_outline = if cfg.titletext.r > 200 && cfg.titletext.g > 200 && cfg.titletext.b > 200 {
                Some((Rgba::new(0, 0, 0, 200), 1))
            } else {
                None
            };
            self.text.draw(
                &mut self.canvas,
                TRAINER_VERSION_TAG,
                menu_x + menu_w - 10 - vw,
                hy + 8,
                MenuFont::Caps,
                13,
                true,
                cfg.titletext,
                ver_outline,
            );
            hy
        };

        // --- OPTIONS BACKGROUND (`CommonMenu/Gradient_Bgd`) ---
        let list_h = (visible_rows as i32) * row_h;
        self.canvas
            .fill_gradient_bg(menu_x, list_y, menu_w, list_h, cfg.bg, cfg.gradients);

        // Exact GotTwoApples scroll window (`Menu.cpp` lines 1181-1201):
        let cur_1 = state.current_op + 1;
        let start_idx = if total <= MENU_MAXOP || cur_1 < MENU_SCROLLOP {
            0
        } else if cur_1 > total.saturating_sub(MENU_BETOP) {
            total.saturating_sub(MENU_MAXOP)
        } else {
            cur_1 - MENU_SCROLLOP
        };
        let end_idx = (start_idx + MENU_MAXOP).min(total);

        let mut selected_item: Option<&MenuItem> = None;
        let mut selected_row_y = list_y;

        for (vis_i, idx) in (start_idx..end_idx).enumerate() {
            let item = &items[idx];
            let ry = list_y + (vis_i as i32) * row_h;
            let is_sel = idx == state.current_op && !item.is_break;

            if is_sel {
                selected_item = Some(item);
                selected_row_y = ry;
                self.canvas.fill_gradient_nav(
                    menu_x,
                    ry,
                    menu_w,
                    row_h,
                    cfg.selectionhi,
                    cfg.gradients,
                );
            }

            if item.is_break {
                // Exact `AddBreak` (`Menu.cpp` lines 1407-1445): HouseScript italic, no heavy outline.
                let brk_lbl = crate::i18n::tr(&item.label);
                let mut brk_px = 21i32;
                let (mut bw, mut bh) = self.text.measure(&brk_lbl, cfg.font_breaks, brk_px, false);
                while bw > menu_w - 16 && brk_px > 14 {
                    brk_px -= 1;
                    let (nw, nh) = self.text.measure(&brk_lbl, cfg.font_breaks, brk_px, false);
                    bw = nw;
                    bh = nh;
                }
                let bx = if cfg.centre_breaks {
                    menu_x + (menu_w - bw) / 2
                } else {
                    menu_x + 12
                };
                self.text.draw(
                    &mut self.canvas,
                    &brk_lbl,
                    bx,
                    ry + (row_h - bh) / 2,
                    cfg.font_breaks,
                    brk_px,
                    false,
                    cfg.optionbreaks,
                    None,
                );
                continue;
            }

            let row_font = if is_sel { cfg.font_selection } else { cfg.font_options };
            let text_col = if is_sel { cfg.selectedtext } else { cfg.optiontext };
            // Font 4 at scale 0.40 has a ~14px cap height at 1080p in real GotTwoApples; `Menu.cpp`
            // line 1210 drops Font 0 (`Arial`) to 0.33.
            let opt_px = if matches!(row_font, MenuFont::Arial) { 17 } else { 21 };
            let right_edge = menu_x + menu_w - 8;
            let max_right_w = (menu_w * RIGHT_CONTROL_MAX_FRAC_NUM) / RIGHT_CONTROL_MAX_FRAC_DEN;

            // Prepare right-side control text & reserve horizontal space so Classic labels
            // never collide with toggles/sliders/tags or overflow the 384px panel.
            let (right_reserved, right_text_fitted) = match &item.right {
                ItemRight::None => (0, None),
                ItemRight::SubmenuArrow => {
                    let glyph = if matches!(row_font, MenuFont::Pricedown | MenuFont::Caps) {
                        "=="
                    } else {
                        ">"
                    };
                    let (gw, _) = self.text.measure(glyph, row_font, opt_px, false);
                    (gw + 14, None)
                }
                ItemRight::ToggleGlobe(_) => (34, None),
                ItemRight::Tick(_) => (26, None),
                ItemRight::Slider { text, adjustable } => {
                    let tr_val = crate::i18n::tr(text);
                    let pad = if is_sel && *adjustable { 34 } else { 10 };
                    let max_val_w = (max_right_w - pad).max(40);
                    let fitted = fit_text_ellipsis(
                        &mut self.text,
                        &tr_val,
                        MenuFont::Arial,
                        15,
                        false,
                        max_val_w,
                    );
                    let (vw, _) = self.text.measure(&fitted, MenuFont::Arial, 15, false);
                    (vw + pad, Some(fitted))
                }
                ItemRight::Tag(tag) => {
                    let tr_tag = crate::i18n::tr(tag);
                    let pad = 10;
                    let max_tag_w = (max_right_w - pad).max(40);
                    let fitted = fit_text_ellipsis(
                        &mut self.text,
                        &tr_tag,
                        MenuFont::Arial,
                        15,
                        false,
                        max_tag_w,
                    );
                    let (vw, _) = self.text.measure(&fitted, MenuFont::Arial, 15, false);
                    (vw + pad, Some(fitted))
                }
            };

            let show_star = matches!(item.action, Action::OpenSub(SubmenuId::Favorites))
                || state.is_item_favorited(state.current_sub, item);
            let is_modified = state.item_is_modified(item);
            let mod_reserve = if is_modified { 12 } else { 0 };
            let mut span_left = menu_x + 12;
            let cy = ry as f32 + row_h as f32 * 0.5;
            if show_star {
                let star_col = if is_sel && cfg.selectionhi.r > 200 && cfg.selectionhi.g > 200 {
                    Rgba::new(196, 136, 12, 255)
                } else {
                    Rgba::new(250, 204, 60, 255)
                };
                self.canvas.draw_star((span_left + 7) as f32, cy, 6.2, star_col);
                span_left += 18;
            }
            let span_right = (right_edge - right_reserved - mod_reserve - 6).max(span_left + 48);
            let max_label_w = (span_right - span_left).max(48);
            let tr_label = crate::i18n::tr(&item.label);
            let label_shown = fit_text_ellipsis(
                &mut self.text,
                &tr_label,
                row_font,
                opt_px,
                false,
                max_label_w,
            );
            let (lw, lh) = self.text.measure(&label_shown, row_font, opt_px, false);
            let lx = compute_row_text_x(span_left, span_right, lw, cfg.centre_options);
            let ly = ry + (row_h - lh) / 2;
            let label_col = if let Some(c) = item.label_colour {
                if is_sel
                    && (u16::from(cfg.selectionhi.r)
                        + u16::from(cfg.selectionhi.g)
                        + u16::from(cfg.selectionhi.b))
                        > 480
                {
                    Rgba::new(
                        ((u16::from(c.r) * 4) / 5) as u8,
                        ((u16::from(c.g) * 3) / 5) as u8,
                        ((u16::from(c.b) * 3) / 5) as u8,
                        c.a,
                    )
                } else {
                    c
                }
            } else {
                text_col
            };
            self.text.draw(
                &mut self.canvas,
                &label_shown,
                lx,
                ly,
                row_font,
                opt_px,
                false,
                label_col,
                None,
            );

            if is_modified {
                let dot_col = Rgba::new(250, 180, 50, 235);
                let dot_x = (right_edge - right_reserved - 6) as f32;
                self.canvas.fill_circle(dot_x, cy, 3.0, dot_col);
            }

            // Right-side indicator (Submenu `"  ~b~>"`, `rankglobe_21x21_colour`, Tick, `< Value >`, Tag).
            match &item.right {
                ItemRight::None => {}
                ItemRight::SubmenuArrow => {
                    // Exact `Menu.cpp` lines 1216-1235: `"  ~b~>"` (or `"  ~b~=="` for Pricedown/Caps)
                    // in native GTA `HUD_COLOUR_BLUE` (93, 182, 229)!
                    let glyph = if matches!(row_font, MenuFont::Pricedown | MenuFont::Caps) {
                        "=="
                    } else {
                        ">"
                    };
                    let arrow_col = Rgba::new(93, 182, 229, 255);
                    self.text.draw(
                        &mut self.canvas,
                        glyph,
                        lx + lw + 10,
                        ly,
                        row_font,
                        opt_px,
                        false,
                        arrow_col,
                        None,
                    );
                }
                ItemRight::ToggleGlobe(on) => {
                    // `Menu.cpp` lines 1300-1315: centre sits 0.002 + 0.011 (25px) in from the edge.
                    self.canvas
                        .draw_rank_globe((right_edge - 17) as f32, cy, 10.5, *on);
                }
                ItemRight::Tick(active) => {
                    if *active {
                        self.canvas.draw_tick(
                            (right_edge - 12) as f32,
                            cy,
                            9.5,
                            if is_sel {
                                cfg.selectedtext
                            } else {
                                cfg.optiontext
                            },
                        );
                    }
                }
                ItemRight::Slider { text, adjustable } => {
                    // Exact `AddNumber`/`AddTexter` (`Menu.cpp` lines 1455-1484):
                    // Font 0 (`ChaletLondon`) at compact scale 0.26 (~17px) + solid `arrowleft`/`arrowright`!
                    let shown = right_text_fitted.as_deref().unwrap_or(text.as_str());
                    let (vw, vh) = self.text.measure(shown, MenuFont::Arial, 15, false);
                    let vy = ry + (row_h - vh) / 2;
                    if is_sel && *adjustable {
                        let vx = right_edge - vw - 16;
                        self.canvas.draw_chevron((vx - 9) as f32, cy, 5.5, 2, text_col);
                        self.text.draw(
                            &mut self.canvas,
                            shown,
                            vx,
                            vy,
                            MenuFont::Arial,
                            15,
                            false,
                            text_col,
                            None,
                        );
                        self.canvas.draw_chevron((right_edge - 6) as f32, cy, 5.5, 3, text_col);
                    } else {
                        self.text.draw(
                            &mut self.canvas,
                            shown,
                            right_edge - vw - 4,
                            vy,
                            MenuFont::Arial,
                            15,
                            false,
                            text_col,
                            None,
                        );
                    }
                }
                ItemRight::Tag(tag) => {
                    let shown = right_text_fitted.as_deref().unwrap_or(tag.as_str());
                    let (vw, vh) = self.text.measure(shown, MenuFont::Arial, 15, false);
                    let col = if is_sel { cfg.selectedtext } else { cfg.optiontext };
                    self.text.draw(
                        &mut self.canvas,
                        shown,
                        right_edge - vw - 4,
                        ry + (row_h - vh) / 2,
                        MenuFont::Arial,
                        15,
                        false,
                        col,
                        None,
                    );
                }
            }
        }

        // --- THIN WHITE LINE OVER FOOTER (`Menu.cpp` lines 449-453, exact 1px white rule) ---
        let footer_y = list_y + list_h;
        if cfg.thin_line_over_footer {
            self.canvas
                .fill_rect(menu_x, footer_y, menu_w, 1, Rgba::new(255, 255, 255, 255));
        }

        // --- FOOTER / SCROLLER BAR (`Menu.cpp` lines 443-480: CLEAN! No left watermark!) ---
        self.canvas.fill_gradient_nav(
            menu_x,
            footer_y + i32::from(cfg.thin_line_over_footer),
            menu_w,
            footer_h - i32::from(cfg.thin_line_over_footer),
            cfg.titlebox,
            cfg.gradients,
        );

        // Centered `shop_arrows_upANDdown` (two outline chevrons) only when the list scrolls.
        if total > MENU_MAXOP {
            let fcx = (menu_x + menu_w / 2) as f32;
            let fcy = footer_y as f32 + footer_h as f32 * 0.5;
            self.canvas.draw_scroll_arrows(fcx, fcy, cfg.optioncount);
        }

        // Right-aligned option count (`1 / 10`) in `GTAfont::Arial` scale 0.26.
        let count_str = format!("{} / {}", state.current_op + 1, total);
        let (cw, ch) = self.text.measure(&count_str, MenuFont::Arial, 16, false);
        self.text.draw(
            &mut self.canvas,
            &count_str,
            menu_x + menu_w - cw - 8,
            footer_y + (footer_h - ch) / 2,
            MenuFont::Arial,
            16,
            false,
            cfg.optioncount,
            None,
        );

        // --- OPTIONAL DESCRIPTION BAR (OFF by default for pure 1:1 GotTwoApples silhouette!) ---
        if cfg.show_description_bar
            && let Some(sel) = selected_item
            && !sel.description.is_empty()
        {
            let desc_y = footer_y + footer_h + 4;
            let max_desc_w = menu_w - 20;
            let desc_tr = crate::i18n::tr(&sel.description);
            let lines = wrap_text(&mut self.text, &desc_tr, MenuFont::Arial, 15, max_desc_w);
            let desc_h = 12 + (lines.len() as i32) * 18;
            self.canvas
                .fill_rect(menu_x, desc_y, menu_w, desc_h, Rgba::new(0, 0, 0, 195));
            self.canvas
                .fill_rect(menu_x, desc_y, menu_w, 2, cfg.titlebox);
            for (li, line) in lines.iter().enumerate() {
                self.text.draw(
                    &mut self.canvas,
                    line,
                    menu_x + 10,
                    desc_y + 6 + (li as i32) * 18,
                    MenuFont::Arial,
                    15,
                    false,
                    Rgba::new(240, 240, 240, 245),
                    None,
                );
            }
        }

        // --- FLOATING COLOUR PREVIEW SWATCH (`Menu.cpp` lines 1703-1717: exact 192x96 swatch!) ---
        if let Some(sel) = selected_item
            && let Some(prev) = sel.preview_colour
        {
            let sw = 192i32; // 0.10 * 1920
            let sh = 96i32;  // 0.0889 * 1080
            let sx = if menu_x + menu_w + sw + 32 < CANVAS_W as i32 {
                menu_x + menu_w + 27
            } else {
                (menu_x - sw - 27).max(12)
            };
            let sy = selected_row_y.clamp(header_y, CANVAS_H as i32 - sh - 24);
            self.canvas
                .fill_rect(sx - 3, sy - 3, sw + 6, sh + 6, Rgba::new(0, 0, 0, 212));
            self.canvas
                .fill_rect(sx, sy, sw, sh, Rgba::new(prev.r, prev.g, prev.b, 255));
        } else if cfg.show_previews
            && let Some(sel) = selected_item
            && let Some(spec) = sel.preview_spec.as_ref()
        {
            self.draw_preview_card(state, spec, menu_x, header_y, menu_w);
        }
    }

    /// Modern menu panel (`cfg.modern_ui == true`): a flat, square-cornered dark panel in the
    /// style of the game's own menus. One accent colour (a thin strip on top, checkbox fills),
    /// a solid light selection bar, plain right-aligned values and no row icons.
    ///
    /// Keeps the exact `(menu_x, list_y, menu_w = 384, row_h = 38)` row geometry that mouse
    /// hit-testing in `menu.rs` relies on.
    fn draw_menu_panel_modern(&mut self, state: &MenyooState, _phase: f32) {
        let cfg = &state.cfg;
        let pal = derive_modern_palette(cfg);
        let items = state.build_items();
        let total = items.len();
        let visible_rows = total.min(MENU_MAXOP);

        // Exact mouse hit-testing geometry (`menu.rs`):
        let menu_w = 384i32;
        let menu_x = ((0.06 + cfg.menu_pos_x) * CANVAS_W as f32).round() as i32;
        let list_y = ((0.159 + cfg.menu_pos_y) * CANVAS_H as f32).round() as i32;
        let row_h = 38i32;
        let list_h = (visible_rows as i32) * row_h;

        let card_r = 3.0f32;
        let pad_v = 6i32;
        let banner_h = 78i32;
        let footer_h = 34i32;
        let accent_h = 3i32;
        let inset = 18i32;

        let body_y = list_y - pad_v;
        let body_h = list_h + pad_v * 2;
        let header_y = body_y - banner_h;
        let footer_y = body_y + body_h;
        let card_h = (footer_y + footer_h) - header_y;

        // Static chrome (shadow, panel, header, footer, hairlines, accent strip), cached.
        let cw_canvas = self.canvas.width;
        let ch_canvas = self.canvas.height;
        let card_key = ModernCardCacheKey {
            phys_w: cw_canvas,
            phys_h: ch_canvas,
            menu_x,
            header_y,
            menu_w,
            card_h,
            banner_h,
            footer_h,
            gradients: false,
            body_bg: pal.body_bg,
            head_top: pal.head_top,
            head_bot: pal.accent,
            foot_top: pal.foot_top,
            foot_bot: pal.foot_bot,
            border: pal.border,
        };
        let can_cache_card = !cfg.cinematic_bars
            && (cfg.menu_pos_x.abs() < 0.15
                || (cfg.crosshair_style == 0 && !cfg.display_compass));
        let used_card_cache = if can_cache_card
            && let Some(ref cached) = self.modern_card_cache
            && cached.key == card_key
        {
            self.canvas.mark_dirty(
                cached.x0 as i32,
                cached.y0 as i32,
                (cached.x0 + cached.w) as i32,
                (cached.y0 + cached.h) as i32,
            );
            for dy in 0..cached.h {
                let dst_off = (cached.y0 + dy) * cw_canvas + cached.x0;
                let src_off = dy * cached.w;
                self.canvas.pixels[dst_off..dst_off + cached.w]
                    .copy_from_slice(&cached.pixels[src_off..src_off + cached.w]);
            }
            true
        } else {
            self.canvas
                .draw_soft_shadow(menu_x, header_y, menu_w, card_h, card_r, 0, 6, 16.0, 110);
            self.canvas
                .fill_rounded_rect(menu_x, header_y, menu_w, card_h, card_r, pal.body_bg);
            // Header and footer: a shade darker than the list.
            self.canvas.fill_rounded_rect_corners(
                menu_x, header_y, menu_w, banner_h, card_r, card_r, 0.0, 0.0, pal.head_top,
            );
            self.canvas.fill_rounded_rect_corners(
                menu_x, footer_y, menu_w, footer_h, 0.0, 0.0, card_r, card_r, pal.foot_top,
            );
            // Accent strip along the top edge.
            self.canvas.fill_rounded_rect_corners(
                menu_x, header_y, menu_w, accent_h, card_r, card_r, 0.0, 0.0, pal.accent,
            );
            // Hairlines under the header and over the footer, and around the panel.
            self.canvas
                .fill_rect(menu_x, header_y + banner_h - 1, menu_w, 1, pal.break_line);
            self.canvas.fill_rect(menu_x, footer_y, menu_w, 1, pal.break_line);
            self.canvas.stroke_rounded_rect(
                menu_x, header_y, menu_w, card_h, card_r, card_r, card_r, card_r, 1.0, pal.border,
            );

            if can_cache_card {
                let pad_x = (22.0 * self.canvas.scale_x.max(self.canvas.scale_y)).ceil() as i32;
                let pad_y = (22.0 * self.canvas.scale_y.max(self.canvas.scale_x)).ceil() as i32;
                let extra_bot = (10.0 * self.canvas.scale_y).ceil() as i32;
                let x0 = (self.canvas.px_x(menu_x) - pad_x).clamp(0, cw_canvas as i32) as usize;
                let y0 = (self.canvas.px_y(header_y) - pad_y).clamp(0, ch_canvas as i32) as usize;
                let x1 =
                    (self.canvas.px_x(menu_x + menu_w) + pad_x).clamp(0, cw_canvas as i32) as usize;
                let y1 = (self.canvas.px_y(header_y + card_h) + extra_bot + pad_y)
                    .clamp(0, ch_canvas as i32) as usize;
                if x0 < x1 && y0 < y1 {
                    let cw = x1 - x0;
                    let ch = y1 - y0;
                    let mut buf = vec![0u32; cw * ch];
                    for dy in 0..ch {
                        let src_off = (y0 + dy) * cw_canvas + x0;
                        let dst_off = dy * cw;
                        buf[dst_off..dst_off + cw]
                            .copy_from_slice(&self.canvas.pixels[src_off..src_off + cw]);
                    }
                    self.modern_card_cache = Some(CachedModernCard {
                        key: card_key,
                        x0,
                        y0,
                        w: cw,
                        h: ch,
                        pixels: buf,
                    });
                }
            }
            false
        };
        let _ = used_card_cache;

        // Header: small eyebrow over the submenu title.
        let eyebrow: &str = if cfg.category_banners {
            match state.current_sub {
                SubmenuId::WeaponOptions | SubmenuId::WeaponAttachments => "GOTTWOAPPLES  /  ARMORY",
                SubmenuId::VehicleCustoms
                | SubmenuId::VehicleLscMods
                | SubmenuId::VehicleExtras
                | SubmenuId::VehicleDoors
                | SubmenuId::SavedVehicles
                | SubmenuId::VehicleTechSystems => "GOTTWOAPPLES  /  CUSTOMS",
                SubmenuId::VehicleSpawner => "GOTTWOAPPLES  /  GARAGE",
                _ => "GOTTWOAPPLES",
            }
        } else {
            "GOTTWOAPPLES"
        };
        let eyebrow = crate::i18n::tr(eyebrow);
        let raw_title = if matches!(state.current_sub, SubmenuId::MainMenu) {
            "Main Menu".to_owned()
        } else {
            state.current_title()
        };
        let title = crate::i18n::tr(&raw_title);
        let mut title_px = 28i32;
        let (mut tw, mut th) = self.text.measure(&title, MenuFont::Caps, title_px, true);
        while tw > menu_w - inset * 2 && title_px > 18 {
            title_px -= 1;
            let (nw, nh) = self.text.measure(&title, MenuFont::Caps, title_px, true);
            tw = nw;
            th = nh;
        }
        let (ew, eh) = self.text.measure(&eyebrow, MenuFont::Caps, 13, true);
        let (vw, _) = self.text.measure(TRAINER_VERSION_TAG, MenuFont::Caps, 13, true);
        let head_inner_top = header_y + accent_h;
        let head_inner_h = banner_h - accent_h;
        let block_h = eh + 2 + th;
        let ey = head_inner_top + (head_inner_h - block_h) / 2;
        let title_x = menu_x + inset;
        self.text.draw(
            &mut self.canvas,
            &eyebrow,
            menu_x + inset,
            ey,
            MenuFont::Caps,
            13,
            true,
            pal.accent_text,
            None,
        );
        let ver_x = menu_x + menu_w - inset - vw;
        if ver_x >= menu_x + inset + ew + 8 {
            self.text.draw(
                &mut self.canvas,
                TRAINER_VERSION_TAG,
                ver_x,
                ey,
                MenuFont::Caps,
                13,
                true,
                pal.row_muted,
                None,
            );
        }
        self.text.draw(
            &mut self.canvas,
            &title,
            title_x,
            ey + eh + 2,
            MenuFont::Caps,
            title_px,
            true,
            pal.title_text,
            None,
        );

        // Scroll window & option rows.
        let cur_1 = state.current_op + 1;
        let start_idx = if total <= MENU_MAXOP || cur_1 < MENU_SCROLLOP {
            0
        } else if cur_1 > total.saturating_sub(MENU_BETOP) {
            total.saturating_sub(MENU_MAXOP)
        } else {
            cur_1 - MENU_SCROLLOP
        };
        let end_idx = (start_idx + MENU_MAXOP).min(total);

        let mut selected_item: Option<&MenuItem> = None;
        let mut selected_row_y = list_y;

        for (vis_i, idx) in (start_idx..end_idx).enumerate() {
            let item = &items[idx];
            let ry = list_y + (vis_i as i32) * row_h;
            let is_sel = idx == state.current_op && !item.is_break;

            if item.is_break {
                let clean_lbl = item.label.trim().trim_matches('-').trim();
                let raw_show = if clean_lbl.is_empty() {
                    item.label.trim()
                } else {
                    clean_lbl
                };
                let show = crate::i18n::tr(raw_show).to_uppercase();
                let mut brk_px = 13i32;
                let (mut bw, mut bh) = self.text.measure(&show, MenuFont::Caps, brk_px, true);
                while bw > menu_w - inset * 2 && brk_px > 10 {
                    brk_px -= 1;
                    let (nw, nh) = self.text.measure(&show, MenuFont::Caps, brk_px, true);
                    bw = nw;
                    bh = nh;
                }
                let _ = bw;
                // Sits low in its row so it reads as the heading of the rows below it.
                self.text.draw(
                    &mut self.canvas,
                    &show,
                    menu_x + inset,
                    ry + row_h - bh - 7,
                    MenuFont::Caps,
                    brk_px,
                    true,
                    pal.break_text,
                    None,
                );
                continue;
            }

            if is_sel {
                selected_item = Some(item);
                selected_row_y = ry;
                self.canvas.fill_rect(menu_x + 1, ry, menu_w - 2, row_h, pal.sel_bg);
            }

            // Rows use the clean sans (Chalet London / Segoe UI) unless the user picked a
            // specific face other than the default.
            let raw_font = if is_sel { cfg.font_selection } else { cfg.font_options };
            let row_font = if matches!(raw_font, MenuFont::Impact | MenuFont::Italic) {
                MenuFont::Arial
            } else {
                raw_font
            };
            let opt_px = match row_font {
                MenuFont::Arial => 17,
                MenuFont::Caps => 17,
                MenuFont::Pricedown => 20,
                _ => 19,
            };
            let text_col = if is_sel { pal.sel_text } else { pal.row_text };
            let value_col = if is_sel { pal.sel_text } else { pal.row_muted };
            let right_edge = menu_x + menu_w - inset;
            let cy = ry as f32 + row_h as f32 * 0.5;

            // Right-side controls get at most 42% of the width; reserve it so labels never
            // run into them.
            let max_right_w = (menu_w * RIGHT_CONTROL_MAX_FRAC_NUM) / RIGHT_CONTROL_MAX_FRAC_DEN;
            let (right_reserved, right_text_fitted) = match &item.right {
                ItemRight::None => (0, None),
                ItemRight::SubmenuArrow => (14, None),
                ItemRight::ToggleGlobe(_) => (22, None),
                ItemRight::Tick(_) => (20, None),
                ItemRight::Slider { text, adjustable } => {
                    let tr_val = crate::i18n::tr(text);
                    let pad = if is_sel && *adjustable { 30 } else { 4 };
                    let max_val_w = (max_right_w - pad).max(40);
                    let fitted = fit_text_ellipsis(
                        &mut self.text,
                        &tr_val,
                        MenuFont::Arial,
                        16,
                        false,
                        max_val_w,
                    );
                    let (vw, _) = self.text.measure(&fitted, MenuFont::Arial, 16, false);
                    (vw + pad, Some(fitted))
                }
                ItemRight::Tag(tag) => {
                    let tr_tag = crate::i18n::tr(tag);
                    let max_tag_w = (max_right_w - 4).max(40);
                    let fitted = fit_text_ellipsis(
                        &mut self.text,
                        &tr_tag,
                        MenuFont::Arial,
                        16,
                        false,
                        max_tag_w,
                    );
                    let (vw, _) = self.text.measure(&fitted, MenuFont::Arial, 16, false);
                    (vw + 4, Some(fitted))
                }
            };

            let show_star = matches!(item.action, Action::OpenSub(SubmenuId::Favorites))
                || state.is_item_favorited(state.current_sub, item);
            let is_modified = state.item_is_modified(item);
            let mod_reserve = if is_modified { 12 } else { 0 };
            let mut span_left = menu_x + inset;
            if show_star {
                let star_col = if is_sel && pal.sel_bg.r > 200 && pal.sel_bg.g > 200 {
                    Rgba::new(196, 136, 12, 255)
                } else {
                    Rgba::new(250, 204, 60, 255)
                };
                self.canvas.draw_star((span_left + 7) as f32, cy, 6.2, star_col);
                span_left += 18;
            }
            let span_right = (right_edge - right_reserved - mod_reserve - 10).max(span_left + 60);
            let max_label_w = (span_right - span_left).max(60);
            let tr_label = crate::i18n::tr(&item.label);
            let label_shown = fit_text_ellipsis(
                &mut self.text,
                &tr_label,
                row_font,
                opt_px,
                false,
                max_label_w,
            );
            let (lw, lh) = self.text.measure(&label_shown, row_font, opt_px, false);
            let lx = compute_row_text_x(span_left, span_right, lw, cfg.centre_options);
            let ly = ry + (row_h - lh) / 2;
            let label_col = if let Some(c) = item.label_colour {
                if is_sel
                    && (u16::from(pal.sel_bg.r)
                        + u16::from(pal.sel_bg.g)
                        + u16::from(pal.sel_bg.b))
                        > 480
                {
                    Rgba::new(
                        ((u16::from(c.r) * 4) / 5) as u8,
                        ((u16::from(c.g) * 3) / 5) as u8,
                        ((u16::from(c.b) * 3) / 5) as u8,
                        c.a,
                    )
                } else {
                    c
                }
            } else {
                text_col
            };
            self.text.draw(
                &mut self.canvas,
                &label_shown,
                lx,
                ly,
                row_font,
                opt_px,
                false,
                label_col,
                None,
            );

            if is_modified {
                let dot_col = if is_sel {
                    Rgba::new(250, 195, 65, 255)
                } else {
                    Rgba::new(245, 175, 55, 230)
                };
                let dot_x = (right_edge - right_reserved - 6) as f32;
                self.canvas.fill_circle(dot_x, cy, 3.0, dot_col);
            }

            match &item.right {
                ItemRight::None => {}
                ItemRight::SubmenuArrow => {
                    self.canvas
                        .draw_chevron((right_edge - 3) as f32, cy + 0.5, 4.0, 3, value_col);
                }
                ItemRight::ToggleGlobe(on) => {
                    self.draw_checkbox(right_edge - 7, cy, *on, is_sel, &pal);
                }
                ItemRight::Tick(active) => {
                    if *active {
                        let col = if is_sel { pal.sel_text } else { pal.accent };
                        self.canvas.draw_tick((right_edge - 7) as f32, cy, 8.0, col);
                    }
                }
                ItemRight::Slider { text, adjustable } => {
                    let shown = right_text_fitted.as_deref().unwrap_or(text.as_str());
                    let (vw, vh) = self.text.measure(shown, MenuFont::Arial, 16, false);
                    let vy = ry + (row_h - vh) / 2;
                    if is_sel && *adjustable {
                        let vx = right_edge - vw - 14;
                        self.canvas.draw_chevron((vx - 9) as f32, cy, 4.0, 2, value_col);
                        self.text.draw(
                            &mut self.canvas,
                            shown,
                            vx,
                            vy,
                            MenuFont::Arial,
                            16,
                            false,
                            value_col,
                            None,
                        );
                        self.canvas.draw_chevron((right_edge - 3) as f32, cy, 4.0, 3, value_col);
                    } else {
                        self.text.draw(
                            &mut self.canvas,
                            shown,
                            right_edge - vw,
                            vy,
                            MenuFont::Arial,
                            16,
                            false,
                            value_col,
                            None,
                        );
                    }
                }
                ItemRight::Tag(tag) => {
                    let shown = right_text_fitted.as_deref().unwrap_or(tag.as_str());
                    let (vw, vh) = self.text.measure(shown, MenuFont::Arial, 16, false);
                    self.text.draw(
                        &mut self.canvas,
                        shown,
                        right_edge - vw,
                        ry + (row_h - vh) / 2,
                        MenuFont::Arial,
                        16,
                        false,
                        value_col,
                        None,
                    );
                }
            }
        }

        // Footer: open/close hint on the left, scroll arrows, `<cur> / <total>` on the right.
        let use_ps = state_use_playstation_glyphs(state);
        let foot = compute_modern_footer_layout(
            &mut self.text,
            menu_x,
            menu_w,
            cfg.open_key_vk,
            state.using_controller,
            use_ps,
            state.current_op,
            total,
        );
        self.text.draw(
            &mut self.canvas,
            &foot.badge_text,
            foot.badge_x,
            footer_y + (footer_h - foot.badge_h) / 2,
            MenuFont::Arial,
            13,
            true,
            pal.foot_text,
            None,
        );
        if let Some(fcx) = foot.scroll_arrows_cx {
            let fcy = footer_y as f32 + footer_h as f32 * 0.5;
            self.canvas.draw_scroll_arrows(fcx, fcy, pal.foot_text);
        }
        self.text.draw(
            &mut self.canvas,
            &foot.count_text,
            foot.count_x,
            footer_y + (footer_h - foot.count_h) / 2,
            MenuFont::Arial,
            14,
            true,
            pal.foot_text,
            None,
        );

        // Description bar below the footer (when enabled).
        if cfg.show_description_bar
            && let Some(sel) = selected_item
            && !sel.description.is_empty()
        {
            let desc_y = footer_y + footer_h + 6;
            let max_desc_w = menu_w - inset * 2;
            let desc_tr = crate::i18n::tr(&sel.description);
            let lines = wrap_text(&mut self.text, &desc_tr, MenuFont::Arial, 15, max_desc_w);
            let desc_h = 18 + (lines.len() as i32) * 19;
            self.canvas
                .draw_soft_shadow(menu_x, desc_y, menu_w, desc_h, card_r, 0, 4, 12.0, 90);
            self.canvas
                .fill_rounded_rect(menu_x, desc_y, menu_w, desc_h, card_r, pal.body_bg);
            self.canvas.stroke_rounded_rect(
                menu_x, desc_y, menu_w, desc_h, card_r, card_r, card_r, card_r, 1.0, pal.border,
            );
            for (li, line) in lines.iter().enumerate() {
                self.text.draw(
                    &mut self.canvas,
                    line,
                    menu_x + inset,
                    desc_y + 9 + (li as i32) * 19,
                    MenuFont::Arial,
                    15,
                    false,
                    pal.row_text,
                    None,
                );
            }
        }

        // Colour swatch OR studio preview card beside the menu.
        if let Some(sel) = selected_item
            && let Some(prev) = sel.preview_colour
        {
            let sw = 192i32;
            let sh = 96i32;
            let sx = if menu_x + menu_w + sw + 32 < CANVAS_W as i32 {
                menu_x + menu_w + 16
            } else {
                (menu_x - sw - 16).max(12)
            };
            let sy = selected_row_y.clamp(header_y, CANVAS_H as i32 - sh - 24);
            self.canvas
                .draw_soft_shadow(sx - 4, sy - 4, sw + 8, sh + 8, card_r, 0, 4, 12.0, 100);
            self.canvas
                .fill_rounded_rect(sx - 4, sy - 4, sw + 8, sh + 8, card_r, pal.body_bg);
            self.canvas
                .fill_rect(sx, sy, sw, sh, Rgba::new(prev.r, prev.g, prev.b, 255));
            self.canvas.stroke_rounded_rect(
                sx - 4, sy - 4, sw + 8, sh + 8, card_r, card_r, card_r, card_r, 1.0, pal.border,
            );
        } else if cfg.show_previews
            && let Some(sel) = selected_item
            && let Some(spec) = sel.preview_spec.as_ref()
        {
            self.draw_preview_card(state, spec, menu_x, header_y, menu_w);
        }
    }

    /// Square checkbox for on/off rows: accent fill with a tick when on, an outline when off.
    fn draw_checkbox(&mut self, cx: i32, cy: f32, on: bool, selected: bool, pal: &ModernPalette) {
        let size = 14i32;
        let x = cx - size / 2;
        let y = (cy - size as f32 / 2.0).round() as i32;
        if on {
            let fill = if selected { pal.sel_text } else { pal.accent };
            let tick = if selected { pal.sel_bg } else { pal.on_accent };
            self.canvas.fill_rounded_rect(x, y, size, size, 2.0, fill);
            self.canvas.draw_tick(cx as f32, cy, 6.5, tick);
        } else {
            let rim = if selected {
                Rgba::new(pal.sel_text.r, pal.sel_text.g, pal.sel_text.b, 150)
            } else {
                pal.row_muted
            };
            self.canvas
                .stroke_rounded_rect(x, y, size, size, 2.0, 2.0, 2.0, 2.0, 1.5, rim);
        }
    }

    /// Floating studio / live-snapshot PNG preview card beside the main menu panel
    /// for Vehicles, Weapons, Peds, Props, and Weathers (`GotTwoApples/Previews/*/*.png`).
    fn draw_preview_card(
        &mut self,
        state: &MenyooState,
        spec: &PreviewSpec,
        menu_x: i32,
        header_y: i32,
        menu_w: i32,
    ) {
        // A card only for items that have a real photo.
        if self.previews.resolve(&state.stuff_dir, spec).is_none() {
            return;
        }
        let cfg = &state.cfg;
        let card_w = PREVIEW_W as i32 + 20;
        let card_h = 34 + PREVIEW_H as i32 + 54;
        let cx = if menu_x + menu_w + card_w + 28 < CANVAS_W as i32 {
            menu_x + menu_w + 18
        } else {
            (menu_x - card_w - 18).max(12)
        };
        let cy = header_y.clamp(24, CANVAS_H as i32 - card_h - 68);

        if cfg.modern_ui {
            let pal = derive_modern_palette(cfg);
            let r = 12.0f32;
            let card_h = card_h + 6;
            let cy = header_y.clamp(24, CANVAS_H as i32 - card_h - 68);
            self.canvas
                .draw_soft_shadow(cx, cy, card_w, card_h, r, 0, 10, 16.0, 150);
            self.canvas
                .fill_rounded_rect(cx, cy, card_w, card_h, r, pal.body_bg);
            // Subtle top-rounded tinted glass header band flush with the 12px card radius
            let hdr_h = 34i32;
            let hdr_top = mix_rgba(pal.body_bg, pal.head_top, 0.24, 240);
            let hdr_bot = mix_rgba(pal.body_bg, pal.head_bot, 0.10, 238);
            self.canvas.fill_rounded_gradient(
                cx, cy, card_w, hdr_h, r, r, 0.0, 0.0, hdr_top, hdr_bot, true,
            );
            self.canvas.fill_rect(
                cx + 2,
                cy + hdr_h - 1,
                card_w - 4,
                1,
                Rgba::new(255, 255, 255, 34),
            );

            // Header bar: kind label left + rounded category badge pill right
            let hdr = spec.kind.header_label();
            let (_, hh) = self.text.measure(hdr, MenuFont::Arial, 12, true);
            self.text.draw(
                &mut self.canvas,
                hdr,
                cx + 12,
                cy + (hdr_h - hh) / 2,
                MenuFont::Arial,
                12,
                true,
                pal.break_text,
                None,
            );
            if !spec.badge.is_empty() {
                let (bw, bh) = self.text.measure(&spec.badge, MenuFont::Arial, 11, true);
                let pill_w = (bw + 14).min(134);
                let pill_h = (bh + 6).max(18);
                let px = cx + card_w - pill_w - 10;
                let py = cy + (hdr_h - pill_h) / 2;
                self.canvas.fill_rounded_rect(
                    px,
                    py,
                    pill_w,
                    pill_h,
                    (pill_h as f32) * 0.5,
                    Rgba::new(255, 255, 255, 22),
                );
                self.canvas.stroke_rounded_rect(
                    px,
                    py,
                    pill_w,
                    pill_h,
                    (pill_h as f32) * 0.5,
                    (pill_h as f32) * 0.5,
                    (pill_h as f32) * 0.5,
                    (pill_h as f32) * 0.5,
                    1.0,
                    Rgba::new(pal.border.r, pal.border.g, pal.border.b, 145),
                );
                self.text.draw(
                    &mut self.canvas,
                    &spec.badge,
                    px + 7,
                    py + (pill_h - bh) / 2,
                    MenuFont::Arial,
                    11,
                    true,
                    Rgba::new(245, 250, 255, 250),
                    None,
                );
            }

            // Rounded 320x180 PNG artwork frame
            let ix = cx + 10;
            let iy = cy + 42;
            if let Some(px) = self.previews.resolve(&state.stuff_dir, spec) {
                self.canvas
                    .blit_argb_rounded(ix, iy, PREVIEW_W, PREVIEW_H, 8.0, px);
            } else {
                self.canvas.fill_rounded_gradient(
                    ix,
                    iy,
                    PREVIEW_W as i32,
                    PREVIEW_H as i32,
                    8.0,
                    8.0,
                    8.0,
                    8.0,
                    Rgba::new(26, 34, 52, 255),
                    Rgba::new(14, 19, 32, 255),
                    true,
                );
            }
            self.canvas.stroke_rounded_rect(
                ix,
                iy,
                PREVIEW_W as i32,
                PREVIEW_H as i32,
                8.0,
                8.0,
                8.0,
                8.0,
                1.0,
                Rgba::new(255, 255, 255, 45),
            );

            // Bottom caption strip: clean modern typography
            let max_text_w = card_w - 24;
            let title = fit_text_ellipsis(
                &mut self.text,
                &spec.title,
                MenuFont::Arial,
                18,
                true,
                max_text_w,
            );
            self.text.draw(
                &mut self.canvas,
                &title,
                cx + 12,
                iy + PREVIEW_H as i32 + 6,
                MenuFont::Arial,
                18,
                true,
                Rgba::new(248, 250, 252, 255),
                None,
            );
            let sub = fit_text_ellipsis(
                &mut self.text,
                &spec.subtitle,
                MenuFont::Arial,
                13,
                false,
                max_text_w,
            );
            self.text.draw(
                &mut self.canvas,
                &sub,
                cx + 12,
                iy + PREVIEW_H as i32 + 28,
                MenuFont::Arial,
                13,
                false,
                pal.break_text,
                None,
            );

            // Outer glowing theme border
            self.canvas.stroke_rounded_rect(
                cx, cy, card_w, card_h, r, r, r, r, 1.5, pal.border,
            );
            return;
        }

        // Outer soft shadow & translucent dark glass frame
        self.canvas
            .fill_rect(cx - 3, cy - 3, card_w + 6, card_h + 6, Rgba::new(0, 0, 0, 165));
        self.canvas
            .fill_rect(cx, cy, card_w, card_h, Rgba::new(10, 12, 18, 228));
        self.canvas.fill_rect(cx, cy, card_w, 3, cfg.titlebox);
        self.canvas
            .fill_rect(cx, cy + card_h - 2, card_w, 2, cfg.accent);

        // Header bar: kind label left + category badge pill right
        let hdr = spec.kind.header_label();
        self.text.draw(
            &mut self.canvas,
            hdr,
            cx + 11,
            cy + 10,
            MenuFont::Caps,
            13,
            true,
            Rgba::new(210, 224, 240, 240),
            None,
        );
        if !spec.badge.is_empty() {
            let (bw, _) = self.text.measure(&spec.badge, MenuFont::Caps, 12, true);
            let pill_w = (bw + 14).min(130);
            let px = cx + card_w - pill_w - 10;
            self.canvas
                .fill_rect(px, cy + 7, pill_w, 20, Rgba::new(255, 255, 255, 22));
            self.canvas.fill_rect(px, cy + 25, pill_w, 2, cfg.accent);
            self.text.draw(
                &mut self.canvas,
                &spec.badge,
                px + 7,
                cy + 10,
                MenuFont::Caps,
                12,
                true,
                Rgba::new(245, 250, 255, 250),
                None,
            );
        }

        // 320x180 PNG artwork frame
        let ix = cx + 10;
        let iy = cy + 34;
        self.canvas.fill_rect(
            ix - 1,
            iy - 1,
            PREVIEW_W as i32 + 2,
            PREVIEW_H as i32 + 2,
            Rgba::new(255, 255, 255, 42),
        );
        if let Some(px) = self.previews.resolve(&state.stuff_dir, spec) {
            self.canvas
                .blit_argb_opaque(ix, iy, PREVIEW_W, PREVIEW_H, px);
        } else {
            self.canvas.fill_gradient_nav(
                ix,
                iy,
                PREVIEW_W as i32,
                PREVIEW_H as i32,
                Rgba::new(24, 30, 44, 255),
                true,
            );
        }

        // Bottom caption strip: title + subtitle
        let max_text_w = card_w - 22;
        let title = fit_text_ellipsis(
            &mut self.text,
            &spec.title,
            MenuFont::Impact,
            20,
            true,
            max_text_w,
        );
        self.text.draw(
            &mut self.canvas,
            &title,
            cx + 11,
            iy + PREVIEW_H as i32 + 7,
            MenuFont::Impact,
            20,
            true,
            Rgba::new(255, 255, 255, 255),
            Some((Rgba::new(0, 0, 0, 180), 1)),
        );
        let sub = fit_text_ellipsis(
            &mut self.text,
            &spec.subtitle,
            MenuFont::Arial,
            14,
            false,
            max_text_w,
        );
        self.text.draw(
            &mut self.canvas,
            &sub,
            cx + 11,
            iy + PREVIEW_H as i32 + 31,
            MenuFont::Arial,
            14,
            false,
            Rgba::new(178, 224, 245, 235),
            None,
        );
    }

    /// Classic GTA V `THEFEED` bottom-left feed notifications (`Game::Print::PrintBottomLeft`).
    fn draw_toasts(&mut self, state: &MenyooState, now: Instant) {
        let card_w = 348i32;
        // Keep toasts clear of the menu panel/footer while GotTwoApples is open; classic bottom-left when closed.
        let (base_x, mut cur_y) = if state.is_open {
            (CANVAS_W as i32 - card_w - 34, CANVAS_H as i32 - 86)
        } else {
            (34i32, CANVAS_H as i32 - 224)
        };

        for toast in state.toasts.iter().rev() {
            let alpha = toast.alpha(now);
            if alpha <= 0.01 {
                continue;
            }
            let a_bg = (182.0 * alpha) as u8;
            let a_fg = (255.0 * alpha) as u8;

            let text_pad_x = if state.cfg.modern_ui { 18 } else { 11 };
            let lines = wrap_text(
                &mut self.text,
                &toast.body,
                MenuFont::Arial,
                16,
                card_w - text_pad_x - 12,
            );
            let has_header = !toast.sender.is_empty();
            let card_h = if has_header {
                34 + (lines.len() as i32) * 19
            } else {
                16 + (lines.len() as i32) * 19
            };
            let top_y = cur_y - card_h;

            if state.cfg.modern_ui {
                let pal = derive_modern_palette(&state.cfg);
                let glass = Rgba::new(
                    pal.body_bg.r,
                    pal.body_bg.g,
                    pal.body_bg.b,
                    (f32::from(pal.body_bg.a) * alpha) as u8,
                );
                let accent_bar = Rgba::new(
                    pal.border.r,
                    pal.border.g,
                    pal.border.b,
                    (235.0 * alpha) as u8,
                );
                let rim = Rgba::new(
                    pal.border.r,
                    pal.border.g,
                    pal.border.b,
                    (130.0 * alpha) as u8,
                );
                self.canvas.draw_soft_shadow(
                    base_x,
                    top_y,
                    card_w,
                    card_h,
                    10.0,
                    0,
                    6,
                    12.0,
                    (125.0 * alpha) as u8,
                );
                self.canvas
                    .fill_rounded_rect(base_x, top_y, card_w, card_h, 10.0, glass);
                self.canvas.fill_rounded_rect(
                    base_x + 8,
                    top_y + 8,
                    3,
                    card_h - 16,
                    1.5,
                    accent_bar,
                );
                self.canvas.stroke_rounded_rect(
                    base_x, top_y, card_w, card_h, 10.0, 10.0, 10.0, 10.0, 1.2, rim,
                );
            } else {
                // Authentic GTA V THEFEED dark translucent charcoal card (zero neon sidebars!)
                self.canvas
                    .fill_rect(base_x, top_y, card_w, card_h, Rgba::new(0, 0, 0, a_bg));
                self.canvas.fill_rect(
                    base_x,
                    top_y,
                    card_w,
                    1,
                    Rgba::new(255, 255, 255, (32.0 * alpha) as u8),
                );
            }

            let body_y = if has_header {
                let hdr = compute_toast_header_layout(
                    &mut self.text,
                    base_x,
                    card_w,
                    text_pad_x,
                    &toast.sender,
                    &toast.subtitle,
                );
                if !hdr.sender_text.is_empty() {
                    self.text.draw(
                        &mut self.canvas,
                        &hdr.sender_text,
                        hdr.sender_x,
                        top_y + 7,
                        MenuFont::Arial,
                        16,
                        true,
                        Rgba::new(255, 255, 255, a_fg),
                        None,
                    );
                }
                if let Some((sub_text, sub_x)) = hdr.subtitle {
                    self.text.draw(
                        &mut self.canvas,
                        &sub_text,
                        sub_x,
                        top_y + 8,
                        MenuFont::Arial,
                        14,
                        false,
                        Rgba::new(93, 182, 229, a_fg),
                        None,
                    );
                }
                top_y + 28
            } else {
                top_y + 8
            };

            for (li, line) in lines.iter().enumerate() {
                self.text.draw(
                    &mut self.canvas,
                    line,
                    base_x + text_pad_x,
                    body_y + (li as i32) * 19,
                    MenuFont::Arial,
                    16,
                    false,
                    Rgba::new(236, 236, 236, a_fg),
                    None,
                );
            }
            cur_y = top_y - 8;
        }
    }

    /// Authentic GTA V bottom-right `instructional_buttons` bar (`Menu::set_opened_IB` & `draw_IB`),
    /// automatically rendering PlayStation (PS5 DualSense) analytical vector glyphs or Xbox / KB+M badges.
    fn draw_instructional_buttons(&mut self, state: &MenyooState) {
        enum PromptBadge<'a> {
            Xbox(&'a str, Rgba),
            Ps(PsGlyph),
            Pill(&'a str),
        }

        let bar_h = 34i32;
        let bar_y = CANVAS_H as i32 - 52;
        let back_lbl = if state.current_sub == SubmenuId::MainMenu {
            "Exit"
        } else {
            "Back"
        };
        let items = state.build_items();
        let total = items.len();
        let sel_item = items.get(state.current_op);
        let on_slider = sel_item
            .is_some_and(|i| matches!(i.right, ItemRight::Slider { adjustable: true, .. }));
        let can_fav = sel_item.is_some_and(|i| state.item_is_favoritable(state.current_sub, i));
        let is_fav = sel_item.is_some_and(|i| state.is_item_favorited(state.current_sub, i));
        let can_reset = sel_item.is_some_and(|i| state.item_is_resettable(i));
        let fav_lbl = if is_fav { "Unfavorite" } else { "Favorite" };
        let use_ps = state_use_playstation_glyphs(state);

        let pairs: Vec<(&str, PromptBadge<'_>)> = if state.using_controller {
            if use_ps {
                let mut v = vec![(back_lbl, PromptBadge::Ps(PsGlyph::Circle))];
                if on_slider {
                    v.push(("Adjust", PromptBadge::Pill("◄ ►")));
                } else {
                    v.push(("Select", PromptBadge::Ps(PsGlyph::Cross)));
                }
                if can_fav {
                    v.push((fav_lbl, PromptBadge::Ps(PsGlyph::Triangle)));
                }
                if can_reset {
                    v.push(("Reset", PromptBadge::Ps(PsGlyph::Square)));
                }
                if total > MENU_MAXOP {
                    v.push(("Page", PromptBadge::Pill("L1 / R1")));
                }
                if state.current_sub == SubmenuId::MainMenu {
                    v.push(("Toggle", PromptBadge::Pill("R1 + ◀")));
                }
                v
            } else {
                let mut v = vec![(
                    back_lbl,
                    PromptBadge::Xbox("B", Rgba::new(224, 50, 50, 255)),
                )];
                if on_slider {
                    v.push(("Adjust", PromptBadge::Pill("◄ ►")));
                } else {
                    v.push((
                        "Select",
                        PromptBadge::Xbox("A", Rgba::new(114, 204, 114, 255)),
                    ));
                }
                if can_fav {
                    v.push((
                        fav_lbl,
                        PromptBadge::Xbox("Y", Rgba::new(240, 200, 60, 255)),
                    ));
                }
                if can_reset {
                    v.push((
                        "Reset",
                        PromptBadge::Xbox("X", Rgba::new(70, 150, 240, 255)),
                    ));
                }
                if total > MENU_MAXOP {
                    v.push(("Page", PromptBadge::Pill("LB / RB")));
                }
                if state.current_sub == SubmenuId::MainMenu {
                    v.push(("Toggle", PromptBadge::Pill("RB + ◀")));
                }
                v
            }
        } else {
            let mut v = vec![(back_lbl, PromptBadge::Pill("BKSP"))];
            if on_slider {
                v.push(("Adjust", PromptBadge::Pill("◄ ►")));
            } else {
                v.push(("Select", PromptBadge::Pill("ENTER")));
            }
            if can_fav {
                v.push((fav_lbl, PromptBadge::Pill("F")));
            }
            if can_reset {
                v.push(("Reset", PromptBadge::Pill("R")));
            }
            v
        };

        let mut total_w = 18i32;
        for (lbl, badge) in &pairs {
            let tr_lbl = crate::i18n::tr(lbl);
            let (lw, _) = self.text.measure(&tr_lbl, MenuFont::Arial, 16, false);
            let kw = match badge {
                PromptBadge::Xbox(_, _) | PromptBadge::Ps(_) => 24,
                PromptBadge::Pill(key) => self.text.measure(key, MenuFont::Caps, 13, true).0 + 14,
            };
            total_w += lw + kw + 22;
        }

        // Offset cleanly left of native bottom-right game prompts!
        let bar_x = (CANVAS_W as i32 - total_w - 220).max(24);
        if state.cfg.modern_ui {
            let pal = derive_modern_palette(&state.cfg);
            self.canvas
                .draw_soft_shadow(bar_x, bar_y, total_w, bar_h, 10.0, 0, 5, 10.0, 110);
            self.canvas
                .fill_rounded_rect(bar_x, bar_y, total_w, bar_h, 10.0, pal.body_bg);
            self.canvas.stroke_rounded_rect(
                bar_x,
                bar_y,
                total_w,
                bar_h,
                10.0,
                10.0,
                10.0,
                10.0,
                1.2,
                Rgba::new(pal.border.r, pal.border.g, pal.border.b, 135),
            );
        } else {
            // Exact `Menu.cpp` line 829: `RGBA(0, 0, 0, 80)` subtle dark strip!
            self.canvas
                .fill_rect(bar_x, bar_y, total_w, bar_h, Rgba::new(0, 0, 0, 108));
        }

        let mut cx = bar_x + 12;
        for (lbl, badge) in pairs {
            let tr_lbl = crate::i18n::tr(lbl);
            let (lw, lh) = self.text.measure(&tr_lbl, MenuFont::Arial, 16, false);
            self.text.draw(
                &mut self.canvas,
                &tr_lbl,
                cx,
                bar_y + (bar_h - lh) / 2,
                MenuFont::Arial,
                16,
                false,
                Rgba::new(242, 242, 242, 245),
                None,
            );
            cx += lw + 8;

            match badge {
                PromptBadge::Xbox(key, col) => {
                    self.canvas
                        .fill_circle((cx + 11) as f32, (bar_y + bar_h / 2) as f32, 11.0, col);
                    let (kw, kh) = self.text.measure(key, MenuFont::Arial, 14, true);
                    self.text.draw(
                        &mut self.canvas,
                        key,
                        cx + 11 - kw / 2,
                        bar_y + (bar_h - kh) / 2,
                        MenuFont::Arial,
                        14,
                        true,
                        Rgba::new(10, 10, 14, 255),
                        None,
                    );
                    cx += 34;
                }
                PromptBadge::Ps(glyph) => {
                    self.canvas
                        .draw_ps_button((cx + 11) as f32, (bar_y + bar_h / 2) as f32, glyph);
                    cx += 34;
                }
                PromptBadge::Pill(key) => {
                    let (kw, kh) = self.text.measure(key, MenuFont::Caps, 13, true);
                    let bw = kw + 12;
                    if state.cfg.modern_ui {
                        self.canvas.fill_rounded_rect(
                            cx,
                            bar_y + 6,
                            bw,
                            bar_h - 12,
                            5.0,
                            Rgba::new(241, 245, 249, 240),
                        );
                    } else {
                        self.canvas.fill_rect(
                            cx,
                            bar_y + 6,
                            bw,
                            bar_h - 12,
                            Rgba::new(242, 242, 242, 235),
                        );
                    }
                    self.text.draw(
                        &mut self.canvas,
                        key,
                        cx + 6,
                        bar_y + (bar_h - kh) / 2,
                        MenuFont::Caps,
                        13,
                        true,
                        Rgba::new(10, 10, 14, 255),
                        None,
                    );
                    cx += bw + 16;
                }
            }
        }
    }

    fn draw_top_right_hud(&mut self, state: &MenyooState) -> i32 {
        // Start cleanly below GTA's native top-right Wanted Stars + Cash/Bank HUD stack (`y = 24..156`)!
        let mut y = 168i32;
        let right = CANVAS_W as i32 - 32;
        let snap = crate::host_bridge::latest_perf();

        if crate::profiler::show_on_screen() {
            for line in crate::profiler::latest_lines() {
                let (w, h) = self.text.measure(&line, MenuFont::Arial, 17, true);
                self.canvas
                    .fill_rect(right - w - 20, y - 4, w + 20, h + 8, Rgba::new(8, 10, 16, 200));
                self.text.draw(
                    &mut self.canvas,
                    &line,
                    right - w - 10,
                    y,
                    MenuFont::Arial,
                    17,
                    true,
                    Rgba::new(255, 225, 120, 255),
                    None,
                );
                y += h + 10;
            }
            y += 6;
        }

        if state.cfg.display_fps {
            let text = if snap.fps > 0.05 {
                format!("{:.1} FPS  ({:.1} ms)", snap.fps, snap.frame_ms)
            } else {
                "GOTTWOAPPLES  •  READY".to_owned()
            };
            let (w, h) = self.text.measure(&text, MenuFont::Impact, 26, true);
            self.canvas
                .fill_rect(right - w - 22, y - 4, w + 22, h + 10, Rgba::new(8, 10, 16, 175));
            self.text.draw(
                &mut self.canvas,
                &text,
                right - w - 11,
                y,
                MenuFont::Impact,
                26,
                true,
                Rgba::new(112, 255, 145, 255),
                Some((Rgba::new(0, 0, 0, 210), 1)),
            );
            y += h + 16;
        }

        if state.cfg.display_telemetry {
            let line = if snap.draws > 0 || snap.card_busy_pct > 0.0 {
                format!(
                    "DRAWS {:.0}  |  GPU {:.0}%  |  VRAM {:.1}/{:.1} GB  |  RAM {:.1} GB",
                    snap.draws,
                    snap.card_busy_pct,
                    snap.vram_used_mb as f64 / 1024.0,
                    snap.vram_budget_mb as f64 / 1024.0,
                    snap.ram_ws_mb as f64 / 1024.0,
                )
            } else {
                format!(
                    "FPS {:.1} ({:.1} ms)  |  VRAM {:.1}/{:.1} GB  |  RAM {:.1} GB",
                    snap.fps,
                    snap.frame_ms,
                    snap.vram_used_mb as f64 / 1024.0,
                    snap.vram_budget_mb as f64 / 1024.0,
                    snap.ram_ws_mb as f64 / 1024.0,
                )
            };
            let (w, h) = self.text.measure(&line, MenuFont::Arial, 17, true);
            self.canvas
                .fill_rect(right - w - 20, y - 4, w + 20, h + 8, Rgba::new(8, 10, 16, 185));
            self.canvas.fill_rect(right - w - 20, y - 4, 3, h + 8, state.cfg.accent);
            self.text.draw(
                &mut self.canvas,
                &line,
                right - w - 10,
                y,
                MenuFont::Arial,
                17,
                true,
                Rgba::new(225, 240, 255, 255),
                None,
            );
            y += h + 14;

            if let Some([px, py, pz]) = state.world.player_xyz {
                let wline = format!(
                    "XYZ  {px:.1}, {py:.1}, {pz:.1}  |  PEDS {}/{}  |  VEHS {}/{}",
                    state.world.peds_active,
                    state.world.peds_max,
                    state.world.vehs_active,
                    state.world.vehs_max,
                );
                let (ww, wh) = self.text.measure(&wline, MenuFont::Arial, 16, true);
                self.canvas
                    .fill_rect(right - ww - 20, y - 4, ww + 20, wh + 8, Rgba::new(8, 10, 16, 185));
                self.canvas
                    .fill_rect(right - ww - 20, y - 4, 3, wh + 8, Rgba::new(82, 245, 145, 255));
                self.text.draw(
                    &mut self.canvas,
                    &wline,
                    right - ww - 10,
                    y,
                    MenuFont::Arial,
                    16,
                    true,
                    Rgba::new(210, 255, 224, 255),
                    None,
                );
                y += wh + 14;
            }
        }

        if state.cfg.display_xyzh {
            let text = if let Some([x, y, z]) = state.world.player_xyz {
                format!(
                    "X: {x:.1}   Y: {y:.1}   Z: {z:.1}   H: {:.0}° {}",
                    state.world.heading_deg.rem_euclid(360.0),
                    state.world.compass_cardinal()
                )
            } else {
                format!(
                    "X: {:.1}   Y: {:.1}   Z: {:.1}   H: {:.0}°",
                    state.custom_coords[0],
                    state.custom_coords[1],
                    state.custom_coords[2],
                    state.world.heading_deg.rem_euclid(360.0),
                )
            };
            let (w, h) = self.text.measure(&text, MenuFont::Arial, 17, true);
            self.canvas
                .fill_rect(right - w - 20, y - 4, w + 20, h + 8, Rgba::new(0, 0, 0, 175));
            self.text.draw(
                &mut self.canvas,
                &text,
                right - w - 10,
                y,
                MenuFont::Arial,
                17,
                true,
                Rgba::new(255, 255, 255, 245),
                None,
            );
            y += h + 14;
        }

        if state.cfg.display_clock {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let (h24, m, s) = if let Some(hms) = state.world.clock_hms {
                hms
            } else if state.time_sync_system {
                (((secs / 3600) % 24) as i32, ((secs / 60) % 60) as i32, (secs % 60) as i32)
            } else {
                (state.time_hour, state.time_minute, (secs % 60) as i32)
            };
            let clock = if state.cfg.clock_24h {
                format!("{h24:02}:{m:02}:{s:02}")
            } else {
                let ampm = if h24 >= 12 { "PM" } else { "AM" };
                let h12 = match h24 % 12 {
                    0 => 12,
                    v => v,
                };
                format!("{h12:02}:{m:02} {ampm}")
            };
            let (w, h) = self.text.measure(&clock, MenuFont::Impact, 24, true);
            self.canvas
                .fill_rect(right - w - 20, y - 4, w + 20, h + 8, Rgba::new(8, 10, 16, 175));
            self.text.draw(
                &mut self.canvas,
                &clock,
                right - w - 10,
                y,
                MenuFont::Impact,
                24,
                true,
                Rgba::new(255, 255, 255, 245),
                Some((Rgba::new(0, 0, 0, 200), 1)),
            );
            y += h + 16;
        }

        // Classic GotTwoApples Circular Analogue Watch Face
        if state.cfg.display_analogue_clock {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let (h24, m, s) = if let Some(hms) = state.world.clock_hms {
                hms
            } else if state.time_sync_system {
                (((secs / 3600) % 24) as i32, ((secs / 60) % 60) as i32, (secs % 60) as i32)
            } else {
                (state.time_hour, state.time_minute, (secs % 60) as i32)
            };
            let r = 46.0f32;
            let cx = right as f32 - r - 6.0;
            let cy = y as f32 + r + 4.0;
            self.canvas.fill_circle(cx, cy, r + 3.0, Rgba::new(0, 0, 0, 210));
            self.canvas.fill_circle(cx, cy, r, Rgba::new(12, 16, 24, 215));
            // Outer GTA accent ring
            for i in 0..48 {
                let a0 = (i as f32 / 48.0) * std::f32::consts::TAU;
                let a1 = ((i + 1) as f32 / 48.0) * std::f32::consts::TAU;
                self.canvas.draw_line(
                    cx + a0.cos() * r,
                    cy + a0.sin() * r,
                    cx + a1.cos() * r,
                    cy + a1.sin() * r,
                    2.0,
                    state.cfg.titlebox,
                );
            }
            // 12 hour tick marks
            for i in 0..12 {
                let ang = (i as f32 / 12.0) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
                let inner = if i % 3 == 0 { r - 10.0 } else { r - 6.0 };
                let thick = if i % 3 == 0 { 2.4 } else { 1.4 };
                self.canvas.draw_line(
                    cx + ang.cos() * inner,
                    cy + ang.sin() * inner,
                    cx + ang.cos() * (r - 2.0),
                    cy + ang.sin() * (r - 2.0),
                    thick,
                    Rgba::new(235, 242, 252, 225),
                );
            }
            // Hour, Minute, Second hands
            let ha = (((h24 % 12) as f32 + m as f32 / 60.0) / 12.0) * std::f32::consts::TAU
                - std::f32::consts::FRAC_PI_2;
            let ma = ((m as f32 + s as f32 / 60.0) / 60.0) * std::f32::consts::TAU
                - std::f32::consts::FRAC_PI_2;
            let sa = (s as f32 / 60.0) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            self.canvas.draw_line(cx, cy, cx + ha.cos() * (r * 0.50), cy + ha.sin() * (r * 0.50), 3.4, Rgba::new(255, 255, 255, 255));
            self.canvas.draw_line(cx, cy, cx + ma.cos() * (r * 0.72), cy + ma.sin() * (r * 0.72), 2.4, Rgba::new(220, 245, 255, 255));
            self.canvas.draw_line(cx, cy, cx + sa.cos() * (r * 0.80), cy + sa.sin() * (r * 0.80), 1.4, state.cfg.accent);
            self.canvas.fill_circle(cx, cy, 3.6, state.cfg.accent);
            y += (r * 2.0).round() as i32 + 16;
        }
        y
    }

    /// Classic GotTwoApples Bottom-Right Digital Speedometer (MPH / KPH + Cyan->Magenta Bar).
    fn draw_speedometer(&mut self, state: &MenyooState) {
        let speed = if state.cfg.speedo_kph {
            state.world.speed_kph()
        } else {
            state.world.speed_mph()
        };
        let unit = if state.cfg.speedo_kph { "KPH" } else { "MPH" };
        let max_scale = if state.cfg.speedo_kph { 260.0 } else { 160.0 };
        let ratio = (speed / max_scale).clamp(0.0, 1.0);

        let card_w = 216i32;
        let card_h = 84i32;
        let x = CANVAS_W as i32 - card_w - 36;
        // Sit neatly above instructional buttons bar when menu is open!
        let y = if state.is_open && state.cfg.show_instructional {
            CANVAS_H as i32 - card_h - 74
        } else {
            CANVAS_H as i32 - card_h - 32
        };

        self.canvas.fill_rect(x, y, card_w, card_h, Rgba::new(10, 12, 18, 208));
        self.canvas.fill_rect(x, y, 4, card_h, state.cfg.titlebox);

        let num = format!("{:03}", speed.round() as u32);
        self.text.draw(
            &mut self.canvas,
            &num,
            x + 16,
            y + 6,
            MenuFont::Pricedown,
            46,
            true,
            Rgba::new(255, 255, 255, 255),
            Some((Rgba::new(0, 0, 0, 220), 2)),
        );
        self.text.draw(
            &mut self.canvas,
            unit,
            x + 114,
            y + 24,
            MenuFont::Caps,
            20,
            true,
            state.cfg.titlebox,
            None,
        );
        let dir = state.world.compass_cardinal();
        let (dw, _) = self.text.measure(dir, MenuFont::Caps, 16, true);
        self.text.draw(
            &mut self.canvas,
            dir,
            x + card_w - dw - 14,
            y + 26,
            MenuFont::Caps,
            16,
            true,
            state.cfg.accent,
            None,
        );

        // Sleek horizontal speed gauge bar
        let bar_x = x + 14;
        let bar_y = y + card_h - 18;
        let bar_w = card_w - 28;
        self.canvas.fill_rect(bar_x, bar_y, bar_w, 8, Rgba::new(255, 255, 255, 34));
        let fill_w = ((bar_w as f32) * ratio).round() as i32;
        if fill_w > 0 {
            for px in 0..fill_w {
                let t = px as f32 / bar_w.max(1) as f32;
                let r = (f32::from(state.cfg.titlebox.r) * (1.0 - t) + f32::from(state.cfg.accent.r) * t) as u8;
                let g = (f32::from(state.cfg.titlebox.g) * (1.0 - t) + f32::from(state.cfg.accent.g) * t) as u8;
                let b = (f32::from(state.cfg.titlebox.b) * (1.0 - t) + f32::from(state.cfg.accent.b) * t) as u8;
                self.canvas.fill_rect(bar_x + px, bar_y, 1, 8, Rgba::new(r, g, b, 245));
            }
        }
    }

    /// Top-Center Compass Heading Strip (`N / NE / E / SE / S / SW / W / NW` + degrees).
    fn draw_compass(&mut self, state: &MenyooState) {
        let w = 340i32;
        let h = 34i32;
        let x = (CANVAS_W as i32 - w) / 2;
        let y = 20i32;
        self.canvas.fill_rect(x, y, w, h, Rgba::new(8, 10, 16, 185));
        self.canvas.fill_rect(x, y + h - 2, w, 2, state.cfg.titlebox);

        let deg = state.world.heading_deg.rem_euclid(360.0);
        let label = format!(
            "◀   {}   {:03}°   ▶",
            state.world.compass_cardinal(),
            deg.round() as u32 % 360
        );
        let (lw, lh) = self.text.measure(&label, MenuFont::Caps, 18, true);
        self.text.draw(
            &mut self.canvas,
            &label,
            x + (w - lw) / 2,
            y + (h - lh) / 2 - 1,
            MenuFont::Caps,
            18,
            true,
            Rgba::new(240, 248, 255, 250),
            None,
        );
    }

    /// Consumes and draws all queued Plugin SDK v2 2D overlay primitives (`Rect` & `Text`).
    /// Colors are unpacked from `0xRR_GG_BB_AA` into premultiplied BGRA on the 1920x1080 canvas.
    fn draw_plugin_overlay_cmds(&mut self) {
        let cmds = super::plugins::take_plugin_draw_cmds();
        for cmd in cmds {
            match cmd {
                super::plugins::PluginDrawCmd::Rect { x, y, w, h, rgba } => {
                    let col = Rgba::new(
                        ((rgba >> 24) & 0xFF) as u8,
                        ((rgba >> 16) & 0xFF) as u8,
                        ((rgba >> 8) & 0xFF) as u8,
                        (rgba & 0xFF) as u8,
                    );
                    self.canvas.fill_rect(x, y, w, h, col);
                }
                super::plugins::PluginDrawCmd::Text { x, y, text, rgba } => {
                    let col = Rgba::new(
                        ((rgba >> 24) & 0xFF) as u8,
                        ((rgba >> 16) & 0xFF) as u8,
                        ((rgba >> 8) & 0xFF) as u8,
                        (rgba & 0xFF) as u8,
                    );
                    self.text.draw(
                        &mut self.canvas,
                        &text,
                        x,
                        y,
                        MenuFont::Arial,
                        16,
                        true,
                        col,
                        Some((Rgba::new(0, 0, 0, 190), 1)),
                    );
                }
            }
        }
    }

    /// Draws crisp floating 3D-projected nametag pills for synced IPv6/UDP P2P Co-Op peers.
    fn draw_coop_nametags(&mut self, cfg: &super::config::MenyooConfig) {
        let aspect = if self.canvas.height > 0 {
            self.canvas.width as f32 / self.canvas.height as f32
        } else {
            CANVAS_W as f32 / CANVAS_H as f32
        };
        let tags = super::coop::project_peer_nametags_with_aspect(
            CANVAS_W as f32,
            CANVAS_H as f32,
            aspect,
        );
        if tags.is_empty() {
            return;
        }
        for tag in tags {
            if !tag.screen_x.is_finite()
                || !tag.screen_y.is_finite()
                || tag.screen_x < -200.0
                || tag.screen_x > CANVAS_W as f32 + 200.0
                || tag.screen_y < -80.0
                || tag.screen_y > CANVAS_H as f32 + 80.0
            {
                continue;
            }
            let a = tag.alpha.clamp(0.0, 1.0);
            if a <= 0.01 {
                continue;
            }
            let fade = |alpha: u8| (f32::from(alpha) * a).round() as u8;
            let accent = Rgba::new(cfg.accent.r, cfg.accent.g, cfg.accent.b, fade(225));
            let caption = if tag.in_vehicle {
                format!("{} [CAR]  {:.0}m", tag.label, tag.distance_m.max(0.0))
            } else {
                format!("{}  {:.0}m", tag.label, tag.distance_m.max(0.0))
            };
            let (tw, th) = self.text.measure(&caption, MenuFont::Arial, 14, true);
            let pill_w = (tw + 26).min(340);
            let pill_h = (th + 10).max(24);
            let cx = tag.screen_x.round() as i32;
            let cy = tag.screen_y.round() as i32;
            let px = (cx - pill_w / 2).clamp(8, CANVAS_W as i32 - pill_w - 8);
            let py = (cy - pill_h - 6).clamp(8, CANVAS_H as i32 - pill_h - 8);
            let r = (pill_h as f32) * 0.5;

            self.canvas
                .fill_rounded_rect(px, py, pill_w, pill_h, r, Rgba::new(10, 14, 24, fade(212)));
            self.canvas
                .stroke_rounded_rect(px, py, pill_w, pill_h, r, r, r, r, 1.25, accent);
            let dot_col = if tag.in_vehicle {
                Rgba::new(56, 210, 255, fade(255))
            } else {
                Rgba::new(46, 232, 145, fade(255))
            };
            self.canvas.fill_circle(
                (px + 12) as f32,
                py as f32 + (pill_h as f32) * 0.5,
                3.6,
                dot_col,
            );
            let shown = fit_text_ellipsis(
                &mut self.text,
                &caption,
                MenuFont::Arial,
                14,
                true,
                pill_w - 24,
            );
            self.text.draw(
                &mut self.canvas,
                &shown,
                px + 20,
                py + (pill_h - th) / 2,
                MenuFont::Arial,
                14,
                true,
                Rgba::new(248, 252, 255, fade(255)),
                Some((Rgba::new(0, 0, 0, fade(185)), 1)),
            );
            let ptr_x = cx.clamp(px + 10, px + pill_w - 10) as f32;
            self.canvas
                .draw_chevron(ptr_x, (py + pill_h + 4) as f32, 4.2, 1, accent);
        }
    }

    /// Subtle FiveM-style top-left co-op server info badge: server name, player ID, player count,
    /// ping, and active traffic role. Zero allocations on steady-state frames; 0.00 ms when offline.
    fn draw_coop_server_hud(&mut self, state: &MenyooState, now: Instant) {
        if !state.coop_server_hud || !super::coop::is_active() {
            self.coop_hud.last_poll = None;
            return;
        }
        if state.coop_hud_game_hidden
            || state.cfg.cinematic_bars
            || super::hook::photo_booth_running()
            || super::hook::photo_mode_cam_active()
        {
            return;
        }
        let need_poll = self.coop_hud.last_poll.is_none_or(|t| {
            now.duration_since(t) >= std::time::Duration::from_millis(COOP_HUD_POLL_MS)
        });
        if need_poll {
            let st = super::coop::status();
            format_coop_server_hud_into(&st, &mut self.coop_hud.text);
            self.coop_hud.last_poll = Some(now);
        }
        self.draw_coop_server_hud_cached(state);
    }

    fn draw_coop_server_hud_cached(&mut self, state: &MenyooState) {
        if !self.coop_hud.text.visible {
            return;
        }
        let (pw, ph) = self.text.measure(
            &self.coop_hud.text.primary,
            MenuFont::Arial,
            COOP_HUD_FONT_PX,
            true,
        );
        let (mw, mh) = if self.coop_hud.text.meta.is_empty() {
            (0, ph)
        } else {
            self.text.measure(
                &self.coop_hud.text.meta,
                MenuFont::Arial,
                COOP_HUD_FONT_PX,
                false,
            )
        };
        let layout = compute_coop_server_hud_layout(pw, ph, mw, mh);
        let menu_bounds = state.is_open.then(|| {
            compute_menu_panel_bounds(
                state.cfg.modern_ui,
                state.cfg.menu_pos_x,
                state.cfg.menu_pos_y,
                is_shop_banner_submenu(state.current_sub, &state.cfg),
                MENU_MAXOP,
            )
        });
        if !should_show_coop_server_hud(
            state.coop_server_hud,
            true,
            state.coop_hud_game_hidden,
            state.cfg.cinematic_bars,
            super::hook::photo_booth_running() || super::hook::photo_mode_cam_active(),
            menu_bounds,
            layout.pill,
        ) {
            return;
        }

        let p = layout.pill;
        self.canvas.fill_rounded_rect(
            p.x,
            p.y,
            p.w,
            p.h,
            COOP_HUD_RADIUS,
            Rgba::new(10, 13, 19, 128),
        );
        self.canvas.stroke_rounded_rect(
            p.x,
            p.y,
            p.w,
            p.h,
            COOP_HUD_RADIUS,
            COOP_HUD_RADIUS,
            COOP_HUD_RADIUS,
            COOP_HUD_RADIUS,
            1.0,
            Rgba::new(255, 255, 255, 24),
        );
        self.canvas.fill_circle(
            layout.dot_cx as f32,
            layout.dot_cy as f32,
            3.0,
            self.coop_hud.text.tone.dot_color(),
        );

        let primary_str: &str = if pw <= layout.primary_max_w {
            &self.coop_hud.text.primary
        } else {
            fit_text_ellipsis_into(
                &mut self.text,
                &self.coop_hud.text.primary,
                MenuFont::Arial,
                COOP_HUD_FONT_PX,
                true,
                layout.primary_max_w,
                &mut self.coop_hud.fit_primary,
            );
            &self.coop_hud.fit_primary
        };
        self.text.draw(
            &mut self.canvas,
            primary_str,
            layout.primary_x,
            layout.primary_y,
            MenuFont::Arial,
            COOP_HUD_FONT_PX,
            true,
            Rgba::new(238, 243, 250, 212),
            Some((Rgba::new(0, 0, 0, 115), 1)),
        );

        if layout.show_meta && !self.coop_hud.text.meta.is_empty() {
            let meta_str: &str = if mw <= layout.meta_max_w {
                &self.coop_hud.text.meta
            } else {
                fit_text_ellipsis_into(
                    &mut self.text,
                    &self.coop_hud.text.meta,
                    MenuFont::Arial,
                    COOP_HUD_FONT_PX,
                    false,
                    layout.meta_max_w,
                    &mut self.coop_hud.fit_meta,
                );
                &self.coop_hud.fit_meta
            };
            self.text.draw(
                &mut self.canvas,
                meta_str,
                layout.meta_x,
                layout.meta_y,
                MenuFont::Arial,
                COOP_HUD_FONT_PX,
                false,
                Rgba::new(196, 206, 222, 186),
                Some((Rgba::new(0, 0, 0, 95), 1)),
            );
        }
    }

    #[cfg(test)]
    fn draw_coop_server_hud_for_status(
        &mut self,
        state: &MenyooState,
        st: &super::coop::CoopStatus,
    ) {
        self.canvas.clear();
        format_coop_server_hud_into(st, &mut self.coop_hud.text);
        self.draw_coop_server_hud_cached(state);
    }

    /// Compact semi-transparent Co-Op Traffic Debug Overlay (same visual family as the Server Info
    /// HUD, refreshed ~4x/s, zero allocations on steady frames, never overlaps the Server Info HUD
    /// or the open trainer menu).
    fn draw_traffic_debug_hud(&mut self, state: &MenyooState, now: Instant, top_right_bottom: i32) {
        if !state.coop_traffic_debug {
            self.traffic_debug_hud.last_poll = None;
            return;
        }
        if state.coop_hud_game_hidden
            || state.cfg.cinematic_bars
            || super::hook::photo_booth_running()
            || super::hook::photo_mode_cam_active()
        {
            return;
        }
        let need_poll = self.traffic_debug_hud.last_poll.is_none_or(|t| {
            now.duration_since(t) >= std::time::Duration::from_millis(TRAFFIC_DEBUG_POLL_MS)
        });
        if need_poll {
            let snap = super::coop::traffic_debug_snapshot();
            format_traffic_debug_hud_into(&snap, &mut self.traffic_debug_hud.panel);
            self.traffic_debug_hud.last_poll = Some(now);
        }
        self.draw_traffic_debug_hud_cached(state, top_right_bottom);
    }

    fn draw_traffic_debug_hud_cached(&mut self, state: &MenyooState, top_right_bottom: i32) {
        let count = self.traffic_debug_hud.panel.count;
        if count == 0 {
            return;
        }
        let mut max_line_w = 0i32;
        let mut divider_count = 0usize;
        for i in 0..count {
            let line = &self.traffic_debug_hud.panel.lines[i];
            if i > 0 && line.divider_before {
                divider_count += 1;
            }
            let bold = i == 0 || line.bold;
            let (lw, _) = self.text.measure(&line.text, MenuFont::Arial, TRAFFIC_DEBUG_FONT_PX, bold);
            let extra = if i == 0 { 14 } else { 0 };
            max_line_w = max_line_w.max(lw + extra);
        }
        let menu_bounds = state.is_open.then(|| {
            compute_menu_panel_bounds(
                state.cfg.modern_ui,
                state.cfg.menu_pos_x,
                state.cfg.menu_pos_y,
                is_shop_banner_submenu(state.current_sub, &state.cfg),
                MENU_MAXOP,
            )
        });
        let server_hud_rect = LogicalRect {
            x: COOP_HUD_X,
            y: COOP_HUD_Y,
            w: COOP_HUD_MAX_W,
            h: COOP_HUD_H,
        };
        let Some(rect) = compute_traffic_debug_hud_layout(
            max_line_w,
            count,
            divider_count,
            top_right_bottom,
            menu_bounds,
            server_hud_rect,
        ) else {
            return;
        };

        self.canvas.fill_rounded_rect(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            COOP_HUD_RADIUS,
            Rgba::new(10, 13, 19, 152),
        );
        self.canvas.stroke_rounded_rect(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            COOP_HUD_RADIUS,
            COOP_HUD_RADIUS,
            COOP_HUD_RADIUS,
            COOP_HUD_RADIUS,
            1.0,
            Rgba::new(255, 255, 255, 28),
        );

        let text_x = rect.x + TRAFFIC_DEBUG_PAD_X;
        let max_text_w = (rect.w - TRAFFIC_DEBUG_PAD_X * 2).max(40);
        let mut row_y = rect.y + TRAFFIC_DEBUG_PAD_Y;

        for i in 0..count {
            if i > 0 && self.traffic_debug_hud.panel.lines[i].divider_before {
                self.canvas.fill_rect(
                    rect.x + TRAFFIC_DEBUG_PAD_X,
                    row_y + 2,
                    max_text_w,
                    1,
                    Rgba::new(255, 255, 255, 24),
                );
                row_y += TRAFFIC_DEBUG_DIVIDER_GAP;
            }
            let (is_bold, tone) = (
                i == 0 || self.traffic_debug_hud.panel.lines[i].bold,
                self.traffic_debug_hud.panel.lines[i].tone,
            );
            let x_off = if i == 0 {
                self.canvas.fill_circle(
                    (text_x + 4) as f32,
                    (row_y + TRAFFIC_DEBUG_ROW_H / 2 - 1) as f32,
                    3.0,
                    self.traffic_debug_hud.panel.tone.dot_color(),
                );
                14
            } else {
                0
            };
            let avail_w = (max_text_w - x_off).max(24);
            let (lw, _) = self.text.measure(
                &self.traffic_debug_hud.panel.lines[i].text,
                MenuFont::Arial,
                TRAFFIC_DEBUG_FONT_PX,
                is_bold,
            );
            let draw_str: &str = if lw <= avail_w {
                &self.traffic_debug_hud.panel.lines[i].text
            } else {
                fit_text_ellipsis_into(
                    &mut self.text,
                    &self.traffic_debug_hud.panel.lines[i].text,
                    MenuFont::Arial,
                    TRAFFIC_DEBUG_FONT_PX,
                    is_bold,
                    avail_w,
                    &mut self.traffic_debug_hud.fit_line,
                );
                &self.traffic_debug_hud.fit_line
            };
            let color = match tone {
                TrafficLineTone::Header => Rgba::new(240, 245, 252, 232),
                TrafficLineTone::Normal => Rgba::new(212, 222, 236, 210),
                TrafficLineTone::Muted => Rgba::new(168, 182, 202, 188),
                TrafficLineTone::Warn => Rgba::new(245, 200, 96, 230),
                TrafficLineTone::Alert => Rgba::new(245, 118, 118, 235),
            };
            self.text.draw(
                &mut self.canvas,
                draw_str,
                text_x + x_off,
                row_y,
                MenuFont::Arial,
                TRAFFIC_DEBUG_FONT_PX,
                is_bold,
                color,
                Some((Rgba::new(0, 0, 0, 115), 1)),
            );
            row_y += TRAFFIC_DEBUG_ROW_H;
        }
    }

    #[cfg(test)]
    fn draw_traffic_debug_hud_for_snapshot(
        &mut self,
        state: &MenyooState,
        snap: &super::coop::TrafficDebugSnapshot,
        top_right_bottom: i32,
    ) {
        self.canvas.clear();
        format_traffic_debug_hud_into(snap, &mut self.traffic_debug_hud.panel);
        self.draw_traffic_debug_hud_cached(state, top_right_bottom);
    }

    /// Optional compact 3D markers for listed-but-not-spawned shared traffic cars.
    fn draw_traffic_missing_markers(&mut self) {
        use std::fmt::Write as _;
        let aspect = if self.canvas.height > 0 {
            self.canvas.width as f32 / self.canvas.height as f32
        } else {
            CANVAS_W as f32 / CANVAS_H as f32
        };
        let markers = super::coop::project_missing_traffic_markers_with_aspect(
            CANVAS_W as f32,
            CANVAS_H as f32,
            aspect,
        );
        if markers.is_empty() {
            return;
        }
        for m in markers {
            if !m.screen_x.is_finite()
                || !m.screen_y.is_finite()
                || m.screen_x < 12.0
                || m.screen_x > CANVAS_W as f32 - 12.0
                || m.screen_y < 12.0
                || m.screen_y > CANVAS_H as f32 - 12.0
            {
                continue;
            }
            let (col, tag) = match m.reason {
                super::coop::traffic::MissingCarReason::Queued => (Rgba::new(244, 192, 72, 220), "Q"),
                super::coop::traffic::MissingCarReason::WaitingLook => (Rgba::new(92, 204, 245, 220), "L"),
                super::coop::traffic::MissingCarReason::OutsideRing => (Rgba::new(160, 172, 188, 175), "R"),
                super::coop::traffic::MissingCarReason::RespawnWait => (Rgba::new(240, 108, 108, 220), "W"),
            };
            self.canvas.fill_circle(m.screen_x, m.screen_y, 4.5, Rgba::new(0, 0, 0, 175));
            self.canvas.fill_circle(m.screen_x, m.screen_y, 3.2, col);
            self.traffic_debug_hud.fit_line.clear();
            let _ = write!(self.traffic_debug_hud.fit_line, "#{}{} {:.0}m", m.id, tag, m.distance_m.max(0.0));
            let lx = (m.screen_x.round() as i32 + 7).clamp(8, CANVAS_W as i32 - 80);
            let ly = (m.screen_y.round() as i32 - 6).clamp(8, CANVAS_H as i32 - 20);
            self.text.draw(
                &mut self.canvas,
                &self.traffic_debug_hud.fit_line,
                lx,
                ly,
                MenuFont::Arial,
                12,
                true,
                col,
                Some((Rgba::new(0, 0, 0, 160), 1)),
            );
        }
    }

    /// Compact Object Spooner HUD card at top-center/below-compass when Spooner Mode is ON.
    fn draw_spooner_hud(&mut self, state: &MenyooState) {
        let hud = super::hook::spooner_hud_snapshot();
        let w = 520i32;
        let h = 64i32;
        let x = (CANVAS_W as i32 - w) / 2;
        let y = if state.cfg.display_compass { 62 } else { 20 };

        self.canvas.fill_rect(x, y, w, h, Rgba::new(10, 12, 20, 212));
        self.canvas.fill_rect(x, y, w, 3, state.cfg.titlebox);
        self.canvas.fill_rect(x, y + h - 2, w, 2, state.cfg.accent);

        let status = if hud.pending_spawn {
            "OBJECT SPOONER  •  STREAMING PROP MODEL...".to_owned()
        } else if hud.total_count == 0 {
            "OBJECT SPOONER  •  NO PROP SELECTED  (SPAWN OR GRAB IN MENU)".to_owned()
        } else {
            let flags = match (hud.frozen, hud.invincible, hud.attached) {
                (_, _, true) => "ATTACHED",
                (true, true, false) => "FROZEN | GOD",
                (true, false, false) => "FROZEN",
                (false, true, false) => "GOD",
                (false, false, false) => "DYNAMIC",
            };
            format!(
                "SPOONER #{}/{}  [0x{:08X}]  XYZ {:.1}, {:.1}, {:.1}  ({})",
                hud.selected_idx + 1,
                hud.total_count,
                (hud.selected_hash64 >> 32) as u32,
                hud.selected_pos[0],
                hud.selected_pos[1],
                hud.selected_pos[2],
                flags
            )
        };
        let (sw, _) = self.text.measure(&status, MenuFont::Caps, 14, true);
        self.text.draw(
            &mut self.canvas,
            &status,
            x + (w - sw) / 2,
            y + 11,
            MenuFont::Caps,
            14,
            true,
            Rgba::new(245, 250, 255, 255),
            None,
        );
        let keys = "KEYS (MENU CLOSED):  I/J/K/L MOVE   |   U/O HEIGHT   |   N/M YAW   |   DEL DELETE";
        let (kw, _) = self.text.measure(keys, MenuFont::Caps, 12, false);
        self.text.draw(
            &mut self.canvas,
            keys,
            x + (w - kw) / 2,
            y + 38,
            MenuFont::Caps,
            12,
            false,
            state.cfg.accent,
            None,
        );
    }

    /// Centered GTA Keyboard Input / Search Modal (`TextPrompt`).
    fn draw_text_prompt(
        &mut self,
        prompt: &super::menu::TextPrompt,
        cfg: &super::config::MenyooConfig,
        stuff_dir: &Path,
        phase: f32,
    ) {
        let mw = 560i32;
        let mh = 178i32;
        let mx = (CANVAS_W as i32 - mw) / 2;
        let my = (CANVAS_H as i32 - mh) / 2;

        if cfg.modern_ui {
            let pal = derive_modern_palette(cfg);
            let r = 14.0f32;
            let bar_h = 46i32;
            self.canvas.fill_rect(
                0,
                0,
                CANVAS_W as i32,
                CANVAS_H as i32,
                Rgba::new(2, 5, 12, 135),
            );
            self.canvas
                .draw_soft_shadow(mx, my, mw, mh, r, 0, 14, 24.0, 190);
            self.canvas
                .fill_rounded_rect(mx, my, mw, mh, r, pal.body_bg);
            self.canvas.fill_rounded_gradient(
                mx,
                my,
                mw,
                bar_h,
                r,
                r,
                0.0,
                0.0,
                pal.head_top,
                pal.head_bot,
                true,
            );
            self.canvas.fill_rect(
                mx + 2,
                my + bar_h - 1,
                mw - 4,
                1,
                Rgba::new(255, 255, 255, 52),
            );

            let is_search = matches!(
                prompt.kind,
                TextPromptKind::VehicleSearch
                    | TextPromptKind::WeaponSearch
                    | TextPromptKind::PropSearch
                    | TextPromptKind::PedSearch
                    | TextPromptKind::OutfitSearch
                    | TextPromptKind::SkinSearch
                    | TextPromptKind::LiveStatSearch
                    | TextPromptKind::MissionSearch
                    | TextPromptKind::TattooSearch
                    | TextPromptKind::InventorySearch
            );
            let title_x = if is_search {
                let (icon_sz, mask) = {
                    let (sz, m) = self.icons.resolve(stuff_dir, MenuIcon::Search);
                    (sz, m.to_vec())
                };
                self.canvas
                    .blit_alpha_mask(mx + 26, my + bar_h / 2, icon_sz, &mask, pal.foot_text);
                mx + 44
            } else {
                mx + 18
            };
            let title_tr = crate::i18n::tr(&prompt.title);
            let (_, th) = self.text.measure(&title_tr, MenuFont::Arial, 17, true);
            self.text.draw(
                &mut self.canvas,
                &title_tr,
                title_x,
                my + (bar_h - th) / 2,
                MenuFont::Arial,
                17,
                true,
                pal.foot_text,
                None,
            );

            // Recessed rounded input well with theme accent focus ring
            let ix = mx + 18;
            let iy = my + 60;
            let iw = mw - 36;
            let ih = 44;
            self.canvas
                .fill_rounded_rect(ix, iy, iw, ih, 8.0, Rgba::new(4, 7, 14, 248));
            self.canvas.stroke_rounded_rect(
                ix, iy, iw, ih, 8.0, 8.0, 8.0, 8.0, 1.5, pal.border,
            );

            let blink = ((phase * 2.5) as u32) % 2 == 0;
            let shown = if blink {
                format!("{}|", prompt.buffer)
            } else {
                prompt.buffer.clone()
            };
            let (_, vh) = self.text.measure(&shown, MenuFont::Arial, 21, true);
            self.text.draw(
                &mut self.canvas,
                &shown,
                ix + 14,
                iy + (ih - vh) / 2,
                MenuFont::Arial,
                21,
                true,
                Rgba::new(248, 250, 252, 255),
                None,
            );

            let hint_tr = crate::i18n::tr(&prompt.hint);
            self.text.draw(
                &mut self.canvas,
                &hint_tr,
                mx + 18,
                my + 114,
                MenuFont::Arial,
                15,
                false,
                Rgba::new(196, 208, 224, 235),
                None,
            );
            let foot_tr = crate::i18n::tr("ENTER = Confirm   •   BKSP = Delete   •   ESC = Cancel");
            self.text.draw(
                &mut self.canvas,
                &foot_tr,
                mx + 18,
                my + 144,
                MenuFont::Arial,
                13,
                true,
                pal.break_text,
                None,
            );

            self.canvas
                .stroke_rounded_rect(mx, my, mw, mh, r, r, r, r, 1.5, pal.border);
            return;
        }

        // Soft fullscreen scrim so modal pops clearly
        self.canvas.fill_rect(0, 0, CANVAS_W as i32, CANVAS_H as i32, Rgba::new(0, 0, 0, 110));
        self.canvas.fill_rect(mx - 4, my - 4, mw + 8, mh + 8, Rgba::new(0, 0, 0, 200));
        self.canvas.fill_rect(mx, my, mw, mh, Rgba::new(12, 14, 22, 246));
        self.canvas.fill_gradient_nav(mx, my, mw, 42, cfg.titlebox, cfg.gradients);
        self.canvas.fill_rect(mx, my, mw, 3, cfg.accent);

        let title_tr = crate::i18n::tr(&prompt.title);
        self.text.draw(
            &mut self.canvas,
            &title_tr,
            mx + 16,
            my + 10,
            MenuFont::Caps,
            20,
            true,
            cfg.titletext,
            Some((Rgba::new(0, 0, 0, 200), 1)),
        );

        // Input box
        let ix = mx + 16;
        let iy = my + 58;
        let iw = mw - 32;
        let ih = 44;
        self.canvas.fill_rect(ix, iy, iw, ih, Rgba::new(6, 8, 14, 255));
        self.canvas.fill_rect(ix, iy + ih - 2, iw, 2, cfg.accent);

        let blink = ((phase * 2.5) as u32) % 2 == 0;
        let shown = if blink {
            format!("{}|", prompt.buffer)
        } else {
            prompt.buffer.clone()
        };
        self.text.draw(
            &mut self.canvas,
            &shown,
            ix + 12,
            iy + 10,
            MenuFont::Arial,
            22,
            true,
            Rgba::new(255, 255, 255, 255),
            None,
        );

        let hint_tr = crate::i18n::tr(&prompt.hint);
        self.text.draw(
            &mut self.canvas,
            &hint_tr,
            mx + 16,
            my + 112,
            MenuFont::Arial,
            15,
            false,
            Rgba::new(185, 198, 215, 235),
            None,
        );
        let foot_tr = crate::i18n::tr("ENTER = Confirm    |    BKSP = Delete    |    ESC = Cancel");
        self.text.draw(
            &mut self.canvas,
            &foot_tr,
            mx + 16,
            my + 140,
            MenuFont::Caps,
            13,
            true,
            cfg.accent,
            None,
        );
    }

    fn draw_crosshair(&mut self, style: usize, accent: Rgba) {
        let cx = (CANVAS_W / 2) as f32;
        let cy = (CANVAS_H / 2) as f32;
        match style {
            1 => {
                // Classic dot
                self.canvas.fill_circle(cx, cy, 4.0, Rgba::new(0, 0, 0, 200));
                self.canvas.fill_circle(cx, cy, 2.5, Rgba::new(255, 255, 255, 255));
            }
            2 => {
                // Tactical cross
                let col = Rgba::new(110, 255, 130, 235);
                self.canvas.draw_line(cx - 14.0, cy, cx - 4.0, cy, 2.0, col);
                self.canvas.draw_line(cx + 4.0, cy, cx + 14.0, cy, 2.0, col);
                self.canvas.draw_line(cx, cy - 14.0, cx, cy - 4.0, 2.0, col);
                self.canvas.draw_line(cx, cy + 4.0, cx, cy + 14.0, 2.0, col);
                self.canvas.fill_circle(cx, cy, 1.8, Rgba::new(255, 255, 255, 255));
            }
            _ => {
                // Neon Target Ring
                for i in 0..36 {
                    let a0 = (i as f32 / 36.0) * std::f32::consts::TAU;
                    let a1 = ((i + 1) as f32 / 36.0) * std::f32::consts::TAU;
                    self.canvas.draw_line(
                        cx + a0.cos() * 11.0,
                        cy + a0.sin() * 11.0,
                        cx + a1.cos() * 11.0,
                        cy + a1.sin() * 11.0,
                        2.0,
                        accent,
                    );
                }
                self.canvas.fill_circle(cx, cy, 2.2, Rgba::new(0, 245, 255, 255));
            }
        }
    }

    /// Authentic GTA shop-banner artwork rendered ONLY on GotTwoApples's shop submenus
    /// (`shopui_title_gunclub`, `shopui_title_carmod`, `shopui_title_carmod2`, `Menu.cpp` lines 389-401).
    fn draw_category_banner_art(&mut self, x: i32, y: i32, w: i32, h: i32, kind: u8) {
        match kind {
            1 => {
                // `shopui_title_gunclub`: AMMU-NATION classic red/navy patriotic banner!
                self.canvas.fill_rect(x, y, w, h, Rgba::new(18, 28, 54, 250));
                self.canvas.fill_rect(x, y, w, 12, Rgba::new(186, 22, 32, 255));
                self.canvas.fill_rect(x, y + h - 12, w, 12, Rgba::new(186, 22, 32, 255));
                self.canvas.fill_rect(x, y + 12, w, 3, Rgba::new(245, 245, 245, 245));
                self.canvas.fill_rect(x, y + h - 15, w, 3, Rgba::new(245, 245, 245, 245));
                // Subtle diagonal star-bar sheen
                for s in 0..5 {
                    let sx = x + 16 + s * 22;
                    self.canvas.fill_circle(sx as f32, (y + 6) as f32, 2.6, Rgba::new(255, 245, 220, 220));
                    self.canvas.fill_circle((x + w - 16 - s * 22) as f32, (y + 6) as f32, 2.6, Rgba::new(255, 245, 220, 220));
                }
                let lbl = "AMMU-NATION";
                let (tw, th) = self.text.measure(lbl, MenuFont::Pricedown, 42, true);
                self.text.draw(
                    &mut self.canvas,
                    lbl,
                    x + (w - tw) / 2,
                    y + (h - th) / 2 - 2,
                    MenuFont::Pricedown,
                    42,
                    true,
                    Rgba::new(255, 255, 255, 255),
                    Some((Rgba::new(140, 12, 18, 255), 2)),
                );
                let sub = crate::i18n::tr("TACTICAL ARMORY & LOADOUTS");
                let (sw, _) = self.text.measure(&sub, MenuFont::Caps, 11, true);
                self.text.draw(
                    &mut self.canvas,
                    &sub,
                    x + (w - sw) / 2,
                    y + h - 27,
                    MenuFont::Caps,
                    11,
                    true,
                    Rgba::new(235, 220, 180, 235),
                    None,
                );
            }
            2 => {
                // `shopui_title_carmod`: Los Santos / GotTwoApples Customs metallic chrome garage emblem!
                self.canvas.fill_gradient_nav(x, y, w, h, Rgba::new(28, 30, 38, 252), true);
                for i in 0..3 {
                    let col = match i {
                        0 => Rgba::new(212, 32, 54, 220),
                        1 => Rgba::new(242, 198, 64, 220),
                        _ => Rgba::new(0, 218, 240, 210),
                    };
                    self.canvas.draw_line(
                        (x + 16 + i * 11) as f32,
                        (y + h) as f32,
                        (x + 48 + i * 11) as f32,
                        y as f32,
                        6.0,
                        col,
                    );
                }
                let lbl = "GOTTWOAPPLES CUSTOMS";
                let (tw, th) = self.text.measure(lbl, MenuFont::Pricedown, 40, true);
                self.text.draw(
                    &mut self.canvas,
                    lbl,
                    x + (w - tw) / 2 + 12,
                    y + (h - th) / 2 - 4,
                    MenuFont::Pricedown,
                    40,
                    true,
                    Rgba::new(245, 248, 255, 255),
                    Some((Rgba::new(0, 0, 0, 240), 2)),
                );
                let sub = "CUSTOMS";
                let (sw, _) = self.text.measure(sub, MenuFont::Caps, 11, true);
                self.text.draw(
                    &mut self.canvas,
                    sub,
                    x + (w - sw) / 2 + 12,
                    y + h - 22,
                    MenuFont::Caps,
                    11,
                    true,
                    Rgba::new(210, 220, 235, 220),
                    None,
                );
            }
            _ => {
                // `shopui_title_carmod2`: Exotic Garage / Spawner dark steel banner!
                self.canvas.fill_gradient_nav(x, y, w, h, Rgba::new(16, 22, 34, 252), true);
                for gx in (x..x + w).step_by(24) {
                    self.canvas.fill_rect(gx, y, 1, h, Rgba::new(255, 255, 255, 16));
                }
                self.canvas.fill_rect(x, y + h - 4, w, 4, Rgba::new(0, 225, 245, 220));
                let lbl = "GTA GARAGE";
                let (tw, th) = self.text.measure(lbl, MenuFont::Pricedown, 38, true);
                self.text.draw(
                    &mut self.canvas,
                    lbl,
                    x + (w - tw) / 2,
                    y + (h - th) / 2 - 4,
                    MenuFont::Pricedown,
                    38,
                    true,
                    Rgba::new(255, 255, 255, 255),
                    Some((Rgba::new(0, 0, 0, 240), 2)),
                );
                let sub = "VEHICLES";
                let (sw, _) = self.text.measure(sub, MenuFont::Caps, 11, true);
                self.text.draw(
                    &mut self.canvas,
                    sub,
                    x + (w - sw) / 2,
                    y + h - 22,
                    MenuFont::Caps,
                    11,
                    true,
                    Rgba::new(135, 235, 255, 230),
                    None,
                );
            }
        }
    }
}

/// Maximum share of `menu_w` a right-hand Tag/Slider control may occupy (`42%`).
const RIGHT_CONTROL_MAX_FRAC_NUM: i32 = 42;
const RIGHT_CONTROL_MAX_FRAC_DEN: i32 = 100;

/// Computes the x-coordinate for a row label inside `[span_left, span_right]` so centered
/// labels never collide with left icons or right-side controls.
#[inline]
fn compute_row_text_x(span_left: i32, span_right: i32, text_w: i32, centered: bool) -> i32 {
    if centered {
        span_left + ((span_right - span_left) - text_w).max(0) / 2
    } else {
        span_left
    }
}

struct ModernFooterLayout {
    badge_text: String,
    badge_x: i32,
    #[cfg(test)]
    badge_w: i32,
    badge_h: i32,
    count_text: String,
    count_x: i32,
    #[cfg(test)]
    count_w: i32,
    count_h: i32,
    scroll_arrows_cx: Option<f32>,
}

/// Computes collision-free Modern UI footer coordinates for `<KEY> TOGGLE • DX12`
/// (or `R1 + ◀ TOGGLE` / `RB + ◀ TOGGLE` on controller), optional up/down scroll arrows,
/// and the right-aligned `<cur> / <total>` counter.
#[allow(clippy::too_many_arguments)]
fn compute_modern_footer_layout(
    text_rast: &mut TextRasterizer,
    menu_x: i32,
    menu_w: i32,
    open_key_vk: u8,
    using_controller: bool,
    use_ps: bool,
    current_op: usize,
    total: usize,
) -> ModernFooterLayout {
    let count_text = format!("{} / {}", current_op + 1, total);
    let (count_w, count_h) = text_rast.measure(&count_text, MenuFont::Arial, 14, true);
    let count_x = menu_x + menu_w - count_w - 16;

    let has_scroll = total > MENU_MAXOP;
    let badge_x = menu_x + 16;
    // Scroll arrows span ~18px wide (`HALF_W = 8` + stroke) plus 10px margin on each side.
    let arrow_clearance = if has_scroll { 36 } else { 12 };
    let max_badge_w = (count_x - badge_x - arrow_clearance).max(48);

    let key_lbl = if using_controller {
        if use_ps {
            "R1 + ◀".to_owned()
        } else {
            "RB + ◀".to_owned()
        }
    } else {
        super::config::vk_name(open_key_vk).to_uppercase()
    };
    let toggle_word = crate::i18n::tr("TOGGLE");
    let full_badge = format!("{key_lbl} {toggle_word}");
    let badge_text = fit_text_ellipsis(text_rast, &full_badge, MenuFont::Arial, 13, true, max_badge_w);
    let (badge_w, badge_h) = text_rast.measure(&badge_text, MenuFont::Arial, 13, true);

    let scroll_arrows_cx = if has_scroll {
        let min_cx = badge_x + badge_w + 16;
        let max_cx = count_x - 16;
        if min_cx <= max_cx {
            let ideal_cx = menu_x + menu_w / 2;
            Some(ideal_cx.clamp(min_cx, max_cx) as f32)
        } else {
            None
        }
    } else {
        None
    };

    ModernFooterLayout {
        badge_text,
        badge_x,
        #[cfg(test)]
        badge_w,
        badge_h,
        count_text,
        count_x,
        #[cfg(test)]
        count_w,
        count_h,
        scroll_arrows_cx,
    }
}

struct ToastHeaderLayout {
    sender_text: String,
    sender_x: i32,
    subtitle: Option<(String, i32)>,
}

/// Clamps toast `sender` and `subtitle` strictly inside the `card_w` horizontal bounds.
fn compute_toast_header_layout(
    text_rast: &mut TextRasterizer,
    base_x: i32,
    card_w: i32,
    text_pad_x: i32,
    sender: &str,
    subtitle: &str,
) -> ToastHeaderLayout {
    const RIGHT_PAD: i32 = 12;
    let sender_x = base_x + text_pad_x;
    let right_limit = base_x + card_w - RIGHT_PAD;
    let header_max_w = (right_limit - sender_x).max(0);
    let sender_text = fit_text_ellipsis(text_rast, sender, MenuFont::Arial, 16, true, header_max_w);
    let (sw, _) = text_rast.measure(&sender_text, MenuFont::Arial, 16, true);

    let subtitle_out = if subtitle.is_empty() {
        None
    } else {
        let sub_x = sender_x + 7 + sw;
        let sub_max_w = (right_limit - sub_x).max(0);
        if sub_max_w >= 18 {
            let fitted = fit_text_ellipsis(text_rast, subtitle, MenuFont::Arial, 14, false, sub_max_w);
            if fitted.is_empty() {
                None
            } else {
                Some((fitted, sub_x))
            }
        } else {
            None
        }
    };

    ToastHeaderLayout {
        sender_text,
        sender_x,
        subtitle: subtitle_out,
    }
}

/// Truncates `text` cleanly on UTF-8 char boundaries with `"..."` if wider than `max_w`.
fn fit_text_ellipsis(
    text_rast: &mut TextRasterizer,
    text: &str,
    style: MenuFont,
    px_h: i32,
    bold: bool,
    max_w: i32,
) -> String {
    let mut out = String::new();
    fit_text_ellipsis_into(text_rast, text, style, px_h, bold, max_w, &mut out);
    out
}

fn fit_text_ellipsis_into(
    text_rast: &mut TextRasterizer,
    text: &str,
    style: MenuFont,
    px_h: i32,
    bold: bool,
    max_w: i32,
    out: &mut String,
) {
    out.clear();
    if max_w <= 0 {
        return;
    }
    if text_rast.measure(text, style, px_h, bold).0 <= max_w {
        out.push_str(text);
        return;
    }
    out.push_str(text);
    while !out.is_empty() {
        out.pop();
        let trimmed_len = out.trim_end().len();
        out.truncate(trimmed_len);
        out.push_str("...");
        if text_rast.measure(out, style, px_h, bold).0 <= max_w {
            return;
        }
        out.truncate(trimmed_len);
    }
}

// ---------------------------------------------------------------------------
// Subtle FiveM-style Top-Left Co-Op Server Info HUD (pure text, layout & overlap logic)
// ---------------------------------------------------------------------------

const COOP_HUD_X: i32 = 18;
const COOP_HUD_Y: i32 = 14;
const COOP_HUD_H: i32 = 26;
const COOP_HUD_RADIUS: f32 = 5.0;
const COOP_HUD_FONT_PX: i32 = 13;
const COOP_HUD_MAX_W: i32 = 480;
const COOP_HUD_MAX_NAME_CHARS: usize = 22;
const COOP_HUD_OVERLAP_MARGIN: i32 = 6;
const COOP_HUD_POLL_MS: u64 = 350;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CoopHudTone {
    #[default]
    Good,
    Warn,
    Alert,
}

impl CoopHudTone {
    pub(crate) fn dot_color(self) -> Rgba {
        match self {
            Self::Good => Rgba::new(78, 214, 142, 210),
            Self::Warn => Rgba::new(238, 186, 82, 210),
            Self::Alert => Rgba::new(235, 102, 102, 215),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CoopServerHudText {
    pub visible: bool,
    pub tone: CoopHudTone,
    pub primary: String,
    pub meta: String,
}

#[derive(Default)]
struct CoopServerHudCache {
    last_poll: Option<Instant>,
    text: CoopServerHudText,
    fit_primary: String,
    fit_meta: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LogicalRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl LogicalRect {
    pub(crate) fn intersects_with_margin(self, other: Self, margin: i32) -> bool {
        if self.w <= 0 || self.h <= 0 || other.w <= 0 || other.h <= 0 {
            return false;
        }
        let ax0 = self.x - margin;
        let ay0 = self.y - margin;
        let ax1 = self.x + self.w + margin;
        let ay1 = self.y + self.h + margin;
        let bx0 = other.x;
        let by0 = other.y;
        let bx1 = other.x + other.w;
        let by1 = other.y + other.h;
        ax0 < bx1 && ax1 > bx0 && ay0 < by1 && ay1 > by0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CoopServerHudLayout {
    pub pill: LogicalRect,
    pub dot_cx: i32,
    pub dot_cy: i32,
    pub primary_x: i32,
    pub primary_y: i32,
    pub meta_x: i32,
    pub meta_y: i32,
    pub primary_max_w: i32,
    pub meta_max_w: i32,
    pub show_meta: bool,
}

/// Formats `CoopStatus` into reusable primary/meta buffers (zero steady-state allocations).
/// Returns `true` when connected or joining (`mode != COOP_MODE_OFF`).
pub(crate) fn format_coop_server_hud_into(
    st: &super::coop::CoopStatus,
    out: &mut CoopServerHudText,
) -> bool {
    use std::fmt::Write as _;

    out.primary.clear();
    out.meta.clear();
    out.visible = false;
    out.tone = CoopHudTone::Good;

    if st.mode == super::coop::COOP_MODE_OFF {
        return false;
    }

    let raw_name = if !st.server_name.trim().is_empty() {
        st.server_name.trim()
    } else if !st.remote_addr.trim().is_empty() {
        st.remote_addr.trim()
    } else if st.mode == super::coop::COOP_MODE_HOST {
        "Hosting"
    } else {
        "Co-Op"
    };

    let char_count = raw_name.chars().count();
    if char_count <= COOP_HUD_MAX_NAME_CHARS {
        out.primary.push_str(raw_name);
    } else {
        let keep = COOP_HUD_MAX_NAME_CHARS.saturating_sub(3);
        for ch in raw_name.chars().take(keep) {
            out.primary.push(ch);
        }
        let trimmed_len = out.primary.trim_end().len();
        out.primary.truncate(trimmed_len);
        out.primary.push_str("...");
    }

    if !st.joined {
        out.tone = CoopHudTone::Warn;
        out.meta.push_str(" · Joining...");
    } else {
        if st.player_id > 0 {
            let _ = write!(out.meta, " · #{}", st.player_id);
        }
        if st.server_max_players > 0 {
            let _ = write!(out.meta, " · {}/{}", st.server_players, st.server_max_players);
        } else if st.server_players > 0 {
            let _ = write!(out.meta, " · {} online", st.server_players);
        }

        if st.host_silent_secs >= 3 {
            out.tone = CoopHudTone::Alert;
            let _ = write!(out.meta, " · No reply {}s", st.host_silent_secs);
        } else if let Some(ms) = st.ping_ms {
            out.tone = if ms >= 220 {
                CoopHudTone::Alert
            } else if ms >= 120 {
                CoopHudTone::Warn
            } else {
                CoopHudTone::Good
            };
            let _ = write!(out.meta, " · {}ms", ms);
        }

        if st.share_traffic {
            match st.traffic_role {
                super::coop::RoleKind::Owner => out.meta.push_str(" · Owner"),
                super::coop::RoleKind::Follower => {
                    if st.traffic_owner > 0 {
                        let _ = write!(out.meta, " · Follow #{}", st.traffic_owner);
                    } else {
                        out.meta.push_str(" · Following");
                    }
                }
                super::coop::RoleKind::Solo => {}
            }
        }
    }

    out.visible = true;
    true
}

/// Computes top-left pill geometry in logical `1920x1080` coordinates from measured text dimensions.
pub(crate) fn compute_coop_server_hud_layout(
    primary_w: i32,
    primary_h: i32,
    meta_w: i32,
    meta_h: i32,
) -> CoopServerHudLayout {
    let pw = primary_w.max(0);
    let mw = meta_w.max(0);
    let left_text_inset = 20;
    let right_pad = 11;
    let max_text_w = COOP_HUD_MAX_W - left_text_inset - right_pad;

    let (pill_w, primary_max_w, meta_max_w, show_meta) = if pw + mw <= max_text_w {
        let w = (left_text_inset + pw + mw + right_pad).clamp(64, COOP_HUD_MAX_W);
        (w, pw, mw, mw > 0)
    } else {
        let p_budget = pw.min(max_text_w / 2).max(pw.min(150));
        let m_budget = (max_text_w - p_budget).max(0);
        (COOP_HUD_MAX_W, p_budget, m_budget, mw > 0 && m_budget >= 28)
    };

    let primary_x = COOP_HUD_X + left_text_inset;
    let meta_x = primary_x + primary_max_w;
    let primary_y = COOP_HUD_Y + (COOP_HUD_H - primary_h.max(1)) / 2;
    let meta_y = COOP_HUD_Y + (COOP_HUD_H - meta_h.max(1)) / 2;

    CoopServerHudLayout {
        pill: LogicalRect {
            x: COOP_HUD_X,
            y: COOP_HUD_Y,
            w: pill_w,
            h: COOP_HUD_H,
        },
        dot_cx: COOP_HUD_X + 11,
        dot_cy: COOP_HUD_Y + COOP_HUD_H / 2,
        primary_x,
        primary_y,
        meta_x,
        meta_y,
        primary_max_w,
        meta_max_w,
        show_meta,
    }
}

pub(crate) fn is_shop_banner_submenu(
    sub: SubmenuId,
    cfg: &super::config::MenyooConfig,
) -> bool {
    cfg.category_banners
        && !cfg.rainbow_mode
        && matches!(
            sub,
            SubmenuId::WeaponOptions
                | SubmenuId::WeaponAttachments
                | SubmenuId::VehicleCustoms
                | SubmenuId::VehicleLscMods
                | SubmenuId::VehicleExtras
                | SubmenuId::VehicleDoors
                | SubmenuId::SavedVehicles
                | SubmenuId::VehicleTechSystems
                | SubmenuId::VehicleSpawner
        )
}

/// Computes the logical `1920x1080` bounding box of the open trainer menu panel
/// (matching `draw_menu_panel` / `draw_menu_panel_modern`, including modern soft-shadow fringe).
pub(crate) fn compute_menu_panel_bounds(
    modern_ui: bool,
    menu_pos_x: f32,
    menu_pos_y: f32,
    has_shop_banner: bool,
    visible_rows: usize,
) -> LogicalRect {
    let menu_w = 384i32;
    let menu_x = ((0.06 + menu_pos_x) * CANVAS_W as f32).round() as i32;
    let list_y = ((0.159 + menu_pos_y) * CANVAS_H as f32).round() as i32;
    let row_h = 38i32;
    let list_h = (visible_rows.min(MENU_MAXOP) as i32) * row_h;

    if modern_ui {
        let body_y = list_y - 6;
        let body_h = list_h + 12;
        let header_y = body_y - 78;
        let card_h = (body_y + body_h + 34) - header_y;
        LogicalRect {
            x: menu_x - 12,
            y: header_y - 12,
            w: menu_w + 24,
            h: card_h + 24,
        }
    } else {
        let header_y = if has_shop_banner {
            list_y - 90 - 22
        } else {
            list_y - 90
        };
        let total_h = (list_y + list_h + 37) - header_y;
        LogicalRect {
            x: menu_x,
            y: header_y,
            w: menu_w,
            h: total_h,
        }
    }
}

/// Pure visibility gate for the top-left co-op server info HUD.
#[allow(clippy::too_many_arguments)]
pub(crate) fn should_show_coop_server_hud(
    hud_enabled: bool,
    coop_active: bool,
    game_hidden: bool,
    cinematic_bars: bool,
    photo_hidden: bool,
    menu_open_bounds: Option<LogicalRect>,
    pill_rect: LogicalRect,
) -> bool {
    if !hud_enabled || !coop_active || game_hidden || cinematic_bars || photo_hidden {
        return false;
    }
    if let Some(menu_rect) = menu_open_bounds
        && pill_rect.intersects_with_margin(menu_rect, COOP_HUD_OVERLAP_MARGIN)
    {
        return false;
    }
    true
}

const TRAFFIC_DEBUG_POLL_MS: u64 = 250;
const TRAFFIC_DEBUG_FONT_PX: i32 = 13;
const TRAFFIC_DEBUG_ROW_H: i32 = 18;
const TRAFFIC_DEBUG_PAD_X: i32 = 11;
const TRAFFIC_DEBUG_PAD_Y: i32 = 8;
const TRAFFIC_DEBUG_DIVIDER_GAP: i32 = 7;
const TRAFFIC_DEBUG_MIN_W: i32 = 340;
const TRAFFIC_DEBUG_MAX_W: i32 = 520;
const TRAFFIC_DEBUG_RIGHT_MARGIN: i32 = 22;
const TRAFFIC_DEBUG_MAX_LINES: usize = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TrafficLineTone {
    Header,
    #[default]
    Normal,
    Muted,
    Warn,
    Alert,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TrafficDebugLine {
    pub text: String,
    pub bold: bool,
    pub divider_before: bool,
    pub tone: TrafficLineTone,
}

#[derive(Clone, Debug)]
pub(crate) struct TrafficDebugPanelText {
    pub tone: CoopHudTone,
    pub count: usize,
    pub lines: [TrafficDebugLine; TRAFFIC_DEBUG_MAX_LINES],
}

impl Default for TrafficDebugPanelText {
    fn default() -> Self {
        Self {
            tone: CoopHudTone::Good,
            count: 0,
            lines: std::array::from_fn(|_| TrafficDebugLine::default()),
        }
    }
}

impl TrafficDebugPanelText {
    fn clear(&mut self) {
        self.tone = CoopHudTone::Good;
        self.count = 0;
        for l in &mut self.lines {
            l.text.clear();
            l.bold = false;
            l.divider_before = false;
            l.tone = TrafficLineTone::Normal;
        }
    }

    fn push_slot(&mut self, bold: bool, divider_before: bool, tone: TrafficLineTone) -> Option<&mut String> {
        if self.count >= TRAFFIC_DEBUG_MAX_LINES {
            return None;
        }
        let idx = self.count;
        self.count += 1;
        let line = &mut self.lines[idx];
        line.text.clear();
        line.bold = bold;
        line.divider_before = divider_before;
        line.tone = tone;
        Some(&mut line.text)
    }
}

#[derive(Default)]
struct TrafficDebugHudCache {
    last_poll: Option<Instant>,
    panel: TrafficDebugPanelText,
    fit_line: String,
}

/// Formats `TrafficDebugSnapshot` into pre-allocated reusable line buffers (zero allocations on
/// steady-state frames). Explains both local ini and server caps and highlights whichever limits.
pub(crate) fn format_traffic_debug_hud_into(
    snap: &super::coop::TrafficDebugSnapshot,
    out: &mut TrafficDebugPanelText,
) {
    use std::fmt::Write as _;
    use super::coop::RoleKind;

    out.clear();

    // Header: role, owner id, followers/peers.
    let mut overall_tone = CoopHudTone::Good;
    if !snap.active {
        overall_tone = CoopHudTone::Warn;
    } else if !snap.share_traffic {
        overall_tone = CoopHudTone::Warn;
    }
    if let Some(s) = out.push_slot(true, false, TrafficLineTone::Header) {
        if !snap.active {
            s.push_str("TRAFFIC DEBUG · OFFLINE");
        } else if !snap.joined {
            s.push_str("TRAFFIC DEBUG · JOINING...");
        } else if !snap.share_traffic {
            let _ = write!(s, "TRAFFIC DEBUG · OFF (#{})", snap.player_id);
        } else {
            match snap.role {
                RoleKind::Owner => {
                    let _ = write!(s, "TRAFFIC DEBUG · OWNER #{}", snap.owner_id.max(snap.player_id));
                    if snap.member_count > 0 {
                        let _ = write!(s, " · {} follow (", snap.member_count);
                        for i in 0..snap.member_count {
                            if i > 0 {
                                s.push(',');
                            }
                            let _ = write!(s, "#{}", snap.members[i]);
                        }
                        s.push(')');
                    }
                }
                RoleKind::Follower => {
                    let _ = write!(s, "TRAFFIC DEBUG · FOLLOWER -> #{}", snap.owner_id);
                    if snap.member_count > 1 {
                        let _ = write!(s, " ({} in grp)", snap.member_count + 1);
                    }
                }
                RoleKind::Solo => {
                    let _ = write!(s, "TRAFFIC DEBUG · SOLO #{}", snap.player_id);
                }
            }
        }
    }

    // Effective caps line (local ini vs server, showing which side limits!).
    let (eff_cars, eff_peds, limiter_tag, cap_tone) = if let Some(srv) = snap.server_stats {
        let ec = snap.local_cap_cars.min(srv.cap_cars);
        let ep = snap.local_cap_peds.min(srv.cap_peds);
        let tag = if srv.cap_cars < snap.local_cap_cars {
            " <- SRV"
        } else if snap.local_cap_cars < srv.cap_cars {
            " <- INI"
        } else if srv.cap_peds < snap.local_cap_peds {
            " <- SRV peds"
        } else if snap.local_cap_peds < srv.cap_peds {
            " <- INI peds"
        } else {
            ""
        };
        let tone = if ec < 48 || !tag.is_empty() {
            overall_tone = CoopHudTone::Warn;
            TrafficLineTone::Warn
        } else {
            TrafficLineTone::Normal
        };
        (ec, ep, tag, tone)
    } else {
        let tone = if snap.local_cap_cars < 48 {
            TrafficLineTone::Warn
        } else {
            TrafficLineTone::Normal
        };
        (snap.local_cap_cars, snap.local_cap_peds, "", tone)
    };
    if let Some(s) = out.push_slot(false, false, cap_tone) {
        if let Some(srv) = snap.server_stats {
            let _ = write!(
                s,
                "Caps: {}c/{}p  (ini {}/{} · srv {}/{}{})",
                eff_cars, eff_peds, snap.local_cap_cars, snap.local_cap_peds, srv.cap_cars, srv.cap_peds, limiter_tag
            );
        } else {
            let _ = write!(
                s,
                "Caps: {}c/{}p  (ini {}/{} · srv n/a)",
                eff_cars, eff_peds, snap.local_cap_cars, snap.local_cap_peds
            );
        }
    }

    if !snap.active || !snap.joined || !snap.share_traffic {
        if let Some(s) = out.push_slot(false, true, TrafficLineTone::Muted) {
            let _ = write!(
                s,
                "Ini: radius {}m · show {}m · grace {}ms",
                snap.local_radius_m, snap.local_show_cars_m, snap.local_grace_ms
            );
        }
        out.tone = overall_tone;
        return;
    }

    let budget_kbps = snap.server_stats.map_or(80u16, |st| st.budget_kbps);

    match snap.role {
        RoleKind::Owner => {
            let cap_c = if snap.round2 { eff_cars as usize } else { 16 };
            let cap_p = if snap.round2 { eff_peds as usize } else { 12 };
            if let Some(s) = out.push_slot(false, true, TrafficLineTone::Normal) {
                let _ = write!(
                    s,
                    "OWN scan {}/{}c · {}/{}p | share {}/{}c · {}/{}p",
                    snap.owner_scanned_cars,
                    snap.owner_scan_cap_cars,
                    snap.owner_scanned_peds,
                    snap.owner_scan_cap_peds,
                    snap.owner_shared_cars,
                    cap_c,
                    snap.owner_shared_peds,
                    cap_p
                );
            }
            let drop_tone = if snap.owner_cap_dropped_cars > 0 { TrafficLineTone::Warn } else { TrafficLineTone::Muted };
            if let Some(s) = out.push_slot(false, false, drop_tone) {
                let _ = write!(
                    s,
                    "OWN drop {}c {}p | sticky {}c kept · {} evict",
                    snap.owner_cap_dropped_cars,
                    snap.owner_cap_dropped_peds,
                    snap.owner_sticky_kept_cars,
                    snap.owner_evictions
                );
            }
            let bw_tone = if snap.tx_kbps > f32::from(budget_kbps) * 0.9 {
                overall_tone = CoopHudTone::Warn;
                TrafficLineTone::Warn
            } else {
                TrafficLineTone::Normal
            };
            if let Some(s) = out.push_slot(false, false, bw_tone) {
                let _ = write!(
                    s,
                    "OWN set {} B ({} pkts) | TX {:.1} / {} KB/s",
                    snap.owner_set_bytes, snap.owner_set_packets, snap.tx_kbps, budget_kbps
                );
            }
        }
        RoleKind::Follower => {
            let missing_cars = snap.listed_cars.saturating_sub(snap.spawned_cars);
            let miss_tone = if missing_cars >= 6 {
                overall_tone = CoopHudTone::Alert;
                TrafficLineTone::Alert
            } else if missing_cars > 0 {
                if overall_tone == CoopHudTone::Good {
                    overall_tone = CoopHudTone::Warn;
                }
                TrafficLineTone::Warn
            } else {
                TrafficLineTone::Normal
            };
            if let Some(s) = out.push_slot(false, true, miss_tone) {
                let _ = write!(
                    s,
                    "FOL cars {} list · {} spawn · {} miss | peds {}/{}",
                    snap.listed_cars, snap.spawned_cars, missing_cars, snap.spawned_peds, snap.listed_peds
                );
            }
            let queue_tone = if snap.spawn_waiting_model > 0 || snap.spawn_ready_queued > 3 {
                TrafficLineTone::Warn
            } else {
                TrafficLineTone::Normal
            };
            if let Some(s) = out.push_slot(false, false, queue_tone) {
                let _ = write!(
                    s,
                    "FOL spawn {} inflight · {} queued · {} wait-mdl ({} str)",
                    snap.spawn_inflight, snap.spawn_ready_queued, snap.spawn_waiting_model, snap.models_streaming
                );
            }
            if let Some(s) = out.push_slot(false, false, TrafficLineTone::Muted) {
                let _ = write!(
                    s,
                    "FOL hold {} look · {} far (>{}m) · {} resp · {} grace",
                    snap.waiting_look_cars,
                    snap.outside_ring_cars,
                    snap.local_show_cars_m,
                    snap.respawn_cooldown_cars,
                    snap.leaving_cars
                );
            }
            let budget_drops = snap.server_stats.map_or(0, |st| st.budget_drops);
            let popin_tone = if snap.culled_by_game > 0 || snap.spawn_stalls > 0 || budget_drops > 0 {
                overall_tone = CoopHudTone::Warn;
                TrafficLineTone::Warn
            } else {
                TrafficLineTone::Normal
            };
            if let Some(s) = out.push_slot(false, false, popin_tone) {
                let _ = write!(
                    s,
                    "POP cull {} · evict {} ({} resc) · bdg {} · stall {}",
                    snap.culled_by_game, snap.cars_left, snap.cars_rescued, budget_drops, snap.spawn_stalls
                );
            }
            if let Some(s) = out.push_slot(false, false, TrafficLineTone::Normal) {
                let vh = if snap.veh_hold_active { "on" } else { "off" };
                let ph = if snap.ped_hold_active { "on" } else { "off" };
                let _ = write!(
                    s,
                    "LOC {} swept · {} fades · hold V:{vh} P:{ph} | RX {:.1}/{} KB/s",
                    snap.local_suppressed, snap.fades_running, snap.rx_kbps, budget_kbps
                );
            }
        }
        RoleKind::Solo => {
            if let Some(s) = out.push_slot(false, true, TrafficLineTone::Muted) {
                let _ = write!(
                    s,
                    "SOLO own traffic · radius {}m · show {}m · grace {}ms",
                    snap.local_radius_m, snap.local_show_cars_m, snap.local_grace_ms
                );
            }
        }
    }

    // Server stats block.
    if let Some(srv) = snap.server_stats {
        if let Some(s) = out.push_slot(false, true, TrafficLineTone::Normal) {
            let _ = write!(
                s,
                "SRV caps {}c/{}p · {} KB/s | live {}c/{}p · grace {}",
                srv.cap_cars, srv.cap_peds, srv.budget_kbps, srv.live_cars, srv.live_peds, srv.dormant
            );
        }
        let srv_tone = if srv.cap_drops > 0 || srv.budget_drops > 0 {
            TrafficLineTone::Warn
        } else {
            TrafficLineTone::Muted
        };
        if let Some(s) = out.push_slot(false, false, srv_tone) {
            let _ = write!(
                s,
                "SRV resc {} · evict {} · cap-drop {} · bdg-drop {}",
                srv.grace_rescues, srv.evictions, srv.cap_drops, srv.budget_drops
            );
        }
    } else if let Some(s) = out.push_slot(false, true, TrafficLineTone::Muted) {
        s.push_str("SRV stats unavailable (older server)");
    }

    out.tone = overall_tone;
}

/// Computes non-overlapping `1920x1080` panel geometry for the Traffic Debug Overlay.
/// Prefers right-docked below `top_right_bottom`; if the open menu overlaps it (e.g. menu moved
/// right), relocates to left-docked cleanly below the top-left Server Info HUD.
pub(crate) fn compute_traffic_debug_hud_layout(
    max_line_w: i32,
    line_count: usize,
    divider_count: usize,
    top_right_bottom: i32,
    menu_open_bounds: Option<LogicalRect>,
    server_hud_rect: LogicalRect,
) -> Option<LogicalRect> {
    if line_count == 0 {
        return None;
    }
    let w = (max_line_w + TRAFFIC_DEBUG_PAD_X * 2).clamp(TRAFFIC_DEBUG_MIN_W, TRAFFIC_DEBUG_MAX_W);
    let h = TRAFFIC_DEBUG_PAD_Y * 2
        + (line_count as i32) * TRAFFIC_DEBUG_ROW_H
        + (divider_count as i32) * TRAFFIC_DEBUG_DIVIDER_GAP;
    let right_x = CANVAS_W as i32 - w - TRAFFIC_DEBUG_RIGHT_MARGIN;
    let right_y = top_right_bottom.clamp(14, (CANVAS_H as i32 - h - 24).max(14));
    let right_rect = LogicalRect { x: right_x, y: right_y, w, h };

    let overlaps = |r: LogicalRect| {
        r.intersects_with_margin(server_hud_rect, COOP_HUD_OVERLAP_MARGIN)
            || menu_open_bounds.is_some_and(|m| r.intersects_with_margin(m, COOP_HUD_OVERLAP_MARGIN))
    };

    if !overlaps(right_rect) {
        return Some(right_rect);
    }
    // Fallback: top-left cleanly below the Server Info HUD pill.
    let left_rect = LogicalRect {
        x: COOP_HUD_X,
        y: server_hud_rect.y + server_hud_rect.h + 8,
        w,
        h,
    };
    if !overlaps(left_rect) {
        return Some(left_rect);
    }
    None
}

/// Word-wraps `text` into at most 2 clean lines fitting within `max_w` pixels.
fn wrap_text(
    text_rast: &mut TextRasterizer,
    text: &str,
    style: MenuFont,
    px_h: i32,
    max_w: i32,
) -> Vec<String> {
    if text_rast.measure(text, style, px_h, false).0 <= max_w {
        return vec![text.to_owned()];
    }
    let mut lines = Vec::with_capacity(2);
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let candidate = if cur.is_empty() {
            word.to_owned()
        } else {
            format!("{cur} {word}")
        };
        if !cur.is_empty() && text_rast.measure(&candidate, style, px_h, false).0 > max_w {
            lines.push(cur);
            cur = word.to_owned();
            if lines.len() == 2 {
                break;
            }
        } else {
            cur = candidate;
        }
    }
    if lines.len() < 2 && !cur.is_empty() {
        lines.push(cur);
    }
    for line in &mut lines {
        if text_rast.measure(line, style, px_h, false).0 > max_w {
            *line = fit_text_ellipsis(text_rast, line, style, px_h, false, max_w);
        }
    }
    lines
}

/// Writes a 24-bit BMP snapshot of `canvas` over either a real loaded GTA
/// backdrop frame (with live CPU `PostFxParams` applied!) or the fallback twilight sky.
pub fn write_preview_bmp_over(
    canvas: &Canvas,
    backdrop: Option<&[u32]>,
    postfx: PostFxParams,
    path: &std::path::Path,
) -> std::io::Result<()> {
    let cw = canvas.width;
    let ch = canvas.height;
    let w = cw as u32;
    let h = ch as u32;
    let raw_row_bytes = cw * 3;
    let row_pad = (4 - (raw_row_bytes % 4)) % 4;
    let row_bytes = raw_row_bytes + row_pad;
    let mut bg = if let Some(b) = backdrop
        && b.len() == cw * ch
    {
        b.to_vec()
    } else {
        let mut grad = vec![0u32; cw * ch];
        for y in 0..ch {
            let vf = y as f32 / ch as f32;
            let bg_r = (26.0 + 95.0 * (1.0 - (vf - 0.55).abs() * 1.8).max(0.0)) as u32;
            let bg_g = (18.0 + 38.0 * (1.0 - vf)) as u32;
            let bg_b = (48.0 + 68.0 * (1.0 - vf * 0.7)) as u32;
            let px = 0xFF00_0000 | (bg_r << 16) | (bg_g << 8) | bg_b;
            grad[y * cw..(y + 1) * cw].fill(px);
        }
        grad
    };
    if postfx.is_active() {
        apply_cpu_postfx(&mut bg, cw, ch, postfx);
    }

    let mut out = Vec::with_capacity(54 + row_bytes * ch);
    let file_size = (54 + row_bytes * ch) as u32;
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&file_size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&((row_bytes * ch) as u32).to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    for y in (0..ch).rev() {
        let row_off = y * cw;
        for x in 0..cw {
            let bg_px = bg[row_off + x];
            let bg_r = (bg_px >> 16) & 0xFF;
            let bg_g = (bg_px >> 8) & 0xFF;
            let bg_b = bg_px & 0xFF;
            let p = canvas.pixels[row_off + x];
            let sa = (p >> 24) & 0xFF;
            let sr = (p >> 16) & 0xFF;
            let sg = (p >> 8) & 0xFF;
            let sb = p & 0xFF;
            let inv = 255 - sa;
            let r = (sr + (bg_r * inv + 127) / 255).min(255) as u8;
            let g = (sg + (bg_g * inv + 127) / 255).min(255) as u8;
            let b = (sb + (bg_b * inv + 127) / 255).min(255) as u8;
            out.push(b);
            out.push(g);
            out.push(r);
        }
        for _ in 0..row_pad {
            out.push(0);
        }
    }
    std::fs::write(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_chain_detects_installed_faces_and_falls_back() {
        let mut text = TextRasterizer::new();
        let present = create_gdi_font("Segoe UI", 20, FW_NORMAL.0 as i32, 0);
        let missing = create_gdi_font("Menyoo No Such Face 123", 20, FW_NORMAL.0 as i32, 0);
        assert!(text.face_matches(present, "Segoe UI"));
        assert!(!text.face_matches(missing, "Menyoo No Such Face 123"));
        // SAFETY: deleting fonts created above that were never cached.
        unsafe {
            let _ = DeleteObject(present.into());
            let _ = DeleteObject(missing.into());
        }
        // Every slot resolves to a usable font even with no GTA fonts installed.
        for style in [MenuFont::Arial, MenuFont::Italic, MenuFont::Caps, MenuFont::Impact, MenuFont::Pricedown] {
            assert!(!text.font(style, 20, false).is_invalid());
            assert!(text.measure("GotTwoApples", style, 20, false).0 > 0);
        }
    }

    #[test]
    fn modern_sdf_primitives_and_icons_render_cleanly() {
        let mut canvas = Canvas::new();
        canvas.fill_rounded_rect(100, 100, 200, 80, 14.0, Rgba::new(10, 20, 35, 240));
        // Center pixel is filled; outer corner pixel outside radius stays transparent.
        assert_ne!(canvas.pixels[140 * CANVAS_W + 200], 0);
        assert_eq!(canvas.pixels[100 * CANVAS_W + 100], 0);

        canvas.stroke_rounded_rect(
            100,
            100,
            200,
            80,
            14.0,
            14.0,
            14.0,
            14.0,
            1.5,
            Rgba::new(0, 217, 245, 220),
        );
        // Top-center border edge has visible cyan pixels.
        assert_ne!(canvas.pixels[100 * CANVAS_W + 200], 0);

        // Every built-in cleanroom SDF vector icon produces crisp non-empty coverage and stays inside margin.
        for icon in MenuIcon::ALL {
            let mask = render_sdf_icon(icon);
            let lit = mask.iter().filter(|&&a| a > 128).count();
            assert!(lit >= 18, "icon {:?} had too few lit pixels ({lit})", icon);
            assert!(lit <= 260, "icon {:?} overfilled box ({lit})", icon);
            // Outer corners of the 18x18 box remain clean transparent margin.
            assert_eq!(mask[0], 0, "icon {:?} clipped top-left corner", icon);
            assert_eq!(mask[ICON_SZ - 1], 0, "icon {:?} clipped top-right corner", icon);
        }
    }

    #[test]
    fn modern_palette_maintains_legible_contrast_across_all_16_themes() {
        for theme in super::super::config::THEMES {
            let mut cfg = super::super::config::MenyooConfig::default();
            cfg.apply_theme(theme);
            let pal = derive_modern_palette(&cfg);
            let foot_bg_luma = 0.5 * (color_luma(pal.foot_top) + color_luma(pal.foot_bot));
            let foot_fg_luma = color_luma(pal.foot_text);
            assert!(
                (foot_bg_luma - foot_fg_luma).abs() >= 70.0,
                "theme '{}' footer contrast too low: bg={foot_bg_luma:.1} fg={foot_fg_luma:.1}",
                theme.name
            );
            let sel_bg_luma = color_luma(pal.sel_bg);
            let sel_fg_luma = color_luma(pal.sel_text);
            assert!(
                (sel_bg_luma - sel_fg_luma).abs() >= 85.0,
                "theme '{}' selection pill contrast too low: bg={sel_bg_luma:.1} fg={sel_fg_luma:.1}",
                theme.name
            );
        }
    }

    #[test]
    fn modern_and_classic_render_without_panics() {
        let mut renderer = MenyooRenderer::new();
        let mut state = MenyooState::new();
        state.is_open = true;
        state.cfg.modern_ui = true;
        renderer.render(&state);
        let modern_non_zero = renderer.canvas.pixels.iter().filter(|&&p| p != 0).count();
        assert!(modern_non_zero > 50_000, "modern menu rendered empty");

        state.cfg.modern_ui = false;
        renderer.render(&state);
        let classic_non_zero = renderer.canvas.pixels.iter().filter(|&&p| p != 0).count();
        assert!(classic_non_zero > 50_000, "classic menu rendered empty");
    }

    #[test]
    fn row_label_ellipsis_and_centered_bounds_prevent_overlap() {
        let mut text = TextRasterizer::new();
        let menu_x = 115i32;
        let menu_w = 384i32;
        let right_edge = menu_x + menu_w - 16;
        let max_right_w = (menu_w * RIGHT_CONTROL_MAX_FRAC_NUM) / RIGHT_CONTROL_MAX_FRAC_DEN;

        // BUG-15a & BUG-15b: long tag is capped to <= 42% of menu_w, leaving >= 140px for labels.
        let long_tag = "VERY LONG STATUS TAG VALUE THAT WOULD STARVE LABELS";
        let fitted_tag = fit_text_ellipsis(&mut text, long_tag, MenuFont::Arial, 14, true, max_right_w - 22);
        let (tag_w, _) = text.measure(&fitted_tag, MenuFont::Arial, 14, true);
        let right_reserved = tag_w + 22;
        assert!(
            right_reserved <= max_right_w,
            "right tag exceeded 42% cap: {right_reserved} > {max_right_w}"
        );
        assert!(fitted_tag.ends_with("..."), "expected ellipsis on truncated tag: {fitted_tag:?}");

        // Centered label with icon + capped right control stays strictly inside [span_left, span_right].
        let span_left = menu_x + 44;
        let span_right = right_edge - right_reserved - 6;
        assert!(span_right - span_left >= 140, "left label span starved: {}", span_right - span_left);

        let long_label = "Ultra Long Option Label Crossing Thirty Nine Characters Easily";
        let fitted_lbl = fit_text_ellipsis(&mut text, long_label, MenuFont::Arial, 17, false, span_right - span_left);
        let (lw, _) = text.measure(&fitted_lbl, MenuFont::Arial, 17, false);
        assert!(lw <= span_right - span_left, "label overflowed span: {lw} > {}", span_right - span_left);
        assert!(fitted_lbl.ends_with("..."), "expected ellipsis on long label: {fitted_lbl:?}");

        let centered_x = compute_row_text_x(span_left, span_right, lw, true);
        assert!(centered_x >= span_left, "centered label clipped left icon");
        assert!(centered_x + lw <= span_right, "centered label collided with right control");

        // Short centered label stays inside unobstructed span without colliding with right control.
        let (sw, _) = text.measure("Short", MenuFont::Arial, 17, false);
        let short_cx = compute_row_text_x(span_left, span_right, sw, true);
        assert!(short_cx >= span_left && short_cx + sw <= span_right);

        // Zero or tiny max_w never overflows.
        assert_eq!(fit_text_ellipsis(&mut text, "Hello", MenuFont::Arial, 16, false, 0), "");
    }

    #[test]
    fn modern_footer_scroll_arrows_never_collide_across_toggle_keys() {
        let mut text = TextRasterizer::new();
        let menu_x = 115i32;
        let menu_w = 384i32;
        // Test short, medium, and long VK names: F8 (0x77), INSERT (0x2D), NUMPAD 0 (0x60),
        // BACKSPACE (0x08), SCROLL LOCK (0x91), PAGE UP (0x21).
        for vk in [0x77u8, 0x2D, 0x60, 0x08, 0x91, 0x21] {
            for (using_ctrl, use_ps) in [(false, false), (true, false), (true, true)] {
                for total in [8usize, 42, 2714] {
                    let foot = compute_modern_footer_layout(
                        &mut text,
                        menu_x,
                        menu_w,
                        vk,
                        using_ctrl,
                        use_ps,
                        total - 1,
                        total,
                    );
                    if using_ctrl {
                        if use_ps {
                            assert!(foot.badge_text.starts_with("R1 +"));
                        } else {
                            assert!(foot.badge_text.starts_with("RB +"));
                        }
                    }
                    let badge_right = foot.badge_x + foot.badge_w;
                    assert!(
                        badge_right + 10 <= foot.count_x,
                        "vk=0x{vk:02X} total={total}: badge ({badge_right}) collided with counter ({})",
                        foot.count_x
                    );
                    assert!(
                        foot.count_x + foot.count_w <= menu_x + menu_w - 16 + 1,
                        "vk=0x{vk:02X}: counter overflowed panel right edge"
                    );
                    if total > MENU_MAXOP {
                        let fcx = foot.scroll_arrows_cx.expect("scroll arrows should appear when scrolling");
                        let arrow_left = fcx - 9.5;
                        let arrow_right = fcx + 9.5;
                        assert!(
                            arrow_left >= (badge_right as f32) + 4.0,
                            "vk=0x{vk:02X} total={total}: scroll arrow left ({arrow_left:.1}) collided with badge right ({badge_right})"
                        );
                        assert!(
                            arrow_right <= (foot.count_x as f32) - 4.0,
                            "vk=0x{vk:02X} total={total}: scroll arrow right ({arrow_right:.1}) collided with counter ({})",
                            foot.count_x
                        );
                    } else {
                        assert!(foot.scroll_arrows_cx.is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn playstation_dualsense_glyphs_and_inventory_icon_render_cleanly() {
        let mut canvas = Canvas::new();
        for (idx, glyph) in [
            PsGlyph::Cross,
            PsGlyph::Circle,
            PsGlyph::Square,
            PsGlyph::Triangle,
        ]
        .into_iter()
        .enumerate()
        {
            let cx = 60 + (idx as i32) * 40;
            let cy = 60;
            canvas.draw_ps_button(cx as f32, cy as f32, glyph);
            // Verify non-zero colored glyph pixels inside the 22x22 button cap!
            let mut colored = 0usize;
            for py in (cy - 10)..=(cy + 10) {
                for px in (cx - 10)..=(cx + 10) {
                    let argb = canvas.pixels[py as usize * CANVAS_W + px as usize];
                    let r = (argb >> 16) & 0xFF;
                    let g = (argb >> 8) & 0xFF;
                    let b = argb & 0xFF;
                    if r > 120 || g > 120 || b > 120 {
                        colored += 1;
                    }
                }
            }
            assert!(colored >= 16, "PS glyph {glyph:?} rendered too few bright pixels ({colored})");
        }
        // Verify MenuIcon::Inventory renders clean anti-aliased SDF coverage.
        let mask = render_sdf_icon(MenuIcon::Inventory);
        let lit = mask.iter().filter(|&&a| a > 32).count();
        assert!((24..=280).contains(&lit), "MenuIcon::Inventory lit pixels out of bounds: {lit}");
    }

    #[test]
    fn toast_header_clamps_long_subtitle_inside_card_width() {
        let mut text = TextRasterizer::new();
        let base_x = 34i32;
        let card_w = 348i32;
        let right_limit = base_x + card_w - 12;

        for pad in [11i32, 18] {
            let hdr = compute_toast_header_layout(
                &mut text,
                base_x,
                card_w,
                pad,
                "GotTwoApples",
                "Extremely Long Notification Subtitle That Would Overflow The 348px Toast Card Right Edge",
            );
            let (sw, _) = text.measure(&hdr.sender_text, MenuFont::Arial, 16, true);
            assert!(hdr.sender_x + sw <= right_limit);
            let (sub_text, sub_x) = hdr.subtitle.expect("subtitle should remain visible with ellipsis");
            assert!(sub_text.ends_with("..."), "expected ellipsis on overflowing toast subtitle: {sub_text:?}");
            let (sub_w, _) = text.measure(&sub_text, MenuFont::Arial, 14, false);
            assert!(
                sub_x + sub_w <= right_limit,
                "toast subtitle overflowed right limit: {} > {right_limit}",
                sub_x + sub_w
            );
        }
    }

    #[test]
    fn dirty_rect_tracking_selective_clear_and_gdi_text_cache_are_exact() {
        let mut renderer = MenyooRenderer::new();
        let mut state = MenyooState::new();
        state.toasts.clear();
        state.is_open = false;
        state.cfg.display_fps = true;
        state.cfg.modern_ui = true;

        // 1. HUD-only frame: tight top-right dirty rect (< 5% of 1080p canvas).
        renderer.render(&state);
        let hud_rect = renderer.last_upload_rect().expect("hud rect");
        let hud_area = (hud_rect[2] - hud_rect[0]) * (hud_rect[3] - hud_rect[1]);
        assert!(
            hud_area < (CANVAS_W * CANVAS_H) / 10,
            "HUD-only dirty rect too large: {hud_rect:?} ({hud_area} px)"
        );
        // Every non-zero pixel on the canvas must lie strictly inside `hud_rect`.
        for y in 0..CANVAS_H {
            let row = y * CANVAS_W;
            for x in 0..CANVAS_W {
                if renderer.canvas.pixels[row + x] != 0 {
                    assert!(
                        x >= hud_rect[0] && x < hud_rect[2] && y >= hud_rect[1] && y < hud_rect[3],
                        "pixel ({x},{y}) escaped dirty rect {hud_rect:?}"
                    );
                }
            }
        }

        // 2. Open menu (cold render populates GDI text + soft-shadow caches).
        state.cfg.display_fps = false;
        state.cfg.show_instructional = false;
        state.is_open = true;
        renderer.render(&state);
        let first_misses = renderer.text.glyph_cache_misses;
        assert!(first_misses > 0, "expected initial GDI cache misses");

        // Second identical render hits GDI text cache + shadow cache with zero new GDI misses.
        let hits_before = renderer.text.glyph_cache_hits;
        let misses_before = renderer.text.glyph_cache_misses;
        renderer.render(&state);
        assert!(
            renderer.text.glyph_cache_hits > hits_before,
            "expected warm GDI text cache hits"
        );
        assert_eq!(
            renderer.text.glyph_cache_misses, misses_before,
            "expected zero new GDI misses on identical menu redraw"
        );
        let menu_rect = renderer.last_upload_rect().expect("menu rect");
        let menu_area = (menu_rect[2] - menu_rect[0]) * (menu_rect[3] - menu_rect[1]);
        assert!(
            menu_area < (CANVAS_W * CANVAS_H) / 3,
            "menu-only dirty rect should stay tight: {menu_rect:?}"
        );
        // Static cached shadow + GDI text redraw produces 100% bit-exact pixels.
        state.cfg.titlebox_globe = false;
        renderer.render(&state);
        let static1 = renderer.canvas.pixels.clone();
        renderer.render(&state);
        assert_eq!(renderer.canvas.pixels, static1, "cached shadow/text redraw drifted");

        // Measure warm open-menu Modern UI redraw latency (with Titlebox_Globe ON) + HUD-only latency.
        state.cfg.titlebox_globe = true;
        renderer.render(&state);
        let t0 = Instant::now();
        for _ in 0..20 {
            renderer.render(&state);
        }
        let open_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;
        let open_rect = renderer.last_upload_rect().expect("open rect");
        let open_kb = ((open_rect[2] - open_rect[0]) * (open_rect[3] - open_rect[1]) * 4) / 1024;

        state.is_open = false;
        state.cfg.display_fps = true;
        renderer.render(&state);
        renderer.render(&state);
        let t1 = Instant::now();
        for _ in 0..50 {
            renderer.render(&state);
        }
        let hud_ms = t1.elapsed().as_secs_f64() * 1000.0 / 50.0;
        let hud_r = renderer.last_upload_rect().expect("hud rect");
        let hud_kb = ((hud_r[2] - hud_r[0]) * (hud_r[3] - hud_r[1]) * 4) / 1024;
        println!(
            "RENDER_BENCH: warm_open_modern={open_ms:.3}ms ({open_kb} KB upload vs 8100 KB full) | warm_hud_only={hud_ms:.3}ms ({hud_kb} KB upload)"
        );

        // 3. Close menu: selective clear zeroes all pixels and returns the union rect so GPU clears cleanly!
        state.cfg.display_fps = false;
        state.is_open = false;
        renderer.render(&state);
        assert!(
            renderer.last_upload_rect().is_some(),
            "closing frame must report prev dirty rect for GPU clear upload"
        );
        assert!(
            renderer.canvas.pixels.iter().all(|&p| p == 0),
            "selective clear left ghost pixels after closing menu"
        );
        // Subsequent completely empty frame reports None (0 bytes to upload).
        renderer.render(&state);
        assert_eq!(renderer.last_upload_rect(), None);
    }

    #[test]
    fn wave10_submenu_icons_and_translated_modern_ui_render_cleanly() {
        // Verify starter language packs load and render accented UTF-8 cleanly in Modern + Classic UI.
        let repo_cfg = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config");
        if repo_cfg.join("languages").join("pt-BR.json").is_file() {
            crate::i18n::init_languages(&repo_cfg, "pt-BR");
            assert_eq!(crate::i18n::active_language(), "pt-BR");
            assert_eq!(crate::i18n::tr("Player Options").as_ref(), "Opções do Jogador");
            let mut renderer = MenyooRenderer::new();
            let mut state = MenyooState::new();
            state.is_open = true;
            state.cfg.modern_ui = true;
            renderer.render(&state);
            assert!(renderer.canvas.pixels.iter().any(|&p| p != 0));
            state.cfg.modern_ui = false;
            renderer.render(&state);
            assert!(renderer.canvas.pixels.iter().any(|&p| p != 0));
            assert!(crate::i18n::set_language("en"));
        }
    }

    #[test]
    fn favorites_star_and_modified_indicator_render_in_modern_and_classic() {
        let mut renderer = MenyooRenderer::new();
        let mut state = MenyooState::new();
        state.is_open = true;
        state.using_controller = true;
        state.cfg.controller_glyphs = 2; // PlayStation Triangle/Square badges
        state.current_sub = SubmenuId::PlayerOptions;
        let items = state.build_items();
        let god_idx = items.iter().position(|it| it.label.contains("Invincibility")).unwrap();
        state.current_op = god_idx;
        state.player_invincible = true; // modified from default
        state.favorites.push(crate::menu::FavoriteEntry {
            sub_key: SubmenuId::PlayerOptions.key_name(),
            action_key: MenyooState::item_action_key(items[god_idx].action),
            label: items[god_idx].label.clone(),
        });

        for modern in [true, false] {
            state.cfg.modern_ui = modern;
            state.current_sub = SubmenuId::MainMenu;
            state.current_op = 0;
            renderer.render(&state);
            assert!(renderer.canvas.pixels.iter().any(|&p| p != 0));

            state.current_sub = SubmenuId::Favorites;
            state.current_op = 0;
            renderer.render(&state);
            assert!(renderer.canvas.pixels.iter().any(|&p| p != 0));
        }
    }

    #[test]
    fn resolve_target_canvas_size_preserves_native_and_clamps_extremes() {
        // Standard gaming resolutions pass through 1:1 for zero bilinear blur.
        assert_eq!(resolve_target_canvas_size(1920, 1080), (1920, 1080));
        assert_eq!(resolve_target_canvas_size(2560, 1440), (2560, 1440));
        assert_eq!(resolve_target_canvas_size(3840, 2160), (3840, 2160));
        assert_eq!(resolve_target_canvas_size(3440, 1440), (3440, 1440));
        assert_eq!(resolve_target_canvas_size(2560, 1600), (2560, 1600));
        assert_eq!(resolve_target_canvas_size(1280, 720), (1280, 720));

        // Invalid/minimized sizes fall back safely to 1080p.
        assert_eq!(resolve_target_canvas_size(0, 0), (1920, 1080));
        assert_eq!(resolve_target_canvas_size(160, 90), (1920, 1080));

        // Super-4K (8K) clamps within 5120x2160 while preserving 16:9 aspect ratio.
        let (w8k, h8k) = resolve_target_canvas_size(7680, 4320);
        assert!(w8k <= 5120 && h8k <= 2160);
        assert_eq!((w8k, h8k), (3840, 2160));
    }

    #[test]
    fn native_1440p_4k_and_ultrawide_render_sharp_without_seams_or_drift() {
        // 1. Seam-free edge snapping at 1440p (non-integer 4/3 scale): adjacent rows must share exact edges.
        let c1440 = Canvas::new_sized(2560, 1440);
        let mut prev_y1: Option<i32> = None;
        for row in 0..16i32 {
            let (_x0, y0, _pw, ph) = c1440.px_rect(115, 172 + row * 38, 384, 38);
            assert!(ph > 0);
            let y1 = y0 + ph;
            if let Some(py1) = prev_y1 {
                assert_eq!(y0, py1, "1px seam or overlap between adjacent rows at 1440p");
            }
            prev_y1 = Some(y1);
        }

        // 2. Analytical SDF icons rasterize cleanly at 1440p (24px) and 4K (36px).
        for sz in [24usize, 36usize] {
            for icon in MenuIcon::ALL {
                let mask = render_sdf_icon_sized(icon, sz);
                assert_eq!(mask.len(), sz * sz);
                let lit = mask.iter().filter(|&&a| a > 128).count();
                assert!(lit >= sz, "scaled icon {:?} at {sz}px too sparse ({lit})", icon);
                assert_eq!(mask[0], 0, "scaled icon {:?} at {sz}px clipped corner", icon);
            }
        }

        // 3. Full renderer sweep across 1440p, 4K, and 3440x1440 ultrawide.
        let mut renderer = MenyooRenderer::new();
        let mut state = MenyooState::new();
        state.is_open = true;
        state.cfg.display_fps = true;
        state.cfg.display_compass = true;
        state.cfg.display_speedo = true;
        state.cfg.crosshair_style = 2;
        state.push_toast(
            "GotTwoApples",
            "HiDPI Test",
            "Native resolution active.",
            std::time::Duration::from_secs(5),
            false,
        );

        for (w, h) in [(2560u32, 1440u32), (3840, 2160), (3440, 1440)] {
            assert!(renderer.set_output_size(w, h));
            assert!(!renderer.set_output_size(w, h));
            assert_eq!(renderer.canvas.width, w as usize);
            assert_eq!(renderer.canvas.height, h as usize);
            assert_eq!(renderer.canvas.pixels.len(), (w as usize) * (h as usize));

            // Modern UI + cached redraw consistency check (verifies card cache + shadow cache + text cache).
            state.cfg.modern_ui = true;
            state.cfg.display_compass = false;
            state.cfg.display_speedo = false;
            state.cfg.display_fps = false;
            state.cfg.crosshair_style = 0;
            state.text_prompt = None;
            state.toasts.clear();
            renderer.render(&state);
            let frame1 = renderer.canvas.pixels.clone();
            let non_zero = frame1.iter().filter(|&&p| p != 0).count();
            assert!(
                non_zero > 90_000,
                "modern menu rendered too sparse at {w}x{h} ({non_zero} px)"
            );
            let rect = renderer.last_upload_rect().expect("upload rect");
            assert!(rect[2] <= w as usize && rect[3] <= h as usize);

            renderer.render(&state);
            assert_eq!(
                renderer.canvas.pixels, frame1,
                "cached modern card/shadow/text redraw drifted at {w}x{h}"
            );

            // Classic UI + search modal (scaled SDF search icon) + HUD overlays.
            state.cfg.modern_ui = false;
            state.cfg.display_fps = true;
            state.cfg.display_compass = true;
            state.cfg.display_speedo = true;
            state.cfg.crosshair_style = 2;
            state.text_prompt = Some(crate::menu::TextPrompt {
                kind: crate::menu::TextPromptKind::VehicleSearch,
                title: "Search Vehicles".to_owned(),
                hint: "Type model name".to_owned(),
                buffer: "adder".to_owned(),
            });
            renderer.render(&state);
            assert!(renderer.canvas.pixels.iter().any(|&p| p != 0));

            // Close everything and verify selective dirty-rect clear leaves zero ghost pixels.
            state.is_open = false;
            state.cfg.display_fps = false;
            state.cfg.display_compass = false;
            state.cfg.display_speedo = false;
            state.cfg.crosshair_style = 0;
            state.text_prompt = None;
            renderer.render(&state);
            assert!(
                renderer.canvas.pixels.iter().all(|&p| p == 0),
                "selective clear left ghost pixels at {w}x{h}"
            );
            state.is_open = true;
        }
    }

    #[test]
    fn coop_server_hud_formatting_covers_states_roles_truncation_and_buffer_reuse() {
        use super::super::coop::{COOP_MODE_CLIENT, COOP_MODE_HOST, COOP_MODE_OFF, CoopStatus, RoleKind};

        let mut buf = CoopServerHudText::default();

        // 1. Offline: hidden and empty.
        let off = CoopStatus { mode: COOP_MODE_OFF, ..Default::default() };
        assert!(!format_coop_server_hud_into(&off, &mut buf));
        assert!(!buf.visible && buf.primary.is_empty() && buf.meta.is_empty());

        // 2. Joining (before handshake): amber dot + fallback to remote address.
        let joining = CoopStatus {
            mode: COOP_MODE_CLIENT,
            remote_addr: "203.0.113.5:7788".into(),
            joined: false,
            ..Default::default()
        };
        assert!(format_coop_server_hud_into(&joining, &mut buf));
        assert_eq!(buf.tone, CoopHudTone::Warn);
        assert_eq!(buf.primary, "203.0.113.5:7788");
        assert_eq!(buf.meta, " · Joining...");

        // 3. Connected healthy solo: green dot, name, #id, players, ping, no traffic clutter.
        let ok = CoopStatus {
            mode: COOP_MODE_CLIENT,
            server_name: "Vice City Co-Op".into(),
            joined: true,
            player_id: 2,
            server_players: 4,
            server_max_players: 16,
            ping_ms: Some(28),
            share_traffic: true,
            traffic_role: RoleKind::Solo,
            ..Default::default()
        };
        assert!(format_coop_server_hud_into(&ok, &mut buf));
        assert_eq!(buf.tone, CoopHudTone::Good);
        assert_eq!(buf.primary, "Vice City Co-Op");
        assert_eq!(buf.meta, " · #2 · 4/16 · 28ms");

        // 4. Traffic owner + moderate ping (>= 120 ms => Warn).
        let owner = CoopStatus {
            ping_ms: Some(145),
            traffic_role: RoleKind::Owner,
            ..ok.clone()
        };
        assert!(format_coop_server_hud_into(&owner, &mut buf));
        assert_eq!(buf.tone, CoopHudTone::Warn);
        assert_eq!(buf.meta, " · #2 · 4/16 · 145ms · Owner");

        // 5. Traffic follower + high ping (>= 220 ms => Alert).
        let follower = CoopStatus {
            ping_ms: Some(240),
            traffic_role: RoleKind::Follower,
            traffic_owner: 1,
            ..ok.clone()
        };
        assert!(format_coop_server_hud_into(&follower, &mut buf));
        assert_eq!(buf.tone, CoopHudTone::Alert);
        assert_eq!(buf.meta, " · #2 · 4/16 · 240ms · Follow #1");

        // 6. Share traffic disabled: omits traffic role even when role != Solo.
        let no_share = CoopStatus { share_traffic: false, ..follower.clone() };
        assert!(format_coop_server_hud_into(&no_share, &mut buf));
        assert_eq!(buf.meta, " · #2 · 4/16 · 240ms");

        // 7. Silent host (>= 3s): Alert + "No reply Ns" instead of stale ping.
        let silent = CoopStatus { host_silent_secs: 5, ..ok.clone() };
        assert!(format_coop_server_hud_into(&silent, &mut buf));
        assert_eq!(buf.tone, CoopHudTone::Alert);
        assert_eq!(buf.meta, " · #2 · 4/16 · No reply 5s");

        // 8. Host fallback name when server_name and remote_addr are empty.
        let host = CoopStatus {
            mode: COOP_MODE_HOST,
            joined: true,
            player_id: 1,
            server_players: 1,
            server_max_players: 8,
            ..Default::default()
        };
        assert!(format_coop_server_hud_into(&host, &mut buf));
        assert_eq!(buf.primary, "Hosting");
        assert_eq!(buf.meta, " · #1 · 1/8");

        // 9. Long UTF-8 server name truncates cleanly to COOP_HUD_MAX_NAME_CHARS with "...".
        let long = CoopStatus {
            server_name: "Leonida Roleplay — Free Roam Community Server".into(),
            ..ok.clone()
        };
        assert!(format_coop_server_hud_into(&long, &mut buf));
        assert!(buf.primary.chars().count() <= COOP_HUD_MAX_NAME_CHARS);
        assert!(buf.primary.ends_with("..."), "got {:?}", buf.primary);

        // 10. Steady-state buffer reuse does not reallocate heap buffers.
        buf.primary.reserve(64);
        buf.meta.reserve(96);
        let p_ptr = buf.primary.as_ptr();
        let m_ptr = buf.meta.as_ptr();
        for ping in 20..40u32 {
            let s = CoopStatus { ping_ms: Some(ping), ..ok.clone() };
            assert!(format_coop_server_hud_into(&s, &mut buf));
            assert_eq!(buf.primary.as_ptr(), p_ptr);
            assert_eq!(buf.meta.as_ptr(), m_ptr);
        }
    }

    #[test]
    fn coop_server_hud_layout_overlap_and_visibility_rules() {
        // Normal layout stays compact in top-left and well clear of the top-center compass (x=790).
        let lay = compute_coop_server_hud_layout(96, 15, 130, 15);
        assert_eq!(lay.pill.x, COOP_HUD_X);
        assert_eq!(lay.pill.y, COOP_HUD_Y);
        assert_eq!(lay.pill.h, COOP_HUD_H);
        assert_eq!(lay.pill.w, 20 + 96 + 130 + 11);
        assert!(lay.pill.x + lay.pill.w < 790);
        assert!(lay.show_meta);
        assert_eq!(lay.meta_x, lay.primary_x + 96);

        // Overflowing text clamps pill width to COOP_HUD_MAX_W cleanly.
        let wide = compute_coop_server_hud_layout(340, 15, 300, 15);
        assert_eq!(wide.pill.w, COOP_HUD_MAX_W);
        assert!(wide.primary_max_w < 340 && wide.meta_max_w < 300);
        assert!(wide.show_meta);

        // Default trainer menu (0, 0) in Classic, Classic+ShopBanner, and Modern does NOT overlap.
        for (modern, shop) in [(false, false), (false, true), (true, false)] {
            let menu_r = compute_menu_panel_bounds(modern, 0.0, 0.0, shop, MENU_MAXOP);
            assert!(
                should_show_coop_server_hud(true, true, false, false, false, Some(menu_r), lay.pill),
                "default menu (modern={modern}, shop={shop}) should not overlap top-left pill: menu={menu_r:?}, pill={:?}",
                lay.pill
            );
        }

        // Shifting menu upward into the top-left overlaps and hides the HUD.
        let shifted_up = compute_menu_panel_bounds(true, 0.0, -0.06, false, MENU_MAXOP);
        assert!(!should_show_coop_server_hud(
            true,
            true,
            false,
            false,
            false,
            Some(shifted_up),
            lay.pill
        ));

        // Shifting menu upward AND far right leaves top-left clear, so HUD stays visible.
        let shifted_right = compute_menu_panel_bounds(true, 0.55, -0.06, false, MENU_MAXOP);
        assert!(should_show_coop_server_hud(
            true,
            true,
            false,
            false,
            false,
            Some(shifted_right),
            lay.pill
        ));

        // Explicit auto-hide conditions (toggle off, offline, pause/loading, cinematic bars, photo mode).
        assert!(!should_show_coop_server_hud(false, true, false, false, false, None, lay.pill));
        assert!(!should_show_coop_server_hud(true, false, false, false, false, None, lay.pill));
        assert!(!should_show_coop_server_hud(true, true, true, false, false, None, lay.pill));
        assert!(!should_show_coop_server_hud(true, true, false, true, false, None, lay.pill));
        assert!(!should_show_coop_server_hud(true, true, false, false, true, None, lay.pill));
    }

    #[test]
    fn coop_server_hud_renders_sharply_across_hidpi_and_hides_on_menu_overlap() {
        use super::super::coop::{COOP_MODE_CLIENT, CoopStatus, RoleKind};

        let mut renderer = MenyooRenderer::new();
        let mut state = MenyooState::new();
        state.is_open = false;
        state.coop_server_hud = true;

        let status = CoopStatus {
            mode: COOP_MODE_CLIENT,
            server_name: "Leonida Free Roam".into(),
            joined: true,
            player_id: 3,
            server_players: 5,
            server_max_players: 16,
            ping_ms: Some(32),
            share_traffic: true,
            traffic_role: RoleKind::Follower,
            traffic_owner: 1,
            ..Default::default()
        };

        for (w, h) in [(1920u32, 1080u32), (2560, 1440), (3840, 2160)] {
            renderer.set_output_size(w, h);
            renderer.draw_coop_server_hud_for_status(&state, &status);
            let rect = renderer.canvas.dirty_rect.expect("pill should mark dirty rect");
            let lit = renderer.canvas.pixels.iter().filter(|&&p| p != 0).count();
            assert!(lit > 100, "expected visible server HUD pixels at {w}x{h}, got {lit}");
            // Dirty rect stays confined to the top-left corner (< 35% width, < 10% height).
            assert!(
                rect[2] < (w as usize * 35) / 100 && rect[3] < (h as usize * 10) / 100,
                "dirty rect too large at {w}x{h}: {rect:?}"
            );
        }

        // Overlapping open menu suppresses the pill completely (0 pixels drawn).
        renderer.set_output_size(1920, 1080);
        state.is_open = true;
        state.cfg.modern_ui = true;
        state.cfg.menu_pos_y = -0.06;
        renderer.draw_coop_server_hud_for_status(&state, &status);
        assert!(
            renderer.canvas.pixels.iter().all(|&p| p == 0),
            "expected server HUD to hide when open menu overlaps top-left"
        );
    }

    #[test]
    fn traffic_debug_hud_formats_owner_follower_server_and_explains_cap_limiter() {
        use super::super::coop::{RoleKind, TrafficDebugSnapshot, TrafficServerStats};

        let mut panel = TrafficDebugPanelText::default();

        // 1. Follower where server limits to 32 while local ini is 48 -> explicitly shows `<- SRV`!
        let fol = TrafficDebugSnapshot {
            active: true,
            joined: true,
            share_traffic: true,
            player_id: 2,
            role: RoleKind::Follower,
            owner_id: 1,
            members: [1, 0, 0, 0, 0, 0, 0, 0],
            member_count: 1,
            round2: true,
            police: true,
            local_cap_cars: 48,
            local_cap_peds: 24,
            local_radius_m: 320,
            local_show_cars_m: 260,
            local_grace_ms: 4000,
            server_stats: Some(TrafficServerStats {
                cap_cars: 32,
                cap_peds: 24,
                budget_kbps: 80,
                live_cars: 32,
                live_peds: 20,
                dormant: 2,
                grace_rescues: 9,
                evictions: 14,
                cap_drops: 16,
                budget_drops: 1,
            }),
            listed_cars: 32,
            spawned_cars: 30,
            listed_peds: 20,
            spawned_peds: 19,
            leaving_cars: 1,
            waiting_look_cars: 0,
            outside_ring_cars: 1,
            respawn_cooldown_cars: 0,
            spawn_inflight: 1,
            spawn_ready_queued: 1,
            spawn_waiting_model: 0,
            models_streaming: 2,
            cars_left: 5,
            cars_rescued: 3,
            culled_by_game: 0,
            spawn_stalls: 0,
            local_suppressed: 18,
            fades_running: 2,
            veh_hold_active: true,
            ped_hold_active: true,
            rx_kbps: 36.4,
            ..TrafficDebugSnapshot::default()
        };
        format_traffic_debug_hud_into(&fol, &mut panel);
        let joined: Vec<&str> = panel.lines[..panel.count].iter().map(|l| l.text.as_str()).collect();
        let all = joined.join("\n");
        assert!(all.contains("FOLLOWER -> #1"), "{all}");
        assert!(all.contains("Caps: 32c/24p") && all.contains("<- SRV"), "{all}");
        assert!(all.contains("32 list · 30 spawn · 2 miss"), "{all}");
        assert!(all.contains("1 inflight · 1 queued · 0 wait-mdl"), "{all}");
        assert!(all.contains("cull 0 · evict 5 (3 resc) · bdg 1 · stall 0"), "{all}");
        assert!(all.contains("18 swept · 2 fades · hold V:on P:on"), "{all}");
        assert!(all.contains("RX 36.4/80 KB/s"), "{all}");
        assert!(all.contains("SRV resc 9 · evict 14 · cap-drop 16 · bdg-drop 1"), "{all}");

        // 2. Owner where local ini limits to 32 while server allows 48 -> explicitly shows `<- INI`!
        let own = TrafficDebugSnapshot {
            active: true,
            joined: true,
            share_traffic: true,
            player_id: 1,
            role: RoleKind::Owner,
            owner_id: 1,
            members: [2, 3, 0, 0, 0, 0, 0, 0],
            member_count: 2,
            round2: true,
            police: true,
            local_cap_cars: 32,
            local_cap_peds: 24,
            server_stats: Some(TrafficServerStats {
                cap_cars: 48,
                cap_peds: 24,
                budget_kbps: 80,
                live_cars: 32,
                live_peds: 24,
                dormant: 1,
                grace_rescues: 4,
                evictions: 7,
                cap_drops: 0,
                budget_drops: 0,
            }),
            owner_scanned_cars: 61,
            owner_scan_cap_cars: 96,
            owner_scanned_peds: 34,
            owner_scan_cap_peds: 64,
            owner_shared_cars: 32,
            owner_shared_peds: 24,
            owner_cap_dropped_cars: 29,
            owner_cap_dropped_peds: 10,
            owner_sticky_kept_cars: 30,
            owner_evictions: 4,
            owner_set_bytes: 2980,
            owner_set_packets: 3,
            tx_kbps: 38.2,
            ..TrafficDebugSnapshot::default()
        };
        format_traffic_debug_hud_into(&own, &mut panel);
        let own_all: String = panel.lines[..panel.count].iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
        assert!(own_all.contains("OWNER #1 · 2 follow (#2,#3)"), "{own_all}");
        assert!(own_all.contains("Caps: 32c/24p") && own_all.contains("<- INI"), "{own_all}");
        assert!(own_all.contains("scan 61/96c · 34/64p | share 32/32c · 24/24p"), "{own_all}");
        assert!(own_all.contains("drop 29c 10p | sticky 30c kept · 4 evict"), "{own_all}");
        assert!(own_all.contains("set 2980 B (3 pkts) | TX 38.2 / 80 KB/s"), "{own_all}");

        // 3. Layout never overlaps top-left Server Info HUD or default left open menu; relocates
        // cleanly below Server Info HUD if the open menu is moved to the right side!
        let srv_rect = LogicalRect { x: COOP_HUD_X, y: COOP_HUD_Y, w: COOP_HUD_MAX_W, h: COOP_HUD_H };
        let left_menu = compute_menu_panel_bounds(true, 0.0, 0.0, false, MENU_MAXOP);
        let lay_right = compute_traffic_debug_hud_layout(420, panel.count, 2, 168, Some(left_menu), srv_rect)
            .expect("right-docked panel fits with default left menu");
        assert!(!lay_right.intersects_with_margin(srv_rect, COOP_HUD_OVERLAP_MARGIN));
        assert!(!lay_right.intersects_with_margin(left_menu, COOP_HUD_OVERLAP_MARGIN));
        assert!(lay_right.x > 1200, "docked on right side: {lay_right:?}");

        let right_menu = compute_menu_panel_bounds(true, 0.72, 0.0, false, MENU_MAXOP);
        let lay_fallback = compute_traffic_debug_hud_layout(420, panel.count, 2, 168, Some(right_menu), srv_rect)
            .expect("relocates below server HUD when menu is moved right");
        assert!(!lay_fallback.intersects_with_margin(srv_rect, COOP_HUD_OVERLAP_MARGIN));
        assert!(!lay_fallback.intersects_with_margin(right_menu, COOP_HUD_OVERLAP_MARGIN));
        assert_eq!(lay_fallback.x, COOP_HUD_X);
        assert!(lay_fallback.y >= srv_rect.y + srv_rect.h + 8);

        // 4. Smoke-render to canvas to verify crisp pixels are drawn with zero panic.
        let mut renderer = MenyooRenderer::new();
        let mut state = MenyooState::new();
        state.is_open = true;
        state.coop_traffic_debug = true;
        renderer.set_output_size(1920, 1080);
        renderer.draw_traffic_debug_hud_for_snapshot(&state, &fol, 168);
        assert!(renderer.canvas.dirty_rect.is_some());
        assert!(renderer.canvas.pixels.iter().filter(|&&p| p != 0).count() > 200);
    }

    #[test]
    fn header_version_tag_renders_in_top_right_of_modern_and_classic() {
        assert_eq!(TRAINER_VERSION_TAG, concat!("V", env!("CARGO_PKG_VERSION")));
        assert!(TRAINER_VERSION_TAG.starts_with("V1.1.0"));

        for modern in [true, false] {
            let mut renderer = MenyooRenderer::new();
            let mut state = MenyooState::new();
            state.cfg.modern_ui = modern;
            state.is_open = true;
            renderer.set_output_size(1920, 1080);
            renderer.render(&mut state);
            assert!(renderer.canvas.dirty_rect.is_some());
            // Verify top-right header area has rendered pixels (version badge sits inside right 110px of menu header).
            let bounds = compute_menu_panel_bounds(modern, state.cfg.menu_pos_x, state.cfg.menu_pos_y, false, MENU_MAXOP);
            let rx0 = (bounds.x + bounds.w - 110).max(0) as usize;
            let rx1 = (bounds.x + bounds.w).min(1920) as usize;
            let ry0 = bounds.y.max(0) as usize;
            let ry1 = (bounds.y + 42).min(1080) as usize;
            let mut bright = 0usize;
            for y in ry0..ry1 {
                for x in rx0..rx1 {
                    let px = renderer.canvas.pixels[y * 1920 + x];
                    let r = (px >> 16) & 0xFF;
                    let g = (px >> 8) & 0xFF;
                    let b = px & 0xFF;
                    if r > 80 || g > 80 || b > 80 {
                        bright += 1;
                    }
                }
            }
            assert!(bright >= 25, "expected version badge pixels in top-right header (modern={modern}), got {bright}");
        }
    }
}
