# Captured-frame decoding

`decode_and_check_frame()` operates through typed frame methods. RGB24
input becomes a borrowed QR frame. BGR24 input becomes an owned
RGB frame before QR extraction. Both paths transition to a logically
cleared RGB view for hashing. Frame dumps take an owned copy for the
background worker.

## Frame states and ownership

The owned types retain their roles:

- `QRCodeFrame<P>` provides QR extraction and metadata parsing.
- `ClearedFrame<P>` represents the frame after clearing its QR area.
- Only `ClearedFrame<Rgb8>` provides the integrity checksum.

`QRCodeFrameView<'a, P>` and `ClearedFrameView<'a, P>` provide borrowed
counterparts with the same capabilities. The `FramePixel` bound admits
the existing RGB-family frame formats (`Rgb8` and `Bgra8`), but excludes
`Bgr8`. A BGR storage view only supports conversion to an owned RGB
frame; it has no QR extraction method.

`QRCodeFrame::as_view()` and `ClearedFrame::as_view()` preserve the state
and pixel type while borrowing the underlying raster. The owned QR
methods delegate to the borrowed implementation, including JSON parsing.

The validation path follows this transition:

```text
RGB bytes ── checked borrow ──────────────┐
                                        v
                              QRCodeFrameView<Rgb8>
                                        |
BGR bytes ── owned RGB conversion ────────┘
                                        |
                               metadata()
                                        |
                         cleared_frame_with_metadata()
                                        |
                                        v
                             ClearedFrameView<Rgb8>
                                        |
                              compute_checksum()
```

The cleared view records the rectangle to substitute during hashing;
it does not modify or copy the backing pixels. It exposes neither QR
extraction nor the original, uncleared bytes. Compilation tests reject
QR extraction on BGR views or cleared views, hashing a QR-state view,
and hashing a four-channel cleared view.

## Validation pipeline

`decode_and_check_frame()` performs these steps:

1. Check that the frame contains the reserved QR area. Import it through
   a typed constructor, checking dimensions and exact buffer length.
   Borrow RGB input or copy and normalize BGR input.
2. If dumping every frame is requested, call the RGB view's `queue_dump()`
   method to take a snapshot and queue it.
3. Call `QRCodeFrameView::metadata()`, which uses `qrcode_content()` to
   extract the QR payload and then deserializes the JSON.
4. Check the metadata major version and frame index. A decreasing index
   fails; repeated indices are accepted, and skipped indices produce a
   warning.
5. Call `cleared_frame_with_metadata()` and compute the checksum through
   `ClearedFrameView<Rgb8>::compute_checksum()`. Compare the result with
   the metadata hash. A mismatch fails validation and can trigger a dump.
6. Return the decoded metadata.

QR version and metadata version are separate concepts. The QR version
determines the module grid; the metadata version describes the frame
protocol carried by the JSON payload.

## QR algorithm

The decoder follows Boomer's rendering layout:

- The QR image starts at the top-left corner of the frame.
- Modules have an integer pixel size and a four-module white quiet zone.
- The unused portion of the 128×128 reserved area is black.
- The symbol is upright and pixel-aligned.

### Recover geometry

`Geometry::read()` first checks the pixel size, row stride, and buffer
coverage. Its stride is in bytes and can include row padding, although
the complete-frame validation API accepts tightly packed RGB24/BGR24.

Scan the diagonal from the image origin for the first dark green sample.
The white quiet zone occupies four modules on each side, so the first
dark pixel is the top-left finder corner:

```text
origin = 4 * scale
scale = origin / 4
```

The smallest normal QR symbol has 21 modules per side. Including the
quiet zone, it occupies 29 modules, so at most four pixels per module fit
in the 128-pixel area. Thus, the diagonal scan only needs coordinates
zero through 16.

Next, scan row zero. This row belongs to the white quiet zone until the
rendered image ends; the remainder of the reserved area is black. The
first dark pixel gives the rendered extent:

```text
extent = (size + 8) * scale
size = extent / scale - 8
version = (size - 17) / 4
```

Check divisibility, the minimum grid size, and the reserved-area bounds.
For example, `origin = 8` and `extent = 106` imply two-pixel modules,
45 modules per side, and QR version 7.

Recover geometry on every frame because changes in JSON length can
change the encoder's selected version. Normal QR versions 1 through 25
fit the reserved area with their quiet zones.

### Sample module centres

Sampling reads the green byte at each module centre. RGB24, BGR24, and
BGRA32 use byte offset one for green. For module coordinates `(x, y)`,
compute the sample address as follows:

```text
first = 4 * scale + floor(scale / 2)
pixel_x = first + x * scale
pixel_y = first + y * scale
address = pixel_y * stride + pixel_x * channels + 1
dark = bytes[address] < 128
```

The fixed threshold separates perfect black and white modules without
adaptive binarization. RGB/BGR ordering and BGRA alpha do not affect the
result. Read only rows through module centres.

Initialize a `quircs::Code` bitmap to zero. Store each dark module in
row-major order, least-significant bit first within each byte:

```text
bit = y * size + x
cell_bitmap[bit / 8] |= dark << (bit % 8)
```

The quiet zone is excluded from this bitmap. Rows are packed together
without byte-alignment padding. `sample_scalar()` implements this rule
directly and serves as the correctness reference for SIMD sampling.

### Extract eight samples with SIMD

`fearless_simd` performs byte selection, thresholding, and bit packing
for one- and two-pixel modules. Larger modules use sparse scalar loads.
Runtime dispatch selects the x86 instruction set; the portable kernel
also supports NEON.

`sample()` selects a kernel by `STEP = channels * scale`, the distance
in bytes between adjacent green samples. `sample_simd()` specializes
steps of three, four, six, and eight. Each iteration extracts eight
modules using two, three, or four consecutive 16-byte loads.

Precompute one byte-selection shuffle for each load. Output lane `i`
receives byte `i * STEP` from whichever load contains it. Other loads
contribute zero to that lane through out-of-range shuffle indices.
Combine the shuffled vectors with bitwise OR.

For RGB24 with two-pixel modules, `STEP = 6`. Eight samples lie at byte
offsets `0, 6, 12, 18, 24, 30, 36, 42` relative to the first green byte:

| Load | Input byte offsets | Contributed output lanes |
| --- | --- | --- |
| First | 0–15 | 0, 1, 2 |
| Second | 16–31 | 3, 4, 5 |
| Third | 32–47 | 6, 7 |

Compare the combined vector against 128 and extract its low eight mask
bits. Discard the unused upper lanes. Shift the result by `bit % 8` and
OR it into up to two bitmap bytes; this preserves packing when a module
row starts partway through a byte.

Vector loads stay within the reserved row width. A scalar tail handles
fewer than eight remaining modules or a group whose full loads would
cross that bound. Contiguous SIMD loads fetch intervening channel and
pixel bytes, but only the selected green bytes affect the bitmap.

### Validate and decode the matrix

`check_finders()` checks the top-left, top-right, and bottom-left 7×7
finder patterns. Each has a dark border, a light inner ring, and a dark
3×3 centre. This rejects inconsistent geometry before payload decoding.
The finder check requires intact patterns.

`quircs::Code::decode()` handles format information, masks, codewords,
Reed–Solomon correction, and payload segments. The image detector is not
used. Format information is decoded for each frame, so changing masks
and error-correction levels are supported.

Convert the decoded payload into a UTF-8 string, reusing its byte-vector
allocation. Geometry, finder, QR decoding, and UTF-8 failures return
`FrameError::InvalidFrame`. JSON deserialization failures return
`FrameError::IntegrityFailure`.

## Streaming checksum algorithm

The sender hashes a complete RGB24 frame with the metadata's top-left QR
rectangle filled with zero bytes, using xxHash64 with seed zero.
`ClearedFrameView<Rgb8>::compute_checksum()` reproduces that byte stream
without constructing the cleared frame. Its private `checksum::compute()`
kernel handles the incremental hashing.

Clip the clear dimensions to the frame dimensions and calculate:

```text
stride = width * 3
clear_bytes = min(clear_width, width) * 3
clear_rows = min(clear_height, height)
```

For every row intersecting the clear rectangle:

1. Feed `clear_bytes` zero bytes to the hasher.
2. Feed the remaining pixels in that row in RGB order.

Then feed all rows below the clear rectangle. Incremental writes produce
the same hash as one contiguous input. **The QR bytes are replaced with
zeros, not omitted:** their positions and contribution to the stream
length must match the sender.

The checksum kernel accepts RGB pixels from the cleared view. BGR
conversion happens at frame import: copy the complete buffer and
swap red and blue in each three-byte pixel. Both input formats therefore
reach the same RGB hashing method. A full copy keeps conversion
simple and establishes RGB channel order before exposing QR operations.

This explains the RGB/BGR timing difference in full-frame validation.
QR extraction uses only green, but the integrity hash covers every
colour channel outside the clear rectangle in canonical RGB order.
BGR therefore needs normalization to RGB order. The frame API performs
that conversion before exposing QR extraction, even though the sampling
algorithm itself only needs green.

## Ownership and cost

QR extraction borrows the RGB frame storage and uses a bounded stack
bitmap. For RGB captures, this storage is the original input. For
BGR captures, it is the owned RGB copy, retained through QR extraction
and checksum validation. The QR decoder allocates its payload vector,
which becomes the returned string.

`QRCodeFrameView<Rgb8>::queue_dump()` takes an owned RGB snapshot before
queuing the writer. This allows the source storage to be released or
reused while the worker writes PNG and raw RGB files. The worker logs
write failures independently of the validation result.

Sampling requires work proportional to the number of modules squared,
rather than the frame's pixel count. Full integrity validation still
reads the pixels outside the clear rectangle, so its cost grows with
frame size. RGB validation avoids frame-sized allocations; the
BGR path trades an additional allocation and copy for simpler code.

## Benchmarks

`bench_decode` measures QR-only decoding and complete frame validation
using the existing 1280×720 RGB and BGR captures. QR-only measurements
construct `QRCodeFrame` outside the timed loop. Complete validation
includes metadata parsing and the frame checksum, with dumping disabled.

`bench_qr_sampler` compares scalar and SIMD extraction of the same QR
module matrix. Both measurements include matrix initialization and
exclude payload decoding.

Run the benchmarks in release mode:

```sh
cargo bench -p dradis-frame-check --bench bench_decode
cargo bench -p dradis-frame-check --bench bench_qr_sampler
```

Save a Criterion baseline on the original implementation, with the
QR-only benchmark added, and compare the replacement on the same CPU:

```sh
cargo bench -p dradis-frame-check --bench bench_decode -- \
    --save-baseline rxing --warm-up-time 1 \
    --measurement-time 3 --sample-size 50

cargo bench -p dradis-frame-check --bench bench_decode -- \
    --baseline rxing --warm-up-time 1 \
    --measurement-time 3 --sample-size 50
```

### Measured results

Measured on an x86-64 AMD EPYC virtual machine with Rust 1.100.1, using
the workspace's release settings (`opt-level = 3`, fat LTO, one codegen
unit). Each benchmark uses 50 samples, one second of warmup, and three
seconds of measurement. The table compares the original and final
unpinned `cargo bench` runs; times are Criterion point estimates.
Measurements include the typed-view pipeline and the full-copy BGR
import path. QR-only timing excludes frame import and normalization.

| Operation | Original `rxing` | Current decoder | Speedup |
| --- | ---: | ---: | ---: |
| QR payload, RGB | 106.66 µs | 15.37 µs | 6.9× |
| QR payload, BGR | 104.51 µs | 15.34 µs | 6.8× |
| Complete RGB frame check | 552.18 µs | 145.58 µs | 3.8× |
| Complete BGR frame check | 1114.90 µs | 527.63 µs | 2.1× |

A separate CPU-0-pinned sampler comparison measures 1.410 µs for scalar
sampling and 0.533 µs for SIMD sampling, a 2.65× improvement.

Full-frame timings use the unpinned baseline. An earlier pinned run
produced materially higher original full-frame timings, so its larger
speedups are excluded from the table.
