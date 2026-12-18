//! Sample the pixel-aligned QR code emitted by Boomer.
//!
//! Boomer renders integer-sized modules with a four-module quiet zone at
//! the top left of a black QR area. The renderer can choose a different
//! version for each payload. Recover that geometry from the quiet zone,
//! then read only the green channel at module centres.
//!
//! [`Geometry::read`] derives the module size and count from two short
//! scans. [`sample`] packs the sampled modules into a [`Code`] bitmap.
//! [`check_finders`] validates the three finder patterns before
//! [`decode`] delegates format parsing, unmasking, error correction, and
//! payload extraction to `quircs`.
//!
//! A dark module has a green value below 128. RGB24, BGR24, and BGRA32
//! place green at byte offset one, so sampling needs no colour conversion.
//! Only rows through module centres are read during bitmap extraction.

use core::array;

use fearless_simd::{Level, dispatch, prelude::*, u8x16};
use fearless_simd_macros::simd;
use quircs::Code;

use crate::{FrameError, QRCODE_HEIGHT, QRCODE_WIDTH};

const WIDTH: usize = QRCODE_WIDTH as usize;
const HEIGHT: usize = QRCODE_HEIGHT as usize;
const QUIET: usize = 4;

#[cfg(test)]
#[path = "qr/tests.rs"]
mod tests;

/// Module geometry relative to the top-left corner of the reserved area.
///
/// The symbol starts at `(4 * scale, 4 * scale)` after its quiet zone.
/// Construct the geometry with [`Self::read`] before sampling a buffer.
#[derive(Clone, Copy, Debug)]
pub(super) struct Geometry {
    /// Number of modules per side, excluding the quiet zone.
    size: usize,
    /// Width and height of a module, in pixels.
    scale: usize,
}

impl Geometry {
    /// Recover the module geometry from Boomer's rendered quiet zone.
    ///
    /// `bytes` starts at the frame origin, `stride` is the row pitch in
    /// bytes, and `channels` is the number of bytes per pixel (three or
    /// four). Row padding is allowed. The buffer must cover the reserved
    /// QR area, including its last row.
    ///
    /// The first dark diagonal pixel has coordinate `4 * scale`. The
    /// first dark pixel in row zero marks the end of the rendered white
    /// quiet zone and the start of black padding. Divide that extent by
    /// `scale` and subtract eight quiet-zone modules to obtain `size`.
    /// A normal QR symbol has `size = 17 + 4 * version`.
    ///
    /// # Errors
    ///
    /// Return [`FrameError::InvalidFrame`] for an unsupported pixel size,
    /// insufficient buffer coverage, or incompatible geometry. Finder
    /// patterns are checked separately after sampling.
    pub(super) fn read(bytes: &[u8], stride: usize, channels: usize) -> Result<Self, FrameError> {
        if !matches!(channels, 3 | 4)
            || stride < WIDTH * channels
            || bytes.len()
                < stride
                    .saturating_mul(HEIGHT - 1)
                    .saturating_add(WIDTH * channels)
        {
            return Err(FrameError::InvalidFrame);
        }

        // The first dark diagonal pixel is the top-left finder corner.
        // At most four pixels per module fit in the reserved QR area.
        let origin = (0..=QUIET * (WIDTH / (21 + 2 * QUIET)))
            .find(|&p| bytes[p * stride + p * channels + 1] < 128)
            .ok_or(FrameError::InvalidFrame)?;
        if origin == 0 || !origin.is_multiple_of(QUIET) {
            return Err(FrameError::InvalidFrame);
        }
        let scale = origin / QUIET;

        // The first row is the white quiet zone followed by black padding.
        let extent = (0..WIDTH)
            .find(|&x| bytes[x * channels + 1] < 128)
            .unwrap_or(WIDTH);
        if !extent.is_multiple_of(scale) || extent / scale < 21 + 2 * QUIET {
            return Err(FrameError::InvalidFrame);
        }
        let size = extent / scale - 2 * QUIET;
        if !(size - 17).is_multiple_of(4) || extent > HEIGHT {
            return Err(FrameError::InvalidFrame);
        }

        Ok(Self { size, scale })
    }

    /// Return the pixel coordinate of the first module-centre sample.
    ///
    /// Both axes use this coordinate. Integer division selects the pixel
    /// at offset `scale / 2` within a module, including even-sized modules.
    fn first_sample(self) -> usize {
        QUIET * self.scale + self.scale / 2
    }
}

/// Decode a UTF-8 QR payload directly from borrowed frame bytes.
///
/// The input layout follows [`Geometry::read`]. Recover geometry on each
/// call, select the available SIMD level, and fill a zeroed stack bitmap.
/// After finder validation, `quircs` decodes the matrix without invoking
/// its image detector. Converting its payload vector into a string reuses
/// that vector's allocation.
///
/// # Errors
///
/// Return [`FrameError::InvalidFrame`] if geometry, finder patterns, QR
/// decoding, or UTF-8 validation fails.
pub(super) fn decode(bytes: &[u8], stride: usize, channels: usize) -> Result<String, FrameError> {
    let geometry = Geometry::read(bytes, stride, channels)?;
    let mut code = Code {
        size: i32::try_from(geometry.size).map_err(|_error| FrameError::InvalidFrame)?,
        ..Code::default()
    };
    dispatch!(Level::new(), simd => sample(simd, bytes, stride, channels, geometry, &mut code));
    check_finders(&code, geometry)?;
    let data = code.decode().map_err(|_error| FrameError::InvalidFrame)?;
    String::from_utf8(data.payload).map_err(|_error| FrameError::InvalidFrame)
}

/// Validate the three 7-by-7 finder patterns in the sampled bitmap.
///
/// `code` must contain the row-major bitmap described by `geometry`.
/// Each finder has a dark border and dark 3-by-3 centre separated by a
/// light ring. Check the top-left, top-right, and bottom-left corners to
/// reject a wrongly sampled grid before invoking the payload decoder.
///
/// # Errors
///
/// Return [`FrameError::InvalidFrame`] if any finder module differs from
/// the expected pattern. This check requires intact finder patterns.
fn check_finders(code: &Code, geometry: Geometry) -> Result<(), FrameError> {
    let size = geometry.size;
    for (left, top) in [(0, 0), (size - 7, 0), (0, size - 7)] {
        for y in 0..7 {
            for x in 0..7 {
                let expected = x == 0
                    || x == 6
                    || y == 0
                    || y == 6
                    || ((2..=4).contains(&x) && (2..=4).contains(&y));
                let bit = (top + y) * size + left + x;
                let dark = code.cell_bitmap[bit / 8] & (1 << (bit % 8)) != 0;
                if dark != expected {
                    return Err(FrameError::InvalidFrame);
                }
            }
        }
    }
    Ok(())
}

/// Select a sampler for the horizontal distance between green samples.
///
/// `geometry` must come from [`Geometry::read`] for this buffer, stride,
/// and pixel size. The destination bitmap must be zeroed because samples
/// are combined with bitwise OR; this function does not set `code.size`.
///
/// One- and two-pixel modules use SIMD kernels specialized for byte steps
/// of three, four, six, or eight. Larger modules use sparse scalar loads
/// to avoid loading wide spans of intervening pixels.
#[simd]
pub(super) fn sample<S: Simd>(
    simd: S,
    bytes: &[u8],
    stride: usize,
    channels: usize,
    geometry: Geometry,
    code: &mut Code,
) {
    // Sparse loads become preferable as the distance between samples grows.
    match channels * geometry.scale {
        3 => sample_simd::<_, 3, 2>(simd, bytes, stride, channels, geometry, code),
        4 => sample_simd::<_, 4, 2>(simd, bytes, stride, channels, geometry, code),
        6 => sample_simd::<_, 6, 3>(simd, bytes, stride, channels, geometry, code),
        8 => sample_simd::<_, 8, 4>(simd, bytes, stride, channels, geometry, code),
        _ => sample_scalar(bytes, stride, channels, geometry, code),
    }
}

/// Extract eight module bits at a time with byte-selection shuffles.
///
/// The input and zeroed-output requirements match [`sample`]. `STEP`
/// must equal `channels * geometry.scale`. `LOADS` must cover the last
/// green sample: `LOADS * 16 >= 7 * STEP + 1`.
///
/// Build one shuffle per 16-byte load. Each shuffle places its green
/// samples in lanes zero through seven and zeros all other lanes. OR
/// the vectors together, compare against 128, and keep the low eight
/// mask bits. Shift those bits into the row-major bitmap, which can
/// require two destination bytes because rows are not byte-aligned.
///
/// Bound vector loads by the reserved row width. Sample incomplete
/// groups, and groups whose loads would exceed that bound, scalarly.
#[simd]
fn sample_simd<S: Simd, const STEP: usize, const LOADS: usize>(
    simd: S,
    bytes: &[u8],
    stride: usize,
    channels: usize,
    geometry: Geometry,
    code: &mut Code,
) {
    // Each shuffle contributes some of eight green samples. Out-of-range
    // indices produce zero, so OR combines the contributions.
    let shuffles: [_; LOADS] = array::from_fn(|block| {
        u8x16::from_fn(simd, |lane| {
            if lane < 8 && lane * STEP / 16 == block {
                u8::try_from(lane * STEP % 16).expect("Shuffle index is below 16")
            } else {
                128
            }
        })
    });
    let first = geometry.first_sample();
    for y in 0..geometry.size {
        let start = (first + y * geometry.scale) * stride;
        let row = &bytes[start..start + WIDTH * channels];
        let mut x = 0;
        while x + 8 <= geometry.size {
            let offset = first * channels + 1 + x * STEP;
            if offset + LOADS * 16 > row.len() {
                break;
            }
            let mut green = u8x16::splat(simd, 0);
            for (block, indices) in shuffles.iter().enumerate() {
                let offset = offset + block * 16;
                green |= u8x16::from_slice(simd, &row[offset..offset + 16])
                    .swizzle_dyn_precise(*indices);
            }
            let bits = green.simd_lt(128).to_bitmask().to_le_bytes()[0];
            let bit = y * geometry.size + x;
            let packed = u16::from(bits) << (bit % 8);
            let [low, high] = packed.to_le_bytes();
            code.cell_bitmap[bit / 8] |= low;
            code.cell_bitmap[bit / 8 + 1] |= high;
            x += 8;
        }
        for x in x..geometry.size {
            let dark = row[first * channels + 1 + x * STEP] < 128;
            let bit = y * geometry.size + x;
            code.cell_bitmap[bit / 8] |= u8::from(dark) << (bit % 8);
        }
    }
}

/// Extract module-centre samples individually into the packed bitmap.
///
/// The input and zeroed-output requirements match [`sample`]. For module
/// `(x, y)`, read green at pixel `(first + x * scale, first + y * scale)`.
/// Store darkness in bit `y * size + x`, least-significant bit first in
/// each byte. This implementation is also the SIMD correctness reference.
pub(super) fn sample_scalar(
    bytes: &[u8],
    stride: usize,
    channels: usize,
    geometry: Geometry,
    code: &mut Code,
) {
    let first = geometry.first_sample();
    for y in 0..geometry.size {
        let start = (first + y * geometry.scale) * stride;
        let row = &bytes[start..start + WIDTH * channels];
        for x in 0..geometry.size {
            let offset = (first + x * geometry.scale) * channels + 1;
            let bit = y * geometry.size + x;
            code.cell_bitmap[bit / 8] |= u8::from(row[offset] < 128) << (bit % 8);
        }
    }
}
