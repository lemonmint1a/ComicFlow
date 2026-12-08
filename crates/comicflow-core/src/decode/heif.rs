//! HEIF/HEIC still-image decoding with a pure-Rust codec.
//!
//! The Windows HEIF codec allocates a full-resolution HEVC reference-frame
//! pool before returning any pixels, so even a scaled `IWICBitmapScaler`
//! decode peaks around 1.2 GB for a 24 MP photo. `zune-heic` decodes the same
//! file in ~150 ms with a ~130 MB peak, and works even when the HEVC codec
//! extension is not installed.
//!
//! Files `zune-heic` rejects (4:4:4/4:2:2 chroma, interlaced pictures) go to
//! `heifer`, a second pure-Rust decoder that keeps the peak around 270 MB.
//! WIC is only the last resort.

use std::time::Instant;

use zune_heic::HeifDecoder;
use zune_heic::zune_core::bytestream::ZCursor;
use zune_heic::zune_core::colorspace::ColorSpace;
use zune_heic::zune_core::options::DecoderOptions;

use super::jpeg::{DecodeError, DecodeStats};
use super::{ImageData, MAX_DECODE_BYTES, MAX_SOURCE_PIXELS, PixelData, Size};
/// Decode HEIF/HEIC bytes.
pub fn decode_heif(
    bytes: &[u8],
    label: &str,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();

    // Reject oversized ispe boxes before zune allocates its decode buffers.
    // `avif-parse`/zune can reject a grid container before exposing a size, and
    // that error used to be retried through WIC, which allocates the full
    // canvas. The container check is decoder-independent.
    super::avif::check_container_ispe(bytes, label)?;

    let mut decoder = HeifDecoder::new_with_options(
        ZCursor::new(bytes),
        DecoderOptions::default()
            // The default mdat limit is 16 MB. Large (48 MP+) HEICs exceed
            // that, and the whole file is already in memory, so the input
            // length is the only meaningful bound.
            .set_hevc_max_mdat_size(bytes.len().max(1))
            // Keep zune's own dimension guard out of the way; the pixel-area
            // check below is the one this app uses for every format.
            .set_max_width(100_000)
            .set_max_height(100_000),
    );
    decoder
        .decode_headers()
        .map_err(|error| DecodeError::new(format!("{label} 헤더를 읽지 못했습니다: {error}")))?;

    let (width, height) = match (decoder.width(), decoder.height()) {
        (Some(width), Some(height)) if width > 0 && height > 0 => (width, height),
        _ => return Err(DecodeError::new(format!("{label} 크기가 0입니다"))),
    };
    let source = Size::new(width as u32, height as u32);
    if source.area() > MAX_SOURCE_PIXELS {
        return Err(DecodeError::resource_limit(format!(
            "이미지가 너무 큽니다 ({}×{}, 최대 {} MP)",
            source.w,
            source.h,
            MAX_SOURCE_PIXELS / 1_000_000
        )));
    }

    let colorspace = decoder
        .colorspace()
        .ok_or_else(|| DecodeError::new(format!("{label} 색 공간을 알 수 없습니다")))?;
    let capacity = decoder
        .output_buffer_size()
        .ok_or_else(|| DecodeError::new(format!("{label} 출력 크기가 너무 큽니다")))?;
    let (target, resampled) = source.fit_budget(max_pixels, max_side);
    let target_bytes = target
        .area()
        .checked_mul(4)
        .ok_or_else(|| DecodeError::resource_limit("HEIF 출력 크기가 너무 큽니다"))?;
    let expands_to_target = resampled || matches!(colorspace, ColorSpace::Luma | ColorSpace::LumaA);
    let peak_bytes =
        (capacity as u64).saturating_add(if expands_to_target { target_bytes } else { 0 });
    if peak_bytes > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "{label} 디코드 버퍼가 너무 큽니다 ({} MB, 최대 {} MB)",
            peak_bytes / (1024 * 1024),
            MAX_DECODE_BYTES / (1024 * 1024)
        )));
    }
    let mut pixels = vec![0u8; capacity];
    decoder
        .decode_into(&mut pixels)
        .map_err(|error| DecodeError::new(format!("{label} 디코드 실패: {error}")))?;

    // `decode_into` writes `width * height * components` bytes; guard against
    // a codec that reports a different layout than it produces.
    let channels = colorspace.num_components();
    let expected = width
        .checked_mul(height)
        .and_then(|value| value.checked_mul(channels))
        .ok_or_else(|| DecodeError::new(format!("{label} 이미지가 너무 큽니다")))?;
    if pixels.len() < expected || channels == 0 {
        return Err(DecodeError::new(format!(
            "{label} 디코드 결과가 올바르지 않습니다"
        )));
    }
    pixels.truncate(expected);

    let pixels = match colorspace {
        ColorSpace::RGB => PixelData::Rgb8(shrink_rgb(pixels, source, target)?),
        ColorSpace::RGBA => PixelData::Rgba8(shrink_rgba(pixels, source, target)?),
        ColorSpace::Luma => {
            let rgb = expand_luma(&pixels, channels, source, target)?;
            PixelData::Rgb8(rgb)
        }
        ColorSpace::LumaA => {
            let rgba = expand_luma(&pixels, channels, source, target)?;
            PixelData::Rgba8(rgba)
        }
        other => {
            return Err(DecodeError::new(format!(
                "{label} 지원하지 않는 색 공간입니다: {other:?}"
            )));
        }
    };

    let stats = DecodeStats {
        source,
        output: target,
        divisor: 1,
        resampled,
        decode_ms: started.elapsed().as_secs_f64() * 1000.0,
    };
    let format = if label.is_empty() { "HEIF" } else { label };
    let mut image = ImageData::new(target, pixels, format);
    image.orientation_applied = true;
    Ok((image, stats))
}

/// Fallback decoder for HEIC files `zune-heic` rejects (4:4:4/4:2:2 chroma,
/// interlaced pictures, ...). `heifer` is a second pure-Rust HEVC decoder; it
/// decodes directly at 8 bits to keep the peak well below the Windows codec's
/// full-resolution reference-frame pool.
pub fn decode_heif_fallback(
    bytes: &[u8],
    label: &str,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();
    // Same preflight as the primary decoder: heifer may reject the container
    // before reporting its dimensions, and WIC must not see an oversized grid.
    super::avif::check_container_ispe(bytes, label)?;
    // `heifer` decodes to RGBA8, so cap its pixel budget by the global byte
    // limit as well as MAX_SOURCE_PIXELS (200 MP would be 800 MB here).
    let max_rgba_pixels = MAX_SOURCE_PIXELS.min(MAX_DECODE_BYTES / 4);
    let options = heifer::Options::new().with_max_pixels(max_rgba_pixels);
    let image = heifer::decode_rgba8(bytes, &options).map_err(|error| {
        let message = format!("{label} 디코드 실패(폴백): {error}");
        // heifer enforces `max_pixels`; retrying the same file through WIC
        // would bypass that guard and can allocate a full reference-frame
        // pool. Its wording has changed between releases, so match the common
        // limit terms instead of only "size"/"large".
        let over_limit = matches!(
            &error,
            heifer::Error::Invalid(detail)
                if {
                    let detail = detail.to_ascii_lowercase();
                    ["size", "large", "pixel", "limit", "exceed", "max"]
                        .iter()
                        .any(|term| detail.contains(term))
                }
        );
        if over_limit {
            DecodeError::resource_limit(message)
        } else {
            DecodeError::new(message)
        }
    })?;

    let source = Size::new(image.width, image.height);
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
    let target_bytes = target
        .area()
        .checked_mul(4)
        .ok_or_else(|| DecodeError::resource_limit("HEIF 폴백 출력 크기가 너무 큽니다"))?;
    let peak_bytes =
        (image.data.len() as u64).saturating_add(if resampled { target_bytes } else { 0 });
    if peak_bytes > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(
            "HEIF 폴백 디코드 버퍼가 너무 큽니다",
        ));
    }
    let mut rgba = image.data;
    let pixels = if image.has_alpha {
        PixelData::Rgba8(shrink_rgba(rgba, source, target)?)
    } else {
        // Compact RGBA to RGB in place: no extra allocation, and the page
        // cache only stores three bytes per pixel for opaque photos.
        drop_alpha_in_place(&mut rgba);
        PixelData::Rgb8(shrink_rgb(rgba, source, target)?)
    };

    let stats = DecodeStats {
        source,
        output: target,
        divisor: 1,
        resampled,
        decode_ms: started.elapsed().as_secs_f64() * 1000.0,
    };
    let format = if label.is_empty() { "HEIF" } else { label };
    let mut image = ImageData::new(target, pixels, format);
    image.orientation_applied = true;
    Ok((image, stats))
}

/// Remove a fully opaque alpha channel from an interleaved RGBA buffer by
/// compacting it in place.
fn drop_alpha_in_place(pixels: &mut Vec<u8>) {
    let len = pixels.len() / 4 * 4;
    let mut out = 0;
    let mut index = 0;
    while index < len {
        pixels[out] = pixels[index];
        pixels[out + 1] = pixels[index + 1];
        pixels[out + 2] = pixels[index + 2];
        out += 3;
        index += 4;
    }
    pixels.truncate(out);
}

/// Downscale an interleaved RGB buffer to `target` (no-op when already small).
pub(crate) fn shrink_rgb(
    pixels: Vec<u8>,
    source: Size,
    target: Size,
) -> Result<Vec<u8>, DecodeError> {
    let expected = source.area() as usize * 3;
    if pixels.len() != expected {
        return Err(DecodeError::new("RGB 버퍼 크기가 올바르지 않습니다"));
    }
    if source == target {
        return Ok(pixels);
    }
    let image = image::RgbImage::from_raw(source.w, source.h, pixels)
        .ok_or_else(|| DecodeError::new("RGB 버퍼 크기가 올바르지 않습니다"))?;
    Ok(image::imageops::resize(
        &image,
        target.w,
        target.h,
        super::interpolation().image_filter(),
    )
    .into_raw())
}

/// Downscale an interleaved RGBA buffer to `target`.
pub(crate) fn shrink_rgba(
    pixels: Vec<u8>,
    source: Size,
    target: Size,
) -> Result<Vec<u8>, DecodeError> {
    let expected = source.area() as usize * 4;
    if pixels.len() != expected {
        return Err(DecodeError::new("RGBA 버퍼 크기가 올바르지 않습니다"));
    }
    if source == target {
        return Ok(pixels);
    }
    let image = image::RgbaImage::from_raw(source.w, source.h, pixels)
        .ok_or_else(|| DecodeError::new("RGBA 버퍼 크기가 올바르지 않습니다"))?;
    Ok(image::imageops::resize(
        &image,
        target.w,
        target.h,
        super::interpolation().image_filter(),
    )
    .into_raw())
}

/// Expand one- or two-channel luma samples to RGB/RGBA and downscale them.
fn expand_luma(
    pixels: &[u8],
    channels: usize,
    source: Size,
    target: Size,
) -> Result<Vec<u8>, DecodeError> {
    let has_alpha = channels == 2;
    let out_channels = if has_alpha { 4 } else { 3 };
    let expected = source.area() as usize * channels;
    if pixels.len() != expected {
        return Err(DecodeError::new("루마 버퍼 크기가 올바르지 않습니다"));
    }
    // Luma/LumaA expands 1→3 or 2→4 channels. Check the expanded peak before
    // reserving, not just the source capacity that was checked above.
    let expanded_bytes = source
        .area()
        .checked_mul(out_channels as u64)
        .ok_or_else(|| DecodeError::resource_limit("루마 확장 크기가 너무 큽니다"))?;
    if expanded_bytes > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit("루마 확장 버퍼가 너무 큽니다"));
    }
    let mut expanded = Vec::with_capacity(expanded_bytes as usize);
    for pixel in pixels.chunks_exact(channels.max(1)) {
        let luma = pixel[0];
        expanded.extend_from_slice(&[luma, luma, luma]);
        if has_alpha {
            expanded.push(pixel.get(1).copied().unwrap_or(255));
        }
    }
    if source == target {
        return Ok(expanded);
    }
    if has_alpha {
        let image = image::RgbaImage::from_raw(source.w, source.h, expanded)
            .ok_or_else(|| DecodeError::new("RGBA 버퍼 크기가 올바르지 않습니다"))?;
        Ok(image::imageops::resize(
            &image,
            target.w,
            target.h,
            super::interpolation().image_filter(),
        )
        .into_raw())
    } else {
        let image = image::RgbImage::from_raw(source.w, source.h, expanded)
            .ok_or_else(|| DecodeError::new("RGB 버퍼 크기가 올바르지 않습니다"))?;
        Ok(image::imageops::resize(
            &image,
            target.w,
            target.h,
            super::interpolation().image_filter(),
        )
        .into_raw())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_small_heic() {
        let bytes = include_bytes!("../../tests/assets/tiny.heic");
        let (image, stats) = decode_heif(bytes, "HEIF", 4_000_000, 8192).expect("decode");
        assert_eq!(image.size, Size::new(64, 64));
        assert_eq!(stats.source, Size::new(64, 64));
        assert_eq!(stats.output, Size::new(64, 64));
        assert!(matches!(image.pixels, PixelData::Rgb8(_)));
        assert_eq!(image.nbytes(), 64 * 64 * 3);
    }

    #[test]
    fn respects_the_pixel_budget() {
        let bytes = include_bytes!("../../tests/assets/tiny.heic");
        let (image, stats) = decode_heif(bytes, "HEIF", 1_024, 8192).expect("decode");
        assert!(stats.resampled);
        assert!(image.size.w * image.size.h <= 1_024);
    }

    #[test]
    fn fallback_decodes_444_heic() {
        let bytes = include_bytes!("../../tests/assets/tiny_444.heic");
        let (image, stats) =
            decode_heif_fallback(bytes, "HEIF", 4_000_000, 8192).expect("fallback decode");
        assert_eq!(image.size, Size::new(64, 64));
        assert_eq!(stats.source, Size::new(64, 64));
        assert!(matches!(image.pixels, PixelData::Rgb8(_)));
    }

    #[test]
    fn shrink_helpers_reject_mismatched_buffers() {
        let source = Size::new(2, 2);
        let target = Size::new(1, 1);
        assert!(shrink_rgb(vec![0; 11], source, target).is_err());
        assert!(shrink_rgba(vec![0; 15], source, target).is_err());
        assert!(expand_luma(&[0; 3], 1, source, target).is_err());
    }
}
