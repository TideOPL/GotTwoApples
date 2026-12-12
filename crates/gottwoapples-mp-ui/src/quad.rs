// SPDX-License-Identifier: GPL-3.0-or-later
//! GPU-ready quad instance and color primitives shared between layout and D3D12 rendering.

/// Atlas dimensions: `1024 × 512` `DXGI_FORMAT_R8_UNORM` = 512 KiB VRAM, room for five font
/// size tiers (14 to 44 px) so text stays sharp up to 4K.
pub const ATLAS_WIDTH: u32 = 1024;
pub const ATLAS_HEIGHT: u32 = 512;
pub const ATLAS_BYTE_SIZE: usize = (ATLAS_WIDTH as usize) * (ATLAS_HEIGHT as usize);

/// Maximum quads per draw call (`2048 × 32 B = 64 KiB` per ring slot; 4 slots = 256 KiB total).
pub const MAX_QUADS: usize = 2048;

/// Number of frame-in-flight slots in the persistently mapped instance upload ring.
pub const INSTANCE_RING_SLOTS: usize = 4;

/// Total size in bytes of the persistently mapped instance upload ring (`256 KiB`).
pub const INSTANCE_RING_BYTES: usize =
    INSTANCE_RING_SLOTS * MAX_QUADS * core::mem::size_of::<QuadInstance>();

/// Flag bit 0: quad is a glyph that gets a subtle 1 px dark drop-shadow in the pixel shader.
pub const FLAG_TEXT_SHADOW: u32 = 1 << 0;

/// Straight (non-premultiplied) 8-bit sRGB RGBA color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Packs as `R | (G << 8) | (B << 16) | (A << 24)` matching the HLSL unpacker.
    #[inline]
    pub const fn to_u32(self) -> u32 {
        (self.r as u32)
            | ((self.g as u32) << 8)
            | ((self.b as u32) << 16)
            | ((self.a as u32) << 24)
    }

    #[inline]
    pub const fn from_u32(v: u32) -> Self {
        Self {
            r: (v & 0xFF) as u8,
            g: ((v >> 8) & 0xFF) as u8,
            b: ((v >> 16) & 0xFF) as u8,
            a: ((v >> 24) & 0xFF) as u8,
        }
    }
}

/// 32-byte per-instance GPU payload read by `StructuredBuffer<QuadInstance>` in `VSMain`.
///
/// Layout matches HLSL Shader Model 5.0:
/// - `pos_px`: top-left screen pixel coordinate
/// - `size_px`: quad width and height in pixels
/// - `uv_min`: normalized `[u0, v0]` in `0..=65535` (low/high 16 bits of a HLSL `uint`)
/// - `uv_max`: normalized `[u1, v1]` in `0..=65535` (low/high 16 bits of a HLSL `uint`)
/// - `rgba`: packed `R | (G << 8) | (B << 16) | (A << 24)`
/// - `flags`: bit 0 (`FLAG_TEXT_SHADOW`) enables the single-tap 1 px drop-shadow
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QuadInstance {
    pub pos_px: [f32; 2],
    pub size_px: [f32; 2],
    pub uv_min: [u16; 2],
    pub uv_max: [u16; 2],
    pub rgba: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<QuadInstance>() == 32);
const _: () = assert!(INSTANCE_RING_BYTES == 262_144);

impl QuadInstance {
    #[inline]
    pub fn rect(x: f32, y: f32, w: f32, h: f32, white_uv: [u16; 2], color: Rgba) -> Self {
        Self {
            pos_px: [x, y],
            size_px: [w, h],
            uv_min: white_uv,
            uv_max: white_uv,
            rgba: color.to_u32(),
            flags: 0,
        }
    }

    #[inline]
    pub fn glyph(
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        uv_min: [u16; 2],
        uv_max: [u16; 2],
        color: Rgba,
        shadow: bool,
    ) -> Self {
        Self {
            pos_px: [x, y],
            size_px: [w, h],
            uv_min,
            uv_max,
            rgba: color.to_u32(),
            flags: if shadow { FLAG_TEXT_SHADOW } else { 0 },
        }
    }

    #[inline]
    pub fn is_shadowed_text(&self) -> bool {
        (self.flags & FLAG_TEXT_SHADOW) != 0
    }
}

/// Converts a normalized `[0.0, 1.0]` UV coordinate to `0..=65535`.
#[inline]
pub fn pack_uv_norm(v: f32) -> u16 {
    (v.clamp(0.0, 1.0) * 65535.0).round() as u16
}
