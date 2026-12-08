//! Raster decoding through the `image` crate.
//!
//! The listed formats cannot be scaled inside the entropy decoder, so they are
//! decoded once and resampled to the display budget. JPEG keeps its dedicated
//! DCT-scaled path in [`super::jpeg`].

use std::io::Cursor;
use std::time::Instant;

use image::{DynamicImage, ImageReader};

use super::jpeg::{DecodeError, DecodeStats};
use super::{ImageData, MAX_DECODE_BYTES, MAX_SOURCE_PIXELS, PixelData, Size};

impl From<image::ImageError> for DecodeError {
    fn from(value: image::ImageError) -> Self {
        // The `image` crate's limits are the same policy as ours. Treat them as
        // non-retryable so a platform codec cannot decode the same input with
        // a much larger allocation.
        if matches!(&value, image::ImageError::Limits(_)) {
            DecodeError::resource_limit(value.to_string())
        } else {
            DecodeError::new(value.to_string())
        }
    }
}

/// Decode one of the `image`-crate raster formats, guessing the container from
/// its magic bytes.
pub fn decode_raster(
    bytes: &[u8],
    label: &str,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    decode_raster_format(bytes, label, None, max_pixels, max_side)
}

/// Decode with an explicit container format. Formats without a magic signature
/// (TGA, DDS) must use this entry point.
pub fn decode_raster_format(
    bytes: &[u8],
    label: &str,
    format: Option<image::ImageFormat>,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();
    let make_reader = || -> Result<_, DecodeError> {
        let mut reader = match format {
            Some(format) => ImageReader::with_format(Cursor::new(bytes), format),
            None => ImageReader::new(Cursor::new(bytes)).with_guessed_format()?,
        };
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(100_000);
        limits.max_image_height = Some(100_000);
        limits.max_alloc = Some(MAX_DECODE_BYTES);
        reader.limits(limits);
        Ok(reader)
    };

    // Check the header before `decode()` materializes a full-size buffer.
    if let Ok((width, height)) = make_reader()?.into_dimensions() {
        let source = Size::new(width, height);
        if source.area() > MAX_SOURCE_PIXELS {
            return Err(DecodeError::resource_limit(format!(
                "{label}가 너무 큽니다 ({}×{}, 최대 {} MP)",
                source.w,
                source.h,
                MAX_SOURCE_PIXELS / 1_000_000
            )));
        }
    }

    let decoded = make_reader()?.decode()?;
    dynamic_image(decoded, label, max_pixels, max_side, started)
}

/// DDS: the `image` decoder covers DXT/BC compressed surfaces. Legacy
/// uncompressed surfaces are read directly from the header masks.
pub fn decode_dds(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    match decode_uncompressed_dds(bytes, max_pixels, max_side) {
        Ok(Some(decoded)) => Ok(decoded),
        Ok(None) => decode_raster_format(
            bytes,
            "DDS",
            Some(image::ImageFormat::Dds),
            max_pixels,
            max_side,
        ),
        Err(error) => Err(error),
    }
}

fn decode_uncompressed_dds(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<Option<(ImageData, DecodeStats)>, DecodeError> {
    let started = Instant::now();
    if bytes.len() < 128 || &bytes[..4] != b"DDS " {
        return Ok(None);
    }

    let read_u32 = |offset: usize| -> u32 {
        u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    };

    let height = read_u32(12);
    let width = read_u32(16);
    let declared_pitch = read_u32(20) as usize;
    let pixel_flags = read_u32(80);
    let fourcc = &bytes[84..88];
    let bits = read_u32(88);

    const DDPF_FOURCC: u32 = 0x4;
    const DDPF_RGB: u32 = 0x40;
    const DDPF_ALPHAPIXELS: u32 = 0x1;

    if pixel_flags & DDPF_FOURCC != 0 || pixel_flags & DDPF_RGB == 0 {
        return Ok(None);
    }
    if width == 0 || height == 0 {
        return Err(DecodeError::new("DDS 크기가 0입니다"));
    }
    if !matches!(bits, 24 | 32) {
        return Ok(None);
    }
    let _ = fourcc;

    let red_mask = read_u32(92);
    let green_mask = read_u32(96);
    let blue_mask = read_u32(100);
    let alpha_mask = read_u32(104);
    let has_alpha = pixel_flags & DDPF_ALPHAPIXELS != 0 && alpha_mask != 0;

    let bytes_per_pixel = u64::from(bits / 8);
    let source = Size::new(width, height);
    if source.area() > MAX_SOURCE_PIXELS {
        return Err(DecodeError::resource_limit(format!(
            "DDS가 너무 큽니다 ({}×{}, 최대 {} MP)",
            source.w,
            source.h,
            MAX_SOURCE_PIXELS / 1_000_000
        )));
    }
    let out_bytes = source.area() * if has_alpha { 4 } else { 3 };
    if out_bytes > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "DDS 디코드 버퍼가 너무 큽니다 ({} MB, 최대 {} MB)",
            out_bytes / (1024 * 1024),
            MAX_DECODE_BYTES / (1024 * 1024)
        )));
    }
    // Checked arithmetic: a crafted header can declare dimensions whose product
    // would overflow usize and wrap into a small (or bogus) allocation.
    let row_bytes = u64::from(width)
        .checked_mul(bytes_per_pixel)
        .ok_or_else(|| DecodeError::resource_limit("DDS 크기가 너무 큽니다"))?;
    // `dwPitchOrLinearSize` may include row padding. Older writers leave it
    // zero or set it to the total linear size, so only trust a plausible
    // per-row value.
    let row_pitch_u64 =
        if (row_bytes..=row_bytes.saturating_add(1 << 20)).contains(&(declared_pitch as u64)) {
            declared_pitch as u64
        } else {
            row_bytes
        };
    let needed = row_pitch_u64
        .checked_mul(u64::from(height).saturating_sub(1))
        .and_then(|bytes| bytes.checked_add(row_bytes))
        .ok_or_else(|| DecodeError::resource_limit("DDS 크기가 너무 큽니다"))?;
    if needed > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit("DDS 픽셀 데이터가 너무 큽니다"));
    }
    let needed = needed as usize;
    let row_pitch = usize::try_from(row_pitch_u64)
        .map_err(|_| DecodeError::resource_limit("DDS 피치가 너무 큽니다"))?;
    let row_bytes = usize::try_from(row_bytes)
        .map_err(|_| DecodeError::resource_limit("DDS 폭이 너무 큽니다"))?;
    if bytes.len() < 128 + needed {
        return Err(DecodeError::new("DDS 픽셀 데이터가 잘렸습니다"));
    }
    let bytes_per_pixel = bytes_per_pixel as usize;

    let (target, resampled) = source.fit_budget(max_pixels, max_side);
    let mut data = Vec::with_capacity(out_bytes as usize);

    for row_index in 0..height as usize {
        let row_start = 128 + row_index * row_pitch;
        let row = &bytes[row_start..row_start + row_bytes];
        for pixel in row.chunks_exact(bytes_per_pixel) {
            let value = if bytes_per_pixel == 4 {
                u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]])
            } else {
                u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0])
            };
            data.push(extract_mask(value, red_mask));
            data.push(extract_mask(value, green_mask));
            data.push(extract_mask(value, blue_mask));
            if has_alpha {
                data.push(extract_mask(value, alpha_mask));
            }
        }
    }

    let buffer = if has_alpha {
        image::ImageBuffer::<image::Rgba<u8>, Vec<u8>>::from_raw(width, height, data)
            .map(DynamicImage::ImageRgba8)
    } else {
        image::ImageBuffer::<image::Rgb<u8>, Vec<u8>>::from_raw(width, height, data)
            .map(DynamicImage::ImageRgb8)
    }
    .ok_or_else(|| DecodeError::new("DDS 버퍼 크기가 올바르지 않습니다"))?;

    let (mut image, stats) = dynamic_image(buffer, "DDS", max_pixels, max_side, started)?;
    debug_assert_eq!(image.size, target);
    image.is_preview = resampled;
    Ok(Some((image, stats)))
}

/// ICO/CUR: pick the largest entry and decode either the embedded PNG or the
/// DIB payload. WIC has no ICO codec on all Windows builds, so this stays local.
pub fn decode_ico(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();
    if bytes.len() < 6 {
        return Err(DecodeError::new("ICO 헤더가 잘렸습니다"));
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    if count == 0 || bytes.len() < 6 + count * 16 {
        return Err(DecodeError::new("ICO 항목이 없습니다"));
    }

    let mut best: Option<(u64, u16, usize, usize)> = None;
    for index in 0..count {
        let base = 6 + index * 16;
        let width = if bytes[base] == 0 {
            256u32
        } else {
            u32::from(bytes[base])
        };
        let height = if bytes[base + 1] == 0 {
            256u32
        } else {
            u32::from(bytes[base + 1])
        };
        let bpp = u16::from_le_bytes([bytes[base + 6], bytes[base + 7]]);
        let size = u32::from_le_bytes([
            bytes[base + 8],
            bytes[base + 9],
            bytes[base + 10],
            bytes[base + 11],
        ]) as usize;
        let offset = u32::from_le_bytes([
            bytes[base + 12],
            bytes[base + 13],
            bytes[base + 14],
            bytes[base + 15],
        ]) as usize;
        let area = u64::from(width) * u64::from(height);
        if size == 0 || offset + size > bytes.len() {
            continue;
        }
        // Prefer a deeper image over an earlier 8-bit entry of the same size
        // (256x256 is commonly shipped both ways).
        if best
            .map(|(best_area, best_bpp, _, _)| (area, bpp) > (best_area, best_bpp))
            .unwrap_or(true)
        {
            best = Some((area, bpp, offset, size));
        }
    }

    let Some((_, _, offset, size)) = best else {
        return Err(DecodeError::new("ICO 항목 데이터를 찾지 못했습니다"));
    };
    let data = &bytes[offset..offset + size];

    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (mut image, stats) = super::png_image::decode_png(data, max_pixels, max_side)?;
        image.format = "ICO".to_owned();
        return Ok((image, stats));
    }

    let image = decode_ico_dib(data)?;
    let (mut image, stats) = dynamic_image(image, "ICO", max_pixels, max_side, started)?;
    image.is_preview = stats.resampled;
    Ok((image, stats))
}

fn decode_ico_dib(data: &[u8]) -> Result<DynamicImage, DecodeError> {
    if data.len() < 40 {
        return Err(DecodeError::new("ICO DIB 헤더가 잘렸습니다"));
    }
    let read_u32 = |offset: usize| -> u32 {
        u32::from_le_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ])
    };
    let read_i32 = |offset: usize| -> i32 { read_u32(offset) as i32 };

    let header_size = read_u32(0) as usize;
    let width = read_i32(4);
    let height = read_i32(8);
    if width <= 0 || height == 0 {
        return Err(DecodeError::new("ICO DIB 크기가 올바르지 않습니다"));
    }
    let width = width as u32;
    // ICO DIB heights cover the XOR image and the 1-bit AND mask.
    let image_height = (height.unsigned_abs() / 2).max(1);
    let top_down = height < 0;
    let bpp = u16::from_le_bytes([data[12 + 2], data[12 + 3]]);
    let compression = read_u32(16);

    if !matches!(bpp, 1 | 4 | 8 | 24 | 32) {
        return Err(DecodeError::new(format!(
            "지원하지 않는 ICO 비트 수입니다: {bpp}"
        )));
    }
    if !matches!(compression, 0 | 3) {
        return Err(DecodeError::new(format!(
            "지원하지 않는 ICO 압축 형식입니다: {compression}"
        )));
    }

    let mut masks = [0u32; 4];
    if compression == 3 {
        // The masks live at offsets 40..56. `header_size` is attacker-declared,
        // so it cannot stand in for an actual length check.
        if header_size < 52 || data.len() < 52 {
            return Err(DecodeError::new("ICO 비트필드 헤더가 잘렸습니다"));
        }
        masks[0] = read_u32(40);
        masks[1] = read_u32(44);
        masks[2] = read_u32(48);
        if header_size >= 56 {
            if data.len() < 56 {
                return Err(DecodeError::new("ICO 비트필드 알파 마스크가 잘렸습니다"));
            }
            masks[3] = read_u32(52);
        }
    } else if bpp == 32 {
        masks = [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0xff00_0000];
    }

    let colors = read_u32(32) as usize;
    let palette_len = if bpp <= 8 {
        let max_colors = 1usize << bpp;
        if colors == 0 {
            max_colors
        } else {
            // A crafted biClrUsed larger than the bit depth would otherwise
            // push the pixel offset far past the real palette.
            colors.min(max_colors)
        }
    } else {
        0
    };
    let palette_offset = header_size;
    let palette_bytes = palette_len
        .checked_mul(4)
        .ok_or_else(|| DecodeError::resource_limit("ICO 팔레트가 너무 큽니다"))?;
    let pixel_offset = palette_offset
        .checked_add(palette_bytes)
        .ok_or_else(|| DecodeError::resource_limit("ICO 팔레트가 너무 큽니다"))?;
    let row_bits = (width as usize)
        .checked_mul(bpp as usize)
        .ok_or_else(|| DecodeError::resource_limit("ICO 이미지가 너무 큽니다"))?;
    let row_bytes = row_bits
        .div_ceil(32)
        .checked_mul(4)
        .ok_or_else(|| DecodeError::resource_limit("ICO 이미지가 너무 큽니다"))?;
    let image_bytes = row_bytes
        .checked_mul(image_height as usize)
        .ok_or_else(|| DecodeError::resource_limit("ICO 이미지가 너무 큽니다"))?;

    // A 1-bpp input expands 32x into the RGBA buffer. Reject oversized
    // headers before that allocation instead of waiting for `dynamic_image`
    // to check the already-materialized bitmap.
    let source = Size::new(width, image_height);
    let rgba_bytes = (width as usize)
        .checked_mul(image_height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| DecodeError::resource_limit("ICO 이미지가 너무 큽니다"))?;
    if source.area() > MAX_SOURCE_PIXELS || rgba_bytes as u64 > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "ICO 이미지가 너무 큽니다 ({}×{}, 최대 {} MP / {} MB)",
            source.w,
            source.h,
            MAX_SOURCE_PIXELS / 1_000_000,
            MAX_DECODE_BYTES / (1024 * 1024)
        )));
    }

    let pixel_end = pixel_offset
        .checked_add(image_bytes)
        .ok_or_else(|| DecodeError::resource_limit("ICO 이미지가 너무 큽니다"))?;
    if data.len() < pixel_end {
        return Err(DecodeError::new("ICO 픽셀 데이터가 잘렸습니다"));
    }

    let mask_row_bytes = (width as usize).div_ceil(32) * 4;
    let mask_offset = pixel_end;
    let mask_end = mask_row_bytes
        .checked_mul(image_height as usize)
        .and_then(|bytes| mask_offset.checked_add(bytes));
    let has_mask = mask_end.is_some_and(|end| data.len() >= end);

    let mut rgba = vec![0u8; rgba_bytes];
    let mut any_alpha = false;
    let mut any_nonzero_alpha = false;

    for src_row in 0..image_height as usize {
        let dst_row = if top_down {
            src_row
        } else {
            image_height as usize - 1 - src_row
        };
        let row =
            &data[pixel_offset + src_row * row_bytes..pixel_offset + (src_row + 1) * row_bytes];
        let mask_row = has_mask.then(|| {
            &data[mask_offset + src_row * mask_row_bytes
                ..mask_offset + (src_row + 1) * mask_row_bytes]
        });

        for x in 0..width as usize {
            let (r, g, b, a) = match bpp {
                1 => {
                    let index = (row[x / 8] >> (7 - (x % 8))) & 1;
                    palette_color(data, palette_offset, palette_len, index as usize)
                }
                4 => {
                    let byte = row[x / 2];
                    let index = if x % 2 == 0 { byte >> 4 } else { byte & 0xf };
                    palette_color(data, palette_offset, palette_len, index as usize)
                }
                8 => palette_color(data, palette_offset, palette_len, row[x] as usize),
                24 => (row[x * 3 + 2], row[x * 3 + 1], row[x * 3], 255),
                32 => {
                    let value = u32::from_le_bytes([
                        row[x * 4],
                        row[x * 4 + 1],
                        row[x * 4 + 2],
                        row[x * 4 + 3],
                    ]);
                    (
                        extract_mask(value, masks[0]),
                        extract_mask(value, masks[1]),
                        extract_mask(value, masks[2]),
                        if masks[3] != 0 {
                            extract_mask(value, masks[3])
                        } else {
                            255
                        },
                    )
                }
                _ => unreachable!(),
            };

            let transparent = mask_row
                .map(|mask| mask[x / 8] & (0x80 >> (x % 8)) != 0)
                .unwrap_or(false);
            let alpha = if transparent { 0 } else { a };
            any_alpha |= alpha != 255;
            any_nonzero_alpha |= alpha != 0;

            let offset = (dst_row * width as usize + x) * 4;
            rgba[offset..offset + 4].copy_from_slice(&[r, g, b, alpha]);
        }
    }

    // Legacy 32-bit RGB0 icons leave the alpha byte at zero. Treating that as
    // fully transparent made the whole icon invisible; honour the AND mask if
    // one exists, otherwise restore opacity.
    if bpp == 32 && !any_nonzero_alpha {
        for src_row in 0..image_height as usize {
            let dst_row = if top_down {
                src_row
            } else {
                image_height as usize - 1 - src_row
            };
            let mask_row = has_mask.then(|| {
                &data[mask_offset + src_row * mask_row_bytes
                    ..mask_offset + (src_row + 1) * mask_row_bytes]
            });
            for x in 0..width as usize {
                let transparent = mask_row
                    .map(|mask| mask[x / 8] & (0x80 >> (x % 8)) != 0)
                    .unwrap_or(false);
                let offset = (dst_row * width as usize + x) * 4;
                rgba[offset + 3] = if transparent { 0 } else { 255 };
            }
        }
        any_alpha = rgba.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 255);
    }

    if any_alpha {
        image::ImageBuffer::<image::Rgba<u8>, Vec<u8>>::from_raw(width, image_height, rgba)
            .map(DynamicImage::ImageRgba8)
            .ok_or_else(|| DecodeError::new("ICO RGBA 버퍼 크기가 올바르지 않습니다"))
    } else {
        let rgb = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect();
        image::ImageBuffer::<image::Rgb<u8>, Vec<u8>>::from_raw(width, image_height, rgb)
            .map(DynamicImage::ImageRgb8)
            .ok_or_else(|| DecodeError::new("ICO RGB 버퍼 크기가 올바르지 않습니다"))
    }
}

fn palette_color(data: &[u8], offset: usize, len: usize, index: usize) -> (u8, u8, u8, u8) {
    if index >= len {
        return (0, 0, 0, 255);
    }
    let base = offset + index * 4;
    if base + 4 > data.len() {
        return (0, 0, 0, 255);
    }
    (data[base + 2], data[base + 1], data[base], 255)
}

fn extract_mask(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max = mask >> shift;
    let component = (value & mask) >> shift;
    ((component as u64 * 255 + max as u64 / 2) / max as u64) as u8
}

/// JPEG XL via the pure-Rust `jxl-oxide` decoder.
#[cfg(feature = "jxl")]
pub fn decode_jxl(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    use image::ImageDecoder;

    let started = Instant::now();
    let decoder = jxl_oxide::integration::JxlDecoder::new(Cursor::new(bytes))?;
    // `JxlDecoder::new` only parses the header, so these checks run before the
    // full frame is allocated by `DynamicImage::from_decoder`.
    let (width, height) = decoder.dimensions();
    let source = Size::new(width, height);
    if source.w == 0 || source.h == 0 {
        return Err(DecodeError::new("JXL 크기가 0입니다"));
    }
    if source.area() > MAX_SOURCE_PIXELS {
        return Err(DecodeError::resource_limit(format!(
            "JXL이 너무 큽니다 ({}×{}, 최대 {} MP)",
            source.w,
            source.h,
            MAX_SOURCE_PIXELS / 1_000_000
        )));
    }
    let total_bytes = decoder.total_bytes();
    if total_bytes > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "JXL 디코드 버퍼가 너무 큽니다 ({} MB, 최대 {} MB)",
            total_bytes / (1024 * 1024),
            MAX_DECODE_BYTES / (1024 * 1024)
        )));
    }
    let decoded = DynamicImage::from_decoder(decoder)?;
    dynamic_image(decoded, "JXL", max_pixels, max_side, started)
}

/// TIFF decoding. `image` handles the common 8/16-bit and RGB float layouts;
/// 32-bit float grayscale and grayscale+alpha need a direct `tiff` pass.
pub fn decode_tiff(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    match decode_raster(bytes, "TIFF", max_pixels, max_side) {
        Ok(decoded) => Ok(decoded),
        // A policy/resource-limit failure must not be retried with the direct
        // TIFF path (or WIC): both would bypass the same guard.
        Err(first) if !first.allows_fallback() => Err(first),
        Err(first) => match decode_tiff_direct(bytes, max_pixels, max_side) {
            Ok(decoded) => Ok(decoded),
            Err(second) if !second.allows_fallback() => Err(second),
            Err(second) => Err(DecodeError::new(format!(
                "{first} (float TIFF fallback: {second})"
            ))),
        },
    }
}

fn decode_tiff_direct(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    use tiff::decoder::{Decoder, DecodingResult};

    let started = Instant::now();
    let mut decoder = Decoder::new(Cursor::new(bytes))
        .map_err(tiff_error)?
        .with_limits(tiff::decoder::Limits::default());
    let (width, height) = decoder.dimensions().map_err(tiff_error)?;
    let color = decoder.colortype().map_err(tiff_error)?;

    let source = Size::new(width, height);
    if source.w == 0 || source.h == 0 {
        return Err(DecodeError::new("TIFF 크기가 0입니다"));
    }
    if source.area() > MAX_SOURCE_PIXELS {
        return Err(DecodeError::resource_limit(format!(
            "TIFF가 너무 큽니다 ({}×{}, 최대 {} MP)",
            source.w,
            source.h,
            MAX_SOURCE_PIXELS / 1_000_000
        )));
    }
    // Reject unsupported layouts before `read_image()` allocates the decoded
    // sample vector. `DecodingResult` can contain hundreds of MB; formatting
    // it with `{result:?}` on the error path duplicates that as a string.
    let supported_color = matches!(
        color,
        tiff::ColorType::Gray(16 | 32)
            | tiff::ColorType::GrayA(32)
            | tiff::ColorType::RGB(32)
            | tiff::ColorType::RGBA(32)
    );
    if !supported_color {
        return Err(DecodeError::new(format!(
            "지원하지 않는 TIFF 색상 형식입니다 ({color:?})"
        )));
    }
    // Peak footprint while the source buffer and the expanded RGB(A) buffer
    // are both alive (grayscale, grayscale+alpha, RGB/RGBA float).
    let peak_bytes = source
        .area()
        .checked_mul(tiff_peak_bytes_per_pixel(color))
        .ok_or_else(|| DecodeError::resource_limit("TIFF 크기가 너무 큽니다"))?;
    if peak_bytes > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "TIFF 디코드 버퍼가 너무 큽니다 ({} MB, 최대 {} MB)",
            peak_bytes / (1024 * 1024),
            MAX_DECODE_BYTES / (1024 * 1024)
        )));
    }

    let result = decoder.read_image().map_err(tiff_error)?;

    let image = match (color, result) {
        (tiff::ColorType::Gray(_), DecodingResult::F32(data)) => {
            let rgb = expand_gray_f32(data);
            let buffer =
                image::ImageBuffer::<image::Rgb<f32>, Vec<f32>>::from_raw(width, height, rgb)
                    .ok_or_else(|| {
                        DecodeError::new("TIFF 그레이스케일 버퍼 크기가 올바르지 않습니다")
                    })?;
            DynamicImage::ImageRgb32F(buffer)
        }
        (tiff::ColorType::GrayA(_), DecodingResult::F32(data)) => {
            let rgba = expand_gray_alpha_f32(data);
            let buffer =
                image::ImageBuffer::<image::Rgba<f32>, Vec<f32>>::from_raw(width, height, rgba)
                    .ok_or_else(|| {
                        DecodeError::new("TIFF 그레이스케일 버퍼 크기가 올바르지 않습니다")
                    })?;
            DynamicImage::ImageRgba32F(buffer)
        }
        (tiff::ColorType::RGB(_), DecodingResult::F32(data)) => {
            let buffer =
                image::ImageBuffer::<image::Rgb<f32>, Vec<f32>>::from_raw(width, height, data)
                    .ok_or_else(|| DecodeError::new("TIFF RGB 버퍼 크기가 올바르지 않습니다"))?;
            DynamicImage::ImageRgb32F(buffer)
        }
        (tiff::ColorType::RGBA(_), DecodingResult::F32(data)) => {
            let buffer =
                image::ImageBuffer::<image::Rgba<f32>, Vec<f32>>::from_raw(width, height, data)
                    .ok_or_else(|| DecodeError::new("TIFF RGBA 버퍼 크기가 올바르지 않습니다"))?;
            DynamicImage::ImageRgba32F(buffer)
        }
        (tiff::ColorType::Gray(_), DecodingResult::U16(data)) => {
            let rgb = expand_gray_u16(data);
            let buffer =
                image::ImageBuffer::<image::Rgb<u16>, Vec<u16>>::from_raw(width, height, rgb)
                    .ok_or_else(|| {
                        DecodeError::new("TIFF 그레이스케일 버퍼 크기가 올바르지 않습니다")
                    })?;
            DynamicImage::ImageRgb16(buffer)
        }
        (color, _) => {
            return Err(DecodeError::new(format!(
                "지원하지 않는 TIFF 픽셀 데이터 형식입니다 ({color:?})"
            )));
        }
    };

    dynamic_image(image, "TIFF", max_pixels, max_side, started)
}

fn tiff_error(error: tiff::TiffError) -> DecodeError {
    match error {
        tiff::TiffError::LimitsExceeded | tiff::TiffError::IntSizeError => {
            DecodeError::resource_limit(error.to_string())
        }
        other => DecodeError::new(other.to_string()),
    }
}

/// Worst-case bytes per pixel for the direct TIFF pass, including the expanded
/// output buffer that lives alongside the decoded samples.
fn tiff_peak_bytes_per_pixel(color: tiff::ColorType) -> u64 {
    match color {
        // Gray F32/U16: source sample plus expanded RGB.
        tiff::ColorType::Gray(32) => 4 + 12,
        tiff::ColorType::Gray(16) => 2 + 6,
        // Gray+alpha F32: source pair plus expanded RGBA.
        tiff::ColorType::GrayA(32) => 8 + 16,
        // RGB/RGBA F32 is used as-is.
        tiff::ColorType::RGB(32) => 12,
        tiff::ColorType::RGBA(32) => 16,
        // Anything else is rejected after `read_image`; stay conservative so
        // a crafted header cannot use an unsupported layout for a free pass.
        _ => 24,
    }
}

fn expand_gray_f32(data: Vec<f32>) -> Vec<f32> {
    let mut out = Vec::with_capacity(data.len() * 3);
    for value in data {
        out.extend_from_slice(&[value, value, value]);
    }
    out
}

fn expand_gray_alpha_f32(data: Vec<f32>) -> Vec<f32> {
    let mut out = Vec::with_capacity(data.len() * 2);
    for pair in data.as_chunks::<2>().0 {
        out.extend_from_slice(&[pair[0], pair[0], pair[0], pair[1]]);
    }
    out
}

fn expand_gray_u16(data: Vec<u16>) -> Vec<u16> {
    let mut out = Vec::with_capacity(data.len() * 3);
    for value in data {
        out.extend_from_slice(&[value, value, value]);
    }
    out
}

fn dynamic_image(
    image: DynamicImage,
    label: &str,
    max_pixels: u64,
    max_side: u32,
    started: Instant,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let source = Size::new(image.width(), image.height());
    if source.w == 0 || source.h == 0 {
        return Err(DecodeError::new(format!("{label} 크기가 0입니다")));
    }
    if source.area() > MAX_SOURCE_PIXELS {
        return Err(DecodeError::resource_limit(format!(
            "이미지가 너무 큽니다 ({}×{}, 최대 {} MP)",
            source.w,
            source.h,
            MAX_SOURCE_PIXELS / 1_000_000
        )));
    }

    let (target, resampled) = source.fit_budget(max_pixels, max_side);
    if resampled {
        let source_bytes = image.as_bytes().len() as u64;
        let target_bytes = target
            .area()
            .saturating_mul(u64::from(image.color().bytes_per_pixel()));
        if source_bytes.saturating_add(target_bytes) > MAX_DECODE_BYTES {
            return Err(DecodeError::resource_limit(format!(
                "{label} 리샘플 버퍼가 너무 큽니다 ({} MB)",
                source_bytes.saturating_add(target_bytes) / (1024 * 1024)
            )));
        }
    }
    let image = if resampled {
        image.resize_exact(target.w, target.h, super::interpolation().image_filter())
    } else {
        image
    };

    let pixels = dynamic_to_pixels(image)?;
    let stats = DecodeStats {
        source,
        output: target,
        divisor: 1,
        resampled,
        decode_ms: started.elapsed().as_secs_f64() * 1000.0,
    };

    let mut image = ImageData::new(target, pixels, label);
    image.is_preview = false;

    Ok((image, stats))
}

fn dynamic_to_pixels(image: DynamicImage) -> Result<PixelData, DecodeError> {
    Ok(match image {
        DynamicImage::ImageLuma8(buffer) => {
            let (w, h) = buffer.dimensions();
            let mut out = Vec::with_capacity(w as usize * h as usize * 3);
            for value in buffer.into_raw() {
                out.extend_from_slice(&[value, value, value]);
            }
            PixelData::Rgb8(out)
        }
        DynamicImage::ImageLumaA8(buffer) => {
            let (w, h) = buffer.dimensions();
            let mut out = Vec::with_capacity(w as usize * h as usize * 4);
            for pair in buffer.into_raw().as_chunks::<2>().0 {
                out.extend_from_slice(&[pair[0], pair[0], pair[0], pair[1]]);
            }
            PixelData::Rgba8(out)
        }
        DynamicImage::ImageRgb8(buffer) => PixelData::Rgb8(buffer.into_raw()),
        DynamicImage::ImageRgba8(buffer) => PixelData::Rgba8(buffer.into_raw()),

        DynamicImage::ImageLuma16(buffer) => {
            let (w, h) = buffer.dimensions();
            let mut out = Vec::with_capacity(w as usize * h as usize * 3);
            for value in buffer.into_raw() {
                out.extend_from_slice(&[value, value, value]);
            }
            PixelData::Rgb16(out)
        }
        DynamicImage::ImageLumaA16(buffer) => {
            let (w, h) = buffer.dimensions();
            let mut out = Vec::with_capacity(w as usize * h as usize * 4);
            for pair in buffer.into_raw().as_chunks::<2>().0 {
                out.extend_from_slice(&[pair[0], pair[0], pair[0], pair[1]]);
            }
            PixelData::Rgba16(out)
        }
        DynamicImage::ImageRgb16(buffer) => PixelData::Rgb16(buffer.into_raw()),
        DynamicImage::ImageRgba16(buffer) => PixelData::Rgba16(buffer.into_raw()),

        DynamicImage::ImageRgb32F(buffer) => PixelData::RgbF32(buffer.into_raw()),
        DynamicImage::ImageRgba32F(buffer) => PixelData::RgbaF32(buffer.into_raw()),

        _ => {
            return Err(DecodeError::new(
                "지원하지 않는 픽셀 형식입니다 (8/16-bit, 32-bit float만 지원)",
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_embedded_png_as_generic_raster() {
        const TINY_PNG: &[u8] = include_bytes!("../../tests/assets/tiny.png");
        let (image, stats) = decode_raster(TINY_PNG, "PNG", 16 * 16, 8192).expect("decode");
        assert_eq!(stats.source, Size::new(16, 16));
        assert_eq!(image.size, Size::new(16, 16));
        assert_eq!(image.format, "PNG");
        assert!(!stats.resampled);
    }

    #[test]
    fn generic_raster_respects_budget() {
        const TINY_PNG: &[u8] = include_bytes!("../../tests/assets/tiny.png");
        let (image, stats) = decode_raster(TINY_PNG, "PNG", 64, 8192).expect("decode");
        assert!(stats.resampled);
        assert_eq!(image.size, Size::new(8, 8));
    }

    fn tiny_uncompressed_dds() -> Vec<u8> {
        let mut data = vec![0u8; 128];
        data[..4].copy_from_slice(b"DDS ");
        data[4..8].copy_from_slice(&124u32.to_le_bytes());
        data[8..12].copy_from_slice(&0x1007u32.to_le_bytes());
        data[12..16].copy_from_slice(&2u32.to_le_bytes());
        data[16..20].copy_from_slice(&2u32.to_le_bytes());
        data[20..24].copy_from_slice(&8u32.to_le_bytes());
        data[76..80].copy_from_slice(&32u32.to_le_bytes());
        data[80..84].copy_from_slice(&0x41u32.to_le_bytes());
        data[84..88].copy_from_slice(&0u32.to_le_bytes());
        data[88..92].copy_from_slice(&32u32.to_le_bytes());
        data[92..96].copy_from_slice(&0x00ff_0000u32.to_le_bytes());
        data[96..100].copy_from_slice(&0x0000_ff00u32.to_le_bytes());
        data[100..104].copy_from_slice(&0x0000_00ffu32.to_le_bytes());
        data[104..108].copy_from_slice(&0xff00_0000u32.to_le_bytes());
        // Top row: red, green; bottom row: blue, white.
        for pixel in [
            [0, 0, 255, 255],
            [0, 255, 0, 255],
            [255, 0, 0, 255],
            [255, 255, 255, 255],
        ] {
            data.extend_from_slice(&pixel);
        }
        data
    }

    #[test]
    fn decodes_uncompressed_dds() {
        let (image, stats) = decode_dds(&tiny_uncompressed_dds(), 100, 100).expect("decode");
        assert_eq!(image.size, Size::new(2, 2));
        assert_eq!(stats.source, Size::new(2, 2));
        assert_eq!(image.format, "DDS");
        let PixelData::Rgba8(pixels) = image.pixels else {
            panic!("expected RGBA");
        };
        assert_eq!(&pixels[0..4], &[255, 0, 0, 255]); // top-left red
        assert_eq!(&pixels[4..8], &[0, 255, 0, 255]); // top-right green
        assert_eq!(&pixels[8..12], &[0, 0, 255, 255]); // bottom-left blue
        assert_eq!(&pixels[12..16], &[255, 255, 255, 255]); // bottom-right white
    }

    #[test]
    fn honours_dds_row_pitch_padding() {
        let base = tiny_uncompressed_dds();
        let mut padded = base[..128].to_vec();
        padded[20..24].copy_from_slice(&12u32.to_le_bytes());
        for row in 0..2 {
            padded.extend_from_slice(&base[128 + row * 8..128 + (row + 1) * 8]);
            padded.extend_from_slice(&[0u8; 4]);
        }
        let (image, _) = decode_dds(&padded, 100, 100).expect("decode padded DDS");
        let PixelData::Rgba8(pixels) = image.pixels else {
            panic!("expected RGBA");
        };
        assert_eq!(&pixels[0..4], &[255, 0, 0, 255]);
        assert_eq!(&pixels[12..16], &[255, 255, 255, 255]);
    }

    #[test]
    fn rejects_dds_with_overflowing_dimensions() {
        let mut data = tiny_uncompressed_dds();
        data[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        data[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        let error = decode_dds(&data, 4_000_000, 8192).unwrap_err();
        assert!(error.to_string().contains("너무 큽니다"), "{error}");
    }

    fn tiny_ico() -> Vec<u8> {
        let dib_size = 40 + 16 + 8;
        let mut data = Vec::new();
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.push(2); // width
        data.push(2); // height
        data.push(0);
        data.push(0);
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&32u16.to_le_bytes());
        data.extend_from_slice(&(dib_size as u32).to_le_bytes());
        data.extend_from_slice(&22u32.to_le_bytes());

        data.extend_from_slice(&40u32.to_le_bytes());
        data.extend_from_slice(&2i32.to_le_bytes());
        data.extend_from_slice(&4i32.to_le_bytes()); // XOR + AND
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&32u16.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&[0u8; 20]);
        // DIB rows are bottom-up; BGRA: blue, white then red, green.
        for pixel in [
            [255, 0, 0, 255],
            [255, 255, 255, 255],
            [0, 0, 255, 255],
            [0, 255, 0, 255],
        ] {
            data.extend_from_slice(&pixel);
        }
        data.extend_from_slice(&[0u8; 8]); // opaque AND mask
        data
    }

    #[test]
    fn decodes_ico_dib() {
        let (image, stats) = decode_ico(&tiny_ico(), 100, 100).expect("decode");
        assert_eq!(image.size, Size::new(2, 2));
        assert_eq!(stats.source, Size::new(2, 2));
        assert_eq!(image.format, "ICO");
        let PixelData::Rgb8(pixels) = image.pixels else {
            panic!("expected RGB");
        };
        assert_eq!(&pixels[0..3], &[255, 0, 0]);
        assert_eq!(&pixels[3..6], &[0, 255, 0]);
        assert_eq!(&pixels[6..9], &[0, 0, 255]);
        assert_eq!(&pixels[9..12], &[255, 255, 255]);
    }

    #[test]
    fn legacy_rgb0_ico_is_not_fully_transparent() {
        let mut data = tiny_ico();
        // Pixel data starts after the 6-byte icon directory + 40-byte DIB.
        for offset in [62 + 3, 66 + 3, 70 + 3, 74 + 3] {
            data[offset] = 0;
        }
        let (image, _) = decode_ico(&data, 100, 100).expect("decode RGB0 icon");
        let PixelData::Rgb8(pixels) = image.pixels else {
            panic!("RGB0 should become an opaque RGB image");
        };
        assert_eq!(&pixels[0..3], &[255, 0, 0]);
    }

    fn ico_dib_header(width: i32, height: i32, bpp: u16, compression: u32) -> Vec<u8> {
        let mut data = vec![0u8; 40];
        data[0..4].copy_from_slice(&40u32.to_le_bytes());
        data[4..8].copy_from_slice(&width.to_le_bytes());
        data[8..12].copy_from_slice(&height.to_le_bytes());
        data[12..14].copy_from_slice(&1u16.to_le_bytes());
        data[14..16].copy_from_slice(&bpp.to_le_bytes());
        data[16..20].copy_from_slice(&compression.to_le_bytes());
        data
    }

    #[test]
    fn truncated_ico_bitfield_header_errors_instead_of_panicking() {
        let mut data = ico_dib_header(1, 2, 32, 3);
        data[0..4].copy_from_slice(&52u32.to_le_bytes());
        let error = decode_ico_dib(&data).unwrap_err();
        assert!(error.to_string().contains("비트필드"), "{error}");

        let mut data = ico_dib_header(1, 2, 32, 3);
        data.resize(52, 0);
        data[0..4].copy_from_slice(&56u32.to_le_bytes());
        let error = decode_ico_dib(&data).unwrap_err();
        assert!(error.to_string().contains("알파 마스크"), "{error}");
    }

    #[test]
    fn rejects_oversized_ico_dib_before_allocating() {
        // 144 MP: under the 200 MP source cap, but the RGBA buffer is 576 MB.
        let error = decode_ico_dib(&ico_dib_header(12_000, 24_000, 32, 0)).unwrap_err();
        assert!(!error.allows_fallback());
        assert!(error.to_string().contains("너무 큽니다"), "{error}");

        // 400 MP: over the shared source cap.
        let error = decode_ico_dib(&ico_dib_header(20_000, 40_000, 1, 0)).unwrap_err();
        assert!(!error.allows_fallback());
    }

    #[test]
    fn tiff_peak_budget_covers_expanded_buffers() {
        assert_eq!(tiff_peak_bytes_per_pixel(tiff::ColorType::Gray(32)), 16);
        assert_eq!(tiff_peak_bytes_per_pixel(tiff::ColorType::GrayA(32)), 24);
        assert_eq!(tiff_peak_bytes_per_pixel(tiff::ColorType::RGBA(32)), 16);
        // 25 MP grayscale+alpha float needs 600 MB once expanded to RGBA.
        let peak =
            Size::new(5_000, 5_000).area() * tiff_peak_bytes_per_pixel(tiff::ColorType::GrayA(32));
        assert!(peak > MAX_DECODE_BYTES);
    }

    #[test]
    fn image_limit_errors_do_not_fall_back() {
        let error = DecodeError::from(image::ImageError::Limits(
            image::error::LimitError::from_kind(image::error::LimitErrorKind::InsufficientMemory),
        ));
        assert!(!error.allows_fallback());
    }
}
