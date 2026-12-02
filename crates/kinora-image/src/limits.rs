//! Safety limits applied *before* any pixel buffer is allocated.

use crate::error::{Error, Result};

/// Maximum number of pixels (width x height) we will decode: 300 megapixels.
pub const MAX_PIXELS: u64 = 300_000_000;
/// Maximum single dimension in pixels.
pub const MAX_DIMENSION: u32 = 100_000;
/// Maximum input file size we read into memory (1 GiB).
pub const MAX_FILE_BYTES: u64 = 1 << 30;
/// Allocation ceiling handed to codecs that support one (2 GiB).
pub const MAX_ALLOC_BYTES: u64 = 2 << 30;

/// Reject zero, absurd or over-budget dimensions.
pub fn check_dimensions(width: u32, height: u32) -> Result<()> {
    let px = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || px > MAX_PIXELS
    {
        return Err(Error::TooLarge {
            width: width.into(),
            height: height.into(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bombs() {
        assert!(check_dimensions(6000, 4000).is_ok());
        assert!(check_dimensions(0, 10).is_err());
        assert!(check_dimensions(100_001, 1).is_err());
        assert!(check_dimensions(20_000, 20_000).is_err()); // 400 MP
        assert!(check_dimensions(u32::MAX, u32::MAX).is_err());
        assert!(check_dimensions(17_320, 17_320).is_ok()); // just under 300 MP
    }
}
