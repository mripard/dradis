//! Dradis Frame checker implementation
//!
//! This crate is meant to run from a raw frame, decode the metadata, and check that the frame is
//! valid.

extern crate alloc;

mod checksum;
mod qr;
mod view;

pub use view::{ClearedFrameView, FrameView, QRCodeFrameView};

use alloc::rc::Rc;
use core::{cell::RefCell, fmt, ops::Deref};
use std::{io, path::Path};

use pix::{
    Raster, Region,
    bgr::{Bgr8, Bgra8},
    chan::Ch8,
    el::Pixel,
    rgb::Rgb8,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use threads_pool::ThreadPool;
use tracing::{debug, trace_span, warn};

const HEADER_VERSION_MAJOR: u8 = 2;

/// Width of the QR Code Area, in pixels.
pub const QRCODE_WIDTH: u32 = 128;

/// Height of the QR Code Area, in pixels.
pub const QRCODE_HEIGHT: u32 = 128;

/// Our Error Type.
#[derive(Debug, Error, PartialEq)]
pub enum FrameError {
    /// Metadata could be decoded properly, but the frame doesn't match what the metadata were
    /// describing.
    #[error("Frame Integrity Check Failed.")]
    IntegrityFailure,

    /// The frame metadata couldn't be decoded.
    #[error("Frame Header is Invalid.")]
    InvalidFrame,
}

/// Frame Metadata
#[allow(dead_code)]
#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub struct Metadata {
    /// Metadata Version. The first number is the major version, the second number the minor.
    /// Minors are meant to be backward compatible, majors are breaking changes.
    pub version: (u8, u8),

    /// Width of the QR Code area, in pixels.
    pub qrcode_width: u32,

    /// Height of the QR Code area, in pixels.
    pub qrcode_height: u32,

    /// Frame Width, in pixels.
    pub width: u32,

    /// Frame Height, in pixels.
    pub height: u32,

    /// Frame xxHash with the QR Code area zeroed.
    pub hash: u64,

    /// Frame index. Ever increasing.
    pub index: usize,
}

impl fmt::Display for Metadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_fmt(format_args!(
            "Metadata Version {}.{}, Frame Size {}x{}, QR Code Area {}x{}, index {}, hash {:#x}",
            self.version.0,
            self.version.1,
            self.width,
            self.height,
            self.qrcode_width,
            self.qrcode_height,
            self.index,
            self.hash,
        ))
    }
}

#[doc(hidden)]
pub trait FramePixel: Pixel<Chan = Ch8> {}

// The pixels are stored left to right, and the R, G, B color components are stored in the same
// order. This format is called RGB24 by v4l2, BGR888 by DRM.
impl FramePixel for Rgb8 {}

// The pixels are stored left to right, and the R, G, B, A components are stored in the same order.
// This format is called ABGR32 by v4l2, and  ARGB8888 by KMS.
impl FramePixel for Bgra8 {}

/// A representation of a raw RGB Frame with 8 bits per components.
#[doc(hidden)]
pub struct FrameInner<P>(Raster<P>)
where
    P: FramePixel + Pixel<Chan = Ch8>;

impl<P> FrameInner<P>
where
    P: FramePixel + Pixel<Chan = Ch8>,
{
    fn from_raw_bytes(width: u32, height: u32, bytes: &[u8]) -> Self {
        Self(Raster::<P>::with_u8_buffer(width, height, bytes.to_vec()))
    }

    /// Borrow this raster for read-only frame operations.
    #[must_use]
    pub fn as_view(&self) -> FrameView<'_, P> {
        FrameView::from_frame(self)
    }

    /// Returns the raw framebuffer content, as bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.as_view().as_bytes()
    }

    fn clear(&self, width: u32, height: u32) -> Self {
        let empty_pixel = Rgb8::new(0, 0, 0).convert();

        let mut cleared = self.0.clone();
        let empty = Raster::<P>::with_color(width, height, empty_pixel);
        cleared.copy_raster(
            Region::new(0, 0, self.0.width(), self.0.height()),
            &empty,
            (),
        );

        FrameInner(cleared)
    }

    /// Returns the pixel value located at the given coordinates
    ///
    /// # Panics
    ///
    /// If either coordinate lies outside the frame.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> P {
        self.as_view().pixel(x, y)
    }

    /// Returns the height of the frame, in pixels
    #[must_use]
    pub fn height(&self) -> usize {
        self.as_view().height()
    }

    /// Returns the width of the frame, in pixels
    #[must_use]
    pub fn width(&self) -> usize {
        self.as_view().width()
    }

    /// Writes our frame buffer as is, to a file identified by the given path.
    ///
    /// # Errors
    ///
    /// If we can't access the path.
    pub fn write_to_raw<PA>(&self, path: PA) -> io::Result<()>
    where
        PA: AsRef<Path>,
    {
        self.as_view().write_to_raw(path)
    }
}

impl FrameInner<Rgb8> {
    /// Writes our framebuffer as a png image, to a file identified by the given path.
    ///
    /// # Errors
    ///
    /// If we can't access the path.
    pub fn write_to_png<P>(&self, path: P) -> io::Result<()>
    where
        P: AsRef<Path>,
    {
        self.as_view().write_to_png(path)
    }
}

impl<P> fmt::Debug for FrameInner<P>
where
    P: FramePixel + Pixel<Chan = Ch8>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameInner")
            .field("width", &self.0.width())
            .field("height", &self.0.height())
            .finish()
    }
}

/// A Frame with an the QR Code area cleared, and an embedded QR Code in that area.
///
/// It's likely to have been emitted by Boomer, and received by Dradis. The QR Code contains the
/// metadata describing the frame.
#[derive(Debug)]
pub struct QRCodeFrame<P>(FrameInner<P>)
where
    P: FramePixel;

impl<P> QRCodeFrame<P>
where
    P: FramePixel,
{
    /// Creates a [`QRCodeFrame`] from a raw frame buffer
    #[must_use]
    pub fn from_raw_bytes(width: u32, height: u32, bytes: &[u8]) -> Self {
        Self(FrameInner::from_raw_bytes(width, height, bytes))
    }

    /// Borrow this frame with the same QR state and pixel type.
    #[must_use]
    pub fn as_view(&self) -> QRCodeFrameView<'_, P> {
        QRCodeFrameView::from_frame(&self.0)
    }

    /// Decodes the QR Code content found in a [`QRCodeFrame`].
    ///
    /// Decode through the frame's typed borrowed view.
    ///
    /// # Errors
    ///
    /// IF the QR Code can't be decoded
    pub fn qrcode_content(&self) -> Result<String, FrameError> {
        self.as_view().qrcode_content()
    }

    /// Decodes and parses the [`Metadata`] found in a [`QRCodeFrame`]
    ///
    /// # Errors
    ///
    /// If the QR Code can't be decoded, or if the [`Metadata`] can't be parsed.
    pub fn metadata(&self) -> Result<Metadata, FrameError> {
        self.as_view().metadata()
    }

    /// Creates a [`ClearedFrame`] out of a [`QRCodeFrame`]
    #[must_use]
    pub fn cleared_frame(&self, clear_width: u32, clear_height: u32) -> ClearedFrame<P> {
        ClearedFrame(self.0.clear(clear_width, clear_height))
    }

    /// Creates a [`ClearedFrame`] out of a [`QRCodeFrame`] using preidentified [`Metadata`]
    #[must_use]
    pub fn cleared_frame_with_metadata(&self, metadata: &Metadata) -> ClearedFrame<P> {
        self.cleared_frame(metadata.qrcode_width, metadata.qrcode_height)
    }
}

impl QRCodeFrame<Rgb8> {
    /// Creates a [`QRCodeFrame`] from a raw frame buffer, with inverted Red and Blue Color
    /// Channels
    ///
    /// # Panics
    ///
    /// Panic if the dimensions or buffer length are invalid.
    #[must_use]
    pub fn from_raw_bytes_with_swapped_channels(width: u32, height: u32, bytes: &[u8]) -> Self {
        Self::try_from_raw_bytes_with_swapped_channels(width, height, bytes)
            .expect("Invalid BGR frame dimensions or buffer length")
    }

    /// Validate BGR24 input and copy it into an owned RGB QR frame.
    ///
    /// Normalize channel order before QR extraction, so both QR decoding
    /// and cleared-frame hashing operate on RGB-typed frames.
    ///
    /// # Errors
    ///
    /// Return [`FrameError::InvalidFrame`] if the dimensions or buffer
    /// length are invalid.
    pub fn try_from_raw_bytes_with_swapped_channels(
        width: u32,
        height: u32,
        bytes: &[u8],
    ) -> Result<Self, FrameError> {
        FrameView::<Bgr8>::from_raw_bytes(width, height, bytes).map(FrameView::to_rgb)
    }
}

impl<P> Deref for QRCodeFrame<P>
where
    P: FramePixel,
{
    type Target = FrameInner<P>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// A Frame with the QR Code area cleared.
#[derive(Debug)]
pub struct ClearedFrame<P>(FrameInner<P>)
where
    P: FramePixel;

impl<P> ClearedFrame<P>
where
    P: FramePixel,
{
    /// Borrow this frame in its cleared state without copying its pixels.
    #[must_use]
    pub fn as_view(&self) -> ClearedFrameView<'_, P> {
        ClearedFrameView::from_frame(&self.0)
    }

    /// Converts a [`ClearedFrame`] pixel type to another
    #[must_use]
    pub fn convert<D>(self) -> ClearedFrame<D>
    where
        D: FramePixel,
    {
        ClearedFrame(FrameInner(Raster::with_raster(&self.0.0)))
    }

    /// Adds a QR Code to a [`ClearedFrame`] to create a [`QRCodeFrame`]
    #[must_use]
    pub fn with_qr_code(&self, qr: &Raster<P>) -> QRCodeFrame<P> {
        let mut merged = self.0.0.clone();
        merged.copy_raster((0, 0, QRCODE_WIDTH, QRCODE_HEIGHT), qr, ());

        QRCodeFrame(FrameInner(merged))
    }
}

impl ClearedFrame<Rgb8> {
    /// Computes the checksum of [`QRCodeFrame`], without the QR Code area. Only relevant for RGB24.
    #[must_use]
    pub fn compute_checksum(&self) -> u64 {
        self.as_view().compute_checksum()
    }
}

impl<P> Deref for ClearedFrame<P>
where
    P: FramePixel,
{
    type Target = FrameInner<P>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// A Frame.
#[derive(Debug)]
pub struct Frame(FrameInner<Rgb8>);

impl Frame {
    /// Creates a [`ClearedFrame`] out of a [`Frame`]
    #[must_use]
    pub fn clear(self) -> ClearedFrame<Rgb8> {
        ClearedFrame(self.0.clear(QRCODE_WIDTH, QRCODE_HEIGHT))
    }
}

impl From<Raster<Rgb8>> for Frame {
    fn from(value: Raster<Rgb8>) -> Self {
        Self(FrameInner(value))
    }
}

impl Deref for Frame {
    type Target = FrameInner<Rgb8>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// [`DecodeCheckArgs`] Frame Dump Options, if any
#[derive(Debug)]
pub enum DecodeCheckArgsDump {
    /// Always dump received frames. In this case, the farme index used in the file name is the
    /// `v4l2_buffer` sequence number.
    Always(Rc<RefCell<ThreadPool<()>>>),

    /// Dump corrupted frames only
    Corrupted(Rc<RefCell<ThreadPool<()>>>),

    /// Never dump frames
    Never,
}

/// [`decode_and_check_frame`] Arguments
#[derive(Debug)]
pub struct DecodeCheckArgs {
    /// V4L2 Sequence Number
    pub sequence: u32,

    /// Previous processed frame index, if any.
    pub previous_frame_idx: Option<usize>,

    /// Width of the frame, in pixels.
    pub width: u32,

    /// Width of the frame, in pixels.
    pub height: u32,

    /// Are the Red and Blue color channels inverted?
    pub swap_channels: bool,

    /// Frame Dump options.
    pub dump: DecodeCheckArgsDump,
}

/// Decodes a raw frame buffer and checks whether the frame is valid or not.
///
/// The buffer contains tightly packed RGB24 or BGR24 pixels. Validation
/// borrows RGB input; BGR input becomes an owned RGB frame before
/// QR extraction. A cleared RGB view provides checksum calculation.
/// A frame dump takes an owned copy for its background worker.
///
/// To consider a frame valid, the frame needs to:
/// - Have a QR Code that can be decoded and parsed into [`Metadata`]
/// - Its version must match our current version expectations
/// - Its index must be in sequence compared to the previous frame, if any.
/// - Its hash must be identical.
///
/// # Errors
///
/// If the buffer length does not match its dimensions, the frame metadata
/// cannot be decoded, or the frame is invalid.
#[expect(
    clippy::needless_pass_by_value,
    reason = "Yes, clippy, that's really what we want."
)]
pub fn decode_and_check_frame(data: &[u8], args: DecodeCheckArgs) -> Result<Metadata, FrameError> {
    let last_frame_index = args.previous_frame_idx;
    if args.width < QRCODE_WIDTH || args.height < QRCODE_HEIGHT {
        return Err(FrameError::InvalidFrame);
    }
    let normalized;
    let image = if args.swap_channels {
        normalized =
            QRCodeFrame::try_from_raw_bytes_with_swapped_channels(args.width, args.height, data)?;
        normalized.as_view()
    } else {
        QRCodeFrameView::<Rgb8>::from_raw_bytes(args.width, args.height, data)?
    };

    if let DecodeCheckArgsDump::Always(pool) = &args.dump {
        image.queue_dump(pool, format!("dumped-buffer-{}", args.sequence));
    }

    let metadata = image.metadata()?;
    if metadata.version.0 != HEADER_VERSION_MAJOR {
        warn!("Metadata Version Mismatch");
        return Err(FrameError::IntegrityFailure);
    }

    debug!("Frame {}: Found Metadata {metadata}", metadata.index);

    if let Some(last_index) = last_frame_index {
        let index = metadata.index;

        if index < last_index {
            warn!("Frame {}: Frame Index Mismatch", metadata.index);
            return Err(FrameError::IntegrityFailure);
        } else if index == last_index {
            debug!("Frame {}: Source cannot keep up?", metadata.index);
        } else if index > last_index + 1 {
            warn!("Frame {}: Dropped Frame!", metadata.index);
        }
    }

    let cleared = image.cleared_frame_with_metadata(&metadata);
    let hash = trace_span!("Checksum Computation").in_scope(|| cleared.compute_checksum());

    if hash != metadata.hash {
        warn!(
            "Frame {}: Hash mismatch: {:#x} vs expected {:#x}",
            metadata.index, hash, metadata.hash
        );

        if let DecodeCheckArgsDump::Corrupted(pool) = &args.dump {
            image.queue_dump(pool, format!("dumped-buffer-broken-{}", metadata.index));
        }

        return Err(FrameError::IntegrityFailure);
    }

    Ok(metadata)
}
