//! Hash captured pixels in RGB order with a logically cleared QR area.
//!
//! Feed xxHash64 the same byte stream as an RGB24 frame with its top-left
//! QR rectangle cleared. Replace that rectangle with zero bytes in the
//! hash stream, preserving pixel positions and total length. Read RGB
//! pixels directly through the cleared RGB frame view.

use core::hash::Hasher as _;

use twox_hash::XxHash64;

const ZEROES: [u8; 128 * 3] = [0; 128 * 3];

/// Compute the RGB-order xxHash64 checksum with a cleared QR rectangle.
///
/// `bytes` contains complete, tightly packed RGB24 pixel rows.
/// `width` is nonzero and `width * 3` must fit in `usize`; the caller
/// validates these dimensions before hashing. The frame height is
/// inferred from the buffer length.
///
/// `clear_width` and `clear_height` describe the top-left rectangle in
/// pixels and are clipped to the frame. All three channels outside the
/// rectangle contribute to the checksum in RGB order, with an xxHash64
/// seed of zero.
///
/// [`crate::ClearedFrameView`] supplies the RGB pixels and rectangle.
/// Channel normalization takes place before entering the QR-frame state.
///
/// For each row intersecting the QR rectangle, hash its zeroed prefix
/// followed by its real suffix. Then hash the remaining rows as one
/// contiguous span. Splitting the stream into writes preserves the
/// checksum of the equivalent contiguous RGB frame.
pub(super) fn compute(bytes: &[u8], width: usize, clear_width: usize, clear_height: usize) -> u64 {
    let stride = width * 3;
    let clear_bytes = clear_width.min(width) * 3;
    let clear_rows = clear_height.min(bytes.len() / stride);
    let mut hasher = XxHash64::with_seed(0);
    let (top, rest) = bytes.split_at(clear_rows * stride);
    for row in top.chunks_exact(stride) {
        let mut remaining = clear_bytes;
        while remaining != 0 {
            let count = remaining.min(ZEROES.len());
            hasher.write(&ZEROES[..count]);
            remaining -= count;
        }
        hasher.write(&row[clear_bytes..]);
    }
    hasher.write(rest);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use core::hash::Hasher as _;

    use pix::rgb::Rgb8;
    use twox_hash::XxHash64;

    use super::compute;
    use crate::QRCodeFrame;

    /// Compare streamed hashing against the existing normalized raster.
    ///
    /// Exercise RGB and BGR, varying row widths, and rectangles that
    /// are empty, interior, frame-sized, or clipped at the frame edge.
    /// Empty rectangles use the original RGB bytes as their reference.
    #[test]
    fn matches_cleared_raster_checksum() {
        for width in [1u32, 37, 128, 1025] {
            for height in [1, 129] {
                let bytes: Vec<u8> = (0..width * height * 3)
                    .map(|i| (i * 37 + i / 13).to_le_bytes()[0])
                    .collect();
                for swap in [false, true] {
                    let frame = if swap {
                        QRCodeFrame::from_raw_bytes_with_swapped_channels(width, height, &bytes)
                    } else {
                        QRCodeFrame::<Rgb8>::from_raw_bytes(width, height, &bytes)
                    };
                    for clear_width in [0, 1, 128, width, width + 1] {
                        for clear_height in [0, 1, 128, height, height + 1] {
                            let expected = if clear_width == 0 || clear_height == 0 {
                                let mut hasher = XxHash64::with_seed(0);
                                hasher.write(frame.as_bytes());
                                hasher.finish()
                            } else {
                                let cleared = frame.cleared_frame(clear_width, clear_height);
                                let mut hasher = XxHash64::with_seed(0);
                                hasher.write(cleared.as_bytes());
                                hasher.finish()
                            };
                            assert_eq!(
                                compute(
                                    frame.as_bytes(),
                                    width as usize,
                                    clear_width as usize,
                                    clear_height as usize,
                                ),
                                expected,
                                "{width}x{height}, clear {clear_width}x{clear_height}, swap {swap}"
                            );
                        }
                    }
                }
            }
        }
    }
}
