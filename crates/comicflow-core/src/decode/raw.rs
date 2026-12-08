//! Camera RAW decoding.
//!
//! Full RAW development uses the pure-Rust `rawler` pipeline (camera white
//! balance, AHD/PPG demosaic, colour matrix) and hands a linear sRGB float
//! buffer to the HDR tone mapper. When a camera body is unknown to rawler —
//! very new bodies such as the Sony A7 V are the common case — the TIFF
//! IFD/SubIFD chain is walked and the largest embedded JPEG is displayed
//! instead, mirroring the Python build's fallback.

use std::sync::Mutex;
use std::time::Instant;

use rawler::decoders::RawDecodeParams;
use rawler::imgop::chromatic_adaption::adapt_bradford;
use rawler::imgop::develop::{Intermediate, ProcessingStep, RawDevelop};
use rawler::imgop::matrix::{multiply, normalize, pseudo_inverse};
use rawler::imgop::raw::clip_euclidean_norm_avg;
use rawler::imgop::xyz::{Illuminant, SRGB_TO_XYZ_D65};
use rawler::rawimage::{RawImage, RawImageData, RawPhotometricInterpretation};
use rawler::rawsource::RawSource;

use super::jpeg::{DecodeError, DecodeStats};
use super::{ImageData, MAX_DECODE_BYTES, MAX_SOURCE_PIXELS, PixelData, Size};
use crate::formats;

/// Thumbnails and previews stop at the embedded JPEG instead of a full RAW
/// development. 4 MP is comfortably above the 320 px thumbnail budget while
/// still letting a fit-to-window page use the real RAW pipeline.
const PREVIEW_ONLY_PIXELS: u64 = 400_000;
const PREVIEW_ONLY_SIDE: u32 = 480;
/// A normal high-key photo can have a large white background. Only treat
/// nearly complete clipping as evidence of a partial/corrupt RAW decode.
const MAX_CLIPPED_PERCENT: usize = 90;

const TAG_NEW_SUBFILE_TYPE: u16 = 0x00FE;
const TAG_IMAGE_WIDTH: u16 = 0x0100;
const TAG_IMAGE_HEIGHT: u16 = 0x0101;
const TAG_COMPRESSION: u16 = 0x0103;
const TAG_STRIP_OFFSETS: u16 = 0x0111;
const TAG_STRIP_BYTE_COUNTS: u16 = 0x0117;
const TAG_SUB_IFDS: u16 = 0x014A;
const TAG_JPEG_OFFSET: u16 = 0x0201;
const TAG_JPEG_LENGTH: u16 = 0x0202;

/// Bounds for the untrusted TIFF IFD walker. RAW containers are a handy
/// carrier for a crafted SubIFD graph/count that would otherwise make us
/// allocate or loop without limit.
const MAX_IFD_VISITED: usize = 64;
const MAX_IFD_QUEUE: usize = 128;
const MAX_TAG_VALUES: usize = 256;
const MAX_EMBEDDED_JPEG_BYTES: usize = 32 * 1024 * 1024;

/// rawler and the demosaic pass allocate several hundred MB at peak for large
/// sensors. Two decode workers doing that at once is the main memory spike, so
/// RAW development is serialized (thumbnails still use the embedded JPEG path).
static RAW_DECODE_LOCK: Mutex<()> = Mutex::new(());

/// JPEG preview extracted from a TIFF-based RAW container.
struct EmbeddedPreview {
    jpeg: Vec<u8>,
    width: u32,
    height: u32,
}

/// Decode a camera RAW page.
pub fn decode_raw(
    name: &str,
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();
    let ext = formats::ext_of(name);
    let label = raw_label(&ext);
    let preview_only = max_pixels <= PREVIEW_ONLY_PIXELS || max_side <= PREVIEW_ONLY_SIDE;

    if preview_only && let Some(preview) = tiff_embedded_preview(bytes) {
        return decode_embedded_preview(preview, label, max_pixels, max_side, started);
    }

    match develop_raw(bytes, label, max_pixels, max_side) {
        Ok((image, stats)) => Ok((image, stats)),
        // Resource-limit and other policy errors must not be retried through
        // the embedded JPEG or WIC: both are separate decoders that would
        // allocate the same (or more) memory for the same input.
        Err(raw_error) if !raw_error.allows_fallback() => Err(raw_error),
        Err(raw_error) => {
            if let Some(preview) = tiff_embedded_preview(bytes) {
                let mut result =
                    decode_embedded_preview(preview, label, max_pixels, max_side, started)?;
                result.0.info.note = if preview_only {
                    "RAW 내장 JPEG 미리보기".to_owned()
                } else {
                    "RAW 전체 현상 대신 내장 JPEG 미리보기를 표시합니다".to_owned()
                };
                Ok(result)
            } else {
                Err(DecodeError::new(format!(
                    "RAW를 해석할 수 없습니다 ({raw_error})"
                )))
            }
        }
    }
}

fn develop_raw(
    bytes: &[u8],
    label: &str,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();
    // Keep the whole memory-heavy develop serialized. `RawDevelop` and the
    // colour conversion below allocate several full-resolution float buffers;
    // two decode workers doing that at once was the main OOM spike.
    let _guard = RAW_DECODE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let source = RawSource::new_from_slice(bytes);
    let raw = rawler::decode(&source, &RawDecodeParams::default())
        .map_err(|error| DecodeError::new(error.to_string()))?;
    // The fast CFA path allocates 12 bytes per output pixel. The full develop
    // path additionally materializes the intermediate and expands it to a new
    // float buffer before resizing; budget the worst case here instead of the
    // previous 12 B/px estimate, which let a 42 MP RAW reach >1.5 GiB.
    let max_pixels = max_pixels.min(MAX_DECODE_BYTES / 12);

    let sensor = Size::new(raw.width as u32, raw.height as u32);
    if sensor.w == 0 || sensor.h == 0 {
        return Err(DecodeError::new("RAW 센서 크기가 0입니다"));
    }
    if sensor.area() > MAX_SOURCE_PIXELS {
        return Err(DecodeError::resource_limit(format!(
            "RAW 이미지가 너무 큽니다 ({}×{})",
            sensor.w, sensor.h
        )));
    }
    let camera = camera_name(&raw.clean_make, &raw.clean_model);

    // Fast path: interpolate colour directly at the display resolution. The
    // full rawler demosaic creates several full-resolution float buffers
    // (a 32 MP camera needs ~400 MB); this keeps the peak near one output
    // buffer while preserving camera white balance and the colour matrix.
    let (target, resampled, data) = match demosaic_to_target(&raw, max_pixels, max_side) {
        Ok(Some(result)) => result,
        Ok(None) => {
            // Full RAW development materializes several full-resolution
            // float buffers (source + intermediate + RGB). The worst case is
            // about 28 B/px (FourColor intermediate plus the expanded RGB
            // buffer); keep headroom for the resizer's target as well.
            if sensor.area().saturating_mul(32) > MAX_DECODE_BYTES {
                return Err(DecodeError::resource_limit(
                    "RAW 전체 현상 버퍼가 너무 큽니다",
                ));
            }
            let steps = [
                ProcessingStep::Rescale,
                ProcessingStep::Demosaic,
                ProcessingStep::FujiRotate,
                ProcessingStep::CropActiveArea,
                ProcessingStep::WhiteBalance,
                ProcessingStep::Calibrate,
                ProcessingStep::CropDefault,
            ];
            let develop = RawDevelop::new_with(&steps);
            let intermediate = develop
                .develop_intermediate(&raw)
                .map_err(|error| DecodeError::new(error.to_string()))?;
            let (width, height, data) =
                intermediate_to_linear(intermediate).map_err(DecodeError::new)?;
            if width == 0 || height == 0 {
                return Err(DecodeError::new("RAW 현상 결과가 비어 있습니다"));
            }
            let decoded = Size::new(width as u32, height as u32);
            let (target, resampled) = decoded.fit_budget(max_pixels, max_side);
            let data = if resampled {
                resize_rgb_f32(data, width, height, target.w as usize, target.h as usize)
            } else {
                data
            };
            (target, resampled, data)
        }
        Err(error) => return Err(DecodeError::new(error)),
    };

    let mut image = ImageData::new(target, PixelData::RgbF32(data), label);
    image.is_raw = true;
    image.full_size = sensor;
    image.info.camera = camera;
    image.info.note = "RAW 16-bit · 카메라 WB · 고속 디모자이크".to_owned();

    Ok((
        image,
        DecodeStats {
            source: sensor,
            output: target,
            divisor: 1,
            resampled,
            decode_ms: started.elapsed().as_secs_f64() * 1000.0,
        },
    ))
}

/// Normalize camera white-balance coefficients to the green channel.
///
/// Most rawler decoders already divide by the green coefficient, but DNG
/// `AsShotNeutral` values and future decoders are not guaranteed to do so. A
/// file that stores the common 1024-based coefficients would otherwise
/// multiply every pixel by four orders of magnitude and clip to white.
fn normalize_wb(wb: [f32; 4]) -> [f32; 4] {
    if !wb[..3]
        .iter()
        .all(|value| value.is_finite() && *value > 0.0)
    {
        return [1.0, 1.0, 1.0, 1.0];
    }
    let divisor = wb[1];
    if !divisor.is_finite() || divisor <= f32::EPSILON {
        return [1.0, 1.0, 1.0, 1.0];
    }
    [wb[0] / divisor, 1.0, wb[2] / divisor, 1.0]
}

/// Demosaic a CFA image directly into the display budget.
///
/// Each output pixel averages all colour samples in a small source window
/// (3×3 for Bayer, 7×7 for X-Trans). This is a box/bilinear hybrid: it is not
/// as sharp as a full AHD pass but keeps memory flat and handles every Bayer
/// and X-Trans layout that rawler can decode.
fn demosaic_to_target(
    raw: &RawImage,
    max_pixels: u64,
    max_side: u32,
) -> Result<Option<(Size, bool, Vec<f32>)>, String> {
    let RawPhotometricInterpretation::Cfa(config) = &raw.photometric else {
        return Ok(None);
    };
    if !config.cfa.is_rgb() {
        return Ok(None);
    }

    let (crop_x, crop_y, crop_w, crop_h) = if let Some(area) = raw.crop_area.or(raw.active_area) {
        (
            area.p.x.min(raw.width.saturating_sub(1)),
            area.p.y.min(raw.height.saturating_sub(1)),
            area.d.w.min(raw.width.saturating_sub(area.p.x)).max(2),
            area.d.h.min(raw.height.saturating_sub(area.p.y)).max(2),
        )
    } else {
        (0, 0, raw.width, raw.height)
    };
    let source = Size::new(crop_w as u32, crop_h as u32);
    let (target, resampled) = source.fit_budget(max_pixels, max_side);
    let scale_x = crop_w as f32 / target.w as f32;
    let scale_y = crop_h as f32 / target.h as f32;
    let scale = (scale_x + scale_y) * 0.5;
    let radius = if scale > 2.5 { 2 } else { 1 };
    let radius = if config.sensor == rawler::imgop::sensor::SensorType::Xtrans {
        radius.max(3)
    } else {
        radius
    };

    let black = raw.blacklevel.as_bayer_array();
    let white = raw.whitelevel.as_bayer_array();
    let matrix = camera_to_rgb(raw);
    let wb = normalize_wb(raw.wb_coeffs);

    let pixels: PixelSource<'_> = match &raw.data {
        RawImageData::Integer(data) => PixelSource::U16(data),
        RawImageData::Float(data) => PixelSource::F32(data),
    };
    let width = raw.width;
    let height = raw.height;
    let eval = |ix: isize, iy: isize| -> [f32; 3] {
        let mut sum = [0.0f32; 3];
        let mut count = [0u32; 3];
        for dy in -(radius as isize)..=(radius as isize) {
            let sy = (iy + dy).clamp(crop_y as isize, (crop_y + crop_h - 1) as isize) as usize;
            for dx in -(radius as isize)..=(radius as isize) {
                let sx = (ix + dx).clamp(crop_x as isize, (crop_x + crop_w - 1) as isize) as usize;
                let index = sy * width + sx;
                if index >= width * height {
                    continue;
                }
                let plane = config.cfa.color_at(sy, sx);
                let channel = match config.cfa.cfa_color_at(sy, sx) {
                    rawler::cfa::CFAColor::RED => 0usize,
                    rawler::cfa::CFAColor::BLUE => 2usize,
                    _ => 1usize,
                };
                let mut value = pixels.at(index);
                if matches!(&pixels, PixelSource::U16(_)) {
                    let plane = plane.min(3);
                    let black = black[plane];
                    let range = (white[plane] - black).max(1e-6);
                    value = ((value - black) / range).max(0.0);
                }
                sum[channel] += value;
                count[channel] += 1;
            }
        }

        let r = if count[0] > 0 {
            sum[0] / count[0] as f32
        } else {
            0.0
        } * wb[0];
        let g = if count[1] > 0 {
            sum[1] / count[1] as f32
        } else {
            0.0
        } * wb[1];
        let b = if count[2] > 0 {
            sum[2] / count[2] as f32
        } else {
            0.0
        } * wb[2];
        let srgb = [
            matrix[0][0] * r + matrix[0][1] * g + matrix[0][2] * b,
            matrix[1][0] * r + matrix[1][1] * g + matrix[1][2] * b,
            matrix[2][0] * r + matrix[2][1] * g + matrix[2][2] * b,
        ];
        clip_euclidean_norm_avg(&srgb)
    };

    // Cheap corruption check before allocating the full output. Some
    // containers (older CR2 samples in particular) are only partially decoded
    // by rawler and produce huge clipped areas; the embedded JPEG is a better
    // fallback in that case.
    let grid = 48usize;
    let mut coarse_clipped = 0usize;
    for gy in 0..grid {
        let sy = crop_y + gy * crop_h / grid;
        for gx in 0..grid {
            let sx = crop_x + gx * crop_w / grid;
            let rgb = eval(sx as isize, sy as isize);
            if !rgb.iter().all(|channel| channel.is_finite()) {
                return Err("RAW 현상 결과에 유한하지 않은 픽셀이 있습니다".to_owned());
            }
            if rgb[0] >= 0.98 && rgb[1] >= 0.98 && rgb[2] >= 0.98 {
                coarse_clipped += 1;
            }
        }
    }
    if coarse_clipped * 100 > grid * grid * MAX_CLIPPED_PERCENT {
        return Err(format!(
            "RAW 디모자이크 결과가 손상되었습니다 ({:.0}% 클리핑)",
            coarse_clipped as f32 * 100.0 / (grid * grid) as f32
        ));
    }

    let mut out = vec![0.0f32; target.w as usize * target.h as usize * 3];
    let mut clipped = 0usize;

    for ty in 0..target.h as usize {
        let cy = crop_y as f32 + (ty as f32 + 0.5) * scale_y - 0.5;
        let iy = cy.round() as isize;
        for tx in 0..target.w as usize {
            let cx = crop_x as f32 + (tx as f32 + 0.5) * scale_x - 0.5;
            let ix = cx.round() as isize;

            let srgb = eval(ix, iy);
            if !srgb.iter().all(|channel| channel.is_finite()) {
                return Err("RAW 현상 결과에 유한하지 않은 픽셀이 있습니다".to_owned());
            }
            if srgb[0] >= 0.98 && srgb[1] >= 0.98 && srgb[2] >= 0.98 {
                clipped += 1;
            }
            let dst = (ty * target.w as usize + tx) * 3;
            out[dst..dst + 3].copy_from_slice(&srgb);
        }
    }

    let total = target.w as usize * target.h as usize;
    if total > 0 && clipped * 100 > total * MAX_CLIPPED_PERCENT {
        return Err(format!(
            "RAW 디모자이크 결과가 손상되었습니다 ({:.0}% 클리핑)",
            clipped as f32 * 100.0 / total as f32
        ));
    }

    Ok(Some((target, resampled, out)))
}

enum PixelSource<'a> {
    U16(&'a [u16]),
    F32(&'a [f32]),
}

impl PixelSource<'_> {
    fn at(&self, index: usize) -> f32 {
        match self {
            Self::U16(data) => data.get(index).copied().unwrap_or(0) as f32,
            Self::F32(data) => data.get(index).copied().unwrap_or(0.0),
        }
    }
}

/// XYZ → camera matrix from rawler's DNG metadata, adapted to D65 and
/// inverted into a camera → linear-sRGB matrix (same math as rawler itself).
fn camera_to_rgb(raw: &RawImage) -> [[f32; 3]; 3] {
    let (illuminant, flat) = raw
        .color_matrix_find_first([
            Illuminant::D65,
            Illuminant::A,
            Illuminant::B,
            Illuminant::C,
            Illuminant::D50,
            Illuminant::D55,
            Illuminant::D75,
            Illuminant::Daylight,
            Illuminant::Flash,
        ])
        .unwrap_or_else(|| {
            (
                Illuminant::D65,
                vec![1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            )
        });
    if flat.len() < 9 {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    }
    let xyz2cam = [
        [flat[0], flat[1], flat[2]],
        [flat[3], flat[4], flat[5]],
        [flat[6], flat[7], flat[8]],
    ];
    let xyz2cam = if illuminant == Illuminant::D65 {
        xyz2cam
    } else {
        adapt_bradford(&illuminant, &Illuminant::D65, &xyz2cam)
    };
    let rgb2cam = normalize(multiply(&xyz2cam, &SRGB_TO_XYZ_D65));
    pseudo_inverse(rgb2cam)
}

fn intermediate_to_linear(intermediate: Intermediate) -> Result<(usize, usize, Vec<f32>), String> {
    match intermediate {
        Intermediate::ThreeColor(pixels) => {
            let mut data = Vec::with_capacity(pixels.width * pixels.height * 3);
            for pixel in &pixels.data {
                data.extend_from_slice(pixel);
            }
            Ok((pixels.width, pixels.height, data))
        }
        Intermediate::FourColor(pixels) => {
            let mut data = Vec::with_capacity(pixels.width * pixels.height * 3);
            for pixel in &pixels.data {
                // RGGB: the two green samples are averaged.
                data.extend_from_slice(&[pixel[0], (pixel[1] + pixel[3]) * 0.5, pixel[2]]);
            }
            Ok((pixels.width, pixels.height, data))
        }
        Intermediate::Monochrome(pixels) => {
            let mut data = Vec::with_capacity(pixels.width * pixels.height * 3);
            for value in &pixels.data {
                data.extend_from_slice(&[*value, *value, *value]);
            }
            Ok((pixels.width, pixels.height, data))
        }
    }
}

fn camera_name(make: &str, model: &str) -> String {
    let (make, model) = (make.trim(), model.trim());
    if model.is_empty() {
        make.to_owned()
    } else if make.is_empty() || model.to_lowercase().starts_with(&make.to_lowercase()) {
        model.to_owned()
    } else {
        format!("{make} {model}")
    }
}

fn decode_embedded_preview(
    preview: EmbeddedPreview,
    label: &str,
    max_pixels: u64,
    max_side: u32,
    started: Instant,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let (mut image, mut stats) = super::jpeg::decode_jpeg(&preview.jpeg, max_pixels, max_side)?;
    image.format = label.to_owned();
    image.is_raw = true;
    image.is_preview = true;
    if preview.width > 0 && preview.height > 0 {
        image.full_size = Size::new(preview.width, preview.height);
        stats.source = image.full_size;
    }
    stats.decode_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok((image, stats))
}

/// Walk the TIFF IFD chain (including SubIFDs) and return the largest
/// embedded JPEG preview. CR2/CR3/NEF/ARW/DNG containers all expose previews
/// this way; this is the fallback for bodies rawler does not know yet.
fn tiff_embedded_preview(bytes: &[u8]) -> Option<EmbeddedPreview> {
    if bytes.len() < 8 {
        return None;
    }
    let endian = match &bytes[..2] {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => return None,
    };
    if endian.u16(bytes, 2)? != 42 {
        return None;
    }

    let mut queue = vec![endian.u32(bytes, 4)? as usize];
    let mut seen = Vec::new();
    let mut best: Option<((u64, u64), EmbeddedPreview)> = None;

    while let Some(ifd) = queue.pop() {
        let Some(entries_start) = ifd.checked_add(2) else {
            continue;
        };
        if ifd == 0
            || entries_start > bytes.len()
            || seen.contains(&ifd)
            || seen.len() >= MAX_IFD_VISITED
        {
            continue;
        }
        seen.push(ifd);

        let count = endian.u16(bytes, ifd)? as usize;
        let Some(entries_end) = count
            .checked_mul(12)
            .and_then(|size| entries_start.checked_add(size))
        else {
            continue;
        };
        if count == 0 || count > 4096 || entries_end > bytes.len() {
            continue;
        }
        let mut tags = Vec::with_capacity(count);
        for index in 0..count {
            let base = ifd + 2 + index * 12;
            let tag = endian.u16(bytes, base)?;
            let kind = endian.u16(bytes, base + 2)?;
            let count = endian.u32(bytes, base + 4)? as usize;
            let value = &bytes[base + 8..base + 12];
            tags.push((tag, kind, count, value));
        }

        let values = |tag: u16| -> Vec<u32> { tag_values(bytes, endian, &tags, tag) };
        let next = endian.u32(bytes, entries_end).unwrap_or(0) as usize;
        if next != 0 && queue.len() < MAX_IFD_QUEUE {
            queue.push(next);
        }
        for sub in values(TAG_SUB_IFDS) {
            if queue.len() >= MAX_IFD_QUEUE {
                break;
            }
            queue.push(sub as usize);
        }

        let width = values(TAG_IMAGE_WIDTH).first().copied().unwrap_or(0);
        let height = values(TAG_IMAGE_HEIGHT).first().copied().unwrap_or(0);
        let compression = values(TAG_COMPRESSION).first().copied().unwrap_or(0);
        let jpeg_offset = values(TAG_JPEG_OFFSET).first().copied().unwrap_or(0) as usize;
        let jpeg_length = values(TAG_JPEG_LENGTH).first().copied().unwrap_or(0) as usize;

        let mut candidates: Vec<(usize, usize)> = Vec::new();
        if jpeg_offset > 0 && jpeg_length > 0 {
            candidates.push((jpeg_offset, jpeg_length));
        }
        if matches!(compression, 6 | 7) {
            let offsets = values(TAG_STRIP_OFFSETS);
            let lengths = values(TAG_STRIP_BYTE_COUNTS);
            if !offsets.is_empty() && offsets.len() == lengths.len() {
                candidates.extend(
                    offsets
                        .into_iter()
                        .zip(lengths)
                        .map(|(offset, length)| (offset as usize, length as usize)),
                );
            }
        }

        for (offset, length) in candidates {
            let Some(end) = offset.checked_add(length) else {
                continue;
            };
            if offset < 8 || !(4..=MAX_EMBEDDED_JPEG_BYTES).contains(&length) || end > bytes.len() {
                continue;
            }
            let blob = &bytes[offset..end];
            if !blob.starts_with(b"\xff\xd8") {
                continue;
            }
            let area = u64::from(width) * u64::from(height);
            let score = (area, length as u64);
            if best
                .as_ref()
                .is_none_or(|(best_score, _)| score > *best_score)
            {
                best = Some((
                    score,
                    EmbeddedPreview {
                        jpeg: blob.to_vec(),
                        width,
                        height,
                    },
                ));
            }
        }

        // Keep the "new subfile" tag referenced so the parser documents intent;
        // it is not needed for candidate selection beyond the geometry score.
        let _ = TAG_NEW_SUBFILE_TYPE;
    }

    best.map(|(_, preview)| preview)
}

type TagEntry<'a> = (u16, u16, usize, &'a [u8]);

fn tag_values<'a>(bytes: &'a [u8], endian: Endian, tags: &[TagEntry<'a>], tag: u16) -> Vec<u32> {
    let Some((_, kind, count, inline)) = tags.iter().find(|entry| entry.0 == tag) else {
        return Vec::new();
    };
    // The IFD `count` is attacker-controlled; cap both the value vector and
    // the file slice it can reach before any allocation.
    let count = (*count).min(MAX_TAG_VALUES);
    if count == 0 {
        return Vec::new();
    }
    let element: usize = match kind {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 => 4,
        // TIFF type 12 (DOUBLE) is 8 bytes, not 4.
        5 | 10 | 12 => 8,
        11 => 4,
        _ => return Vec::new(),
    };
    let Some(total) = element.checked_mul(count) else {
        return Vec::new();
    };
    let data: &[u8] = if total <= 4 {
        &inline[..total]
    } else {
        let offset = endian.u32(inline, 0).unwrap_or(0) as usize;
        let Some(end) = offset.checked_add(total) else {
            return Vec::new();
        };
        if offset >= bytes.len() || end > bytes.len() {
            return Vec::new();
        }
        &bytes[offset..end]
    };

    match kind {
        3 | 8 => data
            .as_chunks::<2>()
            .0
            .iter()
            .take(count)
            .filter_map(|chunk| Some(endian.u16(chunk, 0)? as u32))
            .collect(),
        4 | 9 => data
            .as_chunks::<4>()
            .0
            .iter()
            .take(count)
            .filter_map(|chunk| endian.u32(chunk, 0))
            .collect(),
        1 | 6 | 7 => data
            .iter()
            .take(count)
            .map(|value| u32::from(*value))
            .collect(),
        // FLOAT/DOUBLE/SBYTE values are not used by the preview walker.
        _ => Vec::new(),
    }
}

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn u16(self, bytes: &[u8], offset: usize) -> Option<u16> {
        let chunk = bytes.get(offset..offset + 2)?;
        Some(match self {
            Endian::Little => u16::from_le_bytes([chunk[0], chunk[1]]),
            Endian::Big => u16::from_be_bytes([chunk[0], chunk[1]]),
        })
    }

    fn u32(self, bytes: &[u8], offset: usize) -> Option<u32> {
        let chunk = bytes.get(offset..offset + 4)?;
        Some(match self {
            Endian::Little => u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
            Endian::Big => u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
        })
    }
}

fn raw_label(ext: &str) -> &'static str {
    match ext {
        ".nef" | ".nrw" => "Nikon RAW",
        ".arw" | ".srf" | ".sr2" => "Sony RAW",
        ".cr2" | ".cr3" | ".crw" => "Canon RAW",
        ".kdc" | ".dcr" => "Kodak RAW",
        ".orf" => "Olympus RAW",
        ".rw2" | ".raw" => "Panasonic RAW",
        ".raf" => "Fujifilm RAW",
        ".pef" => "Pentax RAW",
        ".dng" => "DNG",
        ".x3f" => "Sigma RAW",
        _ => "RAW",
    }
}

fn resize_rgb_f32(
    mut data: Vec<f32>,
    width: usize,
    height: usize,
    out_w: usize,
    out_h: usize,
) -> Vec<f32> {
    if width == 0 || height == 0 || out_w == 0 || out_h == 0 {
        return vec![0.0f32; out_w.saturating_mul(out_h).saturating_mul(3)];
    }
    let expected = match width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(3))
    {
        Some(expected) if data.len() >= expected => expected,
        _ => return vec![0.0f32; out_w.saturating_mul(out_h).saturating_mul(3)],
    };
    data.truncate(expected);
    if width == out_w && height == out_h {
        return data;
    }
    let Some(image) = image::ImageBuffer::<image::Rgb<f32>, Vec<f32>>::from_raw(
        width as u32,
        height as u32,
        data,
    ) else {
        return vec![0.0f32; out_w.saturating_mul(out_h).saturating_mul(3)];
    };
    image::imageops::resize(
        &image,
        out_w as u32,
        out_h as u32,
        super::interpolation().image_filter(),
    )
    .into_raw()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_labels_are_specific() {
        assert_eq!(raw_label(".nef"), "Nikon RAW");
        assert_eq!(raw_label(".arw"), "Sony RAW");
        assert_eq!(raw_label(".kdc"), "Kodak RAW");
        assert_eq!(raw_label(".dng"), "DNG");
    }

    #[test]
    fn ignores_non_tiff_input() {
        assert!(tiff_embedded_preview(b"not a raw file").is_none());
        assert!(tiff_embedded_preview(&[]).is_none());
    }

    #[test]
    fn white_balance_is_normalized_to_green() {
        // 1024-based camera coefficients must not multiply every pixel.
        assert_eq!(
            normalize_wb([2150.0, 1024.0, 1580.0, 1024.0]),
            [2150.0 / 1024.0, 1.0, 1580.0 / 1024.0, 1.0]
        );
        // Already-normalized values are unchanged.
        assert_eq!(normalize_wb([1.8, 1.0, 1.4, 1.0]), [1.8, 1.0, 1.4, 1.0]);
        // Invalid coefficients fall back to no white balance.
        assert_eq!(normalize_wb([f32::NAN, 1.0, 1.0, 1.0]), [1.0; 4]);
        assert_eq!(normalize_wb([1.0, 0.0, 1.0, 1.0]), [1.0; 4]);
    }

    #[test]
    fn bilinear_resize_preserves_constant() {
        let data = vec![0.5f32; 4 * 4 * 3];
        let out = resize_rgb_f32(data, 4, 4, 2, 2);
        assert_eq!(out.len(), 2 * 2 * 3);
        assert!(out.iter().all(|value| (*value - 0.5).abs() < 1e-6));
    }
}
