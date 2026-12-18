#![allow(missing_docs)]
#![allow(unused_crate_dependencies)]

#[cfg(test)]
mod tests {
    use dradis_frame_check::{
        DecodeCheckArgs, DecodeCheckArgsDump, FrameError, QRCODE_HEIGHT, QRCODE_WIDTH, QRCodeFrame,
        QRCodeFrameView, decode_and_check_frame,
    };
    use pix::{bgr::Bgra8, rgb::Rgb8};

    const RGB: &[u8] = include_bytes!("data/valid-frame-ver-2-0.rgb888.raw");
    const BGR: &[u8] = include_bytes!("data/valid-frame-ver-2-0.bgr888.raw");
    const WIDTH: u32 = 1280;
    const HEIGHT: u32 = 720;

    /// Build validation arguments for the captured RGB or BGR fixture.
    ///
    /// Disable dumping and sequence comparison to isolate decoding and
    /// checksum validation.
    fn args(swap_channels: bool) -> DecodeCheckArgs {
        DecodeCheckArgs {
            sequence: 42,
            previous_frame_idx: None,
            width: WIDTH,
            height: HEIGHT,
            swap_channels,
            dump: DecodeCheckArgsDump::Never,
        }
    }

    /// Follow the QR-to-cleared transition with borrowed RGB pixels.
    ///
    /// Compare metadata and logical clearing against the owned frame
    /// API, including a borrowed view of an already-cleared raster.
    #[test]
    fn borrowed_and_owned_states_agree() {
        let owned = QRCodeFrame::<Rgb8>::from_raw_bytes(WIDTH, HEIGHT, RGB);
        let view =
            QRCodeFrameView::<Rgb8>::from_raw_bytes(WIDTH, HEIGHT, RGB).expect("Valid RGB capture");
        let metadata = view.metadata().expect("Valid QR metadata");
        assert_eq!(
            owned.metadata().expect("Valid owned QR metadata"),
            metadata,
            "Owned and borrowed QR frames expose the same metadata"
        );
        let cleared = owned.cleared_frame_with_metadata(&metadata);
        assert_eq!(
            view.cleared_frame_with_metadata(&metadata)
                .compute_checksum(),
            cleared.compute_checksum(),
            "Logical clearing matches physical clearing"
        );
        assert_eq!(
            cleared.as_view().compute_checksum(),
            metadata.hash,
            "An owned cleared frame retains its state when borrowed"
        );
    }

    /// Normalize BGR bytes before exposing RGB frame operations.
    ///
    /// Use explicit pixel values to check channel order independently of
    /// the decoder and the checksum implementation.
    #[test]
    fn bgr_import_produces_rgb_pixels() {
        let bytes = [1, 2, 3, 4, 5, 6];
        let frame = QRCodeFrame::try_from_raw_bytes_with_swapped_channels(2, 1, &bytes)
            .expect("Valid BGR pixels");
        assert_eq!(
            frame.as_bytes(),
            &[3, 2, 1, 6, 5, 4],
            "The owned frame contains RGB-ordered pixels"
        );
        assert_eq!(
            QRCodeFrame::try_from_raw_bytes_with_swapped_channels(2, 1, &bytes[..5]).err(),
            Some(FrameError::InvalidFrame),
            "Validate the BGR buffer before conversion"
        );
    }

    /// Reject inconsistent dimensions at the borrowed-frame constructor.
    #[test]
    fn borrowed_constructor_validates_layout() {
        assert_eq!(
            QRCodeFrameView::<Rgb8>::from_raw_bytes(WIDTH, HEIGHT, &RGB[..RGB.len() - 1]).err(),
            Some(FrameError::InvalidFrame),
            "A typed borrowed frame requires complete pixel storage"
        );
    }

    /// Validate frames with altered red and blue bytes in the QR area.
    ///
    /// Green-only decoding and zero substitution during hashing must
    /// preserve the original metadata result for both pixel orders.
    #[test]
    fn ignores_red_and_blue_in_qr_area() {
        for (original, swap) in [(RGB, false), (BGR, true)] {
            let expected = decode_and_check_frame(original, args(swap)).expect("Valid capture");
            let mut bytes = original.to_vec();
            for y in 0..QRCODE_HEIGHT as usize {
                for x in 0..QRCODE_WIDTH as usize {
                    let offset = (y * WIDTH as usize + x) * 3;
                    bytes[offset] = 37;
                    bytes[offset + 2] = 211;
                }
            }
            assert_eq!(
                decode_and_check_frame(&bytes, args(swap)),
                Ok(expected),
                "Only green contributes to QR decoding; the entire QR area is excluded from hashing"
            );
        }
    }

    /// Preserve RGB pixel values while borrowing and logically clearing.
    #[test]
    fn rgb_pixel_access_borrows_storage() {
        let bytes = [1, 2, 3, 4, 5, 6];
        let frame =
            QRCodeFrameView::<Rgb8>::from_raw_bytes(2, 1, &bytes).expect("Valid RGB pixels");
        assert!(
            core::ptr::eq(frame.as_bytes().as_ptr(), bytes.as_ptr()),
            "The view borrows the original pixel buffer"
        );
        assert_eq!(
            (frame.width(), frame.height()),
            (2, 1),
            "Preserve dimensions"
        );
        assert_eq!(
            frame.pixel(1, 0),
            Rgb8::new(4, 5, 6),
            "Read RGB channel order"
        );
        let cleared = frame.cleared_frame(1, 1);
        assert_eq!(
            cleared.pixel(0, 0),
            Rgb8::new(0, 0, 0),
            "Clear the first pixel"
        );
        assert_eq!(
            cleared.pixel(1, 0),
            frame.pixel(1, 0),
            "Preserve other pixels"
        );
        assert_eq!(
            frame.pixel(0, 0),
            Rgb8::new(1, 2, 3),
            "Keep the input intact"
        );
    }

    /// Preserve BGRA channels and use opaque black when logically clearing.
    #[test]
    fn bgra_pixel_access_preserves_alpha() {
        let bytes = [1, 2, 3, 4, 5, 6, 7, 8];
        let frame =
            QRCodeFrameView::<Bgra8>::from_raw_bytes(2, 1, &bytes).expect("Valid BGRA pixels");
        let owned = QRCodeFrame::<Bgra8>::from_raw_bytes(2, 1, &bytes).cleared_frame(1, 1);
        let cleared = frame.cleared_frame(1, 1);
        assert_eq!(
            frame.pixel(1, 0),
            Bgra8::new(5, 6, 7, 8),
            "Read all channels"
        );
        assert_eq!(
            cleared.pixel(0, 0),
            owned.pixel(0, 0),
            "Match physical clearing"
        );
        assert_eq!(
            cleared.pixel(1, 0),
            owned.pixel(1, 0),
            "Preserve alpha outside the rectangle"
        );
    }

    /// Reject a changed pixel outside the QR area in either pixel order.
    ///
    /// This exercises full-colour integrity checking after successful
    /// QR extraction.
    #[test]
    fn detects_corruption_outside_qr_area() {
        for (original, swap) in [(RGB, false), (BGR, true)] {
            let mut bytes = original.to_vec();
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
            assert_eq!(
                decode_and_check_frame(&bytes, args(swap)),
                Err(FrameError::IntegrityFailure),
                "Hash every pixel outside the cleared QR area"
            );
        }
    }

    /// Reject invalid dimensions before sampling or checksum traversal.
    ///
    /// Cover truncated captures, frames smaller than the QR area, and
    /// dimensions whose required byte count overflows.
    #[test]
    fn rejects_inconsistent_buffer_dimensions() {
        for length in [0, 1, RGB.len() - 1] {
            assert_eq!(
                decode_and_check_frame(&RGB[..length], args(false)),
                Err(FrameError::InvalidFrame),
                "Reject a truncated capture"
            );
        }
        for (width, height) in [(0, 0), (127, 128), (128, 127), (u32::MAX, u32::MAX)] {
            let mut args = args(false);
            args.width = width;
            args.height = height;
            assert_eq!(
                decode_and_check_frame(&[], args),
                Err(FrameError::InvalidFrame),
                "Reject invalid or overflowing dimensions"
            );
        }
    }
}
