//! EXIF metadata and orientation handling.
//!
//! The Python build used Pillow's `exif_transpose` and `exifread`; this module
//! provides the same two pieces for every decoder in the Rust build. Metadata
//! is read from the encoded container bytes, so it also works for pages inside
//! ZIP/CBZ archives.

use std::io::Cursor;

use exif::{In, Tag, Value};

use super::{ImageInfo, PixelData, Size};

/// Parsed EXIF subset used by the viewer.
#[derive(Debug, Clone, Default)]
pub struct ExifMeta {
    /// EXIF orientation (1 = normal, 5..=8 swap width and height).
    pub orientation: u16,
    pub info: ImageInfo,
}

impl ExifMeta {
    fn is_useful(&self) -> bool {
        self.orientation > 1 || !self.info.is_empty()
    }
}

/// Read orientation and camera metadata from a JPEG/TIFF/PNG/HEIF container.
pub fn read(bytes: &[u8]) -> Option<ExifMeta> {
    if bytes.len() < 8 {
        return None;
    }
    let mut cursor = Cursor::new(bytes);
    let exif = exif::Reader::new().read_from_container(&mut cursor).ok()?;

    let orientation = exif
        .get_field(Tag::Orientation, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .unwrap_or(1) as u16;

    let make = text(&exif, Tag::Make);
    let model = text(&exif, Tag::Model);
    let camera = if model.is_empty() {
        make
    } else if make.is_empty() || model.to_lowercase().starts_with(&make.to_lowercase()) {
        model
    } else {
        format!("{make} {model}")
    };

    let info = ImageInfo {
        camera,
        lens: text(&exif, Tag::LensModel),
        iso: integer_text(&exif, Tag::PhotographicSensitivity),
        shutter: shutter_text(&exif, Tag::ExposureTime),
        aperture: aperture_text(&exif, Tag::FNumber),
        captured: text(&exif, Tag::DateTimeOriginal),
        note: String::new(),
    };

    let meta = ExifMeta { orientation, info };
    meta.is_useful().then_some(meta)
}

fn field(exif: &exif::Exif, tag: Tag) -> Option<&exif::Field> {
    exif.get_field(tag, In::PRIMARY)
}

fn text(exif: &exif::Exif, tag: Tag) -> String {
    let Some(field) = field(exif, tag) else {
        return String::new();
    };
    // `display_value()` quotes ASCII fields ("SONY"); use the raw bytes when
    // possible so camera/lens names render naturally.
    let text = match &field.value {
        Value::Ascii(values) => values
            .first()
            .map(|value| String::from_utf8_lossy(value).into_owned())
            .unwrap_or_default(),
        _ => field.display_value().with_unit(exif).to_string(),
    };
    let text = text
        .trim_matches('\0')
        .trim()
        .trim_matches('"')
        .trim()
        .to_owned();
    if text.is_empty() || text == "0" || text == "None" {
        String::new()
    } else {
        text
    }
}

fn integer_text(exif: &exif::Exif, tag: Tag) -> String {
    field(exif, tag)
        .and_then(|field| field.value.get_uint(0))
        .filter(|value| *value > 0)
        .map(|value| format!("ISO {value}"))
        .unwrap_or_default()
}

fn rational(exif: &exif::Exif, tag: Tag) -> Option<f64> {
    let field = field(exif, tag)?;
    match &field.value {
        Value::Rational(values) => values
            .first()
            .map(|value| value.to_f64())
            .filter(|value| value.is_finite()),
        Value::SRational(values) => values
            .first()
            .map(|value| value.to_f64())
            .filter(|value| value.is_finite()),
        // Some writers store a rational as a two-element integer array
        // instead of the RATIONAL type (Pillow-written test fixtures do this).
        Value::Short(values) if values.len() >= 2 => {
            Some(f64::from(values[0]) / f64::from(values[1].max(1)))
                .filter(|value| value.is_finite())
        }
        Value::Long(values) if values.len() >= 2 => {
            Some(f64::from(values[0]) / f64::from(values[1].max(1)))
                .filter(|value| value.is_finite())
        }
        Value::SShort(values) if values.len() >= 2 => {
            Some(f64::from(values[0]) / f64::from(values[1].max(1)))
                .filter(|value| value.is_finite())
        }
        Value::SLong(values) if values.len() >= 2 => {
            Some(f64::from(values[0]) / f64::from(values[1].max(1)))
                .filter(|value| value.is_finite())
        }
        _ => None,
    }
}

fn shutter_text(exif: &exif::Exif, tag: Tag) -> String {
    let Some(seconds) = rational(exif, tag) else {
        return text(exif, tag);
    };
    if seconds <= 0.0 {
        return text(exif, tag);
    }
    if seconds >= 1.0 {
        return format!("{} s", trim_float(seconds));
    }
    let inverse = 1.0 / seconds;
    if (inverse - inverse.round()).abs() < 0.01 {
        format!("1/{} s", inverse.round() as u64)
    } else {
        format!("{} s", trim_float(seconds))
    }
}

fn aperture_text(exif: &exif::Exif, tag: Tag) -> String {
    let Some(number) = rational(exif, tag) else {
        return text(exif, tag);
    };
    if number <= 0.0 {
        return text(exif, tag);
    }
    format!("f/{}", trim_float(number))
}

/// Short decimal without trailing zeros (2.8 -> "2.8", 4.0 -> "4").
fn trim_float(value: f64) -> String {
    let text = format!("{value:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Rotate/flip a decoded buffer according to the EXIF orientation tag.
///
/// `size` is the buffer's current size; callers swap width/height themselves
/// for orientations 5..=8 (the pixel data is replaced in place).
pub fn apply_orientation(pixels: &mut PixelData, orientation: u16, size: Size) {
    if !(2..=8).contains(&orientation) || size.w == 0 || size.h == 0 {
        return;
    }
    match pixels {
        PixelData::Rgb8(data) => remap(data, size, 3, orientation),
        PixelData::Rgba8(data) => remap(data, size, 4, orientation),
        PixelData::Rgb16(data) => remap(data, size, 3, orientation),
        PixelData::Rgba16(data) => remap(data, size, 4, orientation),
        PixelData::RgbF32(data) => remap(data, size, 3, orientation),
        PixelData::RgbaF32(data) => remap(data, size, 4, orientation),
    }
}

fn remap<T: Copy + Default>(data: &mut Vec<T>, size: Size, channels: usize, orientation: u16) {
    let width = size.w as usize;
    let height = size.h as usize;
    let expected = width * height * channels;
    if data.len() < expected {
        return;
    }

    let swap = matches!(orientation, 5..=8);
    let (out_w, out_h) = if swap {
        (height, width)
    } else {
        (width, height)
    };
    let mut out = vec![T::default(); expected];

    for y in 0..height {
        for x in 0..width {
            let (dx, dy) = match orientation {
                2 => (width - 1 - x, y),              // mirror horizontal
                3 => (width - 1 - x, height - 1 - y), // rotate 180
                4 => (x, height - 1 - y),             // mirror vertical
                5 => (y, x),                          // transpose
                6 => (height - 1 - y, x),             // rotate 90 CW
                7 => (height - 1 - y, width - 1 - x), // transverse
                8 => (y, width - 1 - x),              // rotate 90 CCW
                _ => (x, y),
            };
            let src = (y * width + x) * channels;
            let dst = (dy * out_w + dx) * channels;
            out[dst..dst + channels].copy_from_slice(&data[src..src + channels]);
        }
    }
    let _ = out_h;
    *data = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_90_clockwise() {
        // 2x1 RGB: red, green.
        let mut pixels = PixelData::Rgb8(vec![255, 0, 0, 0, 255, 0]);
        apply_orientation(&mut pixels, 6, Size::new(2, 1));
        let PixelData::Rgb8(data) = pixels else {
            panic!("rgb8")
        };
        // New size is 1x2: red on top, green below.
        assert_eq!(data, vec![255, 0, 0, 0, 255, 0]);
    }

    #[test]
    fn mirrors_horizontally() {
        let mut pixels = PixelData::Rgb8(vec![1, 2, 3, 4, 5, 6]);
        apply_orientation(&mut pixels, 2, Size::new(2, 1));
        let PixelData::Rgb8(data) = pixels else {
            panic!("rgb8")
        };
        assert_eq!(data, vec![4, 5, 6, 1, 2, 3]);
    }
}
