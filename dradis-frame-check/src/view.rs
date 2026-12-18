//! Borrow validated frame pixels with their declared pixel type.
//!
//! A view holds frame dimensions and a borrowed byte slice. BGR pixels
//! can be copied into an owned RGB frame when normalization is needed.

use core::{fmt, marker::PhantomData};

use pix::{Raster, bgr::Bgr8, chan::Ch8, el::Pixel, rgb::Rgb8};

use crate::{FrameError, FrameInner, FramePixel, QRCodeFrame};

/// Validated, tightly packed pixels with their declared pixel type.
///
/// This storage type provides no QR extraction or checksum operations.
#[derive(Clone, Copy)]
pub(super) struct FrameView<'a, P> {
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
}

impl<'a, P: FramePixel> FrameView<'a, P> {
    /// Borrow an owned raster whose layout has already been validated.
    fn from_frame(frame: &'a FrameInner<P>) -> Self {
        Self {
            bytes: frame.as_bytes(),
            width: frame.0.width(),
            height: frame.0.height(),
            pixel: PhantomData,
        }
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
