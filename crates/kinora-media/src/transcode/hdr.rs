//! SDR conversion for PQ and HLG sources when FFmpeg was built without zscale.

use ffmpeg_next::{color, ffi, format, frame, software::scaling};
use std::sync::OnceLock;

use crate::Result;

const INPUT_LEVELS: usize = 1024;
const OUTPUT_LEVELS: usize = 4096;

pub(super) struct ToneMap {
    pq: bool,
    scaler: scaling::Context,
}

impl ToneMap {
    pub fn new(pq: bool, width: u32, height: u32, output: format::Pixel) -> Result<Self> {
        let mut scaler = scaling::Context::get(
            format::Pixel::GBRP10LE,
            width,
            height,
            output,
            width,
            height,
            scaling::Flags::BILINEAR,
        )
        .map_err(super::ff)?;
        // SAFETY: the scaling context is uniquely owned and FFmpeg returns a static
        // coefficient table. Use Rec.709 coefficients for the destination YUV samples.
        let status = unsafe {
            let coefficients = ffi::sws_getCoefficients(ffi::SWS_CS_ITU709);
            ffi::sws_setColorspaceDetails(
                scaler.as_mut_ptr(),
                coefficients,
                1,
                coefficients,
                0,
                0,
                1 << 16,
                1 << 16,
            )
        };
        if status < 0 {
            return Err(super::ff(ffmpeg_next::Error::from(status)));
        }
        Ok(Self { pq, scaler })
    }

    pub fn frame(&mut self, input: &mut frame::Video) -> Result<frame::Video> {
        let lut = tables(self.pq);
        let width = input.width() as usize;
        let height = input.height() as usize;
        let strides = [input.stride(0), input.stride(1), input.stride(2)];
        // A writable copy is required: the filter can still reference the same AVFrame data.
        let mut sdr = frame::Video::new(format::Pixel::GBRP10LE, input.width(), input.height());
        let out_strides = [sdr.stride(0), sdr.stride(1), sdr.stride(2)];
        let mut row = vec![[0u16; 3]; width];
        for y in 0..height {
            let [g, b, r] = std::array::from_fn(|plane| {
                let start = y * strides[plane];
                &input.data(plane)[start..start + width * 2]
            });
            for (x, rgb) in row.iter_mut().enumerate() {
                let linear = |plane: &[u8]| {
                    let start = 2 * x;
                    let index = u16::from_le_bytes([plane[start], plane[start + 1]]) as usize;
                    lut.0[index.min(INPUT_LEVELS - 1)]
                };
                let (r, g, b) = (linear(r), linear(g), linear(b));
                // Linear Rec.2020 to Rec.709, then a luminance-preserving highlight rolloff.
                let lum = 0.2627 * r + 0.6780 * g + 0.0593 * b;
                let gain = (1.0 + lum).recip();
                let out = [
                    -0.1246 * r + 1.1329 * g - 0.0083 * b,
                    -0.0182 * r - 0.1006 * g + 1.1187 * b,
                    1.6605 * r - 0.5876 * g - 0.0728 * b,
                ];
                for (dest, value) in rgb.iter_mut().zip(out) {
                    *dest = lut.1
                        [((value * gain).clamp(0.0, 1.0) * (OUTPUT_LEVELS - 1) as f32) as usize];
                }
            }
            for (plane, stride) in out_strides.into_iter().enumerate() {
                let start = y * stride;
                for (dest, pixel) in sdr.data_mut(plane)[start..start + 2 * width]
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(&row)
                {
                    dest.copy_from_slice(&pixel[plane].to_le_bytes());
                }
            }
        }
        let mut output = frame::Video::empty();
        self.scaler.run(&sdr, &mut output).map_err(super::ff)?;
        output.set_pts(input.pts());
        output.set_color_space(color::Space::BT709);
        output.set_color_range(color::Range::MPEG);
        output.set_color_primaries(color::Primaries::BT709);
        output.set_color_transfer_characteristic(color::TransferCharacteristic::BT709);
        Ok(output)
    }
}

type Tables = ([f32; INPUT_LEVELS], [u16; OUTPUT_LEVELS]);

fn tables(pq: bool) -> &'static Tables {
    static PQ: OnceLock<Tables> = OnceLock::new();
    static HLG: OnceLock<Tables> = OnceLock::new();
    (if pq { &PQ } else { &HLG }).get_or_init(|| {
        let decode = std::array::from_fn(|i| {
            let signal = i as f32 / (INPUT_LEVELS - 1) as f32;
            if pq {
                // ST 2084 EOTF, in multiples of 100 nits.
                let p = signal.powf(32.0 / 2523.0);
                100.0
                    * ((p - 0.8359375).max(0.0) / (18.851563 - 18.6875 * p)).powf(16384.0 / 2610.0)
            } else {
                // HLG inverse OETF and nominal 1000-nit display OOTF.
                let scene = if signal <= 0.5 {
                    signal * signal / 3.0
                } else {
                    (((signal - 0.559_910_7) / 0.178_832_77).exp() + 0.284_668_92) / 12.0
                };
                10.0 * scene.powf(1.2)
            }
        });
        let encode = std::array::from_fn(|i| {
            let v = i as f32 / (OUTPUT_LEVELS - 1) as f32;
            let signal = if v < 0.018 {
                4.5 * v
            } else {
                1.099 * v.powf(0.45) - 0.099
            };
            (signal * (INPUT_LEVELS - 1) as f32).round() as u16
        });
        (decode, encode)
    })
}
