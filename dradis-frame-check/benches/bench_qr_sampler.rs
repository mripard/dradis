#![allow(missing_docs)]
#![allow(unused_crate_dependencies)]

use core::hint::black_box;

use criterion::{criterion_group, criterion_main};
pub use dradis_frame_check::Metadata;
use dradis_frame_check::{FrameError, QRCODE_HEIGHT, QRCODE_WIDTH};
use fearless_simd::{Level, dispatch};
use quircs::Code;

// Compile the private kernels here to measure sampling independently.
#[allow(dead_code, unused_imports)]
#[path = "../src/qr.rs"]
mod qr;

const FRAME: &[u8] = include_bytes!("../tests/data/valid-frame-ver-2-0.rgb888.raw");
const STRIDE: usize = 1280 * 3;

/// Compare scalar and SIMD module extraction from the same capture.
///
/// Resolve geometry and SIMD capabilities before timing. Both paths
/// initialize a fresh bitmap per iteration and expose it to `black_box`;
/// neither includes finder validation or payload decoding.
fn bench_sampling(c: &mut criterion::Criterion) {
    let geometry = qr::Geometry::read(FRAME, STRIDE, 3).expect("Valid captured QR geometry");
    let level = Level::new();
    let mut group = c.benchmark_group("qr_sampling");
    group.bench_function("scalar", |b| {
        b.iter(|| {
            let mut code = Code::default();
            qr::sample_scalar(black_box(FRAME), STRIDE, 3, geometry, &mut code);
            black_box(code);
        });
    });
    group.bench_function("simd", |b| {
        b.iter(|| {
            let mut code = Code::default();
            dispatch!(level, simd => qr::sample(simd, black_box(FRAME), STRIDE, 3, geometry, &mut code));
            black_box(code);
        });
    });
    group.finish();
}

criterion_group!(benches, bench_sampling);
criterion_main!(benches);
