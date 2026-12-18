//! Borrow frame pixels while preserving the owned frame's typestate.
//!
//! QR extraction belongs to [`QRCodeFrameView`]. Logical clearing creates
//! a [`ClearedFrameView`], whose RGB24 specialization can compute a
//! checksum. BGR input becomes an owned RGB frame before entering
//! either state.

use alloc::rc::Rc;
use core::{cell::RefCell, fmt, marker::PhantomData, ops::Deref};
use std::{
    fs::{self, File},
    io::{self, BufWriter},
    path::Path,
};

use pix::{Raster, bgr::Bgr8, chan::Ch8, el::Pixel, gray::Gray8, rgb::Rgb8};
use png::{BitDepth, ColorType, Encoder};
use threads_pool::ThreadPool;
use tracing::{debug, error, trace_span, warn};

use crate::{
    FrameError, FrameInner, FramePixel, Metadata, QRCODE_HEIGHT, QRCODE_WIDTH, QRCodeFrame,
    checksum,
};

/// Validated, tightly packed pixels with their declared pixel type.
///
/// This storage type provides no QR extraction or checksum operations.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct FrameView<'a, P> {
    bytes: &'a [u8],
    width: u32,
    height: u32,
    pixel: PhantomData<P>,
}

impl<'a, P: Pixel<Chan = Ch8>> FrameView<'a, P> {
    /// Borrow pixels after checking raster dimensions and buffer length.
    ///
    /// The caller declares the actual channel order through `P`. Require
    /// positive dimensions and a pixel count representable by `Raster`,
    /// so a validated view can also be copied into owned storage.
    ///
    /// # Errors
    ///
    /// Return [`FrameError::InvalidFrame`] for invalid dimensions,
    /// arithmetic overflow, or a buffer whose length does not match `P`.
    pub(super) fn from_raw_bytes(
        width: u32,
        height: u32,
        bytes: &'a [u8],
    ) -> Result<Self, FrameError> {
        let pixels = width
            .checked_mul(height)
            .and_then(|pixels| i32::try_from(pixels).ok())
            .filter(|&pixels| pixels > 0)
            .ok_or(FrameError::InvalidFrame)?;
        let length = usize::try_from(pixels)
            .ok()
            .and_then(|pixels| pixels.checked_mul(size_of::<P>()))
            .ok_or(FrameError::InvalidFrame)?;
        if bytes.len() != length {
            return Err(FrameError::InvalidFrame);
        }
        Ok(Self {
            bytes,
            width,
            height,
            pixel: PhantomData,
        })
    }

    /// Return the borrowed, tightly packed pixel bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Return the frame width in pixels.
    #[must_use]
    pub fn width(&self) -> usize {
        self.width as usize
    }

    /// Return the frame height in pixels.
    #[must_use]
    pub fn height(&self) -> usize {
        self.height as usize
    }

    /// Read one pixel without copying the frame.
    ///
    /// # Panics
    ///
    /// Panic if either coordinate lies outside the frame.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> P {
        assert!(x < self.width && y < self.height, "Pixel outside frame");
        let channels = size_of::<P>();
        let offset = (y as usize * self.width() + x as usize) * channels;
        let mut pixel = P::default();
        for (channel, byte) in pixel
            .channels_mut()
            .iter_mut()
            .zip(&self.bytes[offset..offset + channels])
        {
            *channel = Ch8::new(*byte);
        }
        pixel
    }

    /// Write the borrowed pixels in their current channel order.
    ///
    /// # Errors
    ///
    /// Propagate filesystem errors when creating or writing the file.
    pub fn write_to_raw<PA: AsRef<Path>>(&self, path: PA) -> io::Result<()> {
        fs::write(path, self.bytes)
    }
}

impl<'a, P: FramePixel> FrameView<'a, P> {
    /// Borrow an owned raster whose layout has already been validated.
    pub(super) fn from_frame(frame: &'a FrameInner<P>) -> Self {
        Self {
            bytes: frame.0.as_u8_slice(),
            width: frame.0.width(),
            height: frame.0.height(),
            pixel: PhantomData,
        }
    }

    /// Copy a top-left rectangle into a raster for QR image processing.
    ///
    /// Both dimensions must be nonzero. Fill pixels outside the input
    /// frame with the raster's default clear value.
    fn crop(&self, width: u32, height: u32) -> Raster<P> {
        let channels = size_of::<P>();
        let columns = self.width.min(width) as usize * channels;
        let rows = self.height.min(height) as usize;
        let mut cropped = Raster::<P>::with_clear(width, height);
        for (source, destination) in self
            .bytes
            .chunks_exact(self.width() * channels)
            .zip(
                cropped
                    .as_u8_slice_mut()
                    .chunks_exact_mut(width as usize * channels),
            )
            .take(rows)
        {
            destination[..columns].copy_from_slice(&source[..columns]);
        }
        cropped
    }
}

impl FrameView<'_, Rgb8> {
    /// Write the borrowed RGB pixels as an eight-bit PNG image.
    ///
    /// # Errors
    ///
    /// Propagate filesystem and PNG encoding errors.
    pub fn write_to_png<PA: AsRef<Path>>(&self, path: PA) -> io::Result<()> {
        let writer = BufWriter::new(File::create(path)?);
        let mut encoder = Encoder::new(writer, self.width, self.height);
        encoder.set_color(ColorType::Rgb);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(self.bytes)?;
        Ok(())
    }
}

impl FrameView<'_, Bgr8> {
    /// Copy BGR pixels into an owned RGB QR-frame representation.
    ///
    /// Swap red and blue in the copy. QR extraction becomes available on
    /// the returned RGB type; the borrowed BGR storage has no such method.
    pub(super) fn to_rgb(self) -> QRCodeFrame<Rgb8> {
        let mut bytes = self.bytes.to_vec();
        for pixel in bytes.as_chunks_mut::<3>().0 {
            pixel.swap(0, 2);
        }
        QRCodeFrame(FrameInner(Raster::with_u8_buffer(
            self.width,
            self.height,
            bytes,
        )))
    }
}

impl<P> fmt::Debug for FrameView<'_, P> {
    /// Describe the layout without formatting the entire capture buffer.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameView")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

/// A borrowed counterpart of [`QRCodeFrame`] with the same pixel bound.
///
/// The type identifies a frame whose QR area can be decoded; successful
/// QR and metadata validation still occurs when its methods are called.
/// Construction validates the buffer layout without copying its pixels.
///
/// BGR input must be converted to an RGB frame before QR extraction:
///
/// ```compile_fail
/// use dradis_frame_check::QRCodeFrameView;
/// use pix::bgr::Bgr8;
///
/// fn extract(frame: &QRCodeFrameView<'_, Bgr8>) {
///     let _ = frame.qrcode_content();
/// }
/// ```
///
/// Transition to the cleared state before computing an integrity hash:
///
/// ```compile_fail
/// use dradis_frame_check::QRCodeFrameView;
/// use pix::rgb::Rgb8;
///
/// fn checksum(frame: &QRCodeFrameView<'_, Rgb8>) {
///     let _ = frame.compute_checksum();
/// }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct QRCodeFrameView<'a, P: FramePixel>(FrameView<'a, P>);

impl<'a, P: FramePixel> QRCodeFrameView<'a, P> {
    /// Borrow a tightly packed frame with pixel layout `P`.
    ///
    /// # Errors
    ///
    /// Return [`FrameError::InvalidFrame`] if dimensions or buffer length
    /// are invalid. QR content is validated when it is decoded.
    pub fn from_raw_bytes(width: u32, height: u32, bytes: &'a [u8]) -> Result<Self, FrameError> {
        FrameView::from_raw_bytes(width, height, bytes).map(Self)
    }

    /// Borrow the validated storage of an owned QR frame.
    pub(super) fn from_frame(frame: &'a FrameInner<P>) -> Self {
        Self(FrameView::from_frame(frame))
    }

    /// Decode the QR payload from the reserved top-left image rectangle.
    ///
    /// Copy the QR crop, convert it to grayscale, and pass it to `rxing`.
    ///
    /// # Errors
    ///
    /// Return [`FrameError::InvalidFrame`] if QR extraction or payload
    /// decoding fails.
    pub fn qrcode_content(&self) -> Result<String, FrameError> {
        trace_span!("QR Code Detection").in_scope(|| {
            let cropped = self.0.crop(QRCODE_WIDTH, QRCODE_HEIGHT);
            let luma = Raster::<Gray8>::with_raster(&cropped);
            let result = rxing::helpers::detect_in_luma(
                luma.as_u8_slice().to_vec(),
                QRCODE_WIDTH,
                QRCODE_HEIGHT,
                Some(rxing::BarcodeFormat::QR_CODE),
            )
            .map_err(|_error| {
                warn!("Couldn't decode a QR Code.");
                FrameError::InvalidFrame
            })?;
            Ok(result.getText().to_owned())
        })
    }

    /// Decode and parse the JSON metadata carried by this QR frame.
    ///
    /// Version, sequence, and integrity validation are performed by
    /// [`crate::decode_and_check_frame`].
    ///
    /// # Errors
    ///
    /// Propagate QR decoding errors, or return
    /// [`FrameError::IntegrityFailure`] if JSON deserialization fails.
    pub fn metadata(&self) -> Result<Metadata, FrameError> {
        let content = self.qrcode_content()?;
        debug!("JSON Payload: {content}");
        trace_span!("JSON Payload Parsing").in_scope(|| {
            serde_json::from_str(&content).map_err(|_error| {
                warn!("Couldn't parse JSON content.");
                FrameError::IntegrityFailure
            })
        })
    }

    /// Create a logically cleared view of the top-left QR rectangle.
    ///
    /// Preserve the borrowed pixels and record the rectangle for zero
    /// substitution during hashing. The rectangle is clipped to the
    /// frame. The returned state exposes no QR extraction operation.
    #[must_use]
    pub fn cleared_frame(&self, clear_width: u32, clear_height: u32) -> ClearedFrameView<'a, P> {
        ClearedFrameView {
            frame: self.0,
            clear_width,
            clear_height,
        }
    }

    /// Create a logically cleared view using decoded metadata dimensions.
    #[must_use]
    pub fn cleared_frame_with_metadata(&self, metadata: &Metadata) -> ClearedFrameView<'a, P> {
        self.cleared_frame(metadata.qrcode_width, metadata.qrcode_height)
    }
}

impl<'a, P: FramePixel> Deref for QRCodeFrameView<'a, P> {
    type Target = FrameView<'a, P>;

    /// Expose read-only access to the pixels of this QR frame.
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl QRCodeFrameView<'_, Rgb8> {
    /// Snapshot this RGB frame and queue PNG and raw RGB output.
    ///
    /// Own the snapshot before returning so the capture buffer can be
    /// reused while the worker writes `<prefix>.png` and
    /// `<prefix>.rgb888.raw`. The pool controls job acceptance; the
    /// worker logs file errors independently of frame validation.
    pub(super) fn queue_dump(&self, pool: &Rc<RefCell<ThreadPool<()>>>, prefix: String) {
        let image = trace_span!("Framebuffer Importation").in_scope(|| {
            QRCodeFrame::<Rgb8>::from_raw_bytes(self.0.width, self.0.height, self.0.bytes)
        });
        pool.borrow_mut().spawn_and_queue(move || {
            if let Err(e) = image.write_to_png(format!("{prefix}.png")) {
                error!("Error writing file: {e}");
            }
            if let Err(e) = image.write_to_raw(format!("{prefix}.rgb888.raw")) {
                error!("Error writing file: {e}");
            }
        });
    }
}

/// A borrowed frame with a logically cleared top-left rectangle.
///
/// The original pixels remain borrowed. Only the RGB24 specialization
/// provides checksum calculation, substituting zeros for that rectangle.
/// Raw bytes are not exposed because the backing buffer is not cleared.
///
/// QR extraction is unavailable in the cleared state:
///
/// ```compile_fail
/// use dradis_frame_check::ClearedFrameView;
/// use pix::rgb::Rgb8;
///
/// fn extract(frame: &ClearedFrameView<'_, Rgb8>) {
///     let _ = frame.qrcode_content();
/// }
/// ```
///
/// Checksums require RGB24 pixels:
///
/// ```compile_fail
/// use dradis_frame_check::ClearedFrameView;
/// use pix::bgr::Bgra8;
///
/// fn checksum(frame: &ClearedFrameView<'_, Bgra8>) {
///     let _ = frame.compute_checksum();
/// }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct ClearedFrameView<'a, P: FramePixel> {
    frame: FrameView<'a, P>,
    clear_width: u32,
    clear_height: u32,
}

impl<'a, P: FramePixel> ClearedFrameView<'a, P> {
    /// Borrow an owned cleared frame whose backing pixels are already zeroed.
    pub(super) fn from_frame(frame: &'a FrameInner<P>) -> Self {
        Self {
            frame: FrameView::from_frame(frame),
            clear_width: 0,
            clear_height: 0,
        }
    }

    /// Return the frame width in pixels.
    #[must_use]
    pub fn width(&self) -> usize {
        self.frame.width()
    }

    /// Return the frame height in pixels.
    #[must_use]
    pub fn height(&self) -> usize {
        self.frame.height()
    }

    /// Read a pixel, substituting black inside the cleared rectangle.
    ///
    /// # Panics
    ///
    /// Panic if either coordinate lies outside the frame.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> P {
        let pixel = self.frame.pixel(x, y);
        if x < self.clear_width && y < self.clear_height {
            Rgb8::new(0, 0, 0).convert()
        } else {
            pixel
        }
    }
}

impl ClearedFrameView<'_, Rgb8> {
    /// Compute xxHash64 in RGB order with the QR rectangle replaced by zeros.
    ///
    /// Preserve the sender's full-frame byte order and length without
    /// copying or modifying the borrowed buffer.
    #[must_use]
    pub fn compute_checksum(&self) -> u64 {
        checksum::compute(
            self.frame.bytes,
            self.frame.width as usize,
            self.clear_width as usize,
            self.clear_height as usize,
        )
    }
}
