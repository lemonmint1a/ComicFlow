//! SVG rendering through `resvg`.
//!
//! The document is rasterized directly at the display size, so even a very
//! large SVG never allocates a full-resolution bitmap.

use std::io::{Cursor, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use resvg::usvg;

use super::jpeg::{DecodeError, DecodeStats};
use super::{ImageData, PixelData, Size};

/// Upper bound for the XML document after `.svgz` decompression. A few-KB
/// gzip stream can otherwise expand to gigabytes before usvg sees a size.
const MAX_SVG_BYTES: u64 = 32 * 1024 * 1024;
/// Total pixels of all embedded raster data URIs in one document. A single
/// document can contain many individually small but cumulatively huge images.
const MAX_EMBEDDED_PIXELS: u64 = super::MAX_DECODE_BYTES / 4;

impl From<usvg::Error> for DecodeError {
    fn from(value: usvg::Error) -> Self {
        DecodeError::new(value.to_string())
    }
}

/// Windows may be installed somewhere other than `C:\Windows`.
fn fonts_dir() -> PathBuf {
    std::env::var_os("WINDIR")
        .or_else(|| std::env::var_os("SystemRoot"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("Fonts")
}

/// Font database, loaded once on the first SVG decode. Loading a handful of
/// common Windows faces is far cheaper than scanning every installed font;
/// text falls back to the system scan only when none of them exist.
static SYSTEM_FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut database = usvg::fontdb::Database::new();
    let directory = fonts_dir();
    for name in [
        "malgun.ttf",
        "malgunsl.ttf",
        "arial.ttf",
        "segoeui.ttf",
        "times.ttf",
        "consola.ttf",
    ] {
        let _ = database.load_font_file(directory.join(name));
    }
    if database.is_empty() {
        database.load_system_fonts();
    }
    Arc::new(database)
});

/// Nested SVG data URIs are rendered at the target size, so they do not need
/// the raster dimension check (and `text/plain` can carry an SVG document).
fn looks_like_svg_data(data: &[u8]) -> bool {
    let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    let data = data
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .map_or(&data[..0], |start| &data[start..]);
    data.starts_with(b"<")
}

/// Account for one embedded image against the document-wide budget. The
/// counter is shared by nested SVG parsing through the same resolver.
fn consume_embedded_pixels(total: &AtomicU64, pixels: u64) -> bool {
    if pixels > MAX_EMBEDDED_PIXELS {
        return false;
    }
    let new_total = total
        .fetch_add(pixels, Ordering::Relaxed)
        .saturating_add(pixels);
    new_total <= MAX_EMBEDDED_PIXELS
}

/// Read an embedded raster's dimensions from its header before resvg
/// materializes the full bitmap. Callers apply both the per-image and the
/// document-wide pixel budget.
fn embedded_raster_pixels(data: &[u8]) -> Option<u64> {
    let reader = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    let (width, height) = reader.into_dimensions().ok()?;
    Some(u64::from(width) * u64::from(height))
}

pub fn decode_svg(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let started = Instant::now();

    // Decompress `.svgz` ourselves with a hard output cap. resvg's built-in
    // svgz support would inflate the gzip stream without a bound.
    let decompressed: Vec<u8>;
    let xml_bytes: &[u8] = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut gz = flate2::read::GzDecoder::new(bytes);
        let mut buf = Vec::new();
        gz.by_ref()
            .take(MAX_SVG_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|error| DecodeError::new(format!("SVGZ 압축 해제 실패: {error}")))?;
        if buf.len() as u64 > MAX_SVG_BYTES {
            return Err(DecodeError::resource_limit(
                "SVGZ 압축 해제 크기가 제한(32 MB)을 초과했습니다",
            ));
        }
        decompressed = buf;
        &decompressed
    } else if bytes.len() as u64 > MAX_SVG_BYTES {
        return Err(DecodeError::resource_limit(
            "SVG 파일 크기가 제한(32 MB)을 초과했습니다",
        ));
    } else {
        bytes
    };

    let mut options = usvg::Options {
        font_family: "Malgun Gothic".to_owned(),
        ..usvg::Options::default()
    };
    options.fontdb = Arc::clone(&SYSTEM_FONTS);
    // Never read absolute/relative local paths from `<image href=...>`.
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    // Inline `data:` images are still useful for self-contained SVGs, but a
    // 32 MB document can embed a highly compressed raster far larger than the
    // viewer's pixel budget. Validate the raster header before usvg accepts it;
    // the actual decode happens later inside resvg.
    let default_data_resolver = usvg::ImageHrefResolver::default_data_resolver();
    let embedded_pixels = Arc::new(AtomicU64::new(0));
    options.image_href_resolver.resolve_data = Box::new(move |mime, data, opts| {
        // Nested SVGZ would be inflated by usvg's own gzip path, bypassing the
        // 32 MB cap above. The top-level `.svgz` was already decompressed by
        // `decode_svg`, so no gzip stream belongs here.
        if data.starts_with(&[0x1f, 0x8b]) {
            return None;
        }
        let is_svg = mime == "image/svg+xml" || looks_like_svg_data(&data);
        if !is_svg {
            let pixels = embedded_raster_pixels(&data)?;
            if !consume_embedded_pixels(&embedded_pixels, pixels) {
                return None;
            }
        }
        default_data_resolver(mime, data, opts)
    });
    let tree = usvg::Tree::from_data(xml_bytes, &options)?;

    let document = tree.size();
    let source = Size::new(
        document.width().round().max(1.0) as u32,
        document.height().round().max(1.0) as u32,
    );
    let (target, resampled) = source.fit_budget(max_pixels, max_side);

    let mut pixmap = resvg::tiny_skia::Pixmap::new(target.w, target.h)
        .ok_or_else(|| DecodeError::new("SVG 렌더 버퍼를 만들지 못했습니다"))?;
    let scale_x = target.w as f32 / document.width().max(f32::EPSILON);
    let scale_y = target.h as f32 / document.height().max(f32::EPSILON);
    {
        let mut canvas = pixmap.as_mut();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::from_scale(scale_x, scale_y),
            &mut canvas,
        );
    }

    // tiny-skia stores premultiplied RGBA; egui expects straight alpha.
    let mut rgba = Vec::with_capacity(target.w as usize * target.h as usize * 4);
    for pixel in pixmap.pixels() {
        let color = pixel.demultiply();
        rgba.extend_from_slice(&[color.red(), color.green(), color.blue(), color.alpha()]);
    }

    let stats = DecodeStats {
        source,
        output: target,
        divisor: 1,
        resampled,
        decode_ms: started.elapsed().as_secs_f64() * 1000.0,
    };

    Ok((ImageData::new(target, PixelData::Rgba8(rgba), "SVG"), stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20">
        <rect width="40" height="20" fill="#3d8bfd"/><circle cx="20" cy="10" r="8" fill="#fff"/>
    </svg>"##;

    #[test]
    fn recognizes_nested_svg_data() {
        assert!(looks_like_svg_data(b"<?xml version=\"1.0\"?><svg/>"));
        assert!(looks_like_svg_data(
            b"\xEF\xBB\xBF  <svg xmlns=\"http://www.w3.org/2000/svg\"/>"
        ));
        assert!(!looks_like_svg_data(b"\x89PNG\r\n\x1a\n"));
    }

    fn png_with_dimensions(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[0, 0, 0, 255]).unwrap();
            writer.finish().unwrap();
        }
        // Patch the IHDR width/height and recompute its CRC. The image data is
        // irrelevant: the data-URI guard must reject it from the header alone.
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        let crc = crc32fast::hash(&bytes[12..29]);
        bytes[29..33].copy_from_slice(&crc.to_be_bytes());
        bytes
    }

    #[test]
    fn top_level_svgz_is_still_decompressed() {
        use std::io::Write as _;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(TINY_SVG).unwrap();
        let bytes = encoder.finish().unwrap();
        let (image, stats) = decode_svg(&bytes, 1_000_000, 8192).expect("svgz render");
        assert_eq!(stats.source, Size::new(40, 20));
        assert_eq!(image.size, Size::new(40, 20));
    }

    #[test]
    fn embedded_pixel_budget_is_cumulative() {
        let total = AtomicU64::new(0);
        let half = MAX_EMBEDDED_PIXELS / 2;
        assert!(consume_embedded_pixels(&total, half));
        assert!(consume_embedded_pixels(&total, half));
        assert!(!consume_embedded_pixels(&total, 1));
        assert!(!consume_embedded_pixels(
            &AtomicU64::new(0),
            MAX_EMBEDDED_PIXELS + 1
        ));
    }

    #[test]
    fn rejects_oversized_embedded_raster_headers() {
        let pixels = embedded_raster_pixels(&png_with_dimensions(100_000, 100_000))
            .expect("PNG header dimensions");
        assert!(pixels > MAX_EMBEDDED_PIXELS);
        assert!(embedded_raster_pixels(&png_with_dimensions(16, 16)).is_some());
    }

    #[test]
    fn renders_at_document_size() {
        let (image, stats) = decode_svg(TINY_SVG, 1_000_000, 8192).expect("render");
        assert_eq!(stats.source, Size::new(40, 20));
        assert_eq!(image.size, Size::new(40, 20));
        assert_eq!(image.pixels.channels(), 4);
        assert!(!stats.resampled);
    }

    #[test]
    fn renders_at_budget_size_without_full_bitmap() {
        let (image, stats) = decode_svg(TINY_SVG, 100, 8192).expect("render");
        assert!(stats.resampled);
        assert_eq!(image.size, Size::new(14, 7));
        assert_eq!(image.nbytes(), 14 * 7 * 4);
    }
}
