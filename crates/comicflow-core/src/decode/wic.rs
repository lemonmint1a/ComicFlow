//! HEIF/HEIC, AVIF and JPEG XR decoding through the Windows Imaging Component.
//!
//! Windows ships HEIF and AV1 image codecs as store extensions, and the JPEG XR
//! codec is part of the OS. Using WIC keeps the executable free of native
//! libheif/dav1d/libjxr binaries while matching the codecs the Python app
//! already relied on.

use std::time::Instant;

use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat16bppGrayFixedPoint,
    GUID_WICPixelFormat16bppGrayHalf, GUID_WICPixelFormat32bppBGRA,
    GUID_WICPixelFormat32bppGrayFixedPoint, GUID_WICPixelFormat32bppGrayFloat,
    GUID_WICPixelFormat32bppRGBA1010102XR, GUID_WICPixelFormat32bppRGBE,
    GUID_WICPixelFormat48bppRGBFixedPoint, GUID_WICPixelFormat64bppPRGBAHalf,
    GUID_WICPixelFormat64bppRGBAFixedPoint, GUID_WICPixelFormat64bppRGBAHalf,
    GUID_WICPixelFormat64bppRGBFixedPoint, GUID_WICPixelFormat64bppRGBHalf,
    GUID_WICPixelFormat96bppRGBFixedPoint, GUID_WICPixelFormat128bppPRGBAFloat,
    GUID_WICPixelFormat128bppRGBAFixedPoint, GUID_WICPixelFormat128bppRGBAFloat,
    GUID_WICPixelFormat128bppRGBFixedPoint, GUID_WICPixelFormat128bppRGBFloat, IWICBitmapScaler,
    IWICBitmapSource, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeHighQualityCubic, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::Interface;

use super::jpeg::{DecodeError, DecodeStats};
use super::{ImageData, MAX_DECODE_BYTES, MAX_SOURCE_PIXELS, PixelData, Size};

/// Decode HEIF/HEIC or AVIF bytes with the installed Windows codecs.
pub fn decode_wic(
    bytes: &[u8],
    label: &str,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    decode_wic_with(bytes, label, max_pixels, max_side, false)
}

/// Decode JPEG XR bytes. The Windows JPEG XR codec is part of the OS, and
/// reports HDR frames as native float pixels, so keep that range for the HDR
/// panel instead of letting WIC tone-map to 8-bit.
pub fn decode_jxr(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    decode_wic_with(bytes, "JXR", max_pixels, max_side, true)
}

fn decode_wic_with(
    bytes: &[u8],
    label: &str,
    max_pixels: u64,
    max_side: u32,
    preserve_hdr: bool,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();
    let decoded = decode_inner(bytes, label, max_pixels, max_side, preserve_hdr)?;
    let stats = DecodeStats {
        source: decoded.source,
        output: decoded.target,
        divisor: 1,
        resampled: decoded.resampled,
        decode_ms: started.elapsed().as_secs_f64() * 1000.0,
    };

    Ok((ImageData::new(decoded.target, decoded.pixels, label), stats))
}

struct Decoded {
    source: Size,
    target: Size,
    resampled: bool,
    pixels: PixelData,
}

fn decode_inner(
    bytes: &[u8],
    label: &str,
    max_pixels: u64,
    max_side: u32,
    preserve_hdr: bool,
) -> Result<Decoded, DecodeError> {
    if bytes.len() > u32::MAX as usize {
        return Err(DecodeError::new("입력이 너무 큽니다"));
    }

    // SAFETY: WIC is a COM API. The decode workers are dedicated threads, so a
    // per-call apartment initialization is safe even when repeated.
    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
    let result = unsafe { decode_com_objects(bytes, label, max_pixels, max_side, preserve_hdr) };
    if initialized {
        unsafe { CoUninitialize() };
    }
    result
}

unsafe fn decode_com_objects(
    bytes: &[u8],
    label: &str,
    max_pixels: u64,
    max_side: u32,
    preserve_hdr: bool,
) -> Result<Decoded, DecodeError> {
    let stream = unsafe { SHCreateMemStream(Some(bytes)) }
        .ok_or_else(|| DecodeError::new(format!("{label} 메모리 스트림을 만들지 못했습니다")))?;

    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.map_err(
            |error| DecodeError::new(format!("WIC 팩토리를 만들지 못했습니다: {error}")),
        )?;

    let decoder = unsafe {
        factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
    }
    .map_err(|error| {
        DecodeError::new(format!(
            "{label} 디코더를 찾지 못했습니다 (Windows 이미지 코덱 확장 설치 확인): {error}"
        ))
    })?;

    let frame = unsafe { decoder.GetFrame(0) }.map_err(|error| {
        DecodeError::new(format!("{label} 첫 프레임을 읽지 못했습니다: {error}"))
    })?;

    let mut width = 0u32;
    let mut height = 0u32;
    unsafe { frame.GetSize(&mut width, &mut height) }
        .map_err(|error| DecodeError::new(format!("{label} 크기를 읽지 못했습니다: {error}")))?;

    let source = Size::new(width, height);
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

    // The JPEG XR codec reports HDR frames as float/fixed-point pixels. Ask for
    // float output only in that case: converting ordinary 8-bit sRGB through
    // 128bppRGBAFloat would linearize it, and the tone mapper expects linear
    // scene data only for actual HDR sources.
    let native_format = unsafe { frame.GetPixelFormat() }.ok();
    let hdr_source =
        preserve_hdr && native_format.is_some_and(|format| is_hdr_pixel_format(&format));

    let (target, resampled) = source.fit_budget(max_pixels, max_side);

    // Native IWICBitmapSourceTransform scaling was evaluated for large HEIC
    // frames: CopyPixels succeeds (32bppBGR at the requested size), but the HEVC
    // codec still allocates its full reference-frame set, so the ~1.2GB peak is
    // unchanged. Keep the simpler scaler path; the peak is documented as a
    // codec limitation in docs/MEMORY-WORK-SUMMARY.md.

    // Scale inside WIC so the full-resolution bitmap is never materialized.
    let scaler: Option<IWICBitmapScaler> = if resampled {
        let scaler = unsafe { factory.CreateBitmapScaler() }.map_err(|error| {
            DecodeError::new(format!("{label} 스케일러를 만들지 못했습니다: {error}"))
        })?;
        unsafe {
            scaler.Initialize(
                &frame,
                target.w,
                target.h,
                WICBitmapInterpolationModeHighQualityCubic,
            )
        }
        .map_err(|error| DecodeError::new(format!("{label} 스케일 초기화 실패: {error}")))?;
        Some(scaler)
    } else {
        None
    };

    let converter = unsafe { factory.CreateFormatConverter() }.map_err(|error| {
        DecodeError::new(format!("{label} 형식 변환기를 만들지 못했습니다: {error}"))
    })?;
    let source_ref: IWICBitmapSource = match &scaler {
        Some(scaler) => scaler.cast().map_err(|error| {
            DecodeError::new(format!(
                "{label} 스케일러 인터페이스를 얻지 못했습니다: {error}"
            ))
        })?,
        None => frame.cast().map_err(|error| {
            DecodeError::new(format!(
                "{label} 프레임 인터페이스를 얻지 못했습니다: {error}"
            ))
        })?,
    };

    if hdr_source {
        unsafe {
            converter.Initialize(
                &source_ref,
                &GUID_WICPixelFormat128bppRGBAFloat,
                WICBitmapDitherTypeNone,
                None::<&windows::Win32::Graphics::Imaging::IWICPalette>,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
        }
        .map_err(|error| DecodeError::new(format!("{label} HDR 변환 실패: {error}")))?;

        let (stride, total_bytes) = checked_output_size(target, 16, label)?;
        let stride_u32 = u32::try_from(stride).map_err(|_| {
            DecodeError::resource_limit(format!("{label} 스트라이드가 너무 큽니다"))
        })?;
        // WIC writes bytes; keep the destination as f32 so dropping the alpha
        // channel can compact in place instead of allocating a second buffer.
        let mut rgba = vec![0f32; total_bytes / size_of::<f32>()];
        unsafe {
            converter.CopyPixels(
                std::ptr::null(),
                stride_u32,
                bytemuck::cast_slice_mut(&mut rgba),
            )
        }
        .map_err(|error| DecodeError::new(format!("{label} 픽셀 복사 실패: {error}")))?;

        return Ok(Decoded {
            source,
            target,
            resampled,
            pixels: pixels_from_rgba_float(rgba),
        });
    }

    unsafe {
        converter.Initialize(
            &source_ref,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None::<&windows::Win32::Graphics::Imaging::IWICPalette>,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
    }
    .map_err(|error| DecodeError::new(format!("{label} RGBA 변환 실패: {error}")))?;

    let (stride, total_bytes) = checked_output_size(target, 4, label)?;
    let stride_u32 = u32::try_from(stride)
        .map_err(|_| DecodeError::resource_limit(format!("{label} 스트라이드가 너무 큽니다")))?;
    let mut bgra = vec![0u8; total_bytes];
    unsafe { converter.CopyPixels(std::ptr::null(), stride_u32, &mut bgra) }
        .map_err(|error| DecodeError::new(format!("{label} 픽셀 복사 실패: {error}")))?;

    // WIC gives BGRA. Swap to RGBA and drop a fully opaque alpha channel.
    Ok(Decoded {
        source,
        target,
        resampled,
        pixels: pixels_from_bgra(&bgra),
    })
}

/// True for the native JPEG XR formats that carry values outside the SDR
/// [0, 1] range. Converting one of these to 8-bit would clip highlights before
/// the tone mapper ever sees them.
fn is_hdr_pixel_format(format: &windows::core::GUID) -> bool {
    // JPEG XR stores HDR in half/float or 16.16 fixed point. 16-bit integer
    // formats are deliberately absent: those are ordinary SDR pixels, and
    // converting them to linear float would change their appearance.
    const HDR_FORMATS: &[windows::core::GUID] = &[
        GUID_WICPixelFormat16bppGrayHalf,
        GUID_WICPixelFormat16bppGrayFixedPoint,
        GUID_WICPixelFormat32bppGrayFloat,
        GUID_WICPixelFormat32bppGrayFixedPoint,
        GUID_WICPixelFormat32bppRGBE,
        GUID_WICPixelFormat32bppRGBA1010102XR,
        GUID_WICPixelFormat48bppRGBFixedPoint,
        GUID_WICPixelFormat64bppRGBHalf,
        GUID_WICPixelFormat64bppRGBAHalf,
        GUID_WICPixelFormat64bppPRGBAHalf,
        GUID_WICPixelFormat64bppRGBFixedPoint,
        GUID_WICPixelFormat64bppRGBAFixedPoint,
        GUID_WICPixelFormat96bppRGBFixedPoint,
        GUID_WICPixelFormat128bppRGBFloat,
        GUID_WICPixelFormat128bppRGBAFloat,
        GUID_WICPixelFormat128bppPRGBAFloat,
        GUID_WICPixelFormat128bppRGBFixedPoint,
        GUID_WICPixelFormat128bppRGBAFixedPoint,
    ];
    HDR_FORMATS.contains(format)
}

/// Compute a row stride and buffer size for `bytes_per_pixel` with overflow
/// and policy checks.
fn checked_output_size(
    target: Size,
    bytes_per_pixel: usize,
    label: &str,
) -> Result<(usize, usize), DecodeError> {
    let stride = usize::try_from(target.w)
        .ok()
        .and_then(|width| width.checked_mul(bytes_per_pixel))
        .ok_or_else(|| DecodeError::resource_limit(format!("{label} 출력 폭이 너무 큽니다")))?;
    let total = stride
        .checked_mul(target.h as usize)
        .ok_or_else(|| DecodeError::resource_limit(format!("{label} 출력 버퍼가 너무 큽니다")))?;
    if total as u64 > MAX_DECODE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "{label} 디코드 버퍼가 제한을 초과했습니다"
        )));
    }
    Ok((stride, total))
}

/// Convert WIC BGRA rows into the compact RGB/RGBA format used by the app.
fn pixels_from_bgra(bgra: &[u8]) -> PixelData {
    let opaque = bgra.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255);
    let mut pixels = Vec::with_capacity(bgra.len() / 4 * if opaque { 3 } else { 4 });
    for pixel in bgra.as_chunks::<4>().0 {
        pixels.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        if !opaque {
            pixels.push(pixel[3]);
        }
    }
    if opaque {
        PixelData::Rgb8(pixels)
    } else {
        PixelData::Rgba8(pixels)
    }
}

/// Convert WIC 128bppRGBAFloat samples into linear float pixels, dropping the
/// alpha channel when every sample is opaque. Compaction happens in place: the
/// RGB write index is always behind the RGBA read index.
fn pixels_from_rgba_float(mut rgba: Vec<f32>) -> PixelData {
    let opaque = rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] >= 1.0);
    if !opaque {
        return PixelData::RgbaF32(rgba);
    }

    let mut write = 0;
    for read in (0..rgba.len()).step_by(4) {
        rgba[write] = rgba[read];
        rgba[write + 1] = rgba[read + 1];
        rgba[write + 2] = rgba[read + 2];
        write += 3;
    }
    rgba.truncate(write);
    PixelData::RgbF32(rgba)
}

/// Decode an embedded thumbnail when the codec exposes one. Returns `Ok(None)`
/// when the file has no thumbnail, so the caller can fall back to the full
/// decode without treating it as an error.
pub fn decode_wic_preview(
    bytes: &[u8],
    label: &str,
    max_pixels: u64,
    max_side: u32,
) -> Result<Option<(ImageData, DecodeStats)>, DecodeError> {
    if bytes.len() > u32::MAX as usize {
        return Err(DecodeError::new("입력이 너무 큽니다"));
    }
    let started = Instant::now();
    // SAFETY: same per-call COM apartment as decode_wic.
    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
    let result = unsafe { preview_com_objects(bytes, label, max_pixels, max_side) };
    if initialized {
        unsafe { CoUninitialize() };
    }
    result.map(|option| {
        option.map(|(image, mut stats)| {
            stats.decode_ms = started.elapsed().as_secs_f64() * 1000.0;
            (image, stats)
        })
    })
}

unsafe fn preview_com_objects(
    bytes: &[u8],
    label: &str,
    max_pixels: u64,
    max_side: u32,
) -> Result<Option<(ImageData, DecodeStats)>, DecodeError> {
    let stream = unsafe { SHCreateMemStream(Some(bytes)) }
        .ok_or_else(|| DecodeError::new(format!("{label} 메모리 스트림을 만들지 못했습니다")))?;
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.map_err(
            |error| DecodeError::new(format!("WIC 팩토리를 만들지 못했습니다: {error}")),
        )?;
    let decoder = unsafe {
        factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
    }
    .map_err(|error| DecodeError::new(format!("{label} 디코더를 찾지 못했습니다: {error}")))?;
    let frame = unsafe { decoder.GetFrame(0) }.map_err(|error| {
        DecodeError::new(format!("{label} 첫 프레임을 읽지 못했습니다: {error}"))
    })?;

    let mut full_width = 0u32;
    let mut full_height = 0u32;
    let _ = unsafe { frame.GetSize(&mut full_width, &mut full_height) };
    let full_size = Size::new(full_width, full_height);

    let thumbnail = match unsafe { frame.GetThumbnail() } {
        Ok(thumbnail) => thumbnail,
        Err(_) => return Ok(None),
    };
    let mut width = 0u32;
    let mut height = 0u32;
    unsafe { thumbnail.GetSize(&mut width, &mut height) }.map_err(|error| {
        DecodeError::new(format!("{label} 썸네일 크기를 읽지 못했습니다: {error}"))
    })?;
    let source = Size::new(width, height);
    if source.w == 0 || source.h == 0 {
        return Ok(None);
    }
    // The thumbnail is decoded and scaled inside WIC before it reaches our
    // output buffer, so bound its declared size like a full frame.
    if source.area() > MAX_SOURCE_PIXELS {
        return Err(DecodeError::resource_limit(format!(
            "썸네일이 너무 큽니다 ({}×{}, 최대 {} MP)",
            source.w,
            source.h,
            MAX_SOURCE_PIXELS / 1_000_000
        )));
    }

    let (target, resampled) = source.fit_budget(max_pixels, max_side);
    let scaler: Option<IWICBitmapScaler> = if resampled {
        let scaler = unsafe { factory.CreateBitmapScaler() }.map_err(|error| {
            DecodeError::new(format!("{label} 스케일러를 만들지 못했습니다: {error}"))
        })?;
        unsafe {
            scaler.Initialize(
                &thumbnail,
                target.w,
                target.h,
                WICBitmapInterpolationModeHighQualityCubic,
            )
        }
        .map_err(|error| DecodeError::new(format!("{label} 썸네일 스케일 실패: {error}")))?;
        Some(scaler)
    } else {
        None
    };

    let converter = unsafe { factory.CreateFormatConverter() }.map_err(|error| {
        DecodeError::new(format!("{label} 형식 변환기를 만들지 못했습니다: {error}"))
    })?;
    let source_ref: IWICBitmapSource = match &scaler {
        Some(scaler) => scaler.cast().map_err(|error| {
            DecodeError::new(format!(
                "{label} 스케일러 인터페이스를 얻지 못했습니다: {error}"
            ))
        })?,
        None => thumbnail,
    };
    unsafe {
        converter.Initialize(
            &source_ref,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None::<&windows::Win32::Graphics::Imaging::IWICPalette>,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
    }
    .map_err(|error| DecodeError::new(format!("{label} 썸네일 RGBA 변환 실패: {error}")))?;

    let (stride, total_bytes) = checked_output_size(target, 4, label)?;
    let stride_u32 = u32::try_from(stride)
        .map_err(|_| DecodeError::resource_limit(format!("{label} 스트라이드가 너무 큽니다")))?;
    let mut bgra = vec![0u8; total_bytes];
    unsafe { converter.CopyPixels(std::ptr::null(), stride_u32, &mut bgra) }
        .map_err(|error| DecodeError::new(format!("{label} 썸네일 픽셀 복사 실패: {error}")))?;

    let mut image = ImageData::new(target, pixels_from_bgra(&bgra), label);
    image.is_preview = true;
    if full_size.w > 0 && full_size.h > 0 {
        image.full_size = full_size;
    }
    let stats = DecodeStats {
        source: if full_size.w > 0 && full_size.h > 0 {
            full_size
        } else {
            source
        },
        output: target,
        divisor: 1,
        resampled,
        decode_ms: 0.0,
    };
    Ok(Some((image, stats)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_a_readable_error_when_codec_is_missing() {
        let error = decode_wic(b"not an image", "AVIF", 1_000_000, 8192).unwrap_err();
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn float_pixels_drop_opaque_alpha_in_place() {
        let rgba = vec![1.0, 2.0, 3.0, 1.0, 4.0, 5.0, 6.0, 1.0, 7.0, 8.0, 9.0, 1.0];
        let PixelData::RgbF32(rgb) = pixels_from_rgba_float(rgba) else {
            panic!("opaque float pixels should drop the alpha channel");
        };
        assert_eq!(rgb, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]);

        let rgba = vec![1.0, 2.0, 3.0, 0.5, 4.0, 5.0, 6.0, 1.0];
        let PixelData::RgbaF32(rgba) = pixels_from_rgba_float(rgba) else {
            panic!("float pixels with alpha must keep four channels");
        };
        assert_eq!(rgba, vec![1.0, 2.0, 3.0, 0.5, 4.0, 5.0, 6.0, 1.0]);
    }
}
