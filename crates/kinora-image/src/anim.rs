//! Lazily decoded animated images (GIF, APNG, animated WebP).

use std::fmt;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use image::AnimationDecoder;
use image::ImageDecoder;

use crate::decode::{DecodeOptions, decode_bytes, read_file, resize_fit};
use crate::error::{Error, Result};
use crate::format::{ImageFormat, sniff};
use crate::image::Image;
use crate::info::is_animated;
use crate::limits::check_dimensions;

/// One frame of an animation.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimFrame {
    /// Fully composited RGBA8 frame (disposal already applied by the codec).
    pub image: Image,
    /// How long to show this frame. Delays of 10 ms or less are bumped to 100 ms (browser behaviour).
    pub delay: Duration,
}

enum Source {
    Frames(image::Frames<'static>),
    Single(Option<Image>),
}

/// Frame iterator: frames are decoded on demand by `next()`. Static images yield one frame.
pub struct Animation {
    data: Arc<[u8]>,
    format: ImageFormat,
    width: u32,
    height: u32,
    max_size: Option<(u32, u32)>,
    source: Source,
}

impl fmt::Debug for Animation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Animation")
            .field("format", &self.format)
            .field("size", &(self.width, self.height))
            .finish_non_exhaustive()
    }
}

impl Animation {
    /// Open `path`. `max_size` optionally downscales every frame to fit.
    pub fn open(path: impl AsRef<Path>, max_size: Option<(u32, u32)>) -> Result<Self> {
        Self::from_bytes(read_file(path.as_ref())?.into(), max_size)
    }

    /// Open from memory.
    pub fn from_bytes(data: Arc<[u8]>, max_size: Option<(u32, u32)>) -> Result<Self> {
        let format = sniff(&data).ok_or(Error::UnsupportedFormat)?;
        let (source, width, height) =
            crate::decode::guard(|| make_source(format, &data, max_size))?;
        Ok(Self {
            data,
            format,
            width,
            height,
            max_size,
            source,
        })
    }

    /// Canvas width in pixels (before any `max_size` downscale).
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Canvas height in pixels (before any `max_size` downscale).
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Source format.
    pub fn format(&self) -> ImageFormat {
        self.format
    }

    /// Rewind to the first frame (for looping).
    pub fn restart(&mut self) -> Result<()> {
        self.source =
            crate::decode::guard(|| make_source(self.format, &self.data, self.max_size))?.0;
        Ok(())
    }
}

fn make_source(
    format: ImageFormat,
    data: &Arc<[u8]>,
    max_size: Option<(u32, u32)>,
) -> Result<(Source, u32, u32)> {
    let cur = || Cursor::new(Arc::clone(data));
    macro_rules! frames {
        ($dec:expr) => {{
            let dec = $dec;
            let (w, h) = dec.dimensions();
            check_dimensions(w, h)?;
            (Source::Frames(dec.into_frames()), w, h)
        }};
    }
    let animated = is_animated(format, data);
    let out = match format {
        ImageFormat::Gif => {
            frames!(image::codecs::gif::GifDecoder::new(cur()).map_err(Error::decode)?)
        }
        ImageFormat::WebP if animated => {
            frames!(image::codecs::webp::WebPDecoder::new(cur()).map_err(Error::decode)?)
        }
        ImageFormat::Png if animated => {
            let png = image::codecs::png::PngDecoder::new(cur()).map_err(Error::decode)?;
            let (w, h) = png.dimensions();
            check_dimensions(w, h)?;
            let apng = png.apng().map_err(Error::decode)?;
            (Source::Frames(apng.into_frames()), w, h)
        }
        _ => {
            let img = decode_bytes(
                data,
                &DecodeOptions {
                    max_size,
                    ..Default::default()
                },
            )?;
            let (w, h) = (img.width, img.height);
            (Source::Single(Some(img)), w, h)
        }
    };
    Ok(out)
}

impl Iterator for Animation {
    type Item = Result<AnimFrame>;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.source {
            Source::Single(slot) => slot.take().map(|image| {
                Ok(AnimFrame {
                    image,
                    delay: Duration::ZERO,
                })
            }),
            Source::Frames(frames) => {
                let max_size = self.max_size;
                let frame = match crate::decode::guard(|| match frames.next() {
                    None => Ok(None),
                    Some(Ok(f)) => Ok(Some(f)),
                    Some(Err(e)) => Err(Error::decode(e)),
                }) {
                    Ok(Some(f)) => f,
                    Ok(None) => return None,
                    Err(e) => {
                        // A broken stream would otherwise yield the same error forever.
                        self.source = Source::Single(None);
                        return Some(Err(e));
                    }
                };
                let (num, den) = frame.delay().numer_denom_ms();
                let mut ms = u64::from(num).checked_div(u64::from(den)).unwrap_or(100);
                if ms <= 10 {
                    ms = 100;
                }
                let buf = frame.into_buffer();
                let (w, h) = buf.dimensions();
                let Some(img) = Image::new(w, h, buf.into_raw()) else {
                    return Some(Err(Error::Decode("bad frame buffer".into())));
                };
                let img = match max_size {
                    Some(max) => match resize_fit(img, max, false) {
                        Ok(i) => i,
                        Err(e) => return Some(Err(e)),
                    },
                    None => img,
                };
                Some(Ok(AnimFrame {
                    image: img,
                    delay: Duration::from_millis(ms),
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Frame, RgbaImage};

    fn gif(n: u8) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut buf);
            for i in 0..n {
                let img = RgbaImage::from_pixel(8, 6, image::Rgba([i * 40, 0, 255 - i * 40, 255]));
                let f = Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(50, 1));
                enc.encode_frame(f).unwrap();
            }
        }
        buf
    }

    #[test]
    fn gif_frames_with_delays() {
        let mut anim = Animation::from_bytes(gif(3).into(), None).unwrap();
        assert_eq!((anim.width(), anim.height()), (8, 6));
        let frames: Vec<_> = anim.by_ref().map(|f| f.unwrap()).collect();
        assert_eq!(frames.len(), 3);
        assert!(frames.iter().all(|f| f.delay == Duration::from_millis(50)));
        assert_eq!(frames[1].image.rgba[0], 40);
        // restart replays from the first frame
        anim.restart().unwrap();
        assert_eq!(anim.count(), 3);
    }

    #[test]
    fn static_image_yields_single_frame() {
        let jpg = crate::synth::jpeg(32, 32, 80);
        let frames: Vec<_> = Animation::from_bytes(jpg.into(), None).unwrap().collect();
        assert_eq!(frames.len(), 1);
    }

    #[test]
    fn frames_can_be_downscaled() {
        let f = Animation::from_bytes(gif(2).into(), Some((4, 4)))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert!(f.image.width <= 4 && f.image.height <= 4);
    }
}
