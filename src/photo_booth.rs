// SPDX-License-Identifier: GPL-3.0-or-later
//! Vehicle photo studio: turns two in-game frames into a white-studio vehicle picture.
//!
//! The game thread (`hook::step_photo_booth`) parks a vehicle in the air in front of a fixed camera
//! and captures frame A, then moves the vehicle out of view and captures frame B from the same
//! camera. Everything that differs between A and B is the vehicle. Because B is the exact
//! background behind it, the edge pixels can be un-mixed from the background (`A = a*F + (1-a)*B`),
//! so the vehicle keeps clean edges when it is put on the white backdrop.

/// One captured frame: tightly packed 8-bit RGB, `w * h * 3` bytes.
#[derive(Clone, Debug)]
pub struct Frame {
    pub w: usize,
    pub h: usize,
    pub rgb: Vec<u8>,
}

/// The vehicle cut out of a frame: straight (not premultiplied) RGBA, `w * h * 4` bytes.
#[derive(Clone, Debug)]
pub struct Cutout {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
    /// The vehicle reaches the edge of the frame, so it is cropped: move the camera back.
    pub touches_edge: bool,
}

/// Why no picture came out of a pair of frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutoutError {
    /// The frames have different sizes or are empty.
    BadFrames,
    /// Nothing, or too little, changed between the frames: the vehicle wasn't on screen.
    NothingFound,
}

/// A pixel counts as vehicle above this per-channel difference.
const DIFF_HI: i32 = 24;
/// Below this difference a pixel is pure background (used to grade edge transparency).
const DIFF_LO: i32 = 6;
/// The smallest vehicle, in pixels, worth keeping.
const MIN_AREA: usize = 400;
/// The vehicle "touches the edge" when its box comes this close to the frame border.
const EDGE_MARGIN: usize = 4;

/// Finds the vehicle: the pixels that differ between `with_car` (A) and `without_car` (B).
pub fn extract_cutout(with_car: &Frame, without_car: &Frame) -> Result<Cutout, CutoutError> {
    let (w, h) = (with_car.w, with_car.h);
    if w < 16
        || h < 16
        || without_car.w != w
        || without_car.h != h
        || with_car.rgb.len() != w * h * 3
        || without_car.rgb.len() != w * h * 3
    {
        return Err(CutoutError::BadFrames);
    }
    let a = &with_car.rgb;
    let b = &without_car.rgb;

    // 1. Per-pixel difference (largest channel).
    let diff: Vec<u8> = (0..w * h)
        .map(|i| {
            let o = i * 3;
            let d = (0..3)
                .map(|c| (i32::from(a[o + c]) - i32::from(b[o + c])).abs())
                .max()
                .unwrap_or(0);
            d.min(255) as u8
        })
        .collect();
    let mut mask: Vec<bool> = diff.iter().map(|&d| i32::from(d) > DIFF_HI).collect();

    // 2. Open (erode then dilate) to drop specks from upscaler jitter and moving clouds.
    mask = dilate(&erode(&mask, w, h), w, h);

    // 3. Keep the largest connected blob: the vehicle.
    let Some((blob, area)) = largest_component(&mask, w, h) else {
        return Err(CutoutError::NothingFound);
    };
    if area < MIN_AREA {
        return Err(CutoutError::NothingFound);
    }
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            if blob[y * w + x] {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    let touches_edge =
        x0 <= EDGE_MARGIN || y0 <= EDGE_MARGIN || x1 + EDGE_MARGIN >= w - 1 || y1 + EDGE_MARGIN >= h - 1;

    // 4. Fill holes (windows show the sky through them): background is only what the frame
    //    border can reach without crossing the vehicle.
    let solid = fill_holes(&blob, w, h);

    // 5. Alpha: 1 inside, graded by the difference in a 2-pixel band around the outline.
    let band = dilate(&dilate(&solid, w, h), w, h);
    let alpha_at = |i: usize| -> f32 {
        if solid[i] {
            1.0
        } else if band[i] {
            ((i32::from(diff[i]) - DIFF_LO) as f32 / (DIFF_HI - DIFF_LO) as f32).clamp(0.0, 1.0)
        } else {
            0.0
        }
    };

    // 6. Crop to the vehicle plus a small border and un-mix the background from edge colours.
    let pad = 3usize;
    let cx0 = x0.saturating_sub(pad);
    let cy0 = y0.saturating_sub(pad);
    let cx1 = (x1 + pad).min(w - 1);
    let cy1 = (y1 + pad).min(h - 1);
    let (cw, ch) = (cx1 - cx0 + 1, cy1 - cy0 + 1);
    let mut rgba = vec![0u8; cw * ch * 4];
    for y in 0..ch {
        for x in 0..cw {
            let i = (cy0 + y) * w + (cx0 + x);
            let al = alpha_at(i);
            let o = (y * cw + x) * 4;
            if al <= 0.0 {
                continue;
            }
            for c in 0..3 {
                let av = f32::from(a[i * 3 + c]);
                let bv = f32::from(b[i * 3 + c]);
                let f = if al >= 0.999 { av } else { ((av - (1.0 - al) * bv) / al.max(0.1)).clamp(0.0, 255.0) };
                rgba[o + c] = f.round() as u8;
            }
            rgba[o + 3] = (al * 255.0).round() as u8;
        }
    }
    Ok(Cutout { w: cw, h: ch, rgba, touches_edge })
}

/// Puts the cutout on a white studio backdrop with a soft floor shadow: `out_w * out_h` RGBA.
pub fn compose_studio(cut: &Cutout, out_w: usize, out_h: usize) -> Vec<u8> {
    let mut out = vec![0u8; out_w * out_h * 4];
    // Backdrop: white at the top fading to a light grey floor.
    for y in 0..out_h {
        let t = y as f32 / (out_h.max(2) - 1) as f32;
        let v = (252.0 - 22.0 * t * t) as u8;
        for x in 0..out_w {
            let o = (y * out_w + x) * 4;
            out[o] = v;
            out[o + 1] = v;
            out[o + 2] = v.saturating_add(2);
            out[o + 3] = 255;
        }
    }
    if cut.w == 0 || cut.h == 0 {
        return out;
    }

    // Fit the vehicle into 86% x 74% of the picture, resting on a floor line at 84% height.
    let scale = ((out_w as f32 * 0.86) / cut.w as f32).min((out_h as f32 * 0.74) / cut.h as f32);
    let dw = ((cut.w as f32 * scale).round() as usize).max(1);
    let dh = ((cut.h as f32 * scale).round() as usize).max(1);
    let ox = (out_w.saturating_sub(dw)) / 2;
    let floor = (out_h as f32 * 0.84) as usize;
    let oy = floor.saturating_sub(dh);

    // Floor shadow: a soft ellipse under the vehicle.
    let (scx, scy) = (ox as f32 + dw as f32 * 0.5, floor as f32 - dh as f32 * 0.02);
    let (rx, ry) = (dw as f32 * 0.50, (dh as f32 * 0.09).max(3.0));
    for y in 0..out_h {
        for x in 0..out_w {
            let nx = (x as f32 + 0.5 - scx) / rx;
            let ny = (y as f32 + 0.5 - scy) / ry;
            let d2 = nx * nx + ny * ny;
            if d2 < 1.0 {
                let k = 0.38 * (1.0 - d2).powf(1.6);
                let o = (y * out_w + x) * 4;
                for c in 0..3 {
                    out[o + c] = (f32::from(out[o + c]) * (1.0 - k)).round() as u8;
                }
            }
        }
    }

    // The vehicle, area-averaged in premultiplied colour so edges stay clean when shrinking.
    let sx = cut.w as f32 / dw as f32;
    let sy = cut.h as f32 / dh as f32;
    for y in 0..dh {
        let fy0 = y as f32 * sy;
        let fy1 = ((y + 1) as f32 * sy).max(fy0 + 1.0);
        for x in 0..dw {
            let fx0 = x as f32 * sx;
            let fx1 = ((x + 1) as f32 * sx).max(fx0 + 1.0);
            let mut acc = [0.0f32; 4];
            let mut wsum = 0.0f32;
            let mut syy = fy0.floor() as usize;
            while (syy as f32) < fy1 && syy < cut.h {
                let wy = ((syy + 1) as f32).min(fy1) - (syy as f32).max(fy0);
                let mut sxx = fx0.floor() as usize;
                while (sxx as f32) < fx1 && sxx < cut.w {
                    let wx = ((sxx + 1) as f32).min(fx1) - (sxx as f32).max(fx0);
                    let wgt = wx * wy;
                    let o = (syy * cut.w + sxx) * 4;
                    let al = f32::from(cut.rgba[o + 3]) / 255.0;
                    for c in 0..3 {
                        acc[c] += f32::from(cut.rgba[o + c]) * al * wgt;
                    }
                    acc[3] += al * wgt;
                    wsum += wgt;
                    sxx += 1;
                }
                syy += 1;
            }
            if wsum <= 0.0 {
                continue;
            }
            let al = acc[3] / wsum;
            if al <= 0.0 {
                continue;
            }
            let (px, py) = (ox + x, oy + y);
            if px >= out_w || py >= out_h {
                continue;
            }
            let o = (py * out_w + px) * 4;
            for c in 0..3 {
                let fg = acc[c] / wsum;
                out[o + c] = (fg + f32::from(out[o + c]) * (1.0 - al)).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn erode(m: &[bool], w: usize, h: usize) -> Vec<bool> {
    let mut out = vec![false; w * h];
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let i = y * w + x;
            out[i] = m[i] && m[i - 1] && m[i + 1] && m[i - w] && m[i + w];
        }
    }
    out
}

fn dilate(m: &[bool], w: usize, h: usize) -> Vec<bool> {
    let mut out = m.to_vec();
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if m[i] {
                continue;
            }
            out[i] = (x > 0 && m[i - 1])
                || (x + 1 < w && m[i + 1])
                || (y > 0 && m[i - w])
                || (y + 1 < h && m[i + w]);
        }
    }
    out
}

/// The largest 8-connected set of `true` pixels, and its size.
fn largest_component(m: &[bool], w: usize, h: usize) -> Option<(Vec<bool>, usize)> {
    let mut label = vec![0u32; w * h];
    let mut best = (0u32, 0usize);
    let mut next = 1u32;
    let mut stack = Vec::new();
    for start in 0..w * h {
        if !m[start] || label[start] != 0 {
            continue;
        }
        let id = next;
        next += 1;
        let mut size = 0usize;
        label[start] = id;
        stack.push(start);
        while let Some(i) = stack.pop() {
            size += 1;
            let (x, y) = (i % w, i / w);
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                        continue;
                    }
                    let j = ny as usize * w + nx as usize;
                    if m[j] && label[j] == 0 {
                        label[j] = id;
                        stack.push(j);
                    }
                }
            }
        }
        if size > best.1 {
            best = (id, size);
        }
    }
    if best.1 == 0 {
        return None;
    }
    Some((label.iter().map(|&l| l == best.0).collect(), best.1))
}

/// `m` plus every hole inside it: whatever the frame border can't reach through non-`m` pixels.
fn fill_holes(m: &[bool], w: usize, h: usize) -> Vec<bool> {
    let mut outside = vec![false; w * h];
    let mut stack = Vec::new();
    let seed = |i: usize, outside: &mut Vec<bool>, stack: &mut Vec<usize>| {
        if !m[i] && !outside[i] {
            outside[i] = true;
            stack.push(i);
        }
    };
    for x in 0..w {
        seed(x, &mut outside, &mut stack);
        seed((h - 1) * w + x, &mut outside, &mut stack);
    }
    for y in 0..h {
        seed(y * w, &mut outside, &mut stack);
        seed(y * w + w - 1, &mut outside, &mut stack);
    }
    while let Some(i) = stack.pop() {
        let (x, y) = (i % w, i / w);
        let mut push = |j: usize| {
            if !m[j] && !outside[j] {
                outside[j] = true;
                stack.push(j);
            }
        };
        if x > 0 {
            push(i - 1);
        }
        if x + 1 < w {
            push(i + 1);
        }
        if y > 0 {
            push(i - w);
        }
        if y + 1 < h {
            push(i + w);
        }
    }
    outside.iter().map(|&o| !o).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sky-blue gradient background with mild per-pixel noise.
    fn sky(w: usize, h: usize, seed: u32) -> Frame {
        let mut rgb = vec![0u8; w * h * 3];
        let mut s = seed.wrapping_mul(2_654_435_761).max(1);
        for y in 0..h {
            for x in 0..w {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                let n = (s % 5) as u8;
                let o = (y * w + x) * 3;
                rgb[o] = 110 + n;
                rgb[o + 1] = (150 + y * 60 / h) as u8 + n;
                rgb[o + 2] = 220 + n;
            }
        }
        Frame { w, h, rgb }
    }

    /// Paints a dark red "car" box with a see-through "window" (background tinted) inside it.
    fn with_car(bg: &Frame, x0: usize, y0: usize, cw: usize, ch: usize) -> Frame {
        let mut f = bg.clone();
        for y in y0..y0 + ch {
            for x in x0..x0 + cw {
                let o = (y * f.w + x) * 3;
                let window = y > y0 + 4 && y < y0 + ch / 3 && x > x0 + cw / 4 && x < x0 + cw * 3 / 4;
                if window {
                    f.rgb[o] = (f32::from(f.rgb[o]) * 0.97) as u8;
                } else {
                    f.rgb[o] = 170;
                    f.rgb[o + 1] = 20;
                    f.rgb[o + 2] = 30;
                }
            }
        }
        f
    }

    #[test]
    fn finds_the_car_and_fills_its_windows() {
        let bg = sky(320, 180, 1);
        let a = with_car(&bg, 100, 70, 120, 50);
        let b = sky(320, 180, 2); // different noise, same scene
        let cut = extract_cutout(&a, &b).expect("cutout");
        assert!(!cut.touches_edge);
        assert!((120..=128).contains(&cut.w), "w {}", cut.w);
        assert!((50..=58).contains(&cut.h), "h {}", cut.h);
        // The window (centre, top third) is filled, not see-through.
        let (wx, wy) = (cut.w / 2, 3 + 50 / 6);
        assert_eq!(cut.rgba[(wy * cut.w + wx) * 4 + 3], 255);
        // A body pixel keeps its colour.
        let (bx, by) = (cut.w / 2, cut.h - 8);
        let o = (by * cut.w + bx) * 4;
        assert_eq!(&cut.rgba[o..o + 4], &[170, 20, 30, 255]);
    }

    #[test]
    fn flags_a_car_cut_off_by_the_frame() {
        let bg = sky(200, 120, 3);
        let a = with_car(&bg, 0, 40, 90, 40);
        let cut = extract_cutout(&a, &sky(200, 120, 4)).expect("cutout");
        assert!(cut.touches_edge);
    }

    #[test]
    fn empty_frames_give_nothing() {
        let bg = sky(200, 120, 5);
        assert_eq!(extract_cutout(&bg, &sky(200, 120, 6)).unwrap_err(), CutoutError::NothingFound);
        let small = sky(100, 60, 7);
        assert_eq!(extract_cutout(&bg, &small).unwrap_err(), CutoutError::BadFrames);
    }

    #[test]
    fn studio_picture_has_white_backdrop_car_and_shadow() {
        let bg = sky(400, 240, 8);
        let a = with_car(&bg, 120, 90, 160, 60);
        let cut = extract_cutout(&a, &sky(400, 240, 9)).expect("cutout");
        let out = compose_studio(&cut, 640, 360);
        assert_eq!(out.len(), 640 * 360 * 4);
        let px = |x: usize, y: usize| &out[(y * 640 + x) * 4..(y * 640 + x) * 4 + 3];
        // Top corner: near white.
        assert!(px(5, 5).iter().all(|&v| v >= 245));
        // Centre of the car: red body.
        let car = px(320, 250);
        assert!(car[0] > 140 && car[1] < 60, "{car:?}");
        // Just under the car: darker than the backdrop (shadow).
        let floor_y = (360.0 * 0.84) as usize;
        let shadow = px(320, floor_y + 2)[0];
        let plain = px(10, floor_y + 2)[0];
        assert!(shadow + 10 < plain, "shadow {shadow} plain {plain}");
    }
}
