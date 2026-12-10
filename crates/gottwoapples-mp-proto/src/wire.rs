// SPDX-License-Identifier: GPL-3.0-or-later
//! Internal little-endian wire reader/writer and compact quantization helpers.

use crate::{DecodeError, EncodeError, MAX_COORD, MAX_PACKET_SIZE, MAX_SPEED};

/// Signed 24-bit integer range (`-8_388_608 ..= 8_388_607`).
const I24_MIN: i32 = -(1 << 23);
const I24_MAX: i32 = (1 << 23) - 1;

/// Position quantization scale for compact traffic entities: 64 ticks/metre (`1/64 m = 0.015625 m`).
/// Range with signed 24-bit integers is `±131_071.98 m` (> [`MAX_COORD`]), worst-case error `<= 0.0078125 m`.
pub const POS_I24_SCALE: f32 = 64.0;

/// Velocity quantization scale for compact traffic entities: 100 ticks/(m/s) (cm/s).
/// Range with `i16` is `±327.67 m/s`, worst-case error `<= 0.005 m/s`.
pub const VEL_I16_SCALE: f32 = 100.0;

/// Maximum magnitude of the three non-largest unit quaternion components (`1 / sqrt(2)`).
const QUAT_MAX_COMP: f32 = core::f32::consts::FRAC_1_SQRT_2;
/// 15-bit unsigned range (`0..=32767`) for smallest-three quaternion encoding.
const QUAT_15_MAX: u32 = (1 << 15) - 1;

/// Returns `true` if every component of `v` is finite and strictly within `(-max, max)`.
#[inline]
pub(crate) fn finite3(v: &[f32; 3], max: f32) -> bool {
    v.iter().all(|x| x.is_finite() && x.abs() <= max)
}

/// Validates a world position (`±MAX_COORD` on each axis).
#[inline]
pub(crate) fn valid_pos(v: &[f32; 3]) -> bool {
    finite3(v, MAX_COORD)
}

/// Validates a linear velocity (`±MAX_SPEED` on each axis).
#[inline]
pub(crate) fn valid_vel(v: &[f32; 3]) -> bool {
    finite3(v, MAX_SPEED)
}

/// Validates a finite quaternion with norm near 1 and returns its normalized form.
#[inline]
pub(crate) fn validate_and_normalize_quat(q: [f32; 4]) -> Option<[f32; 4]> {
    if !q.iter().all(|v| v.is_finite()) {
        return None;
    }
    let len_sq: f32 = q.iter().map(|v| v * v).sum();
    let len = len_sq.sqrt();
    if !len.is_finite() || !(0.5..=1.5).contains(&len) {
        return None;
    }
    if (len - 1.0).abs() > 1e-4 {
        Some(q.map(|v| v / len))
    } else {
        Some(q)
    }
}

/// Little-endian wire writer with strict `MAX_PACKET_SIZE` enforcement.
pub(crate) struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub(crate) fn with_capacity(cap: usize) -> Self {
        Self { buf: Vec::with_capacity(cap.min(MAX_PACKET_SIZE)) }
    }

    pub(crate) fn into_bytes(self) -> Result<Vec<u8>, EncodeError> {
        if self.buf.len() > MAX_PACKET_SIZE {
            return Err(EncodeError::Oversize { len: self.buf.len(), max: MAX_PACKET_SIZE });
        }
        Ok(self.buf)
    }

    pub(crate) fn u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }

    pub(crate) fn i8(&mut self, v: i8) -> &mut Self {
        self.buf.push(v as u8);
        self
    }

    pub(crate) fn u16(&mut self, v: u16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub(crate) fn i16(&mut self, v: i16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub(crate) fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub(crate) fn i32(&mut self, v: i32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub(crate) fn u64(&mut self, v: u64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub(crate) fn f32(&mut self, v: f32) -> Result<&mut Self, EncodeError> {
        if !v.is_finite() {
            return Err(EncodeError::NonFiniteFloat);
        }
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(self)
    }

    pub(crate) fn f32s(&mut self, v: &[f32; 3]) -> Result<&mut Self, EncodeError> {
        for &x in v {
            self.f32(x)?;
        }
        Ok(self)
    }

    pub(crate) fn quat(&mut self, q: &[f32; 4]) -> Result<&mut Self, EncodeError> {
        let q = validate_and_normalize_quat(*q).ok_or(EncodeError::InvalidValue("quaternion not near unit length"))?;
        for x in q {
            self.f32(x)?;
        }
        Ok(self)
    }

    pub(crate) fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(b);
        self
    }

    /// Writes a `u8`-prefixed UTF-8 string, rejecting strings longer than `max_bytes` (must be `<= 255`).
    pub(crate) fn str_u8(&mut self, s: &str, max_bytes: usize) -> Result<&mut Self, EncodeError> {
        debug_assert!(max_bytes <= 255);
        if s.len() > max_bytes {
            return Err(EncodeError::StringTooLong { len: s.len(), max: max_bytes });
        }
        self.u8(s.len() as u8).bytes(s.as_bytes());
        Ok(self)
    }

    /// Writes a signed 24-bit little-endian integer.
    pub(crate) fn i24(&mut self, v: i32) -> &mut Self {
        let clamped = v.clamp(I24_MIN, I24_MAX);
        let b = clamped.to_le_bytes();
        self.buf.extend_from_slice(&b[..3]);
        self
    }
}

/// Little-endian wire reader with strict bounds and validity checks.
pub(crate) struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(buf: &'a [u8], pos: usize) -> Self {
        Self { buf, pos }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    pub(crate) fn take<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let end = self.pos.checked_add(N).ok_or(DecodeError::Truncated)?;
        let slice = self.buf.get(self.pos..end).ok_or(DecodeError::Truncated)?;
        self.pos = end;
        slice.try_into().map_err(|_| DecodeError::Truncated)
    }

    pub(crate) fn slice(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let end = self.pos.checked_add(n).ok_or(DecodeError::Truncated)?;
        let slice = self.buf.get(self.pos..end).ok_or(DecodeError::Truncated)?;
        self.pos = end;
        Ok(slice)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take::<1>()?[0])
    }

    pub(crate) fn i8(&mut self) -> Result<i8, DecodeError> {
        Ok(self.u8()? as i8)
    }

    pub(crate) fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(self.take()?))
    }

    pub(crate) fn i16(&mut self) -> Result<i16, DecodeError> {
        Ok(i16::from_le_bytes(self.take()?))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.take()?))
    }

    pub(crate) fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(i32::from_le_bytes(self.take()?))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.take()?))
    }

    pub(crate) fn f32(&mut self) -> Result<f32, DecodeError> {
        let v = f32::from_le_bytes(self.take()?);
        if !v.is_finite() {
            return Err(DecodeError::Malformed("non-finite float"));
        }
        Ok(v)
    }

    pub(crate) fn f32s(&mut self) -> Result<[f32; 3], DecodeError> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }

    pub(crate) fn pos(&mut self) -> Result<[f32; 3], DecodeError> {
        let p = self.f32s()?;
        if !valid_pos(&p) {
            return Err(DecodeError::Malformed("position out of bounds"));
        }
        Ok(p)
    }

    pub(crate) fn vel(&mut self) -> Result<[f32; 3], DecodeError> {
        let v = self.f32s()?;
        if !valid_vel(&v) {
            return Err(DecodeError::Malformed("velocity out of bounds"));
        }
        Ok(v)
    }

    pub(crate) fn quat(&mut self) -> Result<[f32; 4], DecodeError> {
        let q = [self.f32()?, self.f32()?, self.f32()?, self.f32()?];
        validate_and_normalize_quat(q).ok_or(DecodeError::Malformed("invalid quaternion"))
    }

    pub(crate) fn str_u8(&mut self, max_bytes: usize) -> Result<String, DecodeError> {
        let n = usize::from(self.u8()?);
        if n > max_bytes {
            return Err(DecodeError::Malformed("string exceeds field limit"));
        }
        let bytes = self.slice(n)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| DecodeError::Malformed("invalid UTF-8 string"))
    }

    pub(crate) fn i24(&mut self) -> Result<i32, DecodeError> {
        let b = self.take::<3>()?;
        // Sign-extend bit 23 into bits 24..31.
        let sign = if b[2] & 0x80 != 0 { 0xFF } else { 0x00 };
        Ok(i32::from_le_bytes([b[0], b[1], b[2], sign]))
    }

    pub(crate) fn finish(self) -> Result<(), DecodeError> {
        if self.remaining() != 0 {
            return Err(DecodeError::Malformed("unexpected trailing bytes"));
        }
        Ok(())
    }
}

/// Quantizes a world position `[x, y, z]` into three signed 24-bit integers at `1/64 m` resolution.
pub fn quantize_pos_i24(pos: [f32; 3]) -> [i32; 3] {
    pos.map(|v| {
        if v.is_finite() {
            (v.clamp(-MAX_COORD, MAX_COORD) * POS_I24_SCALE).round() as i32
        } else {
            0
        }
    })
}

/// Dequantizes three signed 24-bit integers back into a world position in metres.
pub fn dequantize_pos_i24(q: [i32; 3]) -> [f32; 3] {
    q.map(|v| v as f32 / POS_I24_SCALE)
}

/// Quantizes a velocity component into `i16` at `0.01 m/s` (cm/s) resolution (`±327.67 m/s`).
pub fn quantize_vel_i16(v: f32) -> i16 {
    if v.is_finite() {
        (v * VEL_I16_SCALE).round().clamp(-32767.0, 32767.0) as i16
    } else {
        0
    }
}

/// Dequantizes an `i16` cm/s velocity component back into `m/s`.
pub fn dequantize_vel_i16(q: i16) -> f32 {
    f32::from(q) / VEL_I16_SCALE
}

/// Quantizes a heading in degrees (any finite angle) into `u16` (`360 / 65536` deg resolution).
pub fn quantize_heading_u16(deg: f32) -> u16 {
    if !deg.is_finite() {
        return 0;
    }
    let norm = deg.rem_euclid(360.0);
    let ticks = (norm / 360.0 * 65536.0).round() as u32;
    (ticks & 0xFFFF) as u16
}

/// Dequantizes a `u16` heading back into degrees in `[0.0, 360.0)`.
pub fn dequantize_heading_u16(q: u16) -> f32 {
    f32::from(q) * (360.0 / 65536.0)
}

/// Quantizes a signed unit value (`-1.0..=1.0`, e.g. steering) into `i8` (`-127..=127`).
pub fn quantize_unit_i8(v: f32) -> i8 {
    if v.is_finite() {
        (v.clamp(-1.0, 1.0) * 127.0).round() as i8
    } else {
        0
    }
}

/// Dequantizes an `i8` back into `-1.0..=1.0`.
pub fn dequantize_unit_i8(q: i8) -> f32 {
    (f32::from(q) / 127.0).clamp(-1.0, 1.0)
}

/// Quantizes a normalized health fraction (`0.0..=1.0`) into `u8` (`0..=255`).
pub fn quantize_health_u8(h: f32) -> u8 {
    if h.is_finite() {
        (h.clamp(0.0, 1.0) * 255.0).round() as u8
    } else {
        0
    }
}

/// Dequantizes a `u8` health value back into `0.0..=1.0`.
pub fn dequantize_health_u8(q: u8) -> f32 {
    f32::from(q) / 255.0
}

/// Encodes a unit quaternion `(x, y, z, w)` into 6 bytes using smallest-three 15-bit quantization.
///
/// Layout inside the 48-bit little-endian value:
/// - bits `0..2`: index of the dropped largest-magnitude component (`0..=3`)
/// - bits `2..17`, `17..32`, `32..47`: the remaining three components mapped from
///   `[-1/sqrt(2), +1/sqrt(2)]` to `0..=32767`
/// - bit `47`: 0 (reserved)
///
/// Worst-case angular reconstruction error is under `0.009` degrees (exact analytical bound:
/// `4 * sqrt(3) * (1/sqrt(2)) / 32767 rad ≈ 0.0086°` at the `(±0.5, ±0.5, ±0.5, ±0.5)` corner).
pub fn quantize_quat_48(q: [f32; 4]) -> [u8; 6] {
    let q = validate_and_normalize_quat(q).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let mut largest_idx = 0usize;
    let mut largest_abs = q[0].abs();
    for (i, &c) in q.iter().enumerate().skip(1) {
        if c.abs() > largest_abs {
            largest_abs = c.abs();
            largest_idx = i;
        }
    }
    let sign = if q[largest_idx] < 0.0 { -1.0 } else { 1.0 };
    let mut packed: u64 = largest_idx as u64;
    let mut shift = 2u32;
    for (i, &c) in q.iter().enumerate() {
        if i == largest_idx {
            continue;
        }
        let v = (c * sign).clamp(-QUAT_MAX_COMP, QUAT_MAX_COMP);
        let norm = (v + QUAT_MAX_COMP) / (2.0 * QUAT_MAX_COMP);
        let q15 = (norm * QUAT_15_MAX as f32).round().clamp(0.0, QUAT_15_MAX as f32) as u64;
        packed |= q15 << shift;
        shift += 15;
    }
    let b = packed.to_le_bytes();
    [b[0], b[1], b[2], b[3], b[4], b[5]]
}

/// Decodes a 6-byte smallest-three quantized quaternion back into a unit quaternion `(x, y, z, w)`.
pub fn dequantize_quat_48(bytes: [u8; 6]) -> [f32; 4] {
    let packed = u64::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], 0, 0]);
    let largest_idx = (packed & 0b11) as usize;
    let mask = u64::from(QUAT_15_MAX);
    let mut q = [0.0f32; 4];
    let mut sum_sq = 0.0f32;
    let mut shift = 2u32;
    for (i, slot) in q.iter_mut().enumerate() {
        if i == largest_idx {
            continue;
        }
        let q15 = ((packed >> shift) & mask) as f32;
        shift += 15;
        let v = (q15 / QUAT_15_MAX as f32) * (2.0 * QUAT_MAX_COMP) - QUAT_MAX_COMP;
        *slot = v;
        sum_sq += v * v;
    }
    q[largest_idx] = (1.0 - sum_sq).max(0.0).sqrt();
    let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if len > 0.0 { q.map(|v| v / len) } else { [0.0, 0.0, 0.0, 1.0] }
}
