//! Error type for the photo engine. Decoders never panic; every failure is an `Error`.

use crate::format::ImageFormat;

/// Everything that can go wrong while sniffing, probing or decoding a photo.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Filesystem error.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// Magic bytes did not match any known image format.
    #[error("unrecognised image format")]
    UnsupportedFormat,
    /// The format is recognised but its decoder is not compiled in (see cargo features).
    #[error("{0:?} decoding is not enabled in this build")]
    FormatDisabled(ImageFormat),
    /// RAW/HEIC container without an embedded JPEG preview we can show.
    #[error("this {} has no embedded preview, and full decoding of this format isn't supported yet", match .0 {
        ImageFormat::Heic => "HEIC image",
        _ => "RAW photo",
    })]
    NoPreview(ImageFormat),
    /// Dimensions are zero, absurd, or exceed the pixel budget (decompression-bomb guard).
    #[error("image dimensions {width}x{height} rejected by safety limits")]
    TooLarge {
        /// Declared width.
        width: u64,
        /// Declared height.
        height: u64,
    },
    /// The input file itself is larger than the allowed maximum.
    #[error("file of {0} bytes exceeds the size limit")]
    FileTooLarge(u64),
    /// The codec reported a malformed or unsupported stream.
    #[error("decode error: {0}")]
    Decode(String),
    /// Resizing failed.
    #[error("resize error: {0}")]
    Resize(String),
}

/// Crate result alias.
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn decode(e: impl std::fmt::Display) -> Self {
        Error::Decode(e.to_string())
    }
}
