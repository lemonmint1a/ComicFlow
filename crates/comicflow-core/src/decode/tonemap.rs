//! Tone mapping for scene-referred HDR/RAW data.
//!
//! Mirrors the Python `comicflow/tonemap.py` pipeline: analyse the histogram for
//! an automatic exposure, apply ACES/Hable/Reinhard/Linear, then saturation,
//! gamma, contrast, sRGB encoding and a small Bayer dither. Eight-bit data is
//! passed through untouched; 16-bit data keeps its high byte.

use crate::settings::Settings;

use super::{ImageData, PixelData};

/// Tone-mapping operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Aces,
    Hable,
    Reinhard,
    Linear,
}

impl Operator {
    pub fn key(self) -> &'static str {
        match self {
            Self::Aces => "aces",
            Self::Hable => "hable",
            Self::Reinhard => "reinhard",
            Self::Linear => "linear",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Aces => "ACES (기본)",
            Self::Hable => "Filmic",
            Self::Reinhard => "Reinhard",
            Self::Linear => "Linear / 클리핑",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key {
            "hable" => Self::Hable,
            "reinhard" => Self::Reinhard,
            "linear" => Self::Linear,
            _ => Self::Aces,
        }
    }
}

/// All live HDR/RAW panel controls.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToneMapSettings {
    pub operator: Operator,
    /// Manual exposure in EV, on top of the automatic exposure.
    pub exposure: f32,
    pub gamma: f32,
    pub saturation: f32,
    pub contrast: f32,
    pub auto_exposure: bool,
}

impl Default for ToneMapSettings {
    fn default() -> Self {
        Self {
            operator: Operator::Aces,
            exposure: 0.0,
            gamma: 1.0,
            saturation: 1.0,
            contrast: 1.0,
            auto_exposure: true,
        }
    }
}

impl ToneMapSettings {
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            operator: Operator::from_key(&settings.hdr_operator),
            exposure: settings.hdr_exposure as f32,
            gamma: settings.hdr_gamma as f32,
            saturation: settings.hdr_saturation as f32,
            contrast: settings.hdr_contrast as f32,
            auto_exposure: settings.hdr_auto_exposure,
        }
    }

    pub fn signature(self) -> (u8, i32, i32, i32, i32, bool) {
        (
            match self.operator {
                Operator::Aces => 0,
                Operator::Hable => 1,
                Operator::Reinhard => 2,
                Operator::Linear => 3,
            },
            (self.exposure * 100.0).round() as i32,
            (self.gamma * 100.0).round() as i32,
            (self.saturation * 100.0).round() as i32,
            (self.contrast * 100.0).round() as i32,
            self.auto_exposure,
        )
    }
}

/// Statistics shown in the status bar and HDR panel.
#[derive(Debug, Clone, Copy, Default)]
pub struct ToneMapInfo {
    /// Automatically chosen exposure in EV (0 when auto exposure is off).
    pub auto_ev: f32,
    /// Manual + automatic exposure actually applied, in EV.
    pub total_ev: f32,
    /// Estimated dynamic range in stops.
    pub dynamic_range: f32,
    /// 99.9th percentile luminance of the linear input.
    pub peak: f32,
    /// Geometric mean luminance of the middle 84% of samples.
    pub log_avg: f32,
    /// Kept for the status bar's "peak" readout.
    pub max_luminance: f32,
    pub operator: &'static str,
}

/// Convert any supported pixel buffer to straight-alpha RGBA8 with defaults.
pub fn display_rgba8(pixels: &PixelData) -> (Vec<u8>, ToneMapInfo) {
    display_rgba8_with(pixels, ToneMapSettings::default())
}

/// Convert a decoded page to RGBA8 for upload (default tone settings).
pub fn display_image(image: &ImageData) -> (Vec<u8>, ToneMapInfo) {
    display_image_with(image, ToneMapSettings::default())
}

/// Convert a decoded page to RGBA8 using the live HDR panel settings.
pub fn display_image_with(image: &ImageData, settings: ToneMapSettings) -> (Vec<u8>, ToneMapInfo) {
    display_rgba8_with_width(&image.pixels, image.size.w as usize, settings)
}

pub fn display_rgba8_with(pixels: &PixelData, settings: ToneMapSettings) -> (Vec<u8>, ToneMapInfo) {
    // No dimensions are available here; the 2D Bayer pattern falls back to a
    // one-dimensional index for callers that only have raw pixels.
    display_rgba8_with_width(pixels, 0, settings)
}

fn display_rgba8_with_width(
    pixels: &PixelData,
    width: usize,
    settings: ToneMapSettings,
) -> (Vec<u8>, ToneMapInfo) {
    match pixels {
        PixelData::Rgb8(data) => (rgba_from_rgb8(data), ToneMapInfo::default()),
        PixelData::Rgba8(data) => (data.clone(), ToneMapInfo::default()),
        PixelData::Rgb16(data) => (rgba_from_rgb16(data), ToneMapInfo::default()),
        PixelData::Rgba16(data) => (rgba_from_rgba16(data), ToneMapInfo::default()),
        PixelData::RgbF32(data) => tone_map_float(data, 3, width, settings),
        PixelData::RgbaF32(data) => tone_map_float(data, 4, width, settings),
    }
}

fn rgba_from_rgb8(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 3 * 4);
    for pixel in data.as_chunks::<3>().0 {
        out.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
    }
    out
}

fn rgba_from_rgb16(data: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 3 * 4);
    for pixel in data.as_chunks::<3>().0 {
        out.extend_from_slice(&[
            (pixel[0] >> 8) as u8,
            (pixel[1] >> 8) as u8,
            (pixel[2] >> 8) as u8,
            255,
        ]);
    }
    out
}

fn rgba_from_rgba16(data: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 4 * 4);
    for pixel in data.as_chunks::<4>().0 {
        out.extend_from_slice(&[
            (pixel[0] >> 8) as u8,
            (pixel[1] >> 8) as u8,
            (pixel[2] >> 8) as u8,
            (pixel[3] >> 8) as u8,
        ]);
    }
    out
}

fn tone_map_float(
    data: &[f32],
    channels: usize,
    width: usize,
    settings: ToneMapSettings,
) -> (Vec<u8>, ToneMapInfo) {
    let stats = analyse_hdr(data, channels);
    let mut ev = settings.exposure;
    if settings.auto_exposure {
        ev += stats.auto_ev;
    }
    ev = ev.clamp(-16.0, 16.0);
    let factor = 2.0f32.powf(ev);

    let pixels = data.len() / channels;
    let mut out = Vec::with_capacity(pixels * 4);
    let dither = Dither::new();

    for (index, pixel) in data.chunks_exact(channels).enumerate() {
        let x = [
            (pixel[0].max(0.0) * factor).min(1.0e6),
            (pixel[1].max(0.0) * factor).min(1.0e6),
            (pixel[2].max(0.0) * factor).min(1.0e6),
        ];
        let mut mapped = match settings.operator {
            Operator::Aces => [aces(x[0]), aces(x[1]), aces(x[2])],
            Operator::Hable => [hable(x[0] * 2.0), hable(x[1] * 2.0), hable(x[2] * 2.0)],
            Operator::Reinhard => [reinhard(x[0]), reinhard(x[1]), reinhard(x[2])],
            Operator::Linear => [x[0].min(1.0), x[1].min(1.0), x[2].min(1.0)],
        };

        if (settings.saturation - 1.0).abs() > f32::EPSILON {
            let luminance = luminance(mapped);
            for channel in &mut mapped {
                *channel =
                    (luminance + (*channel - luminance) * settings.saturation).clamp(0.0, 1.0);
            }
        }
        if (settings.gamma - 1.0).abs() > f32::EPSILON {
            let inverse = 1.0 / settings.gamma.max(0.05);
            for channel in &mut mapped {
                *channel = channel.clamp(0.0, 1.0).powf(inverse);
            }
        }
        if (settings.contrast - 1.0).abs() > f32::EPSILON {
            for channel in &mut mapped {
                *channel = ((*channel - 0.5) * settings.contrast + 0.5).clamp(0.0, 1.0);
            }
        }

        let (x, y) = if width > 0 {
            (index % width, index / width)
        } else {
            (index, 0)
        };
        let offset = dither.at(x, y);
        let alpha = if channels == 4 {
            (pixel[3].clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            255
        };
        // Dither in 8-bit sRGB space, immediately before quantization. Adding
        // the offset to linear values amplified it ~12.9x in the shadows and
        // produced visible noise.
        out.extend_from_slice(&[
            encode_srgb_dithered(mapped[0], offset),
            encode_srgb_dithered(mapped[1], offset),
            encode_srgb_dithered(mapped[2], offset),
            alpha,
        ]);
    }

    (
        out,
        ToneMapInfo {
            auto_ev: if settings.auto_exposure {
                stats.auto_ev
            } else {
                0.0
            },
            total_ev: ev,
            dynamic_range: stats.dynamic_range,
            peak: stats.peak,
            log_avg: stats.log_avg,
            max_luminance: stats.peak,
            operator: settings.operator.key(),
        },
    )
}

/// Exposure + metadata for the native-HDR path (float pages only).
#[derive(Debug, Clone, Copy, Default)]
pub struct HdrView {
    /// Linear scale factor (automatic + manual exposure).
    pub factor: f32,
    pub info: ToneMapInfo,
}

/// Prepare native HDR presentation. Returns `None` for non-float pixels.
///
/// The factor maps the image's geometric-mean luminance to 18 % SDR white,
/// exactly like the tone-mapped path, but the highlights are not compressed
/// into [0, 1] here; [`hdr_linear_tile`] applies a soft shoulder up to the
/// display's headroom.
pub fn hdr_view(pixels: &PixelData, settings: ToneMapSettings) -> Option<HdrView> {
    let (data, channels) = match pixels {
        PixelData::RgbF32(data) => (data, 3),
        PixelData::RgbaF32(data) => (data, 4),
        _ => return None,
    };
    let stats = analyse_hdr(data, channels);
    let mut ev = settings.exposure;
    if settings.auto_exposure {
        ev += stats.auto_ev;
    }
    ev = ev.clamp(-16.0, 16.0);
    Some(HdrView {
        factor: 2.0f32.powf(ev),
        info: ToneMapInfo {
            auto_ev: if settings.auto_exposure {
                stats.auto_ev
            } else {
                0.0
            },
            total_ev: ev,
            dynamic_range: stats.dynamic_range,
            peak: stats.peak,
            log_avg: stats.log_avg,
            max_luminance: stats.peak,
            operator: "hdr",
        },
    })
}

/// Convert one tile of a linear float page to premultiplied RGBA linear values.
///
/// Values up to `1.0` are SDR white. Above that a C1-continuous exponential
/// shoulder approaches `headroom` instead of clipping, so highlights keep
/// detail on an HDR display.
// Tile geometry is positional at every call site; a struct would only move
// the same fields into a temporary.
#[allow(clippy::too_many_arguments)]
pub fn hdr_linear_tile(
    pixels: &PixelData,
    image_width: usize,
    x: usize,
    y: usize,
    columns: usize,
    rows: usize,
    factor: f32,
    headroom: f32,
) -> Option<Vec<f32>> {
    let (data, channels) = match pixels {
        PixelData::RgbF32(data) => (data, 3),
        PixelData::RgbaF32(data) => (data, 4),
        _ => return None,
    };
    if image_width == 0 || columns == 0 || rows == 0 {
        return None;
    }
    let pixel_count = data.len() / channels;
    let image_height = pixel_count / image_width;
    if x + columns > image_width || y + rows > image_height {
        return None;
    }

    let headroom = headroom.clamp(1.0, 100.0);
    let mut out = Vec::with_capacity(columns * rows * 4);
    for row in y..y + rows {
        let start = (row * image_width + x) * channels;
        let line = &data[start..start + columns * channels];
        for pixel in line.chunks_exact(channels) {
            let alpha = if channels == 4 {
                pixel[3].clamp(0.0, 1.0)
            } else {
                1.0
            };
            let rgb = [
                hdr_shoulder(pixel[0] * factor, headroom),
                hdr_shoulder(pixel[1] * factor, headroom),
                hdr_shoulder(pixel[2] * factor, headroom),
            ];
            out.extend_from_slice(&[rgb[0] * alpha, rgb[1] * alpha, rgb[2] * alpha, alpha]);
        }
    }
    Some(out)
}

fn hdr_shoulder(value: f32, headroom: f32) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    let value = value.max(0.0);
    let headroom = headroom.clamp(1.0, 100.0);
    if headroom <= 1.0 {
        return value.min(1.0);
    }
    // Keep values exact until the knee so things that still fit inside the
    // display's headroom are not dimmed. Only the top 20 % gets a soft rolloff.
    let knee = (headroom * 0.8).max(1.0);
    if value <= knee {
        return value;
    }
    let range = headroom - knee;
    knee + range * (1.0 - (-(value - knee) / range).exp())
}

/// Extended sRGB OETF. Unlike [`encode_srgb`] this is not clamped at 1.0, so
/// values above SDR white stay above 1.0 for HDR storage. The egui linear
/// framebuffer shader applies the matching inverse for these values.
pub fn encode_extended_srgb(value: f32) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    let value = value.max(0.0);
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct HdrStats {
    auto_ev: f32,
    dynamic_range: f32,
    peak: f32,
    log_avg: f32,
}

/// Sample up to ~160k pixels, then estimate the auto exposure and dynamic range
/// exactly like the Python implementation (middle 84% geometric mean).
fn analyse_hdr(data: &[f32], channels: usize) -> HdrStats {
    let pixels = data.len() / channels;
    if pixels == 0 {
        return HdrStats::default();
    }
    let step = (pixels / 160_000).max(1);
    let mut samples = Vec::with_capacity(pixels / step + 1);

    // Uniform stride across the pixel array. Dimensions are not known here, but
    // a flat stride gives the same statistical sample as the Python grid.
    let mut index = 0;
    while index < pixels {
        let px = index * channels;
        if px + 2 < data.len() {
            let value = 0.2126 * data[px].max(0.0)
                + 0.7152 * data[px + 1].max(0.0)
                + 0.0722 * data[px + 2].max(0.0);
            if value.is_finite() && value > 0.0 {
                samples.push(value);
            }
        }
        index += step;
    }

    if samples.is_empty() {
        return HdrStats::default();
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let p_lo = percentile(&samples, 8.0).max(1e-6);
    let p_hi = percentile(&samples, 92.0);
    let middle: Vec<f32> = samples
        .iter()
        .copied()
        .filter(|value| *value >= p_lo && *value <= p_hi.max(p_lo))
        .collect();
    let log_avg = if middle.is_empty() {
        geometric_mean(&samples)
    } else {
        geometric_mean(&middle)
    };
    let auto_ev = if log_avg > 1e-9 {
        (0.18 / log_avg).log2().clamp(-8.0, 8.0)
    } else {
        0.0
    };
    let peak = percentile(&samples, 99.9);
    let floor = percentile(&samples, 0.5).max(1e-6);
    let dynamic_range = (peak.max(1e-6) / floor).log2().clamp(0.0, 30.0);

    HdrStats {
        auto_ev,
        dynamic_range,
        peak,
        log_avg,
    }
}

fn percentile(samples: &[f32], percent: f32) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let index = ((samples.len() - 1) as f32 * percent / 100.0).round() as usize;
    samples[index.min(samples.len() - 1)]
}

fn geometric_mean(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|value| (value.max(1e-6) as f64).ln())
        .sum();
    (sum / samples.len() as f64).exp() as f32
}

fn luminance(rgb: [f32; 3]) -> f32 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

fn aces(value: f32) -> f32 {
    let x = value.max(0.0);
    ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
}

fn hable_curve(x: f32) -> f32 {
    let (a, b, c, d, e, f) = (0.15, 0.50, 0.10, 0.20, 0.02, 0.30);
    ((x * (a * x + c * b) + d * e) / (x * (a * x + b) + d * f)) - e / f
}

fn hable(value: f32) -> f32 {
    let white = hable_curve(11.2);
    (hable_curve(value.max(0.0)) / white).clamp(0.0, 1.0)
}

fn reinhard(value: f32) -> f32 {
    let x = value.max(0.0);
    let white = 4.0;
    (x * (1.0 + x / (white * white)) / (1.0 + x)).clamp(0.0, 1.0)
}

fn encode_srgb_dithered(value: f32, offset_lsb: f32) -> u8 {
    let mapped = value.clamp(0.0, 1.0);
    let srgb = if mapped <= 0.003_130_8 {
        mapped * 12.92
    } else {
        1.055 * mapped.powf(1.0 / 2.4) - 0.055
    };
    // `offset_lsb` is in 8-bit code values (±0.5), so apply it after the
    // transfer function and before rounding.
    (srgb.clamp(0.0, 1.0) * 255.0 + offset_lsb)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Ordered 4×4 Bayer dither in 8-bit sRGB code values.
struct Dither;

impl Dither {
    const MATRIX: [i8; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

    fn new() -> Self {
        Self
    }

    fn at(&self, x: usize, y: usize) -> f32 {
        // The old 1D index produced vertical stripes for widths divisible by
        // 16 (1920, 2560, ...); index by both axes.
        let value = Self::MATRIX[((y & 3) << 2) | (x & 3)] as f32;
        (value + 0.5) / 16.0 - 0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_bit_is_promoted_to_rgba() {
        let (rgba, info) = display_rgba8(&PixelData::Rgb8(vec![10, 20, 30]));
        assert_eq!(rgba, vec![10, 20, 30, 255]);
        assert_eq!(info.auto_ev, 0.0);
    }

    #[test]
    fn sixteen_bit_keeps_high_byte() {
        let (rgba, _) = display_rgba8(&PixelData::Rgb16(vec![0x1234, 0xabcd, 0xffff]));
        assert_eq!(rgba, vec![0x12, 0xab, 0xff, 255]);
    }

    #[test]
    fn float_preview_is_bounded_and_exposed() {
        let data = vec![0.0, 1.0, 4.0, 20.0, 0.2, 0.5];
        let (rgba, info) = display_rgba8(&PixelData::RgbF32(data));
        assert_eq!(rgba.len(), 2 * 4);
        assert!(info.auto_ev < 0.0);
        assert!(info.dynamic_range > 0.0);
        assert!(info.peak > 1.0);
    }

    #[test]
    fn operators_are_monotonic() {
        for operator in [
            Operator::Aces,
            Operator::Hable,
            Operator::Reinhard,
            Operator::Linear,
        ] {
            let settings = ToneMapSettings {
                operator,
                auto_exposure: false,
                exposure: 0.0,
                ..Default::default()
            };
            let (rgba, _) = display_rgba8_with(
                &PixelData::RgbF32(vec![0.02, 0.02, 0.02, 0.5, 0.5, 0.5, 8.0, 8.0, 8.0]),
                settings,
            );
            assert!(rgba[0] < rgba[4], "{operator:?} low/mid");
            assert!(rgba[4] < rgba[8], "{operator:?} mid/high");
            assert_eq!(rgba[11], 255);
        }
    }

    #[test]
    fn auto_exposure_can_be_disabled() {
        let settings = ToneMapSettings {
            auto_exposure: false,
            ..Default::default()
        };
        let (_, info) = display_rgba8_with(&PixelData::RgbF32(vec![0.01, 0.01, 0.01]), settings);
        assert_eq!(info.auto_ev, 0.0);
        assert_eq!(info.total_ev, 0.0);
    }

    #[test]
    fn hdr_tile_keeps_sdr_range_and_rolls_off_highlights() {
        let settings = ToneMapSettings {
            auto_exposure: false,
            exposure: 0.0,
            ..Default::default()
        };
        let pixels = PixelData::RgbF32(vec![0.5, 1.0, 2.0, 8.0, 8.0, 8.0]);
        let view = hdr_view(&pixels, settings).expect("float page");
        assert_eq!(view.factor, 1.0);
        assert_eq!(view.info.operator, "hdr");

        let tile = hdr_linear_tile(&pixels, 1, 0, 0, 1, 2, view.factor, 4.0).unwrap();
        assert!((tile[0] - 0.5).abs() < 1e-6);
        assert!((tile[1] - 1.0).abs() < 1e-6);
        assert!((tile[2] - 2.0).abs() < 1e-6);
        assert_eq!(tile[3], 1.0);
        assert!(tile[4] > 3.2 && tile[4] < 4.0);
    }

    #[test]
    fn extended_srgb_round_trips_above_sdr_white() {
        let encode = encode_extended_srgb(4.0);
        assert!(encode > 1.0);
        let cutoff = encode >= 0.04045;
        let decoded = if cutoff {
            ((encode + 0.055) / 1.055).powf(2.4)
        } else {
            encode / 12.92
        };
        assert!((decoded - 4.0).abs() < 1e-5);
    }
}
