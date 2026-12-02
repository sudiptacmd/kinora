//! Kinora photo engine: fast, memory-safe image decoding for the viewer.
//!
//! * [`quick_preview`]: embedded EXIF JPEG thumbnail for first pixels in a few milliseconds.
//! * [`decode`]: full decode to RGBA8 at display size, EXIF orientation applied.
//! * [`Animation`]: lazily decoded GIF / APNG / animated WebP frames.
//! * [`image_info`]: dimensions, format and EXIF summary without decoding pixels.
//! * [`PhotoCache`]: background decode pool, byte-bounded LRU, generation-cancelled requests and
//!   neighbour prefetch.
//! * [`list_media`]: naturally sorted photo + video folder listing.
//!
//! Decoders: zune-jpeg (JPEG), image-rs (PNG/GIF/WebP/BMP/TIFF/ICO/QOI), jxl-oxide (JPEG XL).
//! AVIF is behind the `avif` feature (needs a C toolchain for dav1d); HEIC is behind `heic`
//! (not implemented; needs libheif in the decoder sandbox).
#![forbid(unsafe_code)]

mod anim;
mod cache;
mod decode;
mod error;
mod folder;
mod format;
mod image;
mod info;
mod limits;
mod meta;
mod raw;
#[doc(hidden)]
pub mod synth;

pub use anim::{AnimFrame, Animation};
pub use cache::{
    CacheConfig, CacheKey, CacheStats, Completed, DecodeFn, LruBytes, PhotoCache,
    available_memory_bytes,
};
pub use decode::{DecodeOptions, decode, decode_bytes, fit_within};
pub use error::{Error, Result};
pub use folder::{MediaEntry, list_media, list_photos, natural_cmp, natural_cmp_path};
pub use format::{ImageFormat, MediaKind, media_kind, sniff, sniff_refined};
pub use image::{Image, Orientation};
pub use info::{ImageInfo, image_info, is_animated, quick_preview, quick_preview_bytes, thumbnail};
pub use limits::{MAX_ALLOC_BYTES, MAX_DIMENSION, MAX_FILE_BYTES, MAX_PIXELS, check_dimensions};
pub use meta::ExifSummary;
