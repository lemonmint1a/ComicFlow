//! Portable Float Map (PFM) decoding.
//!
//! PFM stores little-endian (negative scale) or big-endian (positive scale)
//! 32-bit floats, with rows ordered bottom-to-top. It is a scene-referred
//! format, so the decoder returns [`PixelData::RgbF32`].

use std::time::Instant;

use image::DynamicImage;

use super::jpeg::{DecodeError, DecodeStats};
use super::{ImageData, MAX_DECODE_BYTES, MAX_SOURCE_PIXELS, PixelData, Size};

pub fn decode_pfm(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();
    let mut cursor = 0usize;

    let magic = next_line(bytes, &mut cursor)?;
    let color = match magic.trim() {
        "PF" => true,
        "Pf" => false,
        other => {
            return Err(DecodeError::new(format!(
                "PFM 매직 넘버가 올바르지 않습니다: {other}"
            )));
        }
    };

    let dimensions = next_line(bytes, &mut cursor)?;
    let mut fields = dimensions.split_whitespace();
    let width: u32 = fields
        .next()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| DecodeError::new("PFM 너비를 읽지 못했습니다"))?;
    let height: u32 = fields
        .next()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| DecodeError::new("PFM 높이를 읽지 못했습니다"))?;
    let scale: f32 = next_line(bytes, &mut cursor)?
        .trim()
        .parse()
        .map_err(|_| DecodeError::new("PFM 스케일을 읽지 못했습니다"))?;

    let source = Size::new(width, height);
    if source.w == 0 || source.h == 0 {
        return Err(DecodeError::new("PFM 크기가 0입니다"));
    }
    if source.area() > MAX_SOURCE_PIXELS {
        return Err(DecodeError::resource_limit(format!(
            "이미지가 너무 큽니다 ({}×{}, 최대 {} MP)",
            source.w,
            source.h,
            MAX_SOURCE_PIXELS / 1_000_000
        )));
    }

    let channels = if color { 3usize } else { 1usize };

    // The final buffer is always scene-referred RGB f32 (12 bytes per pixel).
    // Check it before allocating: MAX_SOURCE_PIXELS alone would allow a 200 MP
    // color map to pin 2.4 GB when decoded directly into RGB.
    let (target, resampled) = source.fit_budget(max_pixels, max_side);
    let out_values = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or_else(|| DecodeError::resource_limit("PFM 크기가 너무 큽니다"))?;
    let out_bytes = (out_values as u64)
        .checked_mul(4)
        .ok_or_else(|| DecodeError::resource_limit("PFM 크기가 너무 큽니다"))?;
    let target_bytes = target
        .area()
        .checked_mul(12)
        .ok_or_else(|| DecodeError::resource_limit("PFM 리샘플 크기가 너무 큽니다"))?;
    let peak_bytes = out_bytes.saturating_add(if resampled { target_bytes } else { 0 });
    if peak_bytes > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "PFM 디코드 버퍼가 너무 큽니다 ({} MB, 최대 {} MB)",
            peak_bytes / (1024 * 1024),
            MAX_DECODE_BYTES / (1024 * 1024)
        )));
    }

    let row_values = (width as usize)
        .checked_mul(channels)
        .ok_or_else(|| DecodeError::resource_limit("PFM 크기가 너무 큽니다"))?;
    let row_bytes = row_values
        .checked_mul(4)
        .ok_or_else(|| DecodeError::resource_limit("PFM 크기가 너무 큽니다"))?;
    let expected = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| DecodeError::resource_limit("PFM 크기가 너무 큽니다"))?;
    if bytes.len().saturating_sub(cursor) < expected {
        return Err(DecodeError::new(format!(
            "PFM 데이터가 잘렸습니다 ({} < {expected})",
            bytes.len().saturating_sub(cursor)
        )));
    }

    let little_endian = scale.is_sign_negative();
    // PFM's scale is a multiplier, not only an endianness sign. Most files
    // use ±1.0, but ignoring e.g. 2.0 made the image half as bright.
    let scale_factor = if scale.is_finite() && scale != 0.0 {
        scale.abs()
    } else {
        1.0
    };
    // PFM rows are bottom-up. Decode them straight into the final RGB buffer so
    // the source floats are never materialized as a second full-size vector.
    let mut rgb = Vec::with_capacity(out_values);
    for y in (0..height as usize).rev() {
        let row_start = cursor + y * row_bytes;
        let row = &bytes[row_start..row_start + row_bytes];
        for chunk in row.as_chunks::<4>().0 {
            let raw = [chunk[0], chunk[1], chunk[2], chunk[3]];
            let value = if little_endian {
                f32::from_le_bytes(raw)
            } else {
                f32::from_be_bytes(raw)
            } * scale_factor;
            if color {
                rgb.push(value);
            } else {
                rgb.extend_from_slice(&[value, value, value]);
            }
        }
    }

    let data = if resampled {
        let buffer = image::ImageBuffer::<image::Rgb<f32>, Vec<f32>>::from_raw(width, height, rgb)
            .ok_or_else(|| DecodeError::new("PFM 버퍼 크기가 올바르지 않습니다"))?;
        let resized = DynamicImage::ImageRgb32F(buffer).resize_exact(
            target.w,
            target.h,
            super::interpolation().image_filter(),
        );
        match resized {
            DynamicImage::ImageRgb32F(buffer) => buffer.into_raw(),
            _ => return Err(DecodeError::new("PFM 리샘플 결과가 올바르지 않습니다")),
        }
    } else {
        rgb
    };

    let stats = DecodeStats {
        source,
        output: target,
        divisor: 1,
        resampled,
        decode_ms: started.elapsed().as_secs_f64() * 1000.0,
    };

    Ok((
        ImageData::new(target, PixelData::RgbF32(data), "PFM"),
        stats,
    ))
}

fn next_line<'a>(bytes: &'a [u8], cursor: &mut usize) -> Result<&'a str, DecodeError> {
    let start = *cursor;
    let Some(relative_end) = bytes[start..].iter().position(|byte| *byte == b'\n') else {
        return Err(DecodeError::new("PFM 헤더가 잘렸습니다"));
    };
    let end = start + relative_end;
    *cursor = end + 1;
    let line = &bytes[start..end];
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    std::str::from_utf8(line).map_err(|_| DecodeError::new("PFM 헤더가 UTF-8이 아닙니다"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_pfm(little_endian: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"PF\n2 2\n");
        bytes.extend_from_slice(if little_endian { b"-1.0\n" } else { b"1.0\n" });
        // Bottom row first: (1, 0, 0), (2, 0, 0); top row: (3, 0, 0), (4, 0, 0).
        for value in [
            1.0f32, 0.0, 0.0, 2.0, 0.0, 0.0, 3.0, 0.0, 0.0, 4.0, 0.0, 0.0,
        ] {
            if little_endian {
                bytes.extend_from_slice(&value.to_le_bytes());
            } else {
                bytes.extend_from_slice(&value.to_be_bytes());
            }
        }
        bytes
    }

    #[test]
    fn decodes_little_endian_and_flips_rows() {
        let (image, stats) = decode_pfm(&tiny_pfm(true), 100, 100).expect("decode");
        assert_eq!(image.size, Size::new(2, 2));
        assert_eq!(stats.source, Size::new(2, 2));
        let PixelData::RgbF32(data) = image.pixels else {
            panic!("expected float pixels");
        };
        assert_eq!(data[0], 3.0);
        assert_eq!(data[3], 4.0);
        assert_eq!(data[6], 1.0);
        assert_eq!(data[9], 2.0);
    }

    #[test]
    fn applies_the_pfm_scale_factor() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"PF\n1 1\n-2.0\n");
        for value in [1.0f32, 2.0, 3.0] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        let (image, _) = decode_pfm(&bytes, 100, 100).expect("decode");
        let PixelData::RgbF32(data) = image.pixels else {
            panic!("expected float pixels");
        };
        assert_eq!(data, vec![2.0, 4.0, 6.0]);
    }

    #[test]
    fn decodes_big_endian() {
        let (image, _) = decode_pfm(&tiny_pfm(false), 100, 100).expect("decode");
        let PixelData::RgbF32(data) = image.pixels else {
            panic!("expected float pixels");
        };
        assert_eq!(data[0], 3.0);
    }

    #[test]
    fn resamples_float_budget() {
        let (image, stats) = decode_pfm(&tiny_pfm(true), 1, 100).expect("decode");
        assert!(stats.resampled);
        assert_eq!(image.size, Size::new(1, 1));
    }

    #[test]
    fn rejects_maps_over_the_decode_budget() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"PF\n10000 10000\n-1.0\n");
        let error = decode_pfm(&bytes, 4_000_000, 8192).unwrap_err();
        assert!(!error.allows_fallback());
        assert!(error.to_string().contains("너무 큽니다"), "{error}");
    }

    #[test]
    fn rejects_truncated_payload() {
        let mut bytes = tiny_pfm(true);
        bytes.pop();
        assert!(decode_pfm(&bytes, 100, 100).is_err());
    }
}
