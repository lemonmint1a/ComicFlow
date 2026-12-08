//! Decoded image representation shared by all decoders.
//!
//! M3 covers the raster formats used by comic archives (JPEG, PNG/APNG, WebP,
//! GIF, TIFF, BMP, TGA, ICO, PNM, QOI, DDS), vector SVG, JPEG XL, HEIF/HEIC
//! via a pure-Rust decoder (Windows imaging codecs as the fallback), AVIF and
//! JPEG XR via the Windows imaging codecs, and the scene-referred float
//! formats (EXR, HDR, PFM).

pub mod animation;
pub mod avif;
pub mod exif_meta;
pub mod heif;
pub mod jpeg;
pub mod pfm;
pub mod png_image;
pub mod raster;
#[cfg(feature = "raw")]
pub mod raw;
pub mod resample;
#[cfg(feature = "svg")]
pub mod svg;
pub mod tonemap;
pub mod wic;

pub use animation::{Animation, AnimationFrame, decode_animation};
pub use jpeg::{DecodeError, DecodeStats, decode_jpeg, decode_jpeg_file};
pub use png_image::{decode_png, decode_png_file};

use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::formats;
use crate::source::Source;

/// Resampling filter shared by all decoders. The UI updates this when the
/// "보간 필터" setting changes; workers read it atomically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interpolation {
    Nearest,
    Bilinear,
    Bicubic,
    Lanczos,
}

impl Interpolation {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "nearest" => Self::Nearest,
            "bicubic" => Self::Bicubic,
            "lanczos" => Self::Lanczos,
            _ => Self::Bilinear,
        }
    }

    pub fn image_filter(self) -> image::imageops::FilterType {
        match self {
            Self::Nearest => image::imageops::FilterType::Nearest,
            Self::Bilinear => image::imageops::FilterType::Triangle,
            Self::Bicubic => image::imageops::FilterType::CatmullRom,
            Self::Lanczos => image::imageops::FilterType::Lanczos3,
        }
    }
}

static INTERPOLATION: AtomicU8 = AtomicU8::new(Interpolation::Bilinear as u8);

pub fn set_interpolation(value: &str) {
    INTERPOLATION.store(Interpolation::from_setting(value) as u8, Ordering::Relaxed);
}

pub fn interpolation() -> Interpolation {
    match INTERPOLATION.load(Ordering::Relaxed) {
        0 => Interpolation::Nearest,
        2 => Interpolation::Bicubic,
        3 => Interpolation::Lanczos,
        _ => Interpolation::Bilinear,
    }
}

/// Source images larger than this are rejected before decoding. The Python app
/// used the same 200 MP safety cap for corrupted or malicious inputs.
pub const MAX_SOURCE_PIXELS: u64 = 200_000_000;

/// Largest decoded buffer a decoder may allocate at full resolution before
/// downscaling. Some decoders have to materialize the source frame (interlaced
/// PNG, uncompressed DDS, 16-bit paths), and a crafted header must not be able
/// to request a multi-gigabyte allocation.
pub const MAX_DECODE_BYTES: u64 = 512 * 1024 * 1024;

/// Extensions whose files have no reliable magic bytes, so the name is the only
/// hint we have. Content sniffing is skipped for these.
fn ext_has_no_magic(ext: &str) -> bool {
    matches!(
        ext,
        ".tga" | ".icb" | ".vda" | ".vst" | ".pfm" | ".hdr" | ".rgbe" | ".pic" | ".svg" | ".svgz"
    )
}

/// Detect the real image format from the first bytes of a file.
///
/// Returns the canonical extension (without the dot) and the offset where the
/// image data starts. A non-zero offset covers files written with a few stray
/// bytes (BOM, padding) in front of the magic number, which most viewers skip.
pub fn sniff_image_ext(bytes: &[u8]) -> Option<(&'static str, usize)> {
    fn at(bytes: &[u8], offset: usize, sig: &[u8]) -> bool {
        bytes.len() >= offset + sig.len() && &bytes[offset..offset + sig.len()] == sig
    }

    fn probe(bytes: &[u8], offset: usize, allow_short: bool) -> Option<&'static str> {
        if at(bytes, offset, b"\xFF\xD8\xFF") {
            return Some("jpg");
        }
        if at(bytes, offset, b"\x89PNG\r\n\x1a\n") {
            return Some("png");
        }
        if !allow_short {
            return None;
        }
        if at(bytes, offset, b"GIF87a") || at(bytes, offset, b"GIF89a") {
            return Some("gif");
        }
        if at(bytes, offset, b"RIFF") && at(bytes, offset + 8, b"WEBP") {
            return Some("webp");
        }
        // ISO-BMFF: `mif1`/`msf1` are generic HEIF brands and only say
        // "AVIF" through a compatible brand, so scan the whole `ftyp` box.
        if at(bytes, offset + 4, b"ftyp") {
            if bytes.len() < offset + 12 {
                return None;
            }
            let major = &bytes[offset + 8..offset + 12];
            let mut is_avif = matches!(major, b"avif" | b"avis");
            let mut is_heic = matches!(
                major,
                b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1"
            );
            let declared = u32::from_be_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ]) as usize;
            let span = if declared < 16 {
                256
            } else {
                declared.min(256)
            };
            let box_end = offset.saturating_add(span).min(bytes.len());
            if box_end > offset + 16 {
                for brand in bytes[offset + 16..box_end].as_chunks::<4>().0 {
                    if matches!(brand, b"avif" | b"avis") {
                        is_avif = true;
                    } else if matches!(brand, b"heic" | b"heix" | b"hevc" | b"hevx") {
                        is_heic = true;
                    }
                }
            }
            if is_avif {
                return Some("avif");
            }
            if is_heic {
                return Some("heic");
            }
            return None;
        }
        // JPEG XR / HD Photo keeps a TIFF-like byte order marker, followed by
        // 0x01BC instead of the TIFF magic.
        if at(bytes, offset, b"II\xBC\x01") || at(bytes, offset, b"MM\x00\xBC") {
            return Some("jxr");
        }
        if at(bytes, offset, b"II\x2A\x00") || at(bytes, offset, b"MM\x00\x2A") {
            return Some("tif");
        }
        if at(bytes, offset, b"BM") && bytes.len() > offset + 14 {
            return Some("bmp");
        }
        if at(bytes, offset, b"\x00\x00\x01\x00") {
            return Some("ico");
        }
        if at(bytes, offset, b"\x00\x00\x02\x00") {
            return Some("cur");
        }
        if at(bytes, offset, b"qoif") {
            return Some("qoi");
        }
        if at(bytes, offset, b"DDS ") {
            return Some("dds");
        }
        if at(bytes, offset, b"\x76\x2F\x31\x01") {
            return Some("exr");
        }
        if at(bytes, offset, b"\xFF\x0A") || at(bytes, offset, b"\x00\x00\x00\x0CJXL ") {
            return Some("jxl");
        }
        None
    }

    if let Some(ext) = probe(bytes, 0, true) {
        return Some((ext, 0));
    }
    // Only very distinctive magic numbers are accepted past the first byte;
    // short signatures could match junk inside unrelated containers.
    (1..=16).find_map(|offset| probe(bytes, offset, false).map(|ext| (ext, offset)))
}

/// Pick the decoder: content first, extension as the fallback.
fn resolve_extension(ext: String, bytes: &[u8]) -> (String, &[u8]) {
    if formats::is_raw_name_ext(&ext) || ext_has_no_magic(&ext) {
        return (ext, bytes);
    }
    match sniff_image_ext(bytes) {
        Some((sniffed, offset)) => (format!(".{sniffed}"), &bytes[offset..]),
        None => (ext, bytes),
    }
}

/// Human-readable format name used for the image label and the Windows fallback.
fn format_label(ext: &str) -> &'static str {
    match ext {
        ".jpg" | ".jpeg" | ".jpe" | ".jfif" => "JPEG",
        ".png" | ".apng" => "PNG",
        ".gif" => "GIF",
        ".webp" => "WEBP",
        ".bmp" | ".dib" => "BMP",
        ".tif" | ".tiff" => "TIFF",
        ".tga" | ".icb" | ".vda" | ".vst" => "TGA",
        ".ico" => "ICO",
        ".cur" => "CUR",
        ".ppm" | ".pgm" | ".pbm" | ".pnm" => "PNM",
        ".qoi" => "QOI",
        ".dds" => "DDS",
        ".hdr" | ".rgbe" | ".pic" => "HDR",
        ".exr" => "EXR",
        ".pfm" => "PFM",
        ".jxr" | ".wdp" | ".hdp" => "JXR",
        ".avif" | ".avifs" => "AVIF",
        ".heic" | ".heif" | ".hif" => "HEIF",
        ".jxl" => "JXL",
        ".svg" | ".svgz" => "SVG",
        _ => "IMAGE",
    }
}

/// Decode bytes whose name (file or archive entry) carries the extension.
pub fn decode_named_bytes(
    name: &str,
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    // Trust the magic bytes over the file name. Renamed WebP/AVIF/PNG files and
    // JPEGs with a few junk bytes in front (BOM, stray header) are common, and
    // every other viewer opens them by sniffing the content instead of the
    // extension.
    let ext = formats::ext_of(name);
    let (ext, bytes) = resolve_extension(ext, bytes);
    let primary: Result<(ImageData, DecodeStats), DecodeError> = match ext.as_str() {
        ".jpg" | ".jpeg" | ".jpe" | ".jfif" => jpeg::decode_jpeg(bytes, max_pixels, max_side),

        ".png" | ".apng" => png_image::decode_png(bytes, max_pixels, max_side),
        ".gif" => raster::decode_raster_format(
            bytes,
            "GIF",
            Some(image::ImageFormat::Gif),
            max_pixels,
            max_side,
        ),
        ".webp" => raster::decode_raster_format(
            bytes,
            "WEBP",
            Some(image::ImageFormat::WebP),
            max_pixels,
            max_side,
        ),
        ".bmp" | ".dib" => raster::decode_raster_format(
            bytes,
            "BMP",
            Some(image::ImageFormat::Bmp),
            max_pixels,
            max_side,
        ),
        ".tif" | ".tiff" => raster::decode_tiff(bytes, max_pixels, max_side),
        ".tga" | ".icb" | ".vda" | ".vst" => raster::decode_raster_format(
            bytes,
            "TGA",
            Some(image::ImageFormat::Tga),
            max_pixels,
            max_side,
        ),
        // The image crate's ICO decoder only accepts PNG entries stored as
        // RGBA, so handle the container locally.
        ".ico" | ".cur" => raster::decode_ico(bytes, max_pixels, max_side),
        ".ppm" | ".pgm" | ".pbm" | ".pnm" => raster::decode_raster_format(
            bytes,
            "PNM",
            Some(image::ImageFormat::Pnm),
            max_pixels,
            max_side,
        ),
        ".qoi" => raster::decode_raster_format(
            bytes,
            "QOI",
            Some(image::ImageFormat::Qoi),
            max_pixels,
            max_side,
        ),
        ".dds" => raster::decode_dds(bytes, max_pixels, max_side),
        ".hdr" | ".rgbe" | ".pic" => raster::decode_raster_format(
            bytes,
            "HDR",
            Some(image::ImageFormat::Hdr),
            max_pixels,
            max_side,
        ),
        ".exr" => raster::decode_raster_format(
            bytes,
            "EXR",
            Some(image::ImageFormat::OpenExr),
            max_pixels,
            max_side,
        ),
        ".pfm" => pfm::decode_pfm(bytes, max_pixels, max_side),
        // JPEG XR is part of the Windows imaging codecs. HDR frames stay float
        // so the tone mapper can roll off highlights above SDR white.
        ".jxr" | ".wdp" | ".hdp" => wic::decode_jxr(bytes, max_pixels, max_side),
        #[cfg(feature = "svg")]
        ".svg" | ".svgz" => svg::decode_svg(bytes, max_pixels, max_side),
        #[cfg(feature = "jxl")]
        ".jxl" => raster::decode_jxl(bytes, max_pixels, max_side),
        ".avif" | ".avifs" => decode_avif_or_wic(bytes, max_pixels, max_side),
        ".heic" | ".heif" | ".hif" => decode_heif_or_wic(bytes, max_pixels, max_side),
        #[cfg(feature = "raw")]
        ext if formats::is_raw_name_ext(ext) => raw::decode_raw(name, bytes, max_pixels, max_side),
        ext => Err(DecodeError::new(format!(
            "아직 지원하지 않는 형식입니다: {}",
            if ext.is_empty() {
                "확장자 없음"
            } else {
                &ext
            }
        ))),
    };
    let (mut image, mut stats) = match primary {
        Ok(decoded) => decoded,
        Err(error) => {
            if !error.allows_fallback() {
                return Err(error);
            }
            // Last resort: the Windows imaging codecs handle JPEG variants the
            // pure-Rust decoder rejects (arithmetic coding, 12-bit, lossless)
            // plus any other format with a store codec installed, which is how
            // other viewers open files this build would otherwise refuse. Keep
            // the original error when the fallback fails too.
            match wic::decode_wic(bytes, format_label(&ext), max_pixels, max_side) {
                Ok(decoded) => decoded,
                // `resolve_extension` already sniffs normal names; this branch
                // covers RAW/no-magic extensions (where sniffing is skipped)
                // and files whose content contradicts an unsupported name.
                // A HEIC/HEIF or AVIF file with a misleading extension has no
                // WIC codec path on a PC without the store extensions, but the
                // pure-Rust decoders still open it from the magic bytes.
                Err(_) => match sniff_image_ext(bytes) {
                    Some(("heic", _)) if !matches!(ext.as_str(), ".heic" | ".heif" | ".hif") => {
                        match heif::decode_heif(bytes, "HEIF", max_pixels, max_side) {
                            Ok(decoded) => decoded,
                            Err(_) => return Err(error),
                        }
                    }
                    Some(("avif", _)) if !matches!(ext.as_str(), ".avif" | ".avifs") => {
                        match avif::decode_avif(bytes, "AVIF", max_pixels, max_side) {
                            Ok(decoded) => decoded,
                            Err(_) => return Err(error),
                        }
                    }
                    _ => return Err(error),
                },
            }
        }
    };

    // Tell the UI whether asking for an animation track is worth it. The check
    // reads the encoded bytes, so a renamed animated WebP/GIF still plays.
    image.may_animate = animation::animation_hint(bytes);

    // EXIF carries orientation and camera metadata for most containers. Apply
    // it after decoding so every format shares the same behavior (the Python
    // build did this through `ImageOps.exif_transpose`).
    apply_exif_metadata(bytes, &mut image, &mut stats);

    Ok((image, stats))
}

/// Apply EXIF metadata/orientation once. HEIF decoders set
/// `orientation_applied` because they already honor `irot`/`imir`; WIC and
/// ordinary raster decoders do not.
fn apply_exif_metadata(bytes: &[u8], image: &mut ImageData, stats: &mut DecodeStats) {
    let Some(meta) = exif_meta::read(bytes) else {
        return;
    };
    image.merge_info(&meta.info);
    if meta.orientation <= 1 || image.orientation_applied {
        return;
    }
    let before = image.size;
    exif_meta::apply_orientation(&mut image.pixels, meta.orientation, before);
    image.size = if matches!(meta.orientation, 5..=8) {
        Size::new(before.h, before.w)
    } else {
        before
    };
    if matches!(meta.orientation, 5..=8) {
        image.full_size = Size::new(image.full_size.h, image.full_size.w);
        stats.source = Size::new(stats.source.h, stats.source.w);
        stats.output = Size::new(stats.output.h, stats.output.w);
    }
}

/// Decode AVIF with the pure-Rust AV1 decoder, then fall back to WIC.
fn decode_avif_or_wic(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    match avif::decode_avif(bytes, "AVIF", max_pixels, max_side) {
        Ok(decoded) => Ok(decoded),
        // A policy/resource-limit error must not be retried with WIC: that
        // would let the same oversized input bypass the guard.
        Err(avif_error) if !avif_error.allows_fallback() => Err(avif_error),
        Err(avif_error) => match wic::decode_wic(bytes, "AVIF", max_pixels, max_side) {
            Ok(decoded) => Ok(decoded),
            Err(_) => Err(avif_error),
        },
    }
}

/// Decode HEIC/HEIF with the fast pure-Rust decoder, then a second pure-Rust
/// decoder for chroma formats it does not handle (4:4:4/4:2:2), and finally
/// WIC for anything else.
fn decode_heif_or_wic(
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    match heif::decode_heif(bytes, "HEIF", max_pixels, max_side) {
        Ok(decoded) => Ok(decoded),
        Err(heif_error) if !heif_error.allows_fallback() => Err(heif_error),
        Err(heif_error) => match heif::decode_heif_fallback(bytes, "HEIF", max_pixels, max_side) {
            Ok(decoded) => Ok(decoded),
            Err(fallback_error) if !fallback_error.allows_fallback() => Err(fallback_error),
            Err(_) => match wic::decode_wic(bytes, "HEIF", max_pixels, max_side) {
                Ok(decoded) => Ok(decoded),
                Err(_) => Err(heif_error),
            },
        },
    }
}

/// Read a whole image file only after checking its declared size. Direct
/// decoder entry points are public; without this, `fs::read` would allocate
/// whatever a local file (or a crafted sparse file) claims.
pub(crate) fn read_file_limited(path: &Path) -> Result<Vec<u8>, DecodeError> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(DecodeError::new("이미지 파일이 아닙니다"));
    }
    if meta.len() > crate::source::MAX_PAGE_BYTES {
        return Err(DecodeError::resource_limit(format!(
            "파일 크기가 허용 한도({} MB)를 초과했습니다",
            crate::source::MAX_PAGE_BYTES / (1024 * 1024)
        )));
    }
    Ok(std::fs::read(path)?)
}

/// Decode any format supported by the current milestone.
pub fn decode_file(
    path: impl AsRef<Path>,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), DecodeError> {
    let path = path.as_ref();
    let bytes = read_file_limited(path)?;
    decode_named_bytes(&path.to_string_lossy(), &bytes, max_pixels, max_side)
}

/// Decode an animated page from any source. Returns `Ok(None)` for still pages.
pub fn load_source_animation(
    source: &dyn Source,
    index: usize,
    max_pixels: u64,
    max_side: u32,
) -> Result<Option<Animation>, String> {
    let name = source.page_name(index).unwrap_or("page");
    let bytes = source
        .read_page_view(index)
        .map_err(|error| error.to_string())?;
    // The bytes are read anyway, so gate on the content: a renamed animated
    // WebP/GIF keeps playing, and a plain PNG costs only a chunk-header walk.
    if !animation::animation_hint(bytes.as_slice()) {
        return Ok(None);
    }
    decode_animation(name, bytes.as_slice(), max_pixels, max_side)
        .map_err(|error| error.to_string())
}

/// Load one page from any source. PDF pages are rendered by the source itself;
/// archive/folder pages are decoded from their encoded bytes.
pub fn load_source_page(
    source: &dyn Source,
    index: usize,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), String> {
    match source.render_page(index, max_pixels, max_side) {
        Ok(Some(page)) => return Ok(page),
        Ok(None) => {}
        Err(error) => return Err(error.to_string()),
    }

    let bytes = source
        .read_page_view(index)
        .map_err(|error| error.to_string())?;
    let name = source.page_name(index).unwrap_or("page");
    decode_named_bytes(name, bytes.as_slice(), max_pixels, max_side)
        .map_err(|error| error.to_string())
}

/// Pixel budget for the quick preview pass on slow formats.
pub const PREVIEW_MAX_PIXELS: u64 = 400_000;
pub const PREVIEW_MAX_SIDE: u32 = 480;

/// True when the format/back-end offers a cheap preview path (an embedded
/// thumbnail or an inexpensive scaled render). JPEG/PNG/WebP return false: for
/// those, a preview is only used when one was already cached from a full
/// decode, never generated by reading the page twice.
pub fn preview_capable(source: &dyn Source, index: usize) -> bool {
    let name = source.page_name(index).unwrap_or("page");
    let ext = formats::ext_of(name);
    if std::env::var_os("COMICFLOW_PREVIEW_ALL").is_some() {
        return true;
    }
    if source.kind() == "pdf" {
        return true;
    }
    if wic_page(source, index, &ext) {
        return true;
    }
    cfg!(feature = "raw") && formats::is_raw_name_ext(&ext)
}

/// True for HEIF/AVIF, whether the name says so or the bytes do.
///
/// Only file-backed pages are peeked: an archive entry would have to be
/// decompressed just to look at its header, which defeats the point of the
/// cheap-preview check. Callers run on a worker thread, so the small read is
/// off the UI path.
fn wic_page(source: &dyn Source, index: usize, ext: &str) -> bool {
    if matches!(ext, ".avif" | ".avifs" | ".heic" | ".heif" | ".hif") {
        return true;
    }
    // A known extension already selects a real decoder. Opening the file just
    // to read 32 bytes doubled the SMB round-trips for ordinary JPEG/PNG pages.
    // Only extension-less or unknown names need a content peek (for a renamed
    // HEIC/AVIF).
    if !ext.is_empty()
        && (formats::IMAGE_EXTS.contains(&ext)
            || formats::HDR_EXTS.contains(&ext)
            || formats::RAW_EXTS.contains(&ext))
    {
        return false;
    }
    let Some(path) = source.page_path(index) else {
        return false;
    };
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 32];
    let read = std::io::Read::read(&mut file, &mut head).unwrap_or(0);
    matches!(sniff_image_ext(&head[..read]), Some(("avif" | "heic", _)))
}

/// Cheap preview for formats whose full decode is expensive. Returns `None`
/// when the format has no fast path (or no embedded thumbnail), so the caller
/// simply shows the full page once it is ready.
pub fn load_source_preview(
    source: &dyn Source,
    index: usize,
) -> Result<Option<(ImageData, DecodeStats)>, String> {
    let name = source.page_name(index).unwrap_or("page");
    let ext = formats::ext_of(name);
    let forced = std::env::var_os("COMICFLOW_PREVIEW_ALL").is_some();
    let is_wic = wic_page(source, index, &ext);
    let is_raw = cfg!(feature = "raw") && formats::is_raw_name_ext(&ext);
    let is_pdf = source.kind() == "pdf";
    if !forced && !is_wic && !is_raw && !is_pdf {
        return Ok(None);
    }

    if is_pdf {
        return source
            .render_page(index, PREVIEW_MAX_PIXELS, PREVIEW_MAX_SIDE)
            .map_err(|error| error.to_string())
            .map(|page| {
                page.map(|(mut image, stats)| {
                    image.is_preview = true;
                    (image, stats)
                })
            });
    }

    let bytes = source
        .read_page_view(index)
        .map_err(|error| error.to_string())?;
    if is_wic && !forced {
        let preview = wic::decode_wic_preview(
            bytes.as_slice(),
            "AVIF/HEIF",
            PREVIEW_MAX_PIXELS,
            PREVIEW_MAX_SIDE,
        )
        .map_err(|error| error.to_string())?;
        return Ok(preview.map(|(mut image, mut stats)| {
            // WIC returns the embedded thumbnail without applying the EXIF
            // orientation (the pure-Rust HEIF path applies container irot).
            apply_exif_metadata(bytes.as_slice(), &mut image, &mut stats);
            image.is_preview = true;
            (image, stats)
        }));
    }

    let (mut image, stats) =
        decode_named_bytes(name, bytes.as_slice(), PREVIEW_MAX_PIXELS, PREVIEW_MAX_SIDE)
            .map_err(|error| error.to_string())?;
    image.is_preview = true;
    Ok(Some((image, stats)))
}

/// Pixel dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    pub w: u32,
    pub h: u32,
}

impl Size {
    pub const fn new(w: u32, h: u32) -> Self {
        Self { w, h }
    }

    pub fn area(self) -> u64 {
        u64::from(self.w) * u64::from(self.h)
    }

    /// Largest size that fits inside `max` while keeping the aspect ratio.
    pub fn fit_within(self, max: Size) -> Size {
        if self.w == 0 || self.h == 0 {
            return self;
        }
        let scale =
            (f64::from(max.w) / f64::from(self.w)).min(f64::from(max.h) / f64::from(self.h));
        if scale >= 1.0 {
            return self;
        }
        let w = (f64::from(self.w) * scale).round().max(1.0) as u32;
        let h = (f64::from(self.h) * scale).round().max(1.0) as u32;
        Size::new(w, h)
    }

    /// Scale down to satisfy a pixel budget and a per-axis texture limit.
    /// Returns the target size and whether any scaling was applied.
    pub fn fit_budget(self, max_pixels: u64, max_side: u32) -> (Size, bool) {
        let area = self.area().max(1);
        let max_pixels = max_pixels.max(1);
        let max_side = max_side.max(1);

        let mut scale = 1.0f64;
        if area > max_pixels {
            scale = (max_pixels as f64 / area as f64).sqrt();
        }
        if self.w as f64 * scale > max_side as f64 {
            scale = max_side as f64 / self.w as f64;
        }
        if self.h as f64 * scale > max_side as f64 {
            scale = max_side as f64 / self.h as f64;
        }

        if scale >= 1.0 {
            return (self, false);
        }

        let width = ((self.w as f64 * scale).round() as u32).max(1);
        let height = ((self.h as f64 * scale).round() as u32).max(1);
        (Size::new(width, height), true)
    }
}

/// Decoded pixels. The variant describes the storage, not the source format.
#[derive(Debug, Clone)]
pub enum PixelData {
    Rgb8(Vec<u8>),
    Rgba8(Vec<u8>),
    Rgb16(Vec<u16>),
    Rgba16(Vec<u16>),
    RgbF32(Vec<f32>),
    RgbaF32(Vec<f32>),
}

impl PixelData {
    pub fn bytes(&self) -> usize {
        match self {
            PixelData::Rgb8(v) | PixelData::Rgba8(v) => v.len(),
            PixelData::Rgb16(v) | PixelData::Rgba16(v) => v.len() * 2,
            PixelData::RgbF32(v) | PixelData::RgbaF32(v) => v.len() * 4,
        }
    }

    pub fn channels(&self) -> u8 {
        match self {
            PixelData::Rgb8(_) | PixelData::Rgb16(_) | PixelData::RgbF32(_) => 3,
            PixelData::Rgba8(_) | PixelData::Rgba16(_) | PixelData::RgbaF32(_) => 4,
        }
    }

    /// Bits per channel (8, 16 or 32).
    pub fn bits(&self) -> u8 {
        match self {
            PixelData::Rgb8(_) | PixelData::Rgba8(_) => 8,
            PixelData::Rgb16(_) | PixelData::Rgba16(_) => 16,
            PixelData::RgbF32(_) | PixelData::RgbaF32(_) => 32,
        }
    }

    /// True for scene-referred linear float buffers.
    pub fn is_float(&self) -> bool {
        matches!(self, PixelData::RgbF32(_) | PixelData::RgbaF32(_))
    }
}

/// Camera / EXIF metadata shown by the status bar and the HDR panel.
#[derive(Debug, Clone, Default)]
pub struct ImageInfo {
    pub camera: String,
    pub lens: String,
    pub iso: String,
    pub shutter: String,
    pub aperture: String,
    pub captured: String,
    /// Free-form note such as "내장 JPEG 미리보기".
    pub note: String,
}

impl ImageInfo {
    pub fn is_empty(&self) -> bool {
        self.camera.is_empty()
            && self.lens.is_empty()
            && self.iso.is_empty()
            && self.shutter.is_empty()
            && self.aperture.is_empty()
            && self.captured.is_empty()
            && self.note.is_empty()
    }

    /// Merge fields from `other` without overwriting known values.
    pub fn merge(&mut self, other: &ImageInfo) {
        merge_string(&mut self.camera, &other.camera);
        merge_string(&mut self.lens, &other.lens);
        merge_string(&mut self.iso, &other.iso);
        merge_string(&mut self.shutter, &other.shutter);
        merge_string(&mut self.aperture, &other.aperture);
        merge_string(&mut self.captured, &other.captured);
        merge_string(&mut self.note, &other.note);
    }

    /// Compact "Canon EOS R5 · f/2.8 · 1/250 s · ISO 100" line.
    pub fn summary(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if !self.camera.is_empty() {
            parts.push(&self.camera);
        }
        if !self.lens.is_empty() {
            parts.push(&self.lens);
        }
        if !self.aperture.is_empty() {
            parts.push(&self.aperture);
        }
        if !self.shutter.is_empty() {
            parts.push(&self.shutter);
        }
        if !self.iso.is_empty() {
            parts.push(&self.iso);
        }
        if !self.captured.is_empty() {
            parts.push(&self.captured);
        }
        parts.join(" · ")
    }
}

fn merge_string(target: &mut String, value: &str) {
    if target.is_empty() && !value.is_empty() {
        target.push_str(value);
    }
}

/// One decoded page.
#[derive(Debug, Clone)]
pub struct ImageData {
    pub size: Size,
    pub pixels: PixelData,
    pub format: String,
    /// True when the data came from an embedded preview (RAW, thumbnail, ...).
    pub is_preview: bool,
    /// The decoder already applied the container's rotation/mirror transform
    /// (HEIF `irot`/`imir`). EXIF `Orientation` is informative in that case.
    pub orientation_applied: bool,
    /// Sensor/source dimensions when they differ from the decoded preview
    /// (RAW embedded JPEGs report the full 7008×4672 sensor size here).
    pub full_size: Size,
    pub is_raw: bool,
    /// The encoded bytes carry an animation track (GIF, animated WebP, APNG).
    /// Detected from the content, so renamed files are still offered the
    /// animation player.
    pub may_animate: bool,
    pub info: ImageInfo,
}

impl ImageData {
    pub fn new(size: Size, pixels: PixelData, format: impl Into<String>) -> Self {
        Self {
            size,
            pixels,
            format: format.into(),
            is_preview: false,
            orientation_applied: false,
            full_size: size,
            is_raw: false,
            may_animate: false,
            info: ImageInfo::default(),
        }
    }

    pub fn nbytes(&self) -> usize {
        self.pixels.bytes()
    }

    pub fn merge_info(&mut self, info: &ImageInfo) {
        self.info.merge(info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_444_heic() {
        let bytes = include_bytes!("../../tests/assets/tiny_444.heic");
        let (image, _) = decode_named_bytes("photo.heic", bytes, 4_000_000, 8192)
            .expect("a 4:4:4 HEIC should decode through the fallback");
        assert_eq!(image.size, Size::new(64, 64));
    }

    #[test]
    fn huge_png_does_not_fall_back_to_wic() {
        let bytes = include_bytes!("../../tests/assets/huge.png");
        let error = decode_named_bytes("huge.png", bytes, 16_000_000, 8192).unwrap_err();
        assert!(error.to_string().contains("너무 큽니다"), "{error}");
    }

    #[test]
    fn opens_avif_renamed_as_jpeg() {
        let bytes = include_bytes!("../../tests/assets/tiny.avif");
        let (image, _) = decode_named_bytes("photo.jpg", bytes, 4_000_000, 8192)
            .expect("an AVIF named .jpg should still decode");
        assert_eq!(image.size, Size::new(64, 64));
    }

    #[test]
    fn opens_heic_renamed_as_jpeg() {
        let bytes = include_bytes!("../../tests/assets/tiny.heic");
        let (image, _) = decode_named_bytes("photo.jpg", bytes, 4_000_000, 8192)
            .expect("a HEIC named .jpg should still decode");
        assert_eq!(image.size, Size::new(64, 64));
    }

    #[test]
    fn opens_sdr_jxr() {
        let bytes = include_bytes!("../../tests/assets/tiny.jxr");
        let (image, _) = decode_named_bytes("photo.jxr", bytes, 4_000_000, 8192)
            .expect("an 8-bit JPEG XR should decode through WIC");
        assert_eq!(image.size, Size::new(4, 2));
        assert!(matches!(image.pixels, PixelData::Rgb8(_)));
    }

    #[test]
    fn opens_hdr_jxr_as_float() {
        let bytes = include_bytes!("../../tests/assets/tiny_hdr.jxr");
        let (image, _) = decode_named_bytes("scene.jxr", bytes, 4_000_000, 8192)
            .expect("a float JPEG XR should decode through WIC");
        assert_eq!(image.size, Size::new(4, 2));
        let PixelData::RgbF32(pixels) = image.pixels else {
            panic!("HDR JPEG XR should keep the float pipeline");
        };
        assert!(
            pixels.iter().any(|&value| value > 1.5),
            "values above SDR white must survive the decode"
        );
    }

    #[test]
    fn opens_half_float_jxr_as_float() {
        // 64bppRGBAHalf is what Microsoft Game DVR writes for HDR clips.
        let bytes = include_bytes!("../../tests/assets/tiny_half.jxr");
        let (image, _) = decode_named_bytes("scene.jxr", bytes, 4_000_000, 8192)
            .expect("a half-float JPEG XR should decode through WIC");
        assert_eq!(image.size, Size::new(4, 2));
        let PixelData::RgbF32(pixels) = image.pixels else {
            panic!("half-float JPEG XR should keep the float pipeline");
        };
        assert!(
            pixels.iter().any(|&value| value > 1.5),
            "values above SDR white must survive the decode"
        );
    }

    #[test]
    fn opens_jxr_renamed_as_jpeg() {
        let bytes = include_bytes!("../../tests/assets/tiny.jxr");
        let (image, _) = decode_named_bytes("photo.jpg", bytes, 4_000_000, 8192)
            .expect("a JPEG XR named .jpg should still decode");
        assert_eq!(image.size, Size::new(4, 2));
    }

    #[test]
    fn opens_png_renamed_as_jpeg() {
        let bytes = include_bytes!("../../tests/assets/tiny.png");
        let (image, _) = decode_named_bytes("page001.jpg", bytes, u64::MAX, 8192)
            .expect("a PNG named .jpg should still decode");
        assert!(image.size.w > 0 && image.size.h > 0);
    }

    #[test]
    fn skips_leading_junk_before_jpeg() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF, 0x00, 0x0A];
        bytes.extend_from_slice(include_bytes!("../../tests/assets/tiny.jpg"));
        let (image, _) = decode_named_bytes("page001.jpg", &bytes, u64::MAX, 8192)
            .expect("stray bytes before the SOI marker should be skipped");
        assert!(image.size.w > 0 && image.size.h > 0);
    }

    #[test]
    fn sniffs_common_containers() {
        assert_eq!(sniff_image_ext(b"\xFF\xD8\xFF\xE0rest"), Some(("jpg", 0)));
        assert_eq!(sniff_image_ext(b"\x89PNG\r\n\x1a\nrest"), Some(("png", 0)));
        assert_eq!(
            sniff_image_ext(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            Some(("webp", 0))
        );
        assert_eq!(
            sniff_image_ext(b"\x00\x00\x00\x20ftypavifrest"),
            Some(("avif", 0))
        );
        assert_eq!(
            sniff_image_ext(b"\x00\x00\x00\x20ftypheicrest"),
            Some(("heic", 0))
        );
        assert_eq!(sniff_image_ext(b"II\xBC\x01rest"), Some(("jxr", 0)));
        assert_eq!(sniff_image_ext(b"MM\x00\xBCrest"), Some(("jxr", 0)));
        // `mif1` is the generic HEIF brand; only the compatible `avif` brand
        // says this is actually AVIF.
        assert_eq!(
            sniff_image_ext(b"\x00\x00\x00\x18ftypmif1\x00\x00\x00\x00avif"),
            Some(("avif", 0))
        );
        assert_eq!(sniff_image_ext(b"not an image at all"), None);
        assert_eq!(sniff_image_ext(b""), None);
    }

    #[test]
    fn flags_animation_for_renamed_pages() {
        let gif = animation::tests::animated_gif();
        let (image, _) = decode_named_bytes("page001.jpg", &gif, u64::MAX, 8192)
            .expect("a GIF named .jpg should still decode its first frame");
        assert!(image.may_animate);

        let still = include_bytes!("../../tests/assets/tiny.png");
        let (image, _) = decode_named_bytes("page001.jpg", still, u64::MAX, 8192).expect("decode");
        assert!(!image.may_animate);
    }

    #[test]
    fn preview_peek_only_for_unknown_extensions() {
        use crate::source::folder::FolderSource;
        use crate::source::{Source, SourceError};

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "comicflow-heif-peek-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut heic = b"\x00\x00\x00\x20ftypheic".to_vec();
        heic.extend_from_slice(&[0u8; 32]);
        // A known image extension is decoded by the normal path and must not
        // cost a 32-byte SMB open just to look for a renamed HEIF.
        std::fs::write(dir.join("photo.jpg"), &heic).expect("write");
        std::fs::write(
            dir.join("still.png"),
            include_bytes!("../../tests/assets/tiny.png"),
        )
        .expect("write");

        let source = FolderSource::open(&dir).expect("folder");
        let photo_jpg = (0..source.len())
            .find(|&index| source.page_name(index) == Some("photo.jpg"))
            .expect("photo.jpg");
        let still = (0..source.len())
            .find(|&index| source.page_name(index) == Some("still.png"))
            .expect("still.png");
        assert!(
            !preview_capable(&source, photo_jpg),
            "known .jpg must not be peeked"
        );
        assert!(
            !preview_capable(&source, still),
            "plain PNG needs no preview"
        );

        // Unknown/extension-less names still get a content peek. A folder
        // source never lists those, so exercise the check directly.
        struct OnePage {
            path: std::path::PathBuf,
            name: &'static str,
        }
        impl Source for OnePage {
            fn uid(&self) -> &str {
                "one-page"
            }
            fn display_name(&self) -> &str {
                "one-page"
            }
            fn len(&self) -> usize {
                1
            }
            fn page_name(&self, _index: usize) -> Option<&str> {
                Some(self.name)
            }
            fn page_path(&self, _index: usize) -> Option<&std::path::Path> {
                Some(&self.path)
            }
            fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
                Ok(std::fs::read(&self.path)?)
            }
        }
        let sniffed = OnePage {
            path: dir.join("photo.jpg"),
            name: "photo.bin",
        };
        assert!(
            preview_capable(&sniffed, 0),
            "unknown extension should still sniff HEIF"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fit_keeps_aspect_ratio() {
        let size = Size::new(6000, 8000).fit_within(Size::new(1200, 900));
        assert_eq!(size, Size::new(675, 900));
    }

    #[test]
    fn fit_does_not_upscale() {
        let size = Size::new(800, 600).fit_within(Size::new(1920, 1080));
        assert_eq!(size, Size::new(800, 600));
    }

    #[test]
    fn budget_scales_both_area_and_side() {
        let (size, scaled) = Size::new(6000, 4000).fit_budget(4_000_000, 8192);
        assert!(scaled);
        assert_eq!(size, Size::new(2449, 1633));

        let (size, scaled) = Size::new(20000, 1000).fit_budget(100_000_000, 8192);
        assert!(scaled);
        assert_eq!(size, Size::new(8192, 410));
    }

    #[test]
    fn pixel_bytes_count_storage() {
        assert_eq!(PixelData::Rgb8(vec![0; 300]).bytes(), 300);
        assert_eq!(PixelData::Rgba8(vec![0; 400]).bytes(), 400);
        assert_eq!(PixelData::Rgb16(vec![0; 300]).bytes(), 600);
        assert_eq!(PixelData::Rgba16(vec![0; 300]).bytes(), 600);
        assert_eq!(PixelData::RgbF32(vec![0.0; 300]).bytes(), 1200);
        assert_eq!(PixelData::RgbaF32(vec![0.0; 300]).bytes(), 1200);
    }
}
