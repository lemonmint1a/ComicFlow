//! PNG decoding with a display-size resample.
//!
//! PNG cannot be DCT-scaled, so the image is decoded once (8-bit, palette and
//! tRNS expanded) and then bilinearly resampled when it exceeds the budget.

use std::io::Cursor;
use std::path::Path;
use std::time::Instant;

use super::jpeg::{DecodeError, DecodeStats};
use super::resample::{resize_bilinear, resize_filtered};
use super::{
    ImageData, Interpolation, MAX_DECODE_BYTES, MAX_SOURCE_PIXELS, PixelData, Size, interpolation,
};

impl From<png::DecodingError> for DecodeError {
    fn from(value: png::DecodingError) -> Self {
        // A limit hit is a policy decision; retrying through WIC would let
        // the same input bypass the PNG decoder's allocation cap.
        if matches!(value, png::DecodingError::LimitsExceeded) {
            DecodeError::resource_limit(value.to_string())
        } else {
            DecodeError::new(value.to_string())
        }
    }
}

pub fn decode_png_file(
    path: impl AsRef<Path>,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let path = path.as_ref();
    let bytes = super::read_file_limited(path)?;
    decode_png(&bytes, max_pixels, max_side)
}

pub fn decode_png(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();

    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    // Keep 16-bit samples; the app can display Rgb16/Rgba16 directly and
    // stripping here permanently discarded a 16-bit PNG's extra precision.
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info()?;

    let (width, height) = reader.info().size();
    let source = Size::new(width, height);
    if source.w == 0 || source.h == 0 {
        return Err(DecodeError::new("PNG 크기가 0입니다"));
    }
    if source.area() > MAX_SOURCE_PIXELS {
        return Err(DecodeError::resource_limit(format!(
            "PNG가 너무 큽니다 ({}×{}, 최대 {} MP)",
            source.w,
            source.h,
            MAX_SOURCE_PIXELS / 1_000_000
        )));
    }

    let (target, resampled) = source.fit_budget(max_pixels, max_side);
    let (color_type, bit_depth) = reader.output_color_type();
    let channels = match color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => 0,
    };
    let filter = interpolation();

    // Non-interlaced 8-bit PNGs can be box-filtered while decoding, so the
    // full-resolution bitmap is never materialized. This is the common case for
    // comic archives and cuts the peak by the whole source buffer.
    // The streaming path is an area/box filter. Bicubic/Lanczos (and nearest,
    // which must not blend) go through a full decode and the selected
    // resampler instead.
    if resampled
        && channels != 0
        && bit_depth == png::BitDepth::Eight
        && !reader.info().interlaced
        && filter == Interpolation::Bilinear
    {
        let pixels = decode_png_scaled(&mut reader, source, target, channels)?;
        let pixel_data = if channels == 2 || channels == 4 {
            PixelData::Rgba8(pixels)
        } else {
            PixelData::Rgb8(pixels)
        };
        let stats = DecodeStats {
            source,
            output: target,
            divisor: 1,
            resampled: true,
            decode_ms: started.elapsed().as_secs_f64() * 1000.0,
        };
        let mut image = ImageData::new(target, pixel_data, "PNG");
        image.is_preview = true;
        return Ok((image, stats));
    }

    let buffer_size = reader
        .output_buffer_size()
        .ok_or_else(|| DecodeError::new("PNG 출력 버퍼 크기를 계산하지 못했습니다"))?;
    // 16-bit samples are expanded to Rgb16/Rgba16 and grayscale is expanded to
    // three/four channels, so the decoded buffer and the expansion live at the
    // same time. Check the combined peak, not just the decoder's own buffer:
    // a 16-bit grayscale PNG otherwise reaches ~8 bytes per source pixel.
    let out_channels: u64 = match color_type {
        png::ColorType::Grayscale | png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha | png::ColorType::Rgba | png::ColorType::Indexed => 4,
    };
    let sample_bytes: u64 = if bit_depth == png::BitDepth::Sixteen {
        2
    } else {
        1
    };
    let expanded_bytes = source
        .area()
        .checked_mul(out_channels)
        .and_then(|value| value.checked_mul(sample_bytes))
        .ok_or_else(|| DecodeError::resource_limit("PNG 크기가 너무 큽니다"))?;
    let needs_extra_copy = bit_depth == png::BitDepth::Sixteen
        || matches!(
            color_type,
            png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha
        );
    let base_bytes = if needs_extra_copy {
        (buffer_size as u64).saturating_add(expanded_bytes)
    } else {
        buffer_size as u64
    };
    // The resampler keeps the source alive while allocating its target. The
    // filtered 8-bit path additionally copies the source into an ImageBuffer.
    // A 16-bit RGBA page that passes the source-buffer check can otherwise add
    // another full target buffer and exceed the shared limit.
    let target_bytes = target
        .area()
        .checked_mul(out_channels)
        .and_then(|value| value.checked_mul(sample_bytes))
        .ok_or_else(|| DecodeError::resource_limit("PNG 리샘플 크기가 너무 큽니다"))?;
    let resize_copy_bytes =
        if resampled && bit_depth == png::BitDepth::Eight && filter != Interpolation::Bilinear {
            expanded_bytes
        } else {
            0
        };
    let peak_bytes = if resampled {
        base_bytes
            .saturating_add(target_bytes)
            .saturating_add(resize_copy_bytes)
    } else {
        base_bytes
    };
    if peak_bytes > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "PNG 디코드 버퍼가 너무 큽니다 ({} MB, 최대 {} MB)",
            peak_bytes / (1024 * 1024),
            MAX_DECODE_BYTES / (1024 * 1024)
        )));
    }
    let mut buffer = vec![0u8; buffer_size];
    let info = reader.next_frame(&mut buffer)?;

    let buffer_len = info.buffer_size();
    if info.bit_depth == png::BitDepth::Sixteen {
        let pixels = png16_pixel_data(
            &buffer[..buffer_len],
            info.color_type,
            source,
            target,
            resampled,
        )?;
        let stats = DecodeStats {
            source,
            output: target,
            divisor: 1,
            resampled,
            decode_ms: started.elapsed().as_secs_f64() * 1000.0,
        };
        let mut image = ImageData::new(target, pixels, "PNG");
        image.is_preview = resampled;
        return Ok((image, stats));
    }

    let (pixels, channels) = match info.color_type {
        // Move the row buffer instead of copying it: this keeps the decoder at
        // a single full-resolution copy until the optional resample.
        png::ColorType::Rgb => {
            buffer.truncate(buffer_len);
            (buffer, 3)
        }
        png::ColorType::Rgba => {
            buffer.truncate(buffer_len);
            (buffer, 4)
        }
        png::ColorType::Grayscale => (expand_gray(&buffer[..buffer_len]), 3),
        png::ColorType::GrayscaleAlpha => (expand_gray_alpha(&buffer[..buffer_len]), 4),
        png::ColorType::Indexed => {
            return Err(DecodeError::new(
                "PNG 팔레트 변환이 완료되지 않았습니다 (EXPAND 실패)",
            ));
        }
    };

    let expected = source.area() as usize * channels;
    if pixels.len() < expected {
        return Err(DecodeError::new(format!(
            "PNG 픽셀 크기가 올바르지 않습니다 ({} < {expected})",
            pixels.len()
        )));
    }

    let filter = interpolation();
    let pixels = if resampled {
        if filter == Interpolation::Bilinear {
            resize_bilinear(&pixels, source.w, source.h, channels, target.w, target.h)
        } else {
            resize_filtered(
                &pixels, source.w, source.h, channels, target.w, target.h, filter,
            )
        }
        .ok_or_else(|| DecodeError::new("PNG 리샘플 크기가 올바르지 않습니다"))?
    } else {
        pixels
    };

    let pixel_data = if channels == 4 {
        PixelData::Rgba8(pixels)
    } else {
        PixelData::Rgb8(pixels)
    };

    let stats = DecodeStats {
        source,
        output: target,
        divisor: 1,
        resampled,
        decode_ms: started.elapsed().as_secs_f64() * 1000.0,
    };

    let mut image = ImageData::new(target, pixel_data, "PNG");
    image.is_preview = resampled;
    Ok((image, stats))
}

/// Decode rows and box-filter them into `target` without a full-size buffer.
///
/// Source rows are accumulated into one target row at a time. Horizontal and
/// vertical averages are rounded independently, which is plenty for display
/// scaling and keeps memory at `target_pixels + one source row`.
fn decode_png_scaled(
    reader: &mut png::Reader<Cursor<&[u8]>>,
    source: Size,
    target: Size,
    channels: usize,
) -> Result<Vec<u8>, DecodeError> {
    let sw = source.w as usize;
    let sh = source.h as usize;
    let tw = target.w as usize;
    let th = target.h as usize;
    let out_channels = match channels {
        1 => 3,
        2 => 4,
        n => n,
    };

    let mut x_ranges = Vec::with_capacity(tw);
    for x in 0..tw {
        let start = x * sw / tw;
        let end = ((x + 1) * sw / tw).max(start + 1).min(sw);
        x_ranges.push((start, end));
    }
    let x_counts: Vec<u64> = x_ranges
        .iter()
        .map(|&(start, end)| (end - start) as u64)
        .collect();
    let mut row_ends = Vec::with_capacity(th);
    for y in 0..th {
        let start = y * sh / th;
        let end = ((y + 1) * sh / th).max(start + 1).min(sh);
        row_ends.push(end);
    }

    let mut out = vec![0u8; tw * th * out_channels];
    let mut acc = vec![0u64; tw * out_channels];
    let mut row_count = 0u64;
    let mut target_y = 0usize;

    for sy in 0..sh {
        let row = reader
            .next_row()?
            .ok_or_else(|| DecodeError::new("PNG 행 데이터가 예상보다 짧습니다"))?;
        let data = row.data();
        if data.len() < sw * channels {
            return Err(DecodeError::new("PNG 행 버퍼가 잘렸습니다"));
        }

        match channels {
            1 => {
                for (x, &(start, end)) in x_ranges.iter().enumerate() {
                    // u64: a 16M-pixel-wide row exceeds u32 when summed.
                    let sum: u64 = data[start..end].iter().map(|&value| u64::from(value)).sum();
                    let base = x * 3;
                    acc[base] += sum;
                    acc[base + 1] += sum;
                    acc[base + 2] += sum;
                }
            }
            2 => {
                for (x, &(start, end)) in x_ranges.iter().enumerate() {
                    let (mut gray, mut alpha) = (0u64, 0u64);
                    for pair in data[start * 2..end * 2].as_chunks::<2>().0 {
                        gray += u64::from(pair[0]);
                        alpha += u64::from(pair[1]);
                    }
                    let base = x * 4;
                    acc[base] += gray;
                    acc[base + 1] += gray;
                    acc[base + 2] += gray;
                    acc[base + 3] += alpha;
                }
            }
            3 => {
                for (x, &(start, end)) in x_ranges.iter().enumerate() {
                    let (mut r, mut g, mut b) = (0u64, 0u64, 0u64);
                    for pixel in data[start * 3..end * 3].as_chunks::<3>().0 {
                        r += u64::from(pixel[0]);
                        g += u64::from(pixel[1]);
                        b += u64::from(pixel[2]);
                    }
                    let base = x * 3;
                    acc[base] += r;
                    acc[base + 1] += g;
                    acc[base + 2] += b;
                }
            }
            _ => {
                for (x, &(start, end)) in x_ranges.iter().enumerate() {
                    let (mut r, mut g, mut b, mut a) = (0u64, 0u64, 0u64, 0u64);
                    for pixel in data[start * 4..end * 4].as_chunks::<4>().0 {
                        r += u64::from(pixel[0]);
                        g += u64::from(pixel[1]);
                        b += u64::from(pixel[2]);
                        a += u64::from(pixel[3]);
                    }
                    let base = x * 4;
                    acc[base] += r;
                    acc[base + 1] += g;
                    acc[base + 2] += b;
                    acc[base + 3] += a;
                }
            }
        }

        row_count += 1;
        if sy + 1 == row_ends[target_y] {
            let out_base = target_y * tw * out_channels;
            for (index, sum) in acc.iter_mut().enumerate() {
                let x = index / out_channels;
                let count = x_counts[x] * row_count;
                out[out_base + index] = ((*sum + count / 2) / count).min(255) as u8;
                *sum = 0;
            }
            row_count = 0;
            target_y += 1;
            if target_y >= th {
                break;
            }
        }
    }

    Ok(out)
}

/// Convert the big-endian 16-bit PNG samples the decoder returns into the
/// compact Rgb16/Rgba16 representation instead of throwing away the low byte.
fn png16_pixel_data(
    bytes: &[u8],
    color: png::ColorType,
    source: Size,
    target: Size,
    resampled: bool,
) -> Result<PixelData, DecodeError> {
    // Expand grayscale directly from the byte slice. Building a full `Vec<u16>`
    // first and then expanding it doubles the peak for 16-bit grayscale pages.
    let (mut samples, channels): (Vec<u16>, usize) = match color {
        png::ColorType::Rgb => (
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|chunk| u16::from_be_bytes(*chunk))
                .collect(),
            3usize,
        ),
        png::ColorType::Rgba => (
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|chunk| u16::from_be_bytes(*chunk))
                .collect(),
            4usize,
        ),
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(bytes.len() / 2 * 3);
            for chunk in bytes.as_chunks::<2>().0 {
                let value = u16::from_be_bytes(*chunk);
                out.extend_from_slice(&[value, value, value]);
            }
            (out, 3)
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(bytes.len());
            for chunk in bytes.as_chunks::<4>().0 {
                let gray = u16::from_be_bytes([chunk[0], chunk[1]]);
                let alpha = u16::from_be_bytes([chunk[2], chunk[3]]);
                out.extend_from_slice(&[gray, gray, gray, alpha]);
            }
            (out, 4)
        }
        png::ColorType::Indexed => {
            return Err(DecodeError::new(
                "16-bit PNG 팔레트 변환이 완료되지 않았습니다",
            ));
        }
    };
    let expected = source.area() as usize * channels;
    if samples.len() < expected {
        return Err(DecodeError::new(format!(
            "PNG 16-bit 픽셀 크기가 올바르지 않습니다 ({} < {expected})",
            samples.len()
        )));
    }
    samples.truncate(expected);
    if resampled && source != target {
        let filter = interpolation().image_filter();
        let resized = if channels == 4 {
            let image = image::ImageBuffer::<image::Rgba<u16>, Vec<u16>>::from_raw(
                source.w, source.h, samples,
            )
            .ok_or_else(|| DecodeError::new("PNG 16-bit RGBA 버퍼가 올바르지 않습니다"))?;
            image::imageops::resize(&image, target.w, target.h, filter).into_raw()
        } else {
            let image = image::ImageBuffer::<image::Rgb<u16>, Vec<u16>>::from_raw(
                source.w, source.h, samples,
            )
            .ok_or_else(|| DecodeError::new("PNG 16-bit RGB 버퍼가 올바르지 않습니다"))?;
            image::imageops::resize(&image, target.w, target.h, filter).into_raw()
        };
        samples = resized;
    }
    Ok(if channels == 4 {
        PixelData::Rgba16(samples)
    } else {
        PixelData::Rgb16(samples)
    })
}

fn expand_gray(data: &[u8]) -> Vec<u8> {
    data.iter()
        .flat_map(|value| [*value, *value, *value])
        .collect()
}

fn expand_gray_alpha(data: &[u8]) -> Vec<u8> {
    data.as_chunks::<2>()
        .0
        .iter()
        .flat_map(|pair| [pair[0], pair[0], pair[0], pair[1]])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_PNG: &[u8] = include_bytes!("../../tests/assets/tiny.png");

    #[test]
    fn sixteen_bit_png_keeps_precision() {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, 2, 1);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Sixteen);
            let mut writer = encoder.write_header().unwrap();
            let samples: [u16; 6] = [0x1234, 0xabcd, 0xffff, 0x0102, 0x0304, 0x0506];
            let bytes: Vec<u8> = samples
                .iter()
                .flat_map(|value| value.to_be_bytes())
                .collect();
            writer.write_image_data(&bytes).unwrap();
        }
        let (image, stats) = decode_png(&out, 16 * 16, 8192).expect("decode 16-bit PNG");
        assert_eq!(stats.source, Size::new(2, 1));
        let PixelData::Rgb16(pixels) = image.pixels else {
            panic!("expected Rgb16");
        };
        assert_eq!(
            &pixels[..6],
            &[0x1234, 0xabcd, 0xffff, 0x0102, 0x0304, 0x0506]
        );
    }

    #[test]
    fn sixteen_bit_grayscale_expands_from_bytes() {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, 2, 1);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::Sixteen);
            let mut writer = encoder.write_header().unwrap();
            let samples: [u16; 2] = [0x1234, 0xabcd];
            let bytes: Vec<u8> = samples
                .iter()
                .flat_map(|value| value.to_be_bytes())
                .collect();
            writer.write_image_data(&bytes).unwrap();
        }
        let (image, stats) = decode_png(&out, 16 * 16, 8192).expect("decode 16-bit gray PNG");
        assert_eq!(stats.source, Size::new(2, 1));
        let PixelData::Rgb16(pixels) = image.pixels else {
            panic!("expected Rgb16");
        };
        assert_eq!(
            &pixels[..6],
            &[0x1234, 0x1234, 0x1234, 0xabcd, 0xabcd, 0xabcd]
        );
    }

    #[test]
    fn decodes_tiny_png() {
        let (image, stats) = decode_png(TINY_PNG, 16 * 16, 8192).expect("decode");
        assert_eq!(stats.source, Size::new(16, 16));
        assert_eq!(image.size, Size::new(16, 16));
        assert_eq!(image.pixels.channels(), 3);
        assert!(!stats.resampled);
    }

    #[test]
    fn rejects_oversized_interlaced_png_before_allocation() {
        // 12000x12000 RGBA Adam7 is 144 MP (under the source cap) but its
        // full-frame buffer is 576 MB, above MAX_DECODE_BYTES (512 MB).
        let bytes = include_bytes!("../../tests/assets/huge.png");
        let error = decode_png(bytes, 4_000_000, 8192).unwrap_err();
        assert!(error.to_string().contains("너무 큽니다"), "{error}");
    }

    #[test]
    fn resizes_to_pixel_budget() {
        let (image, stats) = decode_png(TINY_PNG, 64, 8192).expect("decode");
        assert!(stats.resampled);
        assert_eq!(image.size, Size::new(8, 8));
        assert_eq!(image.nbytes(), 8 * 8 * 3);
    }

    #[test]
    fn caps_texture_side() {
        let (image, stats) = decode_png(TINY_PNG, 16 * 16, 4).expect("decode");
        assert!(stats.resampled);
        assert!(image.size.w <= 4);
        assert!(image.size.h <= 4);
    }

    fn encode(color: png::ColorType, width: u32, height: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(color);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(data).unwrap();
        }
        out
    }

    fn rgb_at(image: &ImageData, x: usize, y: usize) -> [u8; 3] {
        let PixelData::Rgb8(data) = &image.pixels else {
            panic!("expected RGB");
        };
        let base = (y * image.size.w as usize + x) * 3;
        [data[base], data[base + 1], data[base + 2]]
    }

    #[test]
    fn streaming_scale_averages_rgb_columns() {
        let mut data = Vec::new();
        for _ in 0..8 {
            for x in 0..8 {
                if x < 4 {
                    data.extend_from_slice(&[255, 0, 0]);
                } else {
                    data.extend_from_slice(&[0, 0, 255]);
                }
            }
        }
        let bytes = encode(png::ColorType::Rgb, 8, 8, &data);
        let (image, stats) = decode_png(&bytes, 16, 8192).expect("decode");
        assert!(stats.resampled);
        assert_eq!(image.size, Size::new(4, 4));
        assert_eq!(rgb_at(&image, 0, 0), [255, 0, 0]);
        assert_eq!(rgb_at(&image, 1, 3), [255, 0, 0]);
        assert_eq!(rgb_at(&image, 2, 0), [0, 0, 255]);
        assert_eq!(rgb_at(&image, 3, 3), [0, 0, 255]);
    }

    #[test]
    fn streaming_scale_preserves_rgba_alpha() {
        let mut data = Vec::new();
        for _ in 0..8 {
            for _ in 0..8 {
                data.extend_from_slice(&[0, 255, 0, 128]);
            }
        }
        let bytes = encode(png::ColorType::Rgba, 8, 8, &data);
        let (image, stats) = decode_png(&bytes, 16, 8192).expect("decode");
        assert!(stats.resampled);
        assert_eq!(image.size, Size::new(4, 4));
        let PixelData::Rgba8(data) = &image.pixels else {
            panic!("expected RGBA");
        };
        for pixel in data.as_chunks::<4>().0 {
            assert_eq!(pixel, &[0, 255, 0, 128]);
        }
    }

    #[test]
    fn streaming_scale_expands_grayscale_to_rgb() {
        let data = vec![100u8; 8 * 8];
        let bytes = encode(png::ColorType::Grayscale, 8, 8, &data);
        let (image, stats) = decode_png(&bytes, 16, 8192).expect("decode");
        assert!(stats.resampled);
        assert_eq!(image.size, Size::new(4, 4));
        assert_eq!(rgb_at(&image, 0, 0), [100, 100, 100]);
        assert_eq!(rgb_at(&image, 3, 3), [100, 100, 100]);
    }
}
