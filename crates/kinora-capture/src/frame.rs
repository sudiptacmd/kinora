use std::time::Instant;

use crate::source::CameraError;

/// Pixel layout of a [`RawFrame`] as delivered by a camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RawFormat {
    /// Motion JPEG (one JPEG per frame).
    Mjpeg,
    /// Packed 4:2:2, `Y0 U Y1 V`.
    Yuyv,
    /// Y plane followed by an interleaved UV plane (4:2:0).
    Nv12,
    /// Y, U, V planes (4:2:0), tightly packed.
    I420,
    /// Packed `R G B`.
    Rgb,
    /// Packed `B G R`.
    Bgr,
    /// Single luma plane.
    Gray,
}

/// One captured frame, before conversion.
#[derive(Debug, Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub format: RawFormat,
    pub data: Vec<u8>,
    /// When the frame left the camera (monotonic).
    pub captured: Instant,
}

/// Planar YUV 4:2:0 frame with tightly packed planes (stride == plane width). Dimensions are
/// always even. Full-range BT.601 is not assumed: conversions produce limited-range BT.601 like
/// the usual camera pipelines, and FFmpeg/VP8 carry that through unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct I420Frame {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl I420Frame {
    /// A frame filled with one colour (`y`, `u`, `v`). `width`/`height` are rounded up to even.
    pub fn solid(width: u32, height: u32, y: u8, u: u8, v: u8) -> Self {
        let (w, h) = (width.next_multiple_of(2), height.next_multiple_of(2));
        let luma = (w * h) as usize;
        let chroma = luma / 4;
        Self {
            width: w,
            height: h,
            y: vec![y; luma],
            u: vec![u; chroma],
            v: vec![v; chroma],
        }
    }

    pub fn black(width: u32, height: u32) -> Self {
        Self::solid(width, height, 16, 128, 128)
    }

    pub fn chroma_width(&self) -> u32 {
        self.width / 2
    }

    pub fn chroma_height(&self) -> u32 {
        self.height / 2
    }

    /// Check the plane sizes against the dimensions.
    pub fn validate(&self) -> Result<(), CameraError> {
        let luma = self.width as usize * self.height as usize;
        if self.width == 0
            || self.height == 0
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
            || self.y.len() != luma
            || self.u.len() != luma / 4
            || self.v.len() != luma / 4
        {
            return Err(CameraError::Other(format!(
                "malformed I420 frame {}x{}",
                self.width, self.height
            )));
        }
        Ok(())
    }
}
