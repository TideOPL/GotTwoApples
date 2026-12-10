// SPDX-License-Identifier: GPL-3.0-or-later
//! Live game camera reading (`cam_mat_base` + `cam_fov_deg`) and pure 3D-to-2D
//! perspective projection helpers for GotTwoApples MP.
//!
//! Uses VEH-guarded reads (`veh_read`, zero `ReadProcessMemory`/`VirtualQuery`
//! syscalls) over the engine's `g_RenderedCamFrame` `Mat34V` `[right, forward,
//! up, sector_packed_pos]` and vertical FOV in degrees.

use crate::entity::unpack_sector_pos;
use crate::mem::{USER_MIN_ADDR, veh_read};
use crate::rva::RvaTable;

/// Fallback vertical FOV in degrees when `cam_fov_deg` is absent or out of range.
pub const DEFAULT_CAMERA_VFOV_DEG: f32 = 55.0;
/// Minimum accepted camera vertical FOV in degrees.
pub const MIN_CAMERA_VFOV_DEG: f32 = 20.0;
/// Maximum accepted camera vertical FOV in degrees.
pub const MAX_CAMERA_VFOV_DEG: f32 = 120.0;
/// Minimum forward depth (meters) in front of the camera for valid projection.
pub const MIN_PROJECTION_DEPTH_M: f32 = 0.25;
/// Maximum plausible world coordinate magnitude for camera validation.
const MAX_WORLD_COORD_M: f32 = 80_000.0;

/// Snapshot of the engine's active rendered camera basis, world position, and vertical FOV.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraFrame {
    /// Camera world position `[x, y, z]` in meters.
    pub pos: [f32; 3],
    /// Unit right basis vector (+X screen).
    pub right: [f32; 3],
    /// Unit forward basis vector (+depth).
    pub forward: [f32; 3],
    /// Unit up basis vector (+Y screen up).
    pub up: [f32; 3],
    /// Vertical field of view in degrees (clamped to `[20.0, 120.0]`).
    pub vfov_deg: f32,
}

/// Aspect-independent projection of a 3D world point through a [`CameraFrame`].
///
/// Storing `x_by_aspect = ndc_x * aspect` alongside `ndc_y` lets the game thread
/// perform the 3D dot products and distance/depth culling once per frame while
/// the D3D12 Present thread maps directly to the exact swapchain `(width, height)`
/// with zero resize/ultrawide lag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectedPoint {
    /// Horizontal normalized coordinate multiplied by viewport aspect (`x / (depth * tan(vfov/2))`).
    pub x_by_aspect: f32,
    /// Vertical NDC coordinate in `[-1.0, 1.0]` (`+1` = top edge, `-1` = bottom edge).
    pub ndc_y: f32,
    /// Forward distance along `cam.forward` in meters (`> MIN_PROJECTION_DEPTH_M`).
    pub depth_m: f32,
    /// Euclidean 3D distance from `cam.pos` to the world point in meters.
    pub dist_m: f32,
}

impl ProjectedPoint {
    /// Converts this aspect-independent projection into pixel coordinates `[x, y]`
    /// on a `viewport_w × viewport_h` canvas.
    ///
    /// Returns `None` if the viewport is invalid or the point falls outside the
    /// screen (`|ndc_x| > 1.0` or `|ndc_y| > 1.0`).
    #[inline]
    pub fn to_screen_px(self, viewport_w: f32, viewport_h: f32) -> Option<[f32; 2]> {
        if !viewport_w.is_finite()
            || !viewport_h.is_finite()
            || viewport_w <= 1.0
            || viewport_h <= 1.0
        {
            return None;
        }
        let aspect = viewport_w / viewport_h;
        if !aspect.is_finite() || aspect <= 0.1 {
            return None;
        }
        let ndc_x = self.x_by_aspect / aspect;
        if !ndc_x.is_finite()
            || !self.ndc_y.is_finite()
            || ndc_x.abs() > 1.0
            || self.ndc_y.abs() > 1.0
        {
            return None;
        }
        Some([
            (ndc_x * 0.5 + 0.5) * viewport_w,
            (0.5 - self.ndc_y * 0.5) * viewport_h,
        ])
    }
}

/// Reads the engine's live rendered camera (`cam_mat_base` + `cam_fov_deg`) using
/// Tier 2 VEH-guarded memory reads (zero syscalls).
///
/// Returns `None` if `base` / `cam_mat_base` is unset or the matrix fails sanity checks.
pub fn read_camera_frame(base: u64, rvas: &RvaTable) -> Option<CameraFrame> {
    if (base as usize) < USER_MIN_ADDR || rvas.cam_mat_base == 0 {
        return None;
    }
    let addr = base.checked_add(rvas.cam_mat_base)? as usize;
    if addr < USER_MIN_ADDR {
        return None;
    }

    let r = veh_read::<[f32; 4]>(addr)?;
    let f = veh_read::<[f32; 4]>(addr + 0x10)?;
    let u = veh_read::<[f32; 4]>(addr + 0x20)?;
    let p_raw = veh_read::<[u32; 4]>(addr + 0x30)?;
    let pos = unpack_sector_pos(p_raw);

    let flen = (f[0] * f[0] + f[1] * f[1] + f[2] * f[2]).sqrt();
    if !(0.5..=1.5).contains(&flen)
        || !pos
            .iter()
            .all(|v| v.is_finite() && v.abs() < MAX_WORLD_COORD_M)
        || !r[..3].iter().all(|v| v.is_finite())
        || !u[..3].iter().all(|v| v.is_finite())
    {
        return None;
    }

    let vfov_deg = read_camera_vfov_deg(base, rvas);
    Some(CameraFrame {
        pos,
        right: [r[0], r[1], r[2]],
        forward: [f[0] / flen, f[1] / flen, f[2] / flen],
        up: [u[0], u[1], u[2]],
        vfov_deg,
    })
}

/// Reads the active camera vertical FOV in degrees from `cam_fov_deg`, falling
/// back to [`DEFAULT_CAMERA_VFOV_DEG`] (`55.0`) when absent or out of range.
pub fn read_camera_vfov_deg(base: u64, rvas: &RvaTable) -> f32 {
    if (base as usize) >= USER_MIN_ADDR
        && rvas.cam_fov_deg != 0
        && let Some(addr) = base.checked_add(rvas.cam_fov_deg)
        && let Some(v) = veh_read::<f32>(addr as usize)
        && v.is_finite()
        && (MIN_CAMERA_VFOV_DEG..=MAX_CAMERA_VFOV_DEG).contains(&v)
    {
        return v;
    }
    DEFAULT_CAMERA_VFOV_DEG
}

/// Projects `world_pos` into aspect-independent normalized camera coordinates.
///
/// Returns `None` if:
/// - Any input coordinate or basis vector is non-finite.
/// - `max_dist_m > 0.0` and the 3D distance from `cam.pos` exceeds `max_dist_m`.
/// - The point is behind or too close to the camera (`depth <= MIN_PROJECTION_DEPTH_M`).
/// - The point falls outside the vertical screen frustum (`|ndc_y| > 1.0`).
pub fn project_point_aspect_independent(
    world_pos: [f32; 3],
    cam: &CameraFrame,
    max_dist_m: f32,
) -> Option<ProjectedPoint> {
    if !world_pos.iter().all(|v| v.is_finite())
        || !cam.pos.iter().all(|v| v.is_finite())
        || !cam.right.iter().all(|v| v.is_finite())
        || !cam.forward.iter().all(|v| v.is_finite())
        || !cam.up.iter().all(|v| v.is_finite())
        || !cam.vfov_deg.is_finite()
    {
        return None;
    }

    let dx = world_pos[0] - cam.pos[0];
    let dy = world_pos[1] - cam.pos[1];
    let dz = world_pos[2] - cam.pos[2];
    let dist_sq = dx * dx + dy * dy + dz * dz;
    if !dist_sq.is_finite() {
        return None;
    }
    let dist_m = dist_sq.sqrt();
    if max_dist_m > 0.0 && dist_m > max_dist_m {
        return None;
    }

    let depth = dx * cam.forward[0] + dy * cam.forward[1] + dz * cam.forward[2];
    if !depth.is_finite() || depth <= MIN_PROJECTION_DEPTH_M {
        return None;
    }

    let x = dx * cam.right[0] + dy * cam.right[1] + dz * cam.right[2];
    let y = dx * cam.up[0] + dy * cam.up[1] + dz * cam.up[2];
    let tan_half_v = (cam
        .vfov_deg
        .clamp(MIN_CAMERA_VFOV_DEG, MAX_CAMERA_VFOV_DEG)
        .to_radians()
        * 0.5)
        .tan()
        .max(0.05);

    let denom = depth * tan_half_v;
    let x_by_aspect = x / denom;
    let ndc_y = y / denom;
    if !x_by_aspect.is_finite() || !ndc_y.is_finite() || ndc_y.abs() > 1.0 {
        return None;
    }

    Some(ProjectedPoint {
        x_by_aspect,
        ndc_y,
        depth_m: depth,
        dist_m,
    })
}

/// Projects `world_pos` directly to pixel coordinates `[x, y]` on a
/// `viewport_w × viewport_h` canvas.
///
/// Returns `None` when behind the camera, off screen, or farther than `max_dist_m`.
pub fn project_world_to_screen(
    world_pos: [f32; 3],
    cam: &CameraFrame,
    viewport_w: f32,
    viewport_h: f32,
    max_dist_m: f32,
) -> Option<[f32; 2]> {
    project_point_aspect_independent(world_pos, cam, max_dist_m)?
        .to_screen_px(viewport_w, viewport_h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cam(vfov_deg: f32) -> CameraFrame {
        CameraFrame {
            pos: [0.0, 0.0, 0.0],
            right: [1.0, 0.0, 0.0],
            forward: [0.0, 1.0, 0.0],
            up: [0.0, 0.0, 1.0],
            vfov_deg,
        }
    }

    #[test]
    fn center_point_projects_to_exact_screen_center() {
        let cam = test_cam(60.0);
        let px = project_world_to_screen([0.0, 20.0, 0.0], &cam, 1920.0, 1080.0, 150.0)
            .expect("point straight ahead must project");
        assert!((px[0] - 960.0).abs() < 1e-3, "x={}", px[0]);
        assert!((px[1] - 540.0).abs() < 1e-3, "y={}", px[1]);
    }

    #[test]
    fn right_and_up_offsets_respect_fov_and_aspect() {
        // At vfov = 90 deg, tan(45 deg) = 1.0.
        // At depth = 10 m, y = +5 m -> ndc_y = +0.5 -> screen_y = 0.25 * H = 270 px.
        // At 16:9 (aspect = 16/9), x = +10 * (16/9) * 0.5 -> ndc_x = +0.5 -> screen_x = 0.75 * W = 1440 px.
        let cam = test_cam(90.0);
        let aspect = 1920.0_f32 / 1080.0_f32;
        let px = project_world_to_screen(
            [10.0 * aspect * 0.5, 10.0, 5.0],
            &cam,
            1920.0,
            1080.0,
            150.0,
        )
        .expect("in-frustum point");
        assert!((px[0] - 1440.0).abs() < 1e-2, "x={}", px[0]);
        assert!((px[1] - 270.0).abs() < 1e-2, "y={}", px[1]);

        // Same world point on an ultrawide 21:9 (2520x1080) viewport sits closer to center X.
        let proj = project_point_aspect_independent([10.0 * aspect * 0.5, 10.0, 5.0], &cam, 150.0)
            .expect("aspect-independent projection");
        let px_uw = proj.to_screen_px(2520.0, 1080.0).expect("on ultrawide");
        assert!(px_uw[0] > 1260.0 && px_uw[0] < 2520.0 * 0.75);
        assert!((px_uw[1] - 270.0).abs() < 1e-2);
    }

    #[test]
    fn culls_behind_camera_too_far_and_off_screen() {
        let cam = test_cam(90.0);

        // Behind camera.
        assert!(project_world_to_screen([0.0, -5.0, 0.0], &cam, 1920.0, 1080.0, 150.0).is_none());
        // Too close (depth <= 0.25 m).
        assert!(project_world_to_screen([0.0, 0.20, 0.0], &cam, 1920.0, 1080.0, 150.0).is_none());
        // Beyond max distance (150 m).
        assert!(project_world_to_screen([0.0, 150.5, 0.0], &cam, 1920.0, 1080.0, 150.0).is_none());
        // Right at 149.9 m is visible.
        assert!(project_world_to_screen([0.0, 149.9, 0.0], &cam, 1920.0, 1080.0, 150.0).is_some());
        // Off screen above top edge (vfov = 90 => at y=10, z=10.5 -> ndc_y = 1.05 > 1.0).
        assert!(project_world_to_screen([0.0, 10.0, 10.5], &cam, 1920.0, 1080.0, 150.0).is_none());
        // Off screen right edge (aspect 16/9 = 1.777, at y=10, x=19.0 -> ndc_x > 1.0).
        assert!(project_world_to_screen([19.0, 10.0, 0.0], &cam, 1920.0, 1080.0, 150.0).is_none());
        // Non-finite inputs rejected safely.
        assert!(project_world_to_screen([f32::NAN, 10.0, 0.0], &cam, 1920.0, 1080.0, 150.0).is_none());
        assert!(project_world_to_screen([0.0, 10.0, 0.0], &cam, 0.0, 1080.0, 150.0).is_none());
    }
}
