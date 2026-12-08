//! AVIF still-image decoding with a pure-Rust AV1 decoder.
//!
//! `avif-decode` parses the HEIF container (`avif-parse`) and decodes the AV1
//! item with `rav1d`, the Rust port of dav1d. That keeps AVIF working on PCs
//! where the Microsoft AV1 video extension is not installed, and avoids the
//! Windows codec's transient buffers.
//!
//! `rav1d` builds its x86_64 assembly with NASM; the release build needs it.

use std::io::Cursor;
use std::time::Instant;

use avif_decode::Image as DecodedAvif;
use avif_parse::AvifData;
use bytemuck::cast_vec;
use image::{ImageBuffer, Rgb, Rgba};

use super::heif::{shrink_rgb, shrink_rgba};
use super::jpeg::{DecodeError, DecodeStats};
use super::{ImageData, MAX_DECODE_BYTES, MAX_SOURCE_PIXELS, PixelData, Size};

/// Decode AVIF bytes.
pub fn decode_avif(
    bytes: &[u8],
    label: &str,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();

    // `avif-decode` has no pre-decode dimension API, and `to_image()` allocates
    // the whole frame before returning. Parse the AV1 sequence header first so
    // a small compressed bomb cannot request gigabytes of RAM.
    // Grid AVIF is rejected by avif-parse and would otherwise fall back to
    // WIC, which sees only the final canvas; preflight every `ispe` too.
    check_container_ispe(bytes, label)?;
    let (header_source, bytes_per_pixel) = check_header(bytes, label)?;
    let (est_target, est_resampled) = header_source.fit_budget(max_pixels, max_side);
    let est_peak = header_source
        .area()
        .saturating_mul(bytes_per_pixel)
        .saturating_add(if est_resampled {
            est_target.area().saturating_mul(bytes_per_pixel)
        } else {
            0
        });
    if est_peak > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "{label} 리샘플 포함 디코드 버퍼가 너무 큽니다 ({} MB, 최대 {} MB)",
            est_peak / (1024 * 1024),
            MAX_DECODE_BYTES / (1024 * 1024)
        )));
    }

    let decoder = avif_decode::Decoder::from_avif(bytes)
        .map_err(|error| DecodeError::new(format!("{label} 헤더를 읽지 못했습니다: {error}")))?;
    let decoded = decoder
        .to_image()
        .map_err(|error| DecodeError::new(format!("{label} 디코드 실패: {error}")))?;

    let (width, height) = match &decoded {
        DecodedAvif::Rgb8(image) => (image.width(), image.height()),
        DecodedAvif::Rgba8(image) => (image.width(), image.height()),
        DecodedAvif::Rgb16(image) => (image.width(), image.height()),
        DecodedAvif::Rgba16(image) => (image.width(), image.height()),
        DecodedAvif::Gray8(image) => (image.width(), image.height()),
        DecodedAvif::Gray16(image) => (image.width(), image.height()),
    };
    let source = Size::new(width as u32, height as u32);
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

    // The preflight size comes from the sequence header, while the decoder
    // reports the canvas it actually produced. Do not assume they match:
    // derive the resize target from the decoded canvas so a smaller header
    // cannot squeeze (or upscale) the real frame.
    let (target, resampled) = source.fit_budget(max_pixels, max_side);
    let actual_bpp: u64 = match &decoded {
        DecodedAvif::Rgb8(_) | DecodedAvif::Gray8(_) => 3,
        DecodedAvif::Rgba8(_) => 4,
        DecodedAvif::Rgb16(_) | DecodedAvif::Gray16(_) => 6,
        DecodedAvif::Rgba16(_) => 8,
    };
    let actual_peak = source
        .area()
        .saturating_mul(actual_bpp)
        .saturating_add(if resampled {
            target.area().saturating_mul(actual_bpp)
        } else {
            0
        });
    if actual_peak > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "{label} 디코드 버퍼가 너무 큽니다 ({} MB, 최대 {} MB)",
            actual_peak / (1024 * 1024),
            MAX_DECODE_BYTES / (1024 * 1024)
        )));
    }

    let pixels = match decoded {
        DecodedAvif::Rgb8(image) => {
            PixelData::Rgb8(shrink_rgb(cast_vec(image.into_buf()), source, target)?)
        }
        DecodedAvif::Rgba8(image) => {
            PixelData::Rgba8(shrink_rgba(cast_vec(image.into_buf()), source, target)?)
        }
        DecodedAvif::Rgb16(image) => {
            PixelData::Rgb16(shrink_rgb16(cast_vec(image.into_buf()), source, target)?)
        }
        DecodedAvif::Rgba16(image) => {
            PixelData::Rgba16(shrink_rgba16(cast_vec(image.into_buf()), source, target)?)
        }
        DecodedAvif::Gray8(image) => {
            let gray: Vec<u8> = cast_vec(image.into_buf());
            PixelData::Rgb8(shrink_rgb(expand_gray8(&gray), source, target)?)
        }
        DecodedAvif::Gray16(image) => {
            let gray: Vec<u16> = cast_vec(image.into_buf());
            PixelData::Rgb16(shrink_rgb16(expand_gray16(&gray), source, target)?)
        }
    };

    let stats = DecodeStats {
        source,
        output: target,
        divisor: 1,
        resampled,
        decode_ms: started.elapsed().as_secs_f64() * 1000.0,
    };
    let format = if label.is_empty() { "AVIF" } else { label };
    Ok((ImageData::new(target, pixels, format), stats))
}

/// Validate the container and AV1 sequence header before decoding, using the
/// same parser (`avif-parse`) that `avif-decode` uses internally.
fn check_header(bytes: &[u8], label: &str) -> Result<(Size, u64), DecodeError> {
    let parsed = AvifData::from_reader(&mut Cursor::new(bytes))
        .map_err(|error| DecodeError::new(format!("{label} 헤더를 읽지 못했습니다: {error}")))?;
    let meta = parsed
        .primary_item_metadata()
        .map_err(|error| DecodeError::new(format!("{label} 헤더를 읽지 못했습니다: {error}")))?;

    let source = Size::new(meta.max_frame_width.get(), meta.max_frame_height.get());
    let has_alpha = parsed.alpha_item.is_some();
    let mut bytes_per_pixel =
        check_limits(source, meta.bit_depth, has_alpha, meta.monochrome, label)?;

    // The alpha auxiliary item is decoded at full resolution as well, so a
    // small color item with a huge alpha item must not slip past the budget.
    if has_alpha {
        let alpha = parsed
            .alpha_item_metadata()
            .map_err(|error| DecodeError::new(format!("{label} 헤더를 읽지 못했습니다: {error}")))?
            .ok_or_else(|| DecodeError::new(format!("{label} 알파 정보를 읽지 못했습니다")))?;
        let alpha_source = Size::new(alpha.max_frame_width.get(), alpha.max_frame_height.get());
        let alpha_bpp = check_limits(alpha_source, alpha.bit_depth, false, true, label)?;
        bytes_per_pixel = bytes_per_pixel.max(alpha_bpp);
    }
    Ok((source, bytes_per_pixel))
}

/// Reject frames whose full-resolution buffer would exceed the shared limits.
/// Returns the bytes per pixel used for the peak estimate.
fn check_limits(
    source: Size,
    bit_depth: u8,
    has_alpha: bool,
    monochrome: bool,
    label: &str,
) -> Result<u64, DecodeError> {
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

    // Peak footprint at full resolution: the decoded frame plus the expansion
    // this module performs for monochrome samples. AVIF with alpha decodes to
    // RGBA; otherwise RGB. 10/12-bit frames use two bytes per channel.
    let bytes_per_channel = if bit_depth > 8 { 2 } else { 1 };
    let channels = if has_alpha || monochrome { 4 } else { 3 };
    let bytes_per_pixel = bytes_per_channel * channels;
    let decoded_bytes = source
        .area()
        .checked_mul(bytes_per_pixel)
        .ok_or_else(|| DecodeError::resource_limit("AVIF 크기가 너무 큽니다"))?;
    if decoded_bytes > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "{label} 디코드 버퍼가 너무 큽니다 ({} MB, 최대 {} MB)",
            decoded_bytes / (1024 * 1024),
            MAX_DECODE_BYTES / (1024 * 1024)
        )));
    }
    Ok(bytes_per_pixel)
}

/// Downscale an interleaved 16-bit RGB buffer.
fn shrink_rgb16(pixels: Vec<u16>, source: Size, target: Size) -> Result<Vec<u16>, DecodeError> {
    if pixels.len() != source.area() as usize * 3 {
        return Err(DecodeError::new("RGB16 버퍼 크기가 올바르지 않습니다"));
    }
    if source == target {
        return Ok(pixels);
    }
    let image = ImageBuffer::<Rgb<u16>, Vec<u16>>::from_raw(source.w, source.h, pixels)
        .ok_or_else(|| DecodeError::new("RGB16 버퍼 크기가 올바르지 않습니다"))?;
    Ok(image::imageops::resize(
        &image,
        target.w,
        target.h,
        super::interpolation().image_filter(),
    )
    .into_raw())
}

/// Downscale an interleaved 16-bit RGBA buffer.
fn shrink_rgba16(pixels: Vec<u16>, source: Size, target: Size) -> Result<Vec<u16>, DecodeError> {
    if pixels.len() != source.area() as usize * 4 {
        return Err(DecodeError::new("RGBA16 버퍼 크기가 올바르지 않습니다"));
    }
    if source == target {
        return Ok(pixels);
    }
    let image = ImageBuffer::<Rgba<u16>, Vec<u16>>::from_raw(source.w, source.h, pixels)
        .ok_or_else(|| DecodeError::new("RGBA16 버퍼 크기가 올바르지 않습니다"))?;
    Ok(image::imageops::resize(
        &image,
        target.w,
        target.h,
        super::interpolation().image_filter(),
    )
    .into_raw())
}

fn expand_gray8(gray: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(gray.len() * 3);
    for &luma in gray {
        rgb.extend_from_slice(&[luma, luma, luma]);
    }
    rgb
}

fn expand_gray16(gray: &[u16]) -> Vec<u16> {
    let mut rgb = Vec::with_capacity(gray.len() * 3);
    for &luma in gray {
        rgb.extend_from_slice(&[luma, luma, luma]);
    }
    rgb
}

/// Iterate one box header. Returns `(type, content_start, box_end)`.
fn next_box(bytes: &[u8], offset: usize, end: usize) -> Option<([u8; 4], usize, usize)> {
    if offset.checked_add(8)? > end {
        return None;
    }
    let size32 = u32::from_be_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?);
    let name: [u8; 4] = bytes.get(offset + 4..offset + 8)?.try_into().ok()?;
    let (header, size) = if size32 == 1 {
        if offset.checked_add(16)? > end {
            return None;
        }
        let size = u64::from_be_bytes(bytes.get(offset + 8..offset + 16)?.try_into().ok()?);
        (16usize, usize::try_from(size).ok()?)
    } else if size32 == 0 {
        (8usize, end.checked_sub(offset)?)
    } else {
        (8usize, size32 as usize)
    };
    if size < header {
        return None;
    }
    let box_end = offset.checked_add(size)?;
    if box_end > end {
        return None;
    }
    Some((name, offset + header, box_end))
}

/// Reject an AVIF whose container declares a canvas/tile over the shared
/// limits. This covers grid/tiled images that `avif-parse` refuses to decode
/// and that would otherwise reach the WIC fallback unchecked.
pub(crate) fn check_container_ispe(bytes: &[u8], label: &str) -> Result<(), DecodeError> {
    // The `ispe` boxes carry geometry only. A 10/12-bit grid needs more bytes
    // per pixel than an 8-bit RGB canvas, and an alpha/channel count above
    // three needs the fourth channel. Read the `pixi` values first and use the
    // worst case for this preflight.
    let (bits_per_channel, channels) = container_info(bytes).unwrap_or((8, 4));
    let out_channels: u64 = match channels {
        0 | 1 => 3, // monochrome expands to RGB
        2 => 4,     // luma + alpha expands to RGBA
        3 => 3,
        _ => 4,
    };
    let bytes_per_pixel = out_channels * u64::from(bits_per_channel.div_ceil(8)).max(1);
    let mut offset = 0usize;
    while let Some((name, content, end)) = next_box(bytes, offset, bytes.len()) {
        if &name == b"meta" {
            check_meta_boxes(
                bytes,
                content.saturating_add(4),
                end,
                label,
                bytes_per_pixel,
            )?;
        }
        offset = end;
    }
    Ok(())
}

/// Largest `pixi` bit depth and channel count anywhere in the container. Used
/// as a conservative multiplier before item/property association is parsed.
fn container_info(bytes: &[u8]) -> Option<(u8, u8)> {
    let mut max_info: Option<(u8, u8)> = None;
    let mut offset = 0usize;
    while let Some((name, content, end)) = next_box(bytes, offset, bytes.len()) {
        if &name == b"meta"
            && let Some(info) = meta_info(bytes, content.saturating_add(4), end)
        {
            max_info = Some(match max_info {
                Some((bits, channels)) => (bits.max(info.0), channels.max(info.1)),
                None => info,
            });
        }
        offset = end;
    }
    max_info
}

fn meta_info(bytes: &[u8], start: usize, end: usize) -> Option<(u8, u8)> {
    let mut max_info: Option<(u8, u8)> = None;
    let mut offset = start.min(end);
    while let Some((name, content, box_end)) = next_box(bytes, offset, end) {
        if &name == b"iprp"
            && let Some(info) = iprp_info(bytes, content, box_end)
        {
            max_info = Some(match max_info {
                Some((bits, channels)) => (bits.max(info.0), channels.max(info.1)),
                None => info,
            });
        }
        offset = box_end;
    }
    max_info
}

fn iprp_info(bytes: &[u8], start: usize, end: usize) -> Option<(u8, u8)> {
    let mut max_info: Option<(u8, u8)> = None;
    let mut offset = start.min(end);
    while let Some((name, content, box_end)) = next_box(bytes, offset, end) {
        if &name == b"ipco"
            && let Some(info) = ipco_info(bytes, content, box_end)
        {
            max_info = Some(match max_info {
                Some((bits, channels)) => (bits.max(info.0), channels.max(info.1)),
                None => info,
            });
        }
        offset = box_end;
    }
    max_info
}

fn ipco_info(bytes: &[u8], start: usize, end: usize) -> Option<(u8, u8)> {
    let mut max_info: Option<(u8, u8)> = None;
    let mut offset = start.min(end);
    while let Some((name, content, box_end)) = next_box(bytes, offset, end) {
        // FullBox header (4) + channel count (1) + N bit-depth bytes.
        if &name == b"pixi"
            && content
                .checked_add(5)
                .is_some_and(|needed| needed <= box_end)
        {
            let channels = bytes[content + 4];
            let bits_end = content
                .saturating_add(5)
                .saturating_add(usize::from(channels))
                .min(box_end);
            let mut max_bits = 0u8;
            for &bits in &bytes[content + 5..bits_end] {
                max_bits = max_bits.max(bits);
            }
            max_info = Some(match max_info {
                Some((bits, current_channels)) => {
                    (bits.max(max_bits), current_channels.max(channels))
                }
                None => (max_bits, channels),
            });
        }
        offset = box_end;
    }
    max_info
}

fn check_meta_boxes(
    bytes: &[u8],
    start: usize,
    end: usize,
    label: &str,
    bytes_per_pixel: u64,
) -> Result<(), DecodeError> {
    let mut offset = start.min(end);
    while let Some((name, content, box_end)) = next_box(bytes, offset, end) {
        if &name == b"iprp" {
            check_iprp_boxes(bytes, content, box_end, label, bytes_per_pixel)?;
        }
        offset = box_end;
    }
    Ok(())
}

fn check_iprp_boxes(
    bytes: &[u8],
    start: usize,
    end: usize,
    label: &str,
    bytes_per_pixel: u64,
) -> Result<(), DecodeError> {
    let mut offset = start.min(end);
    while let Some((name, content, box_end)) = next_box(bytes, offset, end) {
        if &name == b"ipco" {
            check_ipco_boxes(bytes, content, box_end, label, bytes_per_pixel)?;
        }
        offset = box_end;
    }
    Ok(())
}

fn check_ipco_boxes(
    bytes: &[u8],
    start: usize,
    end: usize,
    label: &str,
    bytes_per_pixel: u64,
) -> Result<(), DecodeError> {
    let mut offset = start.min(end);
    while let Some((name, content, box_end)) = next_box(bytes, offset, end) {
        if &name == b"ispe"
            && content
                .checked_add(12)
                .is_some_and(|needed| needed <= box_end)
        {
            let width = u32::from_be_bytes(
                bytes
                    .get(content + 4..content + 8)
                    .and_then(|slice| slice.try_into().ok())
                    .unwrap_or([0; 4]),
            );
            let height = u32::from_be_bytes(
                bytes
                    .get(content + 8..content + 12)
                    .and_then(|slice| slice.try_into().ok())
                    .unwrap_or([0; 4]),
            );
            let area = u64::from(width) * u64::from(height);
            // RGB/RGBA expansion is included in `bytes_per_pixel`, so this
            // covers 10/12-bit alpha grids as well as plain 8-bit canvases.
            if area > MAX_SOURCE_PIXELS || area.saturating_mul(bytes_per_pixel) > MAX_DECODE_BYTES {
                return Err(DecodeError::resource_limit(format!(
                    "{label} 컨테이너 크기가 너무 큽니다 ({width}×{height})"
                )));
            }
        }
        offset = box_end;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be_box(name: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(payload);
        out
    }

    fn container_with_ispe(width: u32, height: u32) -> Vec<u8> {
        let mut ispe = vec![0u8; 4]; // version/flags
        ispe.extend_from_slice(&width.to_be_bytes());
        ispe.extend_from_slice(&height.to_be_bytes());
        let ipco = be_box(b"ipco", &be_box(b"ispe", &ispe));
        let iprp = be_box(b"iprp", &ipco);
        let mut meta = vec![0u8; 4]; // version/flags
        meta.extend_from_slice(&iprp);
        be_box(b"meta", &meta)
    }

    fn container_with_pixi(width: u32, height: u32, bits: u8) -> Vec<u8> {
        let mut ispe = vec![0u8; 4];
        ispe.extend_from_slice(&width.to_be_bytes());
        ispe.extend_from_slice(&height.to_be_bytes());
        // FullBox version/flags, channel count, three bit depths.
        let pixi = [0u8, 0, 0, 0, 3, bits, bits, bits];
        let mut ipco_payload = be_box(b"ispe", &ispe);
        ipco_payload.extend_from_slice(&be_box(b"pixi", &pixi));
        let ipco = be_box(b"ipco", &ipco_payload);
        let iprp = be_box(b"iprp", &ipco);
        let mut meta = vec![0u8; 4];
        meta.extend_from_slice(&iprp);
        be_box(b"meta", &meta)
    }

    #[test]
    fn container_ispe_rejects_oversized_grid_canvas() {
        assert!(check_container_ispe(&container_with_ispe(64, 64), "AVIF").is_ok());
        let error = check_container_ispe(&container_with_ispe(20_000, 20_000), "AVIF")
            .expect_err("oversized canvas");
        assert!(!error.allows_fallback());
    }

    #[test]
    fn container_ispe_accounts_for_ten_bit_depth() {
        // 100 MP * 4 Bpp = 400 MB fits, but 10-bit RGBA needs 8 Bpp.
        assert!(check_container_ispe(&container_with_ispe(10_000, 10_000), "AVIF").is_ok());
        let error = check_container_ispe(&container_with_pixi(10_000, 10_000, 10), "AVIF")
            .expect_err("10-bit canvas");
        assert!(!error.allows_fallback());
        // 150 MP 8-bit RGB is 450 MB (fits); treating it as RGBA would reject
        // a valid image.
        assert!(check_container_ispe(&container_with_pixi(15_000, 10_000, 8), "AVIF").is_ok());
    }

    #[test]
    fn decodes_small_avif() {
        let bytes = include_bytes!("../../tests/assets/tiny.avif");
        let (image, stats) = decode_avif(bytes, "AVIF", 4_000_000, 8192).expect("decode");
        assert_eq!(image.size, Size::new(64, 64));
        assert_eq!(stats.source, Size::new(64, 64));
        assert_eq!(stats.output, Size::new(64, 64));
        assert!(matches!(image.pixels, PixelData::Rgb8(_)));
    }

    #[test]
    fn decodes_10bit_avif() {
        let bytes = include_bytes!("../../tests/assets/tiny16.avif");
        let (image, stats) = decode_avif(bytes, "AVIF", 4_000_000, 8192).expect("decode");
        assert_eq!(image.size, Size::new(64, 64));
        assert_eq!(stats.source, Size::new(64, 64));
        assert!(matches!(image.pixels, PixelData::Rgb16(_)));
    }

    #[test]
    fn respects_the_pixel_budget() {
        let bytes = include_bytes!("../../tests/assets/tiny.avif");
        let (image, stats) = decode_avif(bytes, "AVIF", 1_024, 8192).expect("decode");
        assert!(stats.resampled);
        assert!(image.size.w * image.size.h <= 1_024);
    }

    #[test]
    fn decodes_avif_with_alpha() {
        let bytes = include_bytes!("../../tests/assets/tiny_alpha.avif");
        let (image, stats) = decode_avif(bytes, "AVIF", 4_000_000, 8192).expect("decode");
        assert_eq!(image.size, Size::new(64, 64));
        assert_eq!(stats.source, Size::new(64, 64));
        assert!(matches!(image.pixels, PixelData::Rgba8(_)));
    }

    #[test]
    fn rejects_non_avif_bytes() {
        assert!(decode_avif(b"not an image", "AVIF", 1_000_000, 8192).is_err());
    }

    #[test]
    fn header_check_reads_the_frame_size() {
        let bytes = include_bytes!("../../tests/assets/tiny.avif");
        assert_eq!(check_header(bytes, "AVIF").unwrap().0, Size::new(64, 64));
        let bytes = include_bytes!("../../tests/assets/tiny16.avif");
        assert_eq!(check_header(bytes, "AVIF").unwrap().0, Size::new(64, 64));
        let bytes = include_bytes!("../../tests/assets/tiny_alpha.avif");
        assert_eq!(check_header(bytes, "AVIF").unwrap().0, Size::new(64, 64));
    }

    #[test]
    fn limits_reject_frames_over_the_byte_budget() {
        // 14000 x 14000 RGB8 = 588 MB > 512 MB, but still under 200 MP.
        let error = check_limits(Size::new(14_000, 14_000), 8, false, false, "AVIF").unwrap_err();
        assert!(!error.allows_fallback());
        assert!(error.to_string().contains("너무 큽니다"), "{error}");

        // 10-bit RGB doubles the per-pixel footprint: 10000 x 10000 = 600 MB.
        let error = check_limits(Size::new(10_000, 10_000), 10, false, false, "AVIF").unwrap_err();
        assert!(!error.allows_fallback());

        // The shared 200 MP source cap still applies first.
        let error = check_limits(Size::new(20_000, 20_000), 8, false, false, "AVIF").unwrap_err();
        assert!(!error.allows_fallback());
    }

    #[test]
    fn shrink_16bit_helpers_reject_mismatched_buffers() {
        let source = Size::new(2, 2);
        let target = Size::new(1, 1);
        assert!(shrink_rgb16(vec![0; 11], source, target).is_err());
        assert!(shrink_rgba16(vec![0; 15], source, target).is_err());
    }
}
