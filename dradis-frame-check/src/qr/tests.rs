#![allow(clippy::unwrap_used)]

use qrcode::{
    Color, EcLevel, QrCode, Version,
    bits::Bits,
    canvas::{Canvas, MaskPattern},
    render::Renderer,
};

use super::*;

/// Render a module matrix into test pixels using Boomer's size settings.
///
/// Preserve the renderer's dimension rounding and four-module quiet
/// zone, and fill the remainder of the reserved area with black pixels.
/// `channels` selects three- or four-byte pixels; `padding` adds unused
/// bytes between rows. Return the buffer and its row stride.
///
/// Different red and blue values ensure that decoding uses only green.
fn render(colors: &[Color], size: usize, channels: usize, padding: usize) -> (Vec<u8>, usize) {
    let text = Renderer::<char>::new(colors, size, 4)
        .dark_color('#')
        .light_color(' ')
        .min_dimensions(QRCODE_WIDTH, QRCODE_HEIGHT)
        .max_dimensions(QRCODE_WIDTH, QRCODE_HEIGHT)
        .build();
    let stride = WIDTH * channels + padding;
    let mut bytes = vec![0; (HEIGHT - 1) * stride + WIDTH * channels];
    for (y, row) in text.lines().take(HEIGHT).enumerate() {
        for (x, value) in row.bytes().take(WIDTH).enumerate() {
            let offset = y * stride + x * channels;
            bytes[offset] = 37;
            bytes[offset + 1] = if value == b'#' { 0 } else { 255 };
            bytes[offset + 2] = 211;
            if channels == 4 {
                bytes[offset + 3] = 83;
            }
        }
    }
    (bytes, stride)
}

/// Assert identical packed bitmaps from scalar and dispatched sampling.
///
/// Recover geometry from the supplied test buffer and initialize both
/// destination matrices to zero before sampling.
fn compare_samplers(bytes: &[u8], stride: usize, channels: usize) {
    let geometry = Geometry::read(bytes, stride, channels).unwrap();
    let mut scalar = Code::default();
    sample_scalar(bytes, stride, channels, geometry, &mut scalar);
    let mut vector = Code::default();
    dispatch!(Level::new(), simd => sample(simd, bytes, stride, channels, geometry, &mut vector));
    assert_eq!(scalar.cell_bitmap, vector.cell_bitmap);
}

/// Decode every fitting version at each error-correction level.
///
/// Compare samplers for three- and four-byte pixels with both packed and
/// padded rows, covering all rendered module sizes and scalar tails.
#[test]
fn versions_levels_and_pixel_layouts() {
    for version in 1..=25 {
        for level in [EcLevel::L, EcLevel::M, EcLevel::Q, EcLevel::H] {
            let qr = QrCode::with_version(b"1234567", Version::Normal(version), level).unwrap();
            for channels in [3, 4] {
                for padding in [0, 19] {
                    let (bytes, stride) = render(&qr.to_colors(), qr.width(), channels, padding);
                    compare_samplers(&bytes, stride, channels);
                    assert_eq!(decode(&bytes, stride, channels).unwrap(), "1234567");
                }
            }
        }
    }
}

/// Decode all eight masks with byte, numeric, and alphanumeric segments.
///
/// Select each mask explicitly so coverage is independent of the
/// encoder's automatic mask selection.
#[test]
fn masks_and_mixed_segments() {
    let version = Version::Normal(7);
    let level = EcLevel::Q;
    let mut bits = Bits::new(version);
    bits.push_byte_data(b"{\"index\":").unwrap();
    bits.push_numeric_data(b"12345678901234567890").unwrap();
    bits.push_alphanumeric_data(b"ABC").unwrap();
    bits.push_byte_data(b"}").unwrap();
    bits.push_terminator(level).unwrap();
    let (data, ecc) = qrcode::ec::construct_codewords(&bits.into_bytes(), version, level).unwrap();
    for mask in [
        MaskPattern::Checkerboard,
        MaskPattern::HorizontalLines,
        MaskPattern::VerticalLines,
        MaskPattern::DiagonalLines,
        MaskPattern::LargeCheckerboard,
        MaskPattern::Fields,
        MaskPattern::Diamonds,
        MaskPattern::Meadow,
    ] {
        let mut canvas = Canvas::new(version, level);
        canvas.draw_all_functional_patterns();
        canvas.draw_data(&data, &ecc);
        canvas.apply_mask(mask);
        let (bytes, stride) = render(&canvas.into_colors(), 45, 3, 0);
        compare_samplers(&bytes, stride, 3);
        assert_eq!(
            decode(&bytes, stride, 3).unwrap(),
            "{\"index\":12345678901234567890ABC}"
        );
    }
}

/// Decode metadata as decimal field lengths change the encoded payload.
///
/// Exercise index digit boundaries and maximum integer values through
/// the producer's automatic version selection.
#[test]
fn metadata_payload_lengths() {
    for index in [0, 9, 10, 99, 100, 999, usize::MAX] {
        for hash in [0, u64::MAX] {
            let metadata = crate::Metadata {
                version: (2, 0),
                qrcode_width: QRCODE_WIDTH,
                qrcode_height: QRCODE_HEIGHT,
                width: 3840,
                height: 2160,
                hash,
                index,
            };
            let json = serde_json::to_string(&metadata).unwrap();
            let qr = QrCode::new(json.as_bytes()).unwrap();
            let (bytes, stride) = render(&qr.to_colors(), qr.width(), 3, 0);
            assert_eq!(decode(&bytes, stride, 3).unwrap(), json);
        }
    }
}

/// Reject truncated buffers and layouts that cannot describe this area.
///
/// Cover invalid pixel sizes and strides, uniform images, and a version
/// whose rendered quiet zone extends beyond the reserved rectangle.
#[test]
fn malformed_geometry_and_buffers() {
    let qr = QrCode::new(b"frame").unwrap();
    let (bytes, stride) = render(&qr.to_colors(), qr.width(), 3, 0);
    for length in [0, 1, stride, bytes.len() - 1] {
        assert_eq!(
            decode(&bytes[..length], stride, 3),
            Err(FrameError::InvalidFrame)
        );
    }
    for bad_stride in [0, WIDTH * 3 - 1, usize::MAX] {
        assert_eq!(decode(&bytes, bad_stride, 3), Err(FrameError::InvalidFrame));
    }
    for channels in [0, 1, 2, 5, usize::MAX] {
        assert_eq!(
            decode(&bytes, stride, channels),
            Err(FrameError::InvalidFrame)
        );
    }
    for value in [0, 255] {
        assert_eq!(
            decode(&vec![value; bytes.len()], stride, 3),
            Err(FrameError::InvalidFrame)
        );
    }
    let qr = QrCode::with_version(b"frame", Version::Normal(26), EcLevel::M).unwrap();
    let (bytes, stride) = render(&qr.to_colors(), qr.width(), 3, 0);
    assert_eq!(decode(&bytes, stride, 3), Err(FrameError::InvalidFrame));
}

/// Reject a damaged finder and data corruption beyond correction.
///
/// Alter finder and payload modules separately to exercise geometry
/// validation and the QR decoder's error-correction failure path.
#[test]
fn invalid_finder_and_uncorrectable_data() {
    let qr = QrCode::new(b"frame").unwrap();
    let (bytes, stride) = render(&qr.to_colors(), qr.width(), 3, 0);
    let geometry = Geometry::read(&bytes, stride, 3).unwrap();
    let first = geometry.first_sample();
    let mut broken = bytes.clone();
    broken[first * stride + (first + geometry.scale) * 3 + 1] = 255;
    assert_eq!(decode(&broken, stride, 3), Err(FrameError::InvalidFrame));

    let mut broken = bytes;
    for y in 9..geometry.size {
        for x in 9..geometry.size {
            let offset =
                (first + y * geometry.scale) * stride + (first + x * geometry.scale) * 3 + 1;
            broken[offset] = 255;
        }
    }
    assert_eq!(decode(&broken, stride, 3), Err(FrameError::InvalidFrame));
}

/// Recover the payload after flipping one sampled data module.
///
/// The bottom-right module belongs to the codeword stream, so this
/// verifies that direct sampling retains Reed–Solomon correction.
#[test]
fn correctable_data_error() {
    let qr = QrCode::new(b"frame").unwrap();
    let (mut bytes, stride) = render(&qr.to_colors(), qr.width(), 3, 0);
    let geometry = Geometry::read(&bytes, stride, 3).unwrap();
    let last = geometry.first_sample() + (geometry.size - 1) * geometry.scale;
    bytes[last * stride + last * 3 + 1] ^= 255;
    assert_eq!(decode(&bytes, stride, 3).unwrap(), "frame");
}
