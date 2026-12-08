//! Supported file types and source classification.
//!
//! Ported from the Python implementation (`comicflow/formats.py`) so that the
//! Rust build accepts exactly the same inputs.

use std::cmp::Ordering;
use std::path::Path;
use std::sync::LazyLock;

/// Plain raster / vector image formats.
/// Formats with a decoder in this build. Do not list PSD/JP2/ICNS/PCX/XBM/XPM/
/// WBMP here: showing them in the Explorer menu and file dialog promised a
/// decoder that did not exist.
pub const IMAGE_EXTS: &[&str] = &[
    ".jpg", ".jpeg", ".jpe", ".jfif", ".png", ".apng", ".gif", ".webp", ".bmp", ".dib", ".tif",
    ".tiff", ".tga", ".icb", ".vda", ".vst", ".ico", ".cur", ".svg", ".svgz", ".avif", ".avifs",
    ".heic", ".heif", ".hif", ".jxl", ".qoi", ".dds", ".ppm", ".pgm", ".pbm", ".pnm",
];

/// Scene-referred high dynamic range formats. JPEG XR (`.jxr`, `.wdp`, `.hdp`)
/// can store either SDR or HDR (scRGB) pixels and is decoded by the Windows
/// imaging codecs.
pub const HDR_EXTS: &[&str] = &[
    ".exr", ".hdr", ".rgbe", ".pic", ".pfm", ".jxr", ".wdp", ".hdp",
];

/// Camera raw formats supported by LibRaw.
pub const RAW_EXTS: &[&str] = &[
    ".3fr", ".ari", ".arw", ".bay", ".cr2", ".cr3", ".crw", ".dcr", ".dng", ".erf", ".fff", ".iiq",
    ".k25", ".kdc", ".mdc", ".mef", ".mos", ".mrw", ".nef", ".nrw", ".orf", ".pef", ".raf", ".raw",
    ".rw2", ".rwl", ".rwz", ".sr2", ".srf", ".srw", ".x3f",
];

pub const ZIP_EXTS: &[&str] = &[".zip", ".cbz"];
pub const RAR_EXTS: &[&str] = &[".rar", ".cbr"];
pub const SEVENZIP_EXTS: &[&str] = &[".7z", ".cb7"];
pub const PDF_EXTS: &[&str] = &[".pdf"];

pub const ARCHIVE_EXTS: &[&str] = &[".zip", ".cbz", ".rar", ".cbr", ".7z", ".cb7"];

/// Every extension ComicFlow can open directly.
pub const SUPPORTED_EXTS: &[&str] = &[
    // image
    ".jpg", ".jpeg", ".jpe", ".jfif", ".png", ".apng", ".gif", ".webp", ".bmp", ".dib", ".tif",
    ".tiff", ".tga", ".icb", ".vda", ".vst", ".ico", ".cur", ".svg", ".svgz", ".avif", ".avifs",
    ".heic", ".heif", ".hif", ".jxl", ".qoi", ".dds", ".ppm", ".pgm", ".pbm", ".pnm",
    // hdr
    ".exr", ".hdr", ".rgbe", ".pic", ".pfm", ".jxr", ".wdp", ".hdp", // raw
    ".3fr", ".ari", ".arw", ".bay", ".cr2", ".cr3", ".crw", ".dcr", ".dng", ".erf", ".fff", ".iiq",
    ".k25", ".kdc", ".mdc", ".mef", ".mos", ".mrw", ".nef", ".nrw", ".orf", ".pef", ".raf", ".raw",
    ".rw2", ".rwl", ".rwz", ".sr2", ".srf", ".srw", ".x3f", // archives / pdf
    ".zip", ".cbz", ".rar", ".cbr", ".7z", ".cb7", ".pdf",
];

/// Types that need the 16-bit / float pipeline.
pub const FLOAT_EXTS: &[&str] = &[".exr", ".hdr", ".rgbe", ".pic", ".pfm"];

static IMAGE_SET: LazyLock<HashSetView> = LazyLock::new(|| HashSetView::new(IMAGE_EXTS));
static HDR_SET: LazyLock<HashSetView> = LazyLock::new(|| HashSetView::new(HDR_EXTS));
static RAW_SET: LazyLock<HashSetView> = LazyLock::new(|| HashSetView::new(RAW_EXTS));

/// Small wrapper that keeps a set lookup without exposing its internals.
struct HashSetView(std::collections::HashSet<&'static str>);

impl HashSetView {
    fn new(items: &'static [&'static str]) -> Self {
        Self(items.iter().copied().collect())
    }

    fn contains(&self, value: &str) -> bool {
        self.0.contains(value)
    }
}

/// Source classification result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Dir,
    Image,
    Hdr,
    Raw,
    Zip,
    Rar,
    SevenZip,
    Pdf,
    Unknown,
}

/// Lowercase extension including the dot, or an empty string.
pub fn ext_of(path: impl AsRef<Path>) -> String {
    path.as_ref()
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{}", ext.to_ascii_lowercase()))
        .unwrap_or_default()
}

/// Classify a path the same way the Python app does.
pub fn classify(path: impl AsRef<Path>) -> Kind {
    let path = path.as_ref();
    if path.is_dir() {
        return Kind::Dir;
    }

    let ext = ext_of(path);
    let ext = ext.as_str();

    if RAW_SET.contains(ext) {
        Kind::Raw
    } else if HDR_SET.contains(ext) {
        Kind::Hdr
    } else if ZIP_EXTS.contains(&ext) {
        Kind::Zip
    } else if RAR_EXTS.contains(&ext) {
        Kind::Rar
    } else if SEVENZIP_EXTS.contains(&ext) {
        Kind::SevenZip
    } else if PDF_EXTS.contains(&ext) {
        Kind::Pdf
    } else if IMAGE_SET.contains(ext) {
        Kind::Image
    } else {
        Kind::Unknown
    }
}

/// True for an image entry inside a ZIP/RAR/7z archive.
pub fn is_archive_image_name(name: &str) -> bool {
    let normalized = name.replace('\\', "/");
    if normalized.starts_with("__MACOSX/") || normalized.contains("/__MACOSX/") {
        return false;
    }
    let base = normalized.rsplit('/').next().unwrap_or("");
    if base.is_empty() || base.starts_with("._") {
        return false;
    }
    is_image_name(base)
}

/// True for the JPEG family handled by the M0 decoder.
pub fn is_jpeg_name(path: impl AsRef<Path>) -> bool {
    matches!(ext_of(path).as_str(), ".jpg" | ".jpeg" | ".jpe" | ".jfif")
}

pub fn is_image_name(name: impl AsRef<Path>) -> bool {
    let ext = ext_of(name);
    let ext = ext.as_str();
    IMAGE_SET.contains(ext) || HDR_SET.contains(ext) || RAW_SET.contains(ext)
}

/// True for a camera RAW extension including the leading dot.
pub fn is_raw_name_ext(ext: &str) -> bool {
    RAW_SET.contains(ext)
}

pub fn is_browsable_file(path: impl AsRef<Path>) -> bool {
    matches!(
        classify(path),
        Kind::Image | Kind::Hdr | Kind::Raw | Kind::Zip | Kind::Rar | Kind::SevenZip | Kind::Pdf
    )
}

/// Short label used in badges and tooltips.
pub fn kind_label(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    match classify(path) {
        Kind::Hdr => "HDR".to_owned(),
        Kind::Raw => "RAW".to_owned(),
        Kind::Zip | Kind::Rar | Kind::SevenZip => "만화 압축".to_owned(),
        Kind::Pdf => "PDF".to_owned(),
        Kind::Dir => "폴더".to_owned(),
        Kind::Image | Kind::Unknown => {
            let ext = ext_of(path);
            let trimmed = ext.trim_start_matches('.');
            if trimmed.is_empty() {
                "이미지".to_owned()
            } else {
                trimmed.to_ascii_uppercase()
            }
        }
    }
}

fn patterns(exts: &[&str]) -> String {
    let mut sorted: Vec<&str> = exts.to_vec();
    sorted.sort_unstable();
    sorted
        .into_iter()
        .map(|ext| format!("*{ext}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Filter string used by the Windows file dialog.
pub fn file_dialog_filter() -> String {
    format!(
        "지원하는 모든 파일 ({});;이미지 ({});;HDR 이미지 ({});;카메라 RAW ({});;만화 압축 (*.cbz *.cbr *.cb7 *.zip *.rar *.7z);;PDF (*.pdf);;모든 파일 (*.*)",
        patterns(SUPPORTED_EXTS),
        patterns(IMAGE_EXTS),
        patterns(HDR_EXTS),
        patterns(RAW_EXTS),
    )
}

/// Explorer-style natural comparison: `page2` sorts before `page10`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let left = tokenize(a);
    let right = tokenize(b);

    for (l, r) in left.iter().zip(right.iter()) {
        let ordering = match (l, r) {
            (Token::Num(l), Token::Num(r)) => compare_numbers(l, r),
            (Token::Text(l), Token::Text(r)) => l.to_lowercase().cmp(&r.to_lowercase()),
            // A number sorts before text at the same position (`2` < `a`).
            (Token::Num(_), Token::Text(_)) => Ordering::Less,
            (Token::Text(_), Token::Num(_)) => Ordering::Greater,
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }

    left.len().cmp(&right.len())
}

enum Token<'a> {
    Text(&'a str),
    Num(&'a str),
}

fn tokenize(value: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut start = 0;
    let bytes = value.as_bytes();
    let mut index = 0;

    while index < bytes.len() {
        let digit = bytes[index].is_ascii_digit();
        if digit != bytes[start].is_ascii_digit() {
            tokens.push(make_token(
                &value[start..index],
                bytes[start].is_ascii_digit(),
            ));
            start = index;
        }
        index += 1;
    }
    if start < value.len() {
        tokens.push(make_token(&value[start..], bytes[start].is_ascii_digit()));
    }
    tokens
}

fn make_token(value: &str, numeric: bool) -> Token<'_> {
    if numeric {
        Token::Num(value)
    } else {
        Token::Text(value)
    }
}

fn compare_numbers(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    let a = if a.is_empty() { "0" } else { a };
    let b = if b.is_empty() { "0" } else { b };

    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Sort paths by their file names using [`natural_cmp`].
pub fn natural_sorted<T: AsRef<Path>>(items: &mut [T]) {
    items.sort_by(|a, b| {
        let a = a.as_ref().file_name().unwrap_or_default().to_string_lossy();
        let b = b.as_ref().file_name().unwrap_or_default().to_string_lossy();
        natural_cmp(&a, &b)
    });
}

/// Chips shown on the welcome screen.
pub fn format_chips() -> &'static [&'static str] {
    &[
        "JPG", "PNG", "WEBP", "GIF", "AVIF", "HEIC", "JXL", "TIFF", "EXR", "HDR", "RAW", "CBZ",
        "CBR", "7Z", "PDF",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_is_lowercase_and_dotted() {
        assert_eq!(ext_of("A.JPG"), ".jpg");
        assert_eq!(ext_of("a.tar.gz"), ".gz");
        assert_eq!(ext_of("no_extension"), "");
    }

    #[test]
    fn categories_match_python_lists() {
        assert_eq!(classify("page.CBZ"), Kind::Zip);
        assert_eq!(classify("photo.NEF"), Kind::Raw);
        assert_eq!(classify("scene.exr"), Kind::Hdr);
        assert_eq!(classify("scene.jxr"), Kind::Hdr);
        assert_eq!(classify("scene.wdp"), Kind::Hdr);
        assert_eq!(classify("scene.hdp"), Kind::Hdr);
        assert_eq!(classify("book.pdf"), Kind::Pdf);
        assert_eq!(classify("page.webp"), Kind::Image);
        assert_eq!(classify("notes.txt"), Kind::Unknown);
    }

    #[test]
    fn supported_set_has_no_duplicates() {
        let mut seen = std::collections::HashSet::new();
        for ext in SUPPORTED_EXTS {
            assert!(seen.insert(*ext), "duplicate extension: {ext}");
        }
    }

    #[test]
    fn image_names_include_hdr_and_raw() {
        assert!(is_image_name("a.jpg"));
        assert!(is_image_name("a.nef"));
        assert!(is_image_name("a.exr"));
        assert!(is_image_name("a.jxr"));
        assert!(!is_image_name("a.cbz"));
    }

    #[test]
    fn natural_sort_orders_numeric_parts() {
        let mut names = ["page10.jpg", "page2.jpg", "Page1.jpg", "page02b.jpg"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            ["Page1.jpg", "page2.jpg", "page02b.jpg", "page10.jpg"]
        );
    }

    #[test]
    fn natural_sort_handles_korean_and_case() {
        assert_eq!(natural_cmp("표지.jpg", "표지.jpg"), Ordering::Equal);
        assert_eq!(natural_cmp("A2", "a10"), Ordering::Less);
        assert_eq!(natural_cmp("img001", "img1"), Ordering::Equal);
    }

    #[test]
    fn archive_entries_filter_junk() {
        assert!(is_archive_image_name("chapter/001.jpg"));
        assert!(is_archive_image_name("001.PNG"));
        assert!(!is_archive_image_name("__MACOSX/._001.jpg"));
        assert!(!is_archive_image_name("chapter/._001.jpg"));
        assert!(!is_archive_image_name("readme.txt"));
        assert!(!is_archive_image_name("folder/"));
    }
}
