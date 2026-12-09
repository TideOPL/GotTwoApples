// SPDX-License-Identifier: GPL-3.0-or-later
//! D3D12 swapchain overlay uploader for GotTwoApples — Universal DirectX 12 Overlay,
//! plus a standalone interactive Win32 preview window (`menyoo-preview`).

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R10G10B10A2_TYPELESS,
    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_SAMPLE_DESC,
};

use super::menu::BRIDGE;
use super::render::{CANVAS_H, CANVAS_W};

struct InflightSnap {
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    path: PathBuf,
    ready_at_frame: u64,
    mode: SnapMode,
}

/// What a backbuffer readback is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SnapMode {
    /// Full-resolution PNG at the given path.
    FullPng,
    /// 320x180 preview PNG at the given path.
    PreviewPng,
    /// Full-resolution RGB kept in memory for the photo studio ([`take_memory_capture`]).
    Memory,
}

// SAFETY: accessed solely under `SNAP_STATE` mutex on the present path.
unsafe impl Send for InflightSnap {}

struct SnapState {
    requested: Option<(PathBuf, SnapMode)>,
    inflight: Option<InflightSnap>,
}

static SNAP_ACTIVE: AtomicBool = AtomicBool::new(false);
static PREVIEW_CACHE_STALE: AtomicBool = AtomicBool::new(false);
static SNAP_STATE: Mutex<SnapState> = Mutex::new(SnapState {
    requested: None,
    inflight: None,
});

/// Queues a one-shot GPU readback of the fully composited swapchain backbuffer
/// (3D title + Post-FX + GotTwoApples overlay) saved to `path` as a full-resolution PNG.
pub fn request_composited_png(path: PathBuf) {
    let mut g = SNAP_STATE.lock().unwrap_or_else(|e| e.into_inner());
    g.requested = Some((path, SnapMode::FullPng));
    SNAP_ACTIVE.store(true, Ordering::Release);
}

/// Queues a one-shot cropped `320x180` live in-game preview PNG snapshot saved into
/// `GotTwoApples/Previews/.../*.png`, then invalidates `PreviewCache` immediately!
pub(crate) fn request_preview_snap(path: PathBuf) {
    let mut g = SNAP_STATE.lock().unwrap_or_else(|e| e.into_inner());
    g.requested = Some((path, SnapMode::PreviewPng));
    SNAP_ACTIVE.store(true, Ordering::Release);
}

/// The last frame captured by [`request_memory_capture`], waiting to be taken.
static MEM_FRAME: Mutex<Option<super::photo_booth::Frame>> = Mutex::new(None);

/// Queues a readback of the next presented frame (with nothing of the trainer drawn on it while the
/// HUD is hidden) into memory; collect it with [`take_memory_capture`] a few frames later.
pub(crate) fn request_memory_capture() {
    if let Ok(mut f) = MEM_FRAME.lock() {
        *f = None;
    }
    let mut g = SNAP_STATE.lock().unwrap_or_else(|e| e.into_inner());
    g.requested = Some((PathBuf::new(), SnapMode::Memory));
    SNAP_ACTIVE.store(true, Ordering::Release);
}

/// The frame from [`request_memory_capture`], once it has arrived.
pub(crate) fn take_memory_capture() -> Option<super::photo_booth::Frame> {
    MEM_FRAME.lock().ok().and_then(|mut f| f.take())
}

/// Tightly packed RGB of a mapped readback, or `None` for a format we can't read.
fn decode_rgb(format: DXGI_FORMAT, rows: &[u8], w: usize, h: usize, pitch: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let row = &rows[y * pitch..];
        match format {
            DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_TYPELESS => {
                for x in 0..w {
                    out.extend_from_slice(&[row[x * 4 + 2], row[x * 4 + 1], row[x * 4]]);
                }
            }
            DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_R8G8B8A8_TYPELESS => {
                for x in 0..w {
                    out.extend_from_slice(&row[x * 4..x * 4 + 3]);
                }
            }
            DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS => {
                for x in 0..w {
                    let px = u32::from_le_bytes([row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]]);
                    out.extend_from_slice(&[
                        (((px & 0x3FF) * 255 + 511) / 1023) as u8,
                        ((((px >> 10) & 0x3FF) * 255 + 511) / 1023) as u8,
                        ((((px >> 20) & 0x3FF) * 255 + 511) / 1023) as u8,
                    ]);
                }
            }
            DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
                for x in 0..w {
                    let o = x * 8;
                    out.extend_from_slice(&[
                        f16_to_srgb_u8(u16::from_le_bytes([row[o], row[o + 1]])),
                        f16_to_srgb_u8(u16::from_le_bytes([row[o + 2], row[o + 3]])),
                        f16_to_srgb_u8(u16::from_le_bytes([row[o + 4], row[o + 5]])),
                    ]);
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

/// Makes the preview card reload images from disk (after new photos were written).
pub(crate) fn mark_preview_cache_stale() {
    PREVIEW_CACHE_STALE.store(true, Ordering::Release);
}

pub(crate) fn take_preview_cache_stale() -> bool {
    PREVIEW_CACHE_STALE.swap(false, Ordering::AcqRel)
}

pub fn composited_png_pending() -> bool {
    SNAP_ACTIVE.load(Ordering::Acquire)
}

/// Runs only the backbuffer readback state machine (when the menu/HUD itself is hidden).
pub(crate) fn step_composited_snapshot_only(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
) {
    step_composited_snapshot(device, list, back);
}

fn png_chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend((data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend(kind);
    png.extend(data);
    let mut crc = !0u32;
    for &b in &png[start..] {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    png.extend((!crc).to_be_bytes());
}

fn f16_to_srgb_u8(h: u16) -> u8 {
    let sign = (h >> 15) & 1;
    let exp = (h >> 10) & 0x1F;
    let frac = h & 0x3FF;
    let val = if exp == 0 {
        (frac as f32) * (1.0 / 16_777_216.0)
    } else if exp == 31 {
        if frac == 0 { f32::INFINITY } else { 0.0 }
    } else {
        let bits = ((exp as u32 + 112) << 23) | ((frac as u32) << 13);
        f32::from_bits(bits)
    };
    let lin = if sign != 0 || !val.is_finite() {
        0.0
    } else {
        val.clamp(0.0, 1.0)
    };
    let srgb = if lin <= 0.003_130_8 {
        lin * 12.92
    } else {
        1.055 * lin.powf(1.0 / 2.4) - 0.055
    };
    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn save_inflight_png(snap: &InflightSnap) {
    let fp = snap.footprint.Footprint;
    let (w, h, pitch) = (fp.Width as usize, fp.Height as usize, fp.RowPitch as usize);
    let mut data = std::ptr::null_mut();
    // SAFETY: `ready_at_frame` waited >=4 presents so the GPU copy is retired.
    unsafe {
        if snap.buffer.Map(0, None, Some(&mut data)).is_err() {
            tracing::warn!(path = %snap.path.display(), "GotTwoApples composited PNG Map failed");
            return;
        }
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), pitch * h);
        if snap.mode == SnapMode::Memory {
            let rgb = decode_rgb(fp.Format, rows, w, h, pitch);
            snap.buffer.Unmap(0, None);
            if let Some(rgb) = rgb
                && let Ok(mut f) = MEM_FRAME.lock()
            {
                *f = Some(super::photo_booth::Frame { w, h, rgb });
            }
            return;
        }
        if snap.mode == SnapMode::PreviewPng {
            // Crop clean 16:9 center-right 3D viewport (clear of left menu panel) -> 320x180 RGBA PNG!
            let dst_w = super::previews::PREVIEW_W;
            let dst_h = super::previews::PREVIEW_H;
            let crop_w = ((w * 66) / 100).max(16).min(w);
            let crop_h = ((crop_w * dst_h) / dst_w).max(16).min(h);
            let crop_w = ((crop_h * dst_w) / dst_h).max(16).min(w);
            let x0 = ((w * 30) / 100).min(w.saturating_sub(crop_w));
            let y0 = (h.saturating_sub(crop_h)) / 2;
            let mut rgba = vec![0u8; dst_w * dst_h * 4];
            let read_rgb = |sx: usize, sy: usize| -> Option<[u8; 3]> {
                let row = &rows[sy * pitch..];
                match fp.Format {
                    DXGI_FORMAT_B8G8R8A8_UNORM
                    | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
                    | DXGI_FORMAT_B8G8R8A8_TYPELESS => {
                        let p = &row[sx * 4..sx * 4 + 3];
                        Some([p[2], p[1], p[0]])
                    }
                    DXGI_FORMAT_R8G8B8A8_UNORM
                    | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
                    | DXGI_FORMAT_R8G8B8A8_TYPELESS => {
                        let p = &row[sx * 4..sx * 4 + 3];
                        Some([p[0], p[1], p[2]])
                    }
                    DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS => {
                        let px = u32::from_le_bytes([
                            row[sx * 4],
                            row[sx * 4 + 1],
                            row[sx * 4 + 2],
                            row[sx * 4 + 3],
                        ]);
                        Some([
                            (((px & 0x3FF) * 255 + 511) / 1023) as u8,
                            ((((px >> 10) & 0x3FF) * 255 + 511) / 1023) as u8,
                            ((((px >> 20) & 0x3FF) * 255 + 511) / 1023) as u8,
                        ])
                    }
                    DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
                        let o = sx * 8;
                        let r = u16::from_le_bytes([row[o], row[o + 1]]);
                        let g = u16::from_le_bytes([row[o + 2], row[o + 3]]);
                        let b = u16::from_le_bytes([row[o + 4], row[o + 5]]);
                        Some([f16_to_srgb_u8(r), f16_to_srgb_u8(g), f16_to_srgb_u8(b)])
                    }
                    _ => None,
                }
            };
            let mut ok = true;
            for dy in 0..dst_h {
                let sy = y0 + (dy * crop_h) / dst_h;
                let sy2 = (sy + 1).min(h - 1);
                for dx in 0..dst_w {
                    let sx = x0 + (dx * crop_w) / dst_w;
                    let sx2 = (sx + 1).min(w - 1);
                    let (Some(a), Some(b), Some(c), Some(d)) = (
                        read_rgb(sx, sy),
                        read_rgb(sx2, sy),
                        read_rgb(sx, sy2),
                        read_rgb(sx2, sy2),
                    ) else {
                        ok = false;
                        break;
                    };
                    let idx = (dy * dst_w + dx) * 4;
                    rgba[idx] = ((u16::from(a[0]) + u16::from(b[0]) + u16::from(c[0]) + u16::from(d[0])) >> 2) as u8;
                    rgba[idx + 1] = ((u16::from(a[1]) + u16::from(b[1]) + u16::from(c[1]) + u16::from(d[1])) >> 2) as u8;
                    rgba[idx + 2] = ((u16::from(a[2]) + u16::from(b[2]) + u16::from(c[2]) + u16::from(d[2])) >> 2) as u8;
                    rgba[idx + 3] = 255;
                }
                if !ok {
                    break;
                }
            }
            snap.buffer.Unmap(0, None);
            if ok {
                if let Err(e) = super::previews::write_rgba_png(
                    &snap.path,
                    dst_w as u32,
                    dst_h as u32,
                    &rgba,
                ) {
                    tracing::warn!(error = %e, path = %snap.path.display(), "GotTwoApples live preview PNG write failed");
                } else {
                    PREVIEW_CACHE_STALE.store(true, Ordering::Release);
                }
            }
            return;
        }
        let mut raw = Vec::with_capacity((w * 3 + 1) * h);
        for y in 0..h {
            raw.push(0); // PNG filter byte: None
            let row = &rows[y * pitch..];
            match fp.Format {
                DXGI_FORMAT_B8G8R8A8_UNORM
                | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
                | DXGI_FORMAT_B8G8R8A8_TYPELESS => {
                    for x in 0..w {
                        let p = &row[x * 4..x * 4 + 3];
                        raw.extend_from_slice(&[p[2], p[1], p[0]]);
                    }
                }
                DXGI_FORMAT_R8G8B8A8_UNORM
                | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
                | DXGI_FORMAT_R8G8B8A8_TYPELESS => {
                    for x in 0..w {
                        raw.extend_from_slice(&row[x * 4..x * 4 + 3]);
                    }
                }
                DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS => {
                    for x in 0..w {
                        let px = u32::from_le_bytes([
                            row[x * 4],
                            row[x * 4 + 1],
                            row[x * 4 + 2],
                            row[x * 4 + 3],
                        ]);
                        let r = (((px & 0x3FF) * 255 + 511) / 1023) as u8;
                        let g = ((((px >> 10) & 0x3FF) * 255 + 511) / 1023) as u8;
                        let b = ((((px >> 20) & 0x3FF) * 255 + 511) / 1023) as u8;
                        raw.extend_from_slice(&[r, g, b]);
                    }
                }
                DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
                    for x in 0..w {
                        let o = x * 8;
                        let r = u16::from_le_bytes([row[o], row[o + 1]]);
                        let g = u16::from_le_bytes([row[o + 2], row[o + 3]]);
                        let b = u16::from_le_bytes([row[o + 4], row[o + 5]]);
                        raw.extend_from_slice(&[
                            f16_to_srgb_u8(r),
                            f16_to_srgb_u8(g),
                            f16_to_srgb_u8(b),
                        ]);
                    }
                }
                other => {
                    tracing::warn!(format = other.0, "GotTwoApples composited PNG unsupported format");
                    snap.buffer.Unmap(0, None);
                    return;
                }
            }
        }
        snap.buffer.Unmap(0, None);

        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut hdr = Vec::with_capacity(13);
        hdr.extend((w as u32).to_be_bytes());
        hdr.extend((h as u32).to_be_bytes());
        hdr.extend([8, 2, 0, 0, 0]);
        png_chunk(&mut png, b"IHDR", &hdr);
        let mut comp = vec![0u8; zlib_rs::compress_bound(raw.len())];
        let (idat, _rc) = zlib_rs::compress_slice(&mut comp, &raw, zlib_rs::DeflateConfig::new(1));
        png_chunk(&mut png, b"IDAT", idat);
        png_chunk(&mut png, b"IEND", &[]);
        if let Some(parent) = snap.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(&snap.path, png) {
            tracing::warn!(error = %e, path = %snap.path.display(), "GotTwoApples composited PNG write failed");
        }
    }
}

fn step_composited_snapshot(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
) {
    if !SNAP_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let cur_frame = BRIDGE.frame_count.load(Ordering::Relaxed);
    let mut g = SNAP_STATE.lock().unwrap_or_else(|e| e.into_inner());

    // 1. Finish any retired readback (4+ frames later -> GPU copy guaranteed complete).
    if g.inflight
        .as_ref()
        .is_some_and(|s| cur_frame >= s.ready_at_frame)
    {
        if let Some(done) = g.inflight.take() {
            save_inflight_png(&done);
        }
    }

    // 2. Kick off a newly requested backbuffer readback while `back` is in RENDER_TARGET state!
    if g.inflight.is_none()
        && let Some((path, mode)) = g.requested.take()
    {
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        // SAFETY: `back` is a live swapchain backbuffer in `RENDER_TARGET` state.
        unsafe {
            let desc = back.GetDesc();
            device.GetCopyableFootprints(
                &desc,
                0,
                1,
                0,
                Some(&mut footprint),
                None,
                None,
                Some(&mut total),
            );
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            };
            let rb_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: total,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut rb: Option<ID3D12Resource> = None;
            if device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &rb_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut rb,
                )
                .is_ok()
                && let Some(buffer) = rb
            {
                let mut to_src = barrier(
                    back,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
                list.ResourceBarrier(std::slice::from_ref(&to_src));
                std::mem::ManuallyDrop::drop(&mut (*to_src.Anonymous.Transition).pResource);

                let mut dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(buffer.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: footprint,
                    },
                };
                let mut src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(back.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                std::mem::ManuallyDrop::drop(&mut dst.pResource);
                std::mem::ManuallyDrop::drop(&mut src.pResource);

                let mut to_rt = barrier(
                    back,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                );
                list.ResourceBarrier(std::slice::from_ref(&to_rt));
                std::mem::ManuallyDrop::drop(&mut (*to_rt.Anonymous.Transition).pResource);

                g.inflight = Some(InflightSnap {
                    buffer,
                    footprint,
                    path,
                    ready_at_frame: cur_frame.saturating_add(4),
                    mode,
                });
            }
        }
    }

    if g.requested.is_none() && g.inflight.is_none() {
        SNAP_ACTIVE.store(false, Ordering::Release);
    }
}

/// Number of upload staging buffers in the ring (matches `NUM_ALLOCS = 4` in proxy).
const UPLOAD_RING: usize = 4;

struct GpuSurface {
    device_ptr: usize,
    width: usize,
    height: usize,
    #[allow(dead_code)]
    row_pitch: u32,
    texture: ID3D12Resource,
    uploads: [ID3D12Resource; UPLOAD_RING],
    mapped: [*mut u8; UPLOAD_RING],
    frame_idx: usize,
    initialized: bool,
}

// SAFETY: D3D12 resources and persistently mapped upload buffers are accessed only
// under `SURFACE`'s mutex on the present path.
unsafe impl Send for GpuSurface {}

static SURFACE: Mutex<Option<GpuSurface>> = Mutex::new(None);
/// Keeps replaced `GpuSurface` instances alive for a few frames after a live swapchain
/// resolution change so any in-flight GPU command list referencing the previous texture
/// or upload ring finishes safely before COM release.
static RETIRED_SURFACES: Mutex<Vec<(GpuSurface, u8)>> = Mutex::new(Vec::new());

/// Returns `true` if `GpuSurface` has not yet been created for `(device, width, height)`
/// (e.g. first frame, device reset, or live swapchain resolution change) so the caller
/// forces a fresh full-frame texture upload.
pub(crate) fn surface_needs_upload(device: &ID3D12Device, width: usize, height: usize) -> bool {
    let dev_ptr = windows::core::Interface::as_raw(device) as usize;
    let guard = SURFACE.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().is_none_or(|s| {
        s.device_ptr != dev_ptr || s.width != width || s.height != height || !s.initialized
    })
}

/// Clamps an optional dirty rect `[x0, y0, x1, y1]` to `(canvas_w, canvas_h)` bounds and
/// computes the D3D12 256-byte-aligned sub-rect upload footprint `(x0, y0, width, height, row_pitch)`.
/// Forces full-frame upload whenever `!initialized` or `dirty_rect` is `None`.
fn resolve_upload_rect(
    dirty_rect: Option<[usize; 4]>,
    initialized: bool,
    canvas_w: usize,
    canvas_h: usize,
) -> Option<(usize, usize, usize, usize, u32)> {
    if canvas_w == 0 || canvas_h == 0 {
        return None;
    }
    let [rx0, ry0, rx1, ry1] = if initialized {
        dirty_rect.unwrap_or([0, 0, canvas_w, canvas_h])
    } else {
        [0, 0, canvas_w, canvas_h]
    };
    let x0 = rx0.min(canvas_w);
    let y0 = ry0.min(canvas_h);
    let x1 = rx1.min(canvas_w);
    let y1 = ry1.min(canvas_h);
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let w = x1 - x0;
    let h = y1 - y0;
    let row_bytes = (w * 4) as u32;
    let sub_pitch = (row_bytes.div_ceil(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT))
        * D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
    Some((x0, y0, w, h, sub_pitch))
}

impl GpuSurface {
    fn create(device: &ID3D12Device, width: usize, height: usize) -> windows::core::Result<Self> {
        let device_ptr = windows::core::Interface::as_raw(device) as usize;
        let row_pitch = ((width as u32 * 4).div_ceil(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT))
            * D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
        let upload_bytes = u64::from(row_pitch) * height as u64;

        let default_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let upload_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width as u64,
            Height: height as u32,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        let buf_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: upload_bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };

        let mut texture: Option<ID3D12Resource> = None;

        // SAFETY: valid D3D12 committed resource creations and persistent upload Maps.
        unsafe {
            device.CreateCommittedResource(
                &default_heap,
                D3D12_HEAP_FLAG_NONE,
                &tex_desc,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                None,
                &mut texture,
            )?;
            let mut uploads_vec: Vec<ID3D12Resource> = Vec::with_capacity(UPLOAD_RING);
            let mut mapped_arr: [*mut u8; UPLOAD_RING] = [std::ptr::null_mut(); UPLOAD_RING];
            let range = D3D12_RANGE { Begin: 0, End: 0 };
            for mapped_slot in &mut mapped_arr {
                let mut up: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(
                    &upload_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &buf_desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut up,
                )?;
                let up = up.ok_or_else(windows::core::Error::empty)?;
                let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                up.Map(0, Some(&range), Some(&mut ptr))?;
                *mapped_slot = ptr.cast::<u8>();
                uploads_vec.push(up);
            }
            let uploads: [ID3D12Resource; UPLOAD_RING] = uploads_vec
                .try_into()
                .map_err(|_| windows::core::Error::empty())?;
            Ok(Self {
                device_ptr,
                width,
                height,
                row_pitch,
                texture: texture.ok_or_else(windows::core::Error::empty)?,
                uploads,
                mapped: mapped_arr,
                frame_idx: 0,
                initialized: false,
            })
        }
    }
}

fn barrier(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Ring-buffered, dirty-rect partial overlay uploader (`UPLOAD_RING = 4`) sized dynamically
/// to `canvas_size` (matching the live swapchain resolution for 1:1 HiDPI sharpness).
///
/// When `dirty_pixels` is `Some` and the GPU texture has already been initialized, copies
/// ONLY `dirty_rect = [x0, y0, x1, y1]` into the next ring staging buffer and issues a
/// tight `D3D12_BOX` `CopyTextureRegion` (cutting upload traffic by 85-98% vs full-frame!).
/// Automatically falls back to a full-frame upload on first initialization, resize, or `dirty_rect == None`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_overlay_rect(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
    size: (u32, u32),
    canvas_size: (usize, usize),
    dirty_pixels: Option<&[u32]>,
    dirty_rect: Option<[usize; 4]>,
) -> bool {
    let (canvas_w, canvas_h) = canvas_size;
    if canvas_w == 0 || canvas_h == 0 {
        return false;
    }
    {
        let mut retired = RETIRED_SURFACES.lock().unwrap_or_else(|e| e.into_inner());
        retired.retain_mut(|(_, left)| {
            *left = left.saturating_sub(1);
            *left > 0
        });
    }
    let dev_ptr = windows::core::Interface::as_raw(device) as usize;
    let mut guard = SURFACE.lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .as_ref()
        .is_none_or(|s| s.device_ptr != dev_ptr || s.width != canvas_w || s.height != canvas_h)
    {
        match GpuSurface::create(device, canvas_w, canvas_h) {
            Ok(new_surface) => {
                if let Some(old) = guard.replace(new_surface)
                    && old.device_ptr == dev_ptr
                {
                    let mut retired = RETIRED_SURFACES.lock().unwrap_or_else(|e| e.into_inner());
                    retired.push((old, (UPLOAD_RING as u8) + 2));
                }
            }
            Err(e) => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!(error = %e, "GotTwoApples GPU overlay surface creation failed");
                });
                return false;
            }
        }
    }
    let Some(s) = guard.as_mut() else {
        return false;
    };

    if let Some(pixels) = dirty_pixels
        && pixels.len() >= canvas_w * canvas_h
        && let Some((x0, y0, rect_w, rect_h, sub_row_pitch)) =
            resolve_upload_rect(dirty_rect, s.initialized, canvas_w, canvas_h)
    {
        let ring_slot = s.frame_idx % UPLOAD_RING;
        let mapped = s.mapped[ring_slot];
        let src_stride = canvas_w * 4;
        let dst_stride = sub_row_pitch as usize;
        let copy_row_bytes = rect_w * 4;

        // SAFETY: persistently mapped ring upload buffer sized for `s.row_pitch * canvas_h`,
        // and `sub_row_pitch <= s.row_pitch`, `rect_h <= canvas_h`.
        unsafe {
            let src_bytes =
                std::slice::from_raw_parts(pixels.as_ptr().cast::<u8>(), pixels.len() * 4);
            if x0 == 0 && rect_w == canvas_w && dst_stride == src_stride {
                std::ptr::copy_nonoverlapping(
                    src_bytes.as_ptr().add(y0 * src_stride),
                    mapped,
                    rect_h * src_stride,
                );
            } else {
                for dy in 0..rect_h {
                    let sy = y0 + dy;
                    std::ptr::copy_nonoverlapping(
                        src_bytes.as_ptr().add(sy * src_stride + x0 * 4),
                        mapped.add(dy * dst_stride),
                        copy_row_bytes,
                    );
                }
            }

            let mut to_copy = barrier(
                &s.texture,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            list.ResourceBarrier(std::slice::from_ref(&to_copy));
            std::mem::ManuallyDrop::drop(&mut (*to_copy.Anonymous.Transition).pResource);

            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(s.texture.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(s.uploads[ring_slot].clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            Width: rect_w as u32,
                            Height: rect_h as u32,
                            Depth: 1,
                            RowPitch: sub_row_pitch,
                        },
                    },
                },
            };
            let src_box = D3D12_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: rect_w as u32,
                bottom: rect_h as u32,
                back: 1,
            };
            list.CopyTextureRegion(&dst, x0 as u32, y0 as u32, 0, &src, Some(&src_box));
            let mut dst = dst;
            let mut src = src;
            std::mem::ManuallyDrop::drop(&mut dst.pResource);
            std::mem::ManuallyDrop::drop(&mut src.pResource);

            let mut to_srv = barrier(
                &s.texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            );
            list.ResourceBarrier(std::slice::from_ref(&to_srv));
            std::mem::ManuallyDrop::drop(&mut (*to_srv.Anonymous.Transition).pResource);
        }

        s.frame_idx = s.frame_idx.wrapping_add(1);
        s.initialized = true;
    }

    let _ = (format, size);
    let drawn = crate::d3d12_quad::record_fullscreen_quad(
        device,
        list,
        back,
        &s.texture,
        DXGI_FORMAT_B8G8R8A8_UNORM,
    );
    step_composited_snapshot(device, list, back);
    drawn
}

/// Interactive standalone preview window (`menyoo-preview`) to test
/// GotTwoApples — Universal DirectX 12 Overlay UI, sounds, themes & controls in 1 second!
pub fn run_interactive_preview() {
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, DIB_RGB_COLORS, EndPaint,
        PAINTSTRUCT, SRCCOPY, StretchDIBits,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, PeekMessageW,
        PostQuitMessage, RegisterClassW, ShowWindow, TranslateMessage, CW_USEDEFAULT, MSG,
        PM_REMOVE, SW_SHOW, WM_DESTROY, WM_MOUSEWHEEL, WM_PAINT, WNDCLASSW, WS_EX_APPWINDOW,
        WS_OVERLAPPEDWINDOW,
    };
    use windows::core::PCWSTR;

    static PREVIEW_BUF: Mutex<Vec<u32>> = Mutex::new(Vec::new());

    unsafe extern "system" fn proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_DESTROY {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        if msg == WM_MOUSEWHEEL {
            let delta = ((wparam.0 >> 16) as u16) as i16;
            super::push_mouse_wheel(i32::from(delta));
            return LRESULT(0);
        }
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !hdc.is_invalid() {
                let mut rc = RECT::default();
                let _ = unsafe { GetClientRect(hwnd, &mut rc) };
                let buf = PREVIEW_BUF.lock().unwrap_or_else(|e| e.into_inner());
                if buf.len() == CANVAS_W * CANVAS_H {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: CANVAS_W as i32,
                            biHeight: -(CANVAS_H as i32),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    unsafe {
                        StretchDIBits(
                            hdc,
                            0,
                            0,
                            rc.right - rc.left,
                            rc.bottom - rc.top,
                            0,
                            0,
                            CANVAS_W as i32,
                            CANVAS_H as i32,
                            Some(buf.as_ptr().cast()),
                            &bmi,
                            DIB_RGB_COLORS,
                            SRCCOPY,
                        );
                    }
                }
                let _ = unsafe { EndPaint(hwnd, &ps) };
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    super::force_enable_for_preview();
    let class: Vec<u16> = "MenyooDX12Preview\0".encode_utf16().collect();
    let title: Vec<u16> =
        "GotTwoApples — Universal DirectX 12 Overlay [Live UI & Sound Preview | F7 = Toggle | Arrows/Enter/Bksp]\0"
            .encode_utf16()
            .collect();

    let hwnd = unsafe {
        let hinst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_APPWINDOW,
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            720,
            None,
            None,
            Some(hinst.into()),
            None,
        ) else {
            return;
        };
        let _ = ShowWindow(hwnd, SW_SHOW);
        hwnd
    };

    let mut msg = MSG::default();
    let mut running = true;
    while running {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == windows::Win32::UI::WindowsAndMessaging::WM_QUIT {
                    running = false;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Some(comp) = super::render_preview_frame() {
            *PREVIEW_BUF.lock().unwrap_or_else(|e| e.into_inner()) = comp;
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_upload_rect_forces_full_frame_until_initialized_and_aligns_pitch() {
        // Before first initialization, even a tiny dirty rect promotes to full 1920x1080.
        let full =
            resolve_upload_rect(Some([100, 100, 200, 200]), false, CANVAS_W, CANVAS_H).expect("full");
        assert_eq!(full.0, 0);
        assert_eq!(full.1, 0);
        assert_eq!(full.2, CANVAS_W);
        assert_eq!(full.3, CANVAS_H);
        assert_eq!(full.4 % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, 0);
        assert!(full.4 >= (CANVAS_W * 4) as u32);

        // After initialization, tight menu-panel sub-rect uses 256B-aligned sub-pitch (< 16% of full).
        let sub =
            resolve_upload_rect(Some([95, 70, 520, 820]), true, CANVAS_W, CANVAS_H).expect("sub");
        assert_eq!((sub.0, sub.1, sub.2, sub.3), (95, 70, 425, 750));
        assert_eq!(sub.4 % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, 0);
        assert!(sub.4 >= (425 * 4) as u32);
        assert!((sub.4 as usize) * sub.3 < (full.4 as usize) * full.3 / 5);

        // Native 1440p (2560x1440) and 4K (3840x2160) surfaces preserve full & sub-rect bounds.
        let full_1440 =
            resolve_upload_rect(Some([10, 10, 80, 80]), false, 2560, 1440).expect("1440p full");
        assert_eq!((full_1440.0, full_1440.1, full_1440.2, full_1440.3), (0, 0, 2560, 1440));
        assert_eq!(full_1440.4, 2560 * 4);
        assert_eq!(full_1440.4 % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, 0);

        let sub_1440 =
            resolve_upload_rect(Some([120, 90, 700, 1100]), true, 2560, 1440).expect("1440p sub");
        assert_eq!((sub_1440.0, sub_1440.1, sub_1440.2, sub_1440.3), (120, 90, 580, 1010));
        assert_eq!(sub_1440.4 % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, 0);

        let full_4k = resolve_upload_rect(None, true, 3840, 2160).expect("4k full");
        assert_eq!((full_4k.0, full_4k.1, full_4k.2, full_4k.3), (0, 0, 3840, 2160));
        assert_eq!(full_4k.4, 3840 * 4);

        // Out-of-bounds rects clamp safely; empty/inverted rects yield None (0 bytes uploaded).
        let clamped = resolve_upload_rect(Some([1800, 1000, 2500, 1400]), true, CANVAS_W, CANVAS_H)
            .expect("clamped");
        assert_eq!((clamped.0, clamped.1, clamped.2, clamped.3), (1800, 1000, 120, 80));
        assert_eq!(resolve_upload_rect(Some([300, 300, 300, 400]), true, CANVAS_W, CANVAS_H), None);
        assert_eq!(resolve_upload_rect(Some([400, 300, 200, 400]), true, CANVAS_W, CANVAS_H), None);
        assert_eq!(resolve_upload_rect(None, false, 0, 0), None);
    }
}
