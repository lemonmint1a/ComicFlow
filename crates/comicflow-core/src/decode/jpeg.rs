//! JPEG decoding with decode-to-fit scaling.
//!
//! The decoder picks the coarsest IDCT scale (1/8, 1/4, 1/2, 1) that still
//! satisfies the requested pixel budget. This keeps the CPU buffer and the
//! upload texture small even for 48MP photos.

use std::fmt;
use std::io::Cursor;
use std::path::Path;
use std::time::Instant;

use super::resample::{resize_bilinear, resize_filtered};
use super::{
    ImageData, Interpolation, MAX_DECODE_BYTES, MAX_SOURCE_PIXELS, PixelData, Size, interpolation,
};

#[derive(Debug)]
pub struct DecodeError {
    message: String,
    /// The input was valid but exceeded a resource limit. Retrying with a
    /// platform codec would bypass the same limit, so `decode_named_bytes`
    /// must not use its WIC fallback.
    skip_fallback: bool,
}

impl DecodeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            skip_fallback: false,
        }
    }

    /// A policy/resource-limit error that the WIC fallback must not retry.
    pub fn resource_limit(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            skip_fallback: true,
        }
    }

    pub fn allows_fallback(&self) -> bool {
        !self.skip_fallback
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DecodeError {}

impl From<std::io::Error> for DecodeError {
    fn from(value: std::io::Error) -> Self {
        Self::new(value.to_string())
    }
}

impl From<jpeg_decoder::Error> for DecodeError {
    fn from(value: jpeg_decoder::Error) -> Self {
        Self::new(value.to_string())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DecodeStats {
    pub source: Size,
    pub output: Size,
    /// JPEG DCT divisor (1 when no DCT scaling was used).
    pub divisor: u32,
    /// True when the decoded pixels were resampled to fit the target.
    pub resampled: bool,
    pub decode_ms: f64,
}

/// Decode a JPEG file, capping the output at roughly `max_pixels` and at
/// `max_side` pixels per axis (the GPU texture limit).
pub fn decode_jpeg_file(
    path: impl AsRef<Path>,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let path = path.as_ref();
    let bytes = super::read_file_limited(path)?;
    decode_jpeg(&bytes, max_pixels, max_side)
}

/// Decode JPEG bytes, capping the output at roughly `max_pixels` and at
/// `max_side` pixels per axis (the GPU texture limit).
pub fn decode_jpeg(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));

    decoder.read_info()?;
    let info = decoder
        .info()
        .ok_or_else(|| DecodeError::new("JPEG 헤더를 읽지 못했습니다"))?;
    let source = Size::new(u32::from(info.width), u32::from(info.height));
    if source.w == 0 || source.h == 0 {
        return Err(DecodeError::new("JPEG 크기가 0입니다"));
    }
    if source.area() > MAX_SOURCE_PIXELS {
        return Err(DecodeError::resource_limit(format!(
            "JPEG가 너무 큽니다 ({}×{}, 최대 {} MP)",
            source.w,
            source.h,
            MAX_SOURCE_PIXELS / 1_000_000
        )));
    }
    let source_area = source.area().max(1);

    let max_pixels = max_pixels.max(1);
    let max_side = max_side.max(1);
    let mut divisor = 1u32;
    while divisor < 8 && source_area / u64::from(divisor * divisor) > max_pixels {
        divisor *= 2;
    }
    while divisor < 8 && (source.w / divisor > max_side || source.h / divisor > max_side) {
        divisor *= 2;
    }

    // A crafted JPEG can declare huge dimensions without a large file. Bound
    // both the decoder's native buffer and the RGB buffer we build from it.
    let scaled_w = u64::from(source.w.div_ceil(divisor));
    let scaled_h = u64::from(source.h.div_ceil(divisor));
    let peak_bytes = scaled_w
        .checked_mul(scaled_h)
        .and_then(|pixels| {
            let decoded = pixels.checked_mul(info.pixel_format.pixel_bytes() as u64)?;
            let rgb = pixels.checked_mul(3)?;
            decoded.checked_add(rgb)
        })
        .ok_or_else(|| DecodeError::resource_limit("JPEG 크기가 너무 큽니다"))?;
    if peak_bytes > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "JPEG 디코드 버퍼가 너무 큽니다 ({} MB, 최대 {} MB)",
            peak_bytes / (1024 * 1024),
            MAX_DECODE_BYTES / (1024 * 1024)
        )));
    }

    if divisor > 1 {
        let requested_w = (source.w / divisor).max(1).min(u32::from(u16::MAX)) as u16;
        let requested_h = (source.h / divisor).max(1).min(u32::from(u16::MAX)) as u16;
        decoder.scale(requested_w, requested_h)?;
    }

    let pixels = decoder.decode()?;
    let out_info = decoder
        .info()
        .ok_or_else(|| DecodeError::new("JPEG 디코드 결과를 읽지 못했습니다"))?;
    let output = Size::new(u32::from(out_info.width), u32::from(out_info.height));

    let rgb = match out_info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => pixels,
        jpeg_decoder::PixelFormat::L8 => pixels.iter().flat_map(|v| [*v, *v, *v]).collect(),
        // Lossless 9..16-bit grayscale is returned as native-endian u16
        // samples without scaling. jpeg-decoder does not expose the frame
        // precision, so read it from the SOF marker: 12-bit samples need a
        // >>4 to reach 8 bits, while 16-bit samples need >>8. Taking one byte
        // directly would either fail the 3-byte length check (L16 emits two
        // bytes per pixel) or throw away most of the dynamic range.
        jpeg_decoder::PixelFormat::L16 => {
            let precision = jpeg_precision(bytes).unwrap_or(12).clamp(8, 16);
            let shift = precision - 8;
            pixels
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| ((u16::from_ne_bytes(*pair) >> shift).min(255)) as u8)
                .flat_map(|value| [value, value, value])
                .collect()
        }
        jpeg_decoder::PixelFormat::CMYK32 => cmyk_to_rgb(&pixels),
    };

    let expected = output.area() as usize * 3;
    if rgb.len() < expected {
        return Err(DecodeError::new(format!(
            "JPEG 픽셀 크기가 올바르지 않습니다 ({} < {expected})",
            rgb.len()
        )));
    }
    let mut rgb = rgb;
    rgb.truncate(expected);

    // DCT scaling stops at 1/8. Very long webtoon pages (or thumbnails) may
    // still exceed the budget, so finish with one bilinear pass.
    let (target, resampled) = output.fit_budget(max_pixels, max_side);
    let filter = interpolation();
    if resampled {
        let source_bytes = rgb.len() as u64;
        let target_bytes = target.area().saturating_mul(3);
        let resize_copy_bytes = if filter == Interpolation::Bilinear {
            0
        } else {
            source_bytes
        };
        let peak_bytes = source_bytes
            .saturating_add(target_bytes)
            .saturating_add(resize_copy_bytes);
        if peak_bytes > MAX_DECODE_BYTES {
            return Err(DecodeError::resource_limit(format!(
                "JPEG 리샘플 버퍼가 너무 큽니다 ({} MB, 최대 {} MB)",
                peak_bytes / (1024 * 1024),
                MAX_DECODE_BYTES / (1024 * 1024)
            )));
        }
    }
    let rgb = if resampled {
        if filter == Interpolation::Bilinear {
            resize_bilinear(&rgb, output.w, output.h, 3, target.w, target.h)
        } else {
            resize_filtered(&rgb, output.w, output.h, 3, target.w, target.h, filter)
        }
        .ok_or_else(|| DecodeError::new("JPEG 리샘플 크기가 올바르지 않습니다"))?
    } else {
        rgb
    };

    let stats = DecodeStats {
        source,
        output: target,
        divisor,
        resampled,
        decode_ms: started.elapsed().as_secs_f64() * 1000.0,
    };

    let mut image = ImageData::new(target, PixelData::Rgb8(rgb), "JPEG");
    image.is_preview = divisor > 1 || resampled;
    Ok((image, stats))
}

/// Read the sample precision from a JPEG SOF marker. Only used for the
/// lossless grayscale (`L16`) path, whose samples are not normalized to 8 bit.
fn jpeg_precision(bytes: &[u8]) -> Option<u8> {
    let mut offset = 2usize; // skip SOI
    while offset + 1 < bytes.len() {
        if bytes[offset] != 0xFF {
            return None;
        }
        // JPEG permits any number of 0xFF fill bytes before a marker
        // (`0xFF 0xFF 0xC0`), not just the single 0xFF prefix.
        let mut marker_offset = offset + 1;
        while marker_offset < bytes.len() && bytes[marker_offset] == 0xFF {
            marker_offset += 1;
        }
        if marker_offset >= bytes.len() {
            return None;
        }
        let marker = bytes[marker_offset];
        if matches!(marker, 0xD8 | 0xD9 | 0x01 | 0xD0..=0xD7) {
            offset = marker_offset + 1;
            continue;
        }
        if marker_offset + 3 > bytes.len() {
            return None;
        }
        let length = usize::from(u16::from_be_bytes([
            bytes[marker_offset + 1],
            bytes[marker_offset + 2],
        ]));
        if length < 2 || marker_offset + 1 + length > bytes.len() {
            return None;
        }
        if matches!(
            marker,
            0xC0 | 0xC1
                | 0xC2
                | 0xC3
                | 0xC5
                | 0xC6
                | 0xC7
                | 0xC9
                | 0xCA
                | 0xCB
                | 0xCD
                | 0xCE
                | 0xCF
        ) {
            return bytes.get(marker_offset + 3).copied();
        }
        if marker == 0xDA {
            return None;
        }
        offset = marker_offset + 1 + length;
    }
    None
}

/// `jpeg-decoder` already converts Adobe/JPEG CMYK and YCCK to four inverted
/// samples (`255-C`, `255-M`, `255-Y`, `255-K`). Standard multiplicative
/// conversion is therefore `R = C' * K' / 255`, not `255 - (C + K)`.
fn cmyk_to_rgb(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 4 * 3);
    for pixel in data.as_chunks::<4>().0 {
        let c = u16::from(pixel[0]);
        let m = u16::from(pixel[1]);
        let y = u16::from(pixel[2]);
        let k = u16::from(pixel[3]);
        out.push(((c * k + 127) / 255) as u8);
        out.push(((m * k + 127) / 255) as u8);
        out.push(((y * k + 127) / 255) as u8);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_JPEG: &[u8] = include_bytes!("../../tests/assets/tiny.jpg");

    #[test]
    fn cmyk_uses_multiplicative_conversion() {
        // jpeg-decoder returns inverted C/M/Y/K samples.
        assert_eq!(cmyk_to_rgb(&[255, 0, 0, 255]), vec![255, 0, 0]);
        assert_eq!(cmyk_to_rgb(&[0, 0, 0, 255]), vec![0, 0, 0]);
        assert_eq!(cmyk_to_rgb(&[255, 255, 255, 0]), vec![0, 0, 0]);
    }

    #[test]
    fn reads_sof_sample_precision() {
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x0C];
        jpeg.extend_from_slice(&[0; 8]);
        assert_eq!(jpeg_precision(&jpeg), Some(12));
        // Fill bytes before a marker are legal (`FF FF C0`).
        let mut padded = vec![0xFF, 0xD8, 0xFF, 0xFF, 0xC0, 0x00, 0x0B, 0x0C];
        padded.extend_from_slice(&[0; 8]);
        assert_eq!(jpeg_precision(&padded), Some(12));
        assert_eq!(jpeg_precision(TINY_JPEG), Some(8));
    }

    #[test]
    fn decodes_tiny_jpeg() {
        let (image, stats) = decode_jpeg(TINY_JPEG, 16 * 16, 8192).expect("decode");
        assert_eq!(stats.source, Size::new(16, 16));
        assert_eq!(image.size, Size::new(16, 16));
        assert_eq!(image.pixels.channels(), 3);
        assert_eq!(image.nbytes(), 16 * 16 * 3);
        assert!(!image.is_preview);
    }

    #[test]
    fn caps_output_pixels() {
        let (image, stats) = decode_jpeg(TINY_JPEG, 64, 8192).expect("decode");
        assert!(stats.divisor >= 2);
        assert_eq!(image.size, Size::new(8, 8));
        assert_eq!(image.nbytes(), 8 * 8 * 3);
        assert!(image.is_preview);
    }

    #[test]
    fn caps_texture_side() {
        let (image, stats) = decode_jpeg(TINY_JPEG, 16 * 16, 4).expect("decode");
        assert!(stats.divisor >= 4);
        assert!(image.size.w <= 4);
        assert!(image.size.h <= 4);
    }

    #[test]
    fn resamples_below_the_dct_floor() {
        let (image, stats) = decode_jpeg(TINY_JPEG, 16 * 16, 1).expect("decode");
        assert_eq!(stats.divisor, 8);
        assert!(stats.resampled);
        assert_eq!(image.size, Size::new(1, 1));
        assert_eq!(image.nbytes(), 3);
    }
}
