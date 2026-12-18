#![allow(missing_docs)]
#![allow(unused_crate_dependencies)]

use core::hint::black_box;

use criterion::{criterion_group, criterion_main};
use dradis_frame_check::{
    DecodeCheckArgs, DecodeCheckArgsDump, Metadata, QRCODE_HEIGHT, QRCODE_WIDTH, QRCodeFrame,
    decode_and_check_frame,
};
use pix::rgb::Rgb8;

const FRAME_WIDTH: u32 = 1280;
const FRAME_HEIGHT: u32 = 720;
const VALID_XXHASH2_FRAME: &[u8] = include_bytes!("../tests/data/valid-frame-ver-2-0.rgb888.raw");
const SWAPPED_XXHASH2_FRAME: &[u8] = include_bytes!("../tests/data/valid-frame-ver-2-0.bgr888.raw");

/// Measure QR payload decoding for the captured RGB and BGR fixtures.
///
/// Import the frame as RGB and verify a nonempty payload before timing.
/// Iterations include QR extraction and decoding, but exclude frame
/// import, JSON parsing, and checksum validation.
fn bench_qrcode_content(c: &mut criterion::Criterion) {
    let mut group = c.benchmark_group("qrcode_content");
    for (name, bytes, swap) in [
        ("rgb", VALID_XXHASH2_FRAME, false),
        ("bgr", SWAPPED_XXHASH2_FRAME, true),
    ] {
        let frame = if swap {
            QRCodeFrame::from_raw_bytes_with_swapped_channels(FRAME_WIDTH, FRAME_HEIGHT, bytes)
        } else {
            QRCodeFrame::<Rgb8>::from_raw_bytes(FRAME_WIDTH, FRAME_HEIGHT, bytes)
        };
        let expected = frame.qrcode_content().expect("Valid captured QR code");
        assert_ne!(expected, "", "The captured QR code contains metadata");
        group.bench_function(name, |b| {
            b.iter(|| {
                black_box(&frame)
                    .qrcode_content()
                    .expect("Valid captured QR code")
            });
        });
    }
    group.finish();
}

/// Measure complete validation and check the returned metadata.
///
/// Include metadata parsing and full-frame hashing. Disable dumping and
/// sequence comparison; the BGR case includes RGB normalization at import.
fn bench_frame_detect(c: &mut criterion::Criterion) {
    let mut group = c.benchmark_group("decode_and_check_frame");
    group.sampling_mode(criterion::SamplingMode::Flat);
    group.bench_function("xxhash2/valid", |b| {
        b.iter(|| {
            let data = decode_and_check_frame(
                VALID_XXHASH2_FRAME,
                DecodeCheckArgs {
                    sequence: 42,
                    previous_frame_idx: None,
                    width: FRAME_WIDTH,
                    height: FRAME_HEIGHT,
                    swap_channels: false,
                    dump: DecodeCheckArgsDump::Never,
                },
            )
            .unwrap();
            assert_eq!(
                data,
                Metadata {
                    version: (2, 0),
                    qrcode_width: QRCODE_WIDTH,
                    qrcode_height: QRCODE_HEIGHT,
                    width: FRAME_WIDTH,
                    height: FRAME_HEIGHT,
                    hash: 0xcddbc559fb8264e6,
                    index: 6
                }
            )
        });
    });
    group.bench_function("xxhash2/swapped", |b| {
        b.iter(|| {
            let data = decode_and_check_frame(
                SWAPPED_XXHASH2_FRAME,
                DecodeCheckArgs {
                    sequence: 42,
                    previous_frame_idx: None,
                    width: FRAME_WIDTH,
                    height: FRAME_HEIGHT,
                    swap_channels: true,
                    dump: DecodeCheckArgsDump::Never,
                },
            )
            .unwrap();
            assert_eq!(
                data,
                Metadata {
                    version: (2, 0),
                    qrcode_width: QRCODE_WIDTH,
                    qrcode_height: QRCODE_HEIGHT,
                    width: FRAME_WIDTH,
                    height: FRAME_HEIGHT,
                    hash: 0xcddbc559fb8264e6,
                    index: 39
                }
            )
        });
    });
    group.finish();
}

criterion_group!(benches, bench_qrcode_content, bench_frame_detect);
criterion_main!(benches);
