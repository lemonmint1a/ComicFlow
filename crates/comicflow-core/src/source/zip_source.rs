//! ZIP/CBZ source using the `zip` crate.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use memmap2::MmapOptions;
use zip::{CompressionMethod, ZipArchive};

use super::{MMAP_THRESHOLD, PageBytes, Source, SourceError};
use crate::formats;

/// The Central Directory itself is materialised by the `zip` crate. A crafted
/// archive with millions of entries can otherwise consume a lot of memory and
/// make the page list unusable.
const MAX_ZIP_ENTRIES: usize = 100_000;

struct ZipEntry {
    index: usize,
    name: String,
}

/// ZIP entries without the UTF-8 flag are decoded as CP437 by the `zip` crate.
/// Most comic archives made by older Korean/Japanese Windows tools use CP949 or
/// Shift-JIS instead, which turned every non-ASCII page name into mojibake and
/// changed the natural sort order.
fn decode_zip_name(raw: &[u8], preferred: Option<&'static encoding_rs::Encoding>) -> String {
    if let Ok(text) = std::str::from_utf8(raw) {
        return text.to_owned();
    }
    if let Some(encoding) = preferred {
        let (text, _, had_errors) = encoding.decode(raw);
        if !had_errors {
            return text.into_owned();
        }
    }
    decode_zip_name_scored(raw)
}

/// Single-name fallback used when an archive-wide encoding could not be
/// determined, or when that encoding could not represent this entry.
fn decode_zip_name_scored(raw: &[u8]) -> String {
    // CP949 (Korean) and Shift-JIS (Japanese) both look plausible to a simple
    // "does it decode without errors" test. The statistical detector is also
    // unreliable on the short byte sequences used by file names (it guessed
    // Arabic for a four-byte CP949 name), so score the candidate scripts and
    // use its guess only as a tie-breaker.
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(raw, true);
    let guessed = detector.guess(None, true);

    let mut best: Option<(String, i32)> = None;
    for encoding in [
        encoding_rs::EUC_KR,
        encoding_rs::SHIFT_JIS,
        encoding_rs::WINDOWS_1252,
    ] {
        let (text, _, had_errors) = encoding.decode(raw);
        let score = legacy_name_score(&text, encoding, guessed) - if had_errors { 20 } else { 0 };
        if best
            .as_ref()
            .is_none_or(|(_, best_score)| score > *best_score)
        {
            best = Some((text.into_owned(), score));
        }
    }
    best.map(|(text, _)| text)
        .unwrap_or_else(|| String::from_utf8_lossy(raw).into_owned())
}

/// Count the lead bytes characteristic of each legacy encoding. CP949 Hangul
/// syllables in ordinary Korean text use leads `0xB0..=0xC8`; Shift-JIS kanji
/// use `0x81..=0x9F`/`0xE0..=0xEF`. Kanji-only Japanese names previously
/// decoded into rare Hangul syllables under CP949, defeating score-only
/// detection.
fn legacy_lead_bias(raw_names: &[&[u8]]) -> (usize, usize) {
    let mut korean = 0usize;
    let mut japanese = 0usize;
    for raw in raw_names {
        if std::str::from_utf8(raw).is_ok() {
            continue;
        }
        let mut index = 0;
        while index < raw.len() {
            let byte = raw[index];
            if (0x81..=0xFE).contains(&byte) {
                if (0xB0..=0xC8).contains(&byte) {
                    korean += 1;
                }
                index += 2; // CP949 double-byte pair
            } else {
                index += 1;
            }
        }
        index = 0;
        while index < raw.len() {
            let byte = raw[index];
            if (0x81..=0x9F).contains(&byte) || (0xE0..=0xEF).contains(&byte) {
                japanese += 1;
                index += 2; // Shift-JIS double-byte pair
            } else {
                index += 1;
            }
        }
    }
    (korean, japanese)
}

/// Choose one legacy encoding for the whole archive. Per-entry detection is
/// unreliable for short names, especially kanji-only Shift-JIS names that
/// decode into rare Hangul syllables under CP949.
fn detect_legacy_zip_encoding(raw_names: &[&[u8]]) -> Option<&'static encoding_rs::Encoding> {
    let mut sample = Vec::new();
    let mut non_ascii = 0usize;
    for raw in raw_names {
        if std::str::from_utf8(raw).is_ok() {
            continue;
        }
        if sample.len() >= 1024 * 1024 {
            break;
        }
        non_ascii += raw.iter().filter(|byte| !byte.is_ascii()).count();
        sample.extend_from_slice(raw);
        sample.push(b'\n');
    }
    if sample.is_empty() {
        return None;
    }

    let (korean_leads, japanese_leads) = legacy_lead_bias(raw_names);
    if korean_leads > japanese_leads {
        return Some(encoding_rs::EUC_KR);
    }
    if japanese_leads > korean_leads {
        return Some(encoding_rs::SHIFT_JIS);
    }

    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(&sample, true);
    let guessed = detector.guess(None, true);
    let candidates = [
        encoding_rs::EUC_KR,
        encoding_rs::SHIFT_JIS,
        encoding_rs::WINDOWS_1252,
    ];

    // With enough bytes, chardetng sees cross-entry patterns (episode numbers,
    // repeated kanji/kana) that a four-byte file name cannot provide.
    if non_ascii >= 8
        && candidates
            .iter()
            .any(|encoding| std::ptr::eq(*encoding, guessed))
    {
        return Some(guessed);
    }

    let mut best: Option<(&'static encoding_rs::Encoding, i64)> = None;
    for encoding in candidates {
        let mut score = 0i64;
        for raw in raw_names {
            if std::str::from_utf8(raw).is_ok() {
                continue;
            }
            let (text, _, had_errors) = encoding.decode(raw);
            score += i64::from(legacy_name_score(&text, encoding, guessed))
                - if had_errors { 20 } else { 0 };
        }
        if std::ptr::eq(encoding, guessed) {
            score += 4;
        }
        if best.is_none_or(|(_, best_score)| score > best_score) {
            best = Some((encoding, score));
        }
    }
    best.map(|(encoding, _)| encoding)
}

fn legacy_name_score(
    text: &str,
    encoding: &'static encoding_rs::Encoding,
    guessed: &'static encoding_rs::Encoding,
) -> i32 {
    let mut score = if std::ptr::eq(encoding, guessed) {
        2
    } else {
        0
    };
    for ch in text.chars() {
        score += match ch {
            // Hangul is a strong CP949 signal. Shift-JIS can produce Hangul-
            // looking nonsense too, but it normally lands in halfwidth kana.
            '\u{AC00}'..='\u{D7A3}' => 4,
            '\u{3040}'..='\u{309F}' => 5, // Hiragana
            '\u{30A0}'..='\u{30FF}' => 4, // Katakana
            '\u{4E00}'..='\u{9FFF}' => 1, // Hanja / kanji (shared)
            // Halfwidth katakana is the usual false positive when CP949
            // Hangul is decoded as Shift-JIS.
            '\u{FF66}'..='\u{FF9D}' => -2,
            // Western accented letters favour the CP1252 candidate.
            '\u{00C0}'..='\u{00FF}' => 2,
            // Common wrong guesses for short CJK names.
            '\u{0600}'..='\u{06FF}' | '\u{0400}'..='\u{04FF}' | '\u{0370}'..='\u{03FF}' => -5,
            '\u{FFFD}' => -10,
            c if c.is_control() => -10,
            c if c.is_ascii_graphic() || c == ' ' => 1,
            _ => 0,
        };
    }
    score
}

pub struct ZipSource {
    uid: String,
    display: String,
    path: PathBuf,
    entries: Vec<ZipEntry>,
    /// Keep the parsed Central Directory open. Reopening and re-parsing it for
    /// every page was the main per-page cost on large CBZ files. Access is
    /// serialized, which is fine because decoding is CPU-bound anyway.
    archive: Mutex<Option<ZipArchive<File>>>,
}

impl ZipSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SourceError> {
        let path = path.as_ref();
        let file = File::open(path)?;
        let archive = ZipArchive::new(file).map_err(|error| SourceError::new(error.to_string()))?;
        if archive.len() > MAX_ZIP_ENTRIES {
            return Err(SourceError::resource_limit(format!(
                "압축 항목이 너무 많습니다 ({}, 최대 {MAX_ZIP_ENTRIES})",
                archive.len()
            )));
        }
        let mut entries = Vec::new();

        // `by_index()` seeks to every entry's Local File Header just to read
        // its name. The Central Directory already holds all names, so scan it
        // once with `file_names_raw()`; decoders still use `by_index()` later
        // only for the page they actually need. Raw bytes let us apply the
        // legacy CP949/Shift-JIS decoding above instead of CP437. Detect the
        // archive-wide encoding once: short per-entry names are not enough
        // evidence to tell CP949 and Shift-JIS apart.
        let raw_names: Vec<&[u8]> = archive.file_names_raw().collect();
        let legacy_encoding = detect_legacy_zip_encoding(&raw_names);
        for (index, raw_name) in raw_names.iter().enumerate() {
            let name = decode_zip_name(raw_name, legacy_encoding);
            if name.ends_with('/') || name.ends_with('\\') {
                continue;
            }
            if formats::is_archive_image_name(&name) {
                entries.push(ZipEntry { index, name });
            }
        }

        if entries.is_empty() {
            return Err(SourceError::new(format!(
                "압축 안에 이미지가 없습니다: {}",
                path.display()
            )));
        }

        entries.sort_by(|a, b| formats::natural_cmp(&a.name, &b.name));

        let display = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());

        Ok(Self {
            uid: format!("zip:{}", path.display()),
            display,
            path: path.to_path_buf(),
            entries,
            archive: Mutex::new(Some(archive)),
        })
    }
}

impl Source for ZipSource {
    fn uid(&self) -> &str {
        &self.uid
    }

    fn display_name(&self) -> &str {
        &self.display
    }

    fn path(&self) -> Option<&Path> {
        Some(&self.path)
    }

    fn kind(&self) -> &'static str {
        "zip"
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        self.entries.get(index).map(|entry| entry.name.as_str())
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
        let entry = self
            .entries
            .get(index)
            .ok_or_else(|| SourceError::new("페이지 범위를 벗어났습니다"))?;

        // Reuse the archive parsed at open time. The previous implementation
        // reopened the file and re-parsed the whole Central Directory for each
        // page.
        if let Ok(mut guard) = self.archive.lock()
            && let Some(archive) = guard.as_mut()
            && let Ok(mut file) = archive.by_index(entry.index)
        {
            let declared = file.size();
            return read_zip_entry(&mut file, declared);
        }

        // A poisoned/closed cached archive still has a correct fallback.
        let file = File::open(&self.path)?;
        let mut archive =
            ZipArchive::new(file).map_err(|error| SourceError::new(error.to_string()))?;
        let mut file = archive
            .by_index(entry.index)
            .map_err(|error| SourceError::new(error.to_string()))?;
        let declared = file.size();
        read_zip_entry(&mut file, declared)
    }

    /// Stored ZIP entries with no encryption are a contiguous range of the
    /// archive file, so large pages can be decoded straight from a read-only
    /// mapping instead of being copied into private memory.
    fn read_page_view(&self, index: usize) -> Result<PageBytes, SourceError> {
        let entry = self
            .entries
            .get(index)
            .ok_or_else(|| SourceError::new("페이지 범위를 벗어났습니다"))?;
        let mmap_enabled = std::env::var_os("COMICFLOW_NO_MMAP_SOURCE").is_none()
            && super::is_local_fixed_drive(&self.path);
        if mmap_enabled {
            let info = {
                let mut guard = self
                    .archive
                    .lock()
                    .map_err(|_| SourceError::new("ZIP 아카이브 잠금이 손상되었습니다"))?;
                if let Some(archive) = guard.as_mut() {
                    let page = archive
                        .by_index(entry.index)
                        .map_err(|error| SourceError::new(error.to_string()))?;
                    Some((
                        page.compression(),
                        page.encrypted(),
                        page.data_start(),
                        page.size(),
                    ))
                } else {
                    None
                }
            };
            let info = match info {
                Some(info) => info,
                None => {
                    let file = File::open(&self.path)?;
                    let mut archive = ZipArchive::new(file)
                        .map_err(|error| SourceError::new(error.to_string()))?;
                    let page = archive
                        .by_index(entry.index)
                        .map_err(|error| SourceError::new(error.to_string()))?;
                    (
                        page.compression(),
                        page.encrypted(),
                        page.data_start(),
                        page.size(),
                    )
                }
            };
            let (compression, encrypted, start, size) = info;
            if size > super::MAX_PAGE_BYTES {
                return Err(SourceError::resource_limit("압축 항목이 너무 큽니다"));
            }
            if compression == CompressionMethod::Stored
                && !encrypted
                && size >= MMAP_THRESHOLD
                && let Some(start) = start
                && let Ok(Some(view)) = map_stored_range(&self.path, start, size)
            {
                return Ok(view);
            }
        }
        self.read_page(index).map(PageBytes::Owned)
    }
}

fn read_zip_entry(file: &mut impl Read, declared: u64) -> Result<Vec<u8>, SourceError> {
    // The declared size only sizes the first allocation; it is capped so a
    // crafted header cannot force a multi-GiB buffer. The read itself is
    // also capped.
    const MAX_PREALLOC: u64 = 64 * 1024 * 1024;
    let declared = declared.min(MAX_PREALLOC);
    let mut bytes = Vec::with_capacity(declared as usize);
    let mut limited = file.take(super::MAX_PAGE_BYTES + 1);
    limited.read_to_end(&mut bytes)?;
    if bytes.len() as u64 > super::MAX_PAGE_BYTES {
        return Err(SourceError::resource_limit("압축 항목이 너무 큽니다"));
    }
    Ok(bytes)
}

/// Map `len` bytes at `start` of `path`, returning `None` when the range is
/// outside the file (corrupt ZIP metadata). Only the requested page range is
/// mapped, and remote/removable volumes fall back to a bounded buffered read.
fn map_stored_range(path: &Path, start: u64, len: u64) -> Result<Option<PageBytes>, SourceError> {
    if len == 0 || len > super::MAX_PAGE_BYTES || !super::is_local_fixed_drive(path) {
        return Ok(None);
    }
    // A symlinked archive could point at an SMB share even though its path
    // looks local; map only regular local files.
    if std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(true)
    {
        return Ok(None);
    }
    // A directory junction or volume mount point can still lead to a remote
    // volume even though the textual path starts with a local drive letter.
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !super::is_local_fixed_drive(&resolved) {
        return Ok(None);
    }
    let Ok(len_usize) = usize::try_from(len) else {
        return Ok(None);
    };
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        std::fs::OpenOptions::new()
            .read(true)
            // Block writers/truncation while the mapping is alive.
            .share_mode(FILE_SHARE_READ)
            .open(path)?
    };
    #[cfg(not(windows))]
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if start.checked_add(len).is_none_or(|end| end > file_len) {
        return Ok(None);
    }
    // SAFETY: read-only mapping; the caller decodes before dropping the view.
    let map = unsafe { MmapOptions::new().offset(start).len(len_usize).map(&file)? };
    // Keep the share-locked handle alive for as long as the mapping exists.
    Ok(Some(PageBytes::Mapped { map, _file: file }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_ZIP: &[u8] = include_bytes!("../../tests/assets/tiny.zip");

    #[test]
    fn decodes_legacy_zip_names() {
        let cp949 = [0xC7u8, 0xD1, 0xB1, 0xDB]; // "한글"
        let shift_jis = [0x82u8, 0xB1, 0x82, 0xF1, 0x82, 0xC9, 0x82, 0xBF, 0x82, 0xCD]; // "こんにちは"
        let cp949_names: [&[u8]; 1] = [&cp949];
        let shift_jis_names: [&[u8]; 1] = [&shift_jis];
        assert_eq!(
            decode_zip_name(&cp949, detect_legacy_zip_encoding(&cp949_names)),
            "한글"
        );
        assert_eq!(
            decode_zip_name(&shift_jis, detect_legacy_zip_encoding(&shift_jis_names)),
            "こんにちは"
        );
        // UTF-8 (with or without the language flag) is untouched.
        let utf8 = "페이지 01.jpg".as_bytes();
        assert_eq!(decode_zip_name(utf8, None), "페이지 01.jpg");
        assert_eq!(decode_zip_name(b"page 01.jpg", None), "page 01.jpg");

        // Western legacy names still use the CP1252 candidate.
        let (latin, _, _) = encoding_rs::WINDOWS_1252.encode("café 01.jpg");
        let latin_names: [&[u8]; 1] = [latin.as_ref()];
        let latin_encoding = detect_legacy_zip_encoding(&latin_names).expect("legacy encoding");
        assert_eq!(
            decode_zip_name(latin.as_ref(), Some(latin_encoding)),
            "café 01.jpg"
        );
    }

    #[test]
    fn detects_kanji_only_shift_jis_across_an_archive() {
        let (first, _, _) = encoding_rs::SHIFT_JIS.encode("第01話.jpg");
        let (second, _, _) = encoding_rs::SHIFT_JIS.encode("第02話.jpg");
        let names: [&[u8]; 2] = [first.as_ref(), second.as_ref()];
        let encoding = detect_legacy_zip_encoding(&names).expect("legacy encoding");
        assert!(std::ptr::eq(encoding, encoding_rs::SHIFT_JIS));
        assert_eq!(
            decode_zip_name(first.as_ref(), Some(encoding)),
            "第01話.jpg"
        );
        assert_eq!(
            decode_zip_name(second.as_ref(), Some(encoding)),
            "第02話.jpg"
        );
    }

    #[test]
    fn reads_zip_pages_in_natural_order() {
        let dir = std::env::temp_dir().join(format!("comicflow-zip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.cbz");
        std::fs::write(&path, TINY_ZIP).unwrap();

        let source = ZipSource::open(&path).unwrap();
        let names: Vec<&str> = (0..source.len())
            .map(|index| source.page_name(index).unwrap())
            .collect();
        assert_eq!(names, ["page2.jpg", "page10.jpg"]);
        assert!(source.read_page(0).unwrap().len() > 100);
        let view = source.read_page_view(0).unwrap();
        assert!(!view.is_mapped(), "deflate entries are not mapped");
        assert_eq!(view.as_slice(), source.read_page(0).unwrap());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn maps_large_stored_entries() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!(
            "comicflow-zip-stored-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stored.cbz");
        let data = vec![0x5Au8; (MMAP_THRESHOLD + 4096) as usize];
        {
            let file = File::create(&path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(CompressionMethod::Stored);
            writer.start_file("page01.bmp", options).unwrap();
            writer.write_all(&data).unwrap();
            writer.finish().unwrap();
        }

        let source = ZipSource::open(&path).unwrap();
        let view = source.read_page_view(0).unwrap();
        assert!(view.is_mapped(), "large stored entry should be mapped");
        assert_eq!(view.len(), data.len());
        assert_eq!(view.as_slice(), &data[..]);
        drop(view);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn maps_a_stored_range() {
        let dir = std::env::temp_dir().join(format!(
            "comicflow-zip-range-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("archive.bin");
        let data: Vec<u8> = (0..=255u8).collect();
        std::fs::write(&path, &data).unwrap();

        let view = map_stored_range(&path, 10, 20).unwrap().expect("range");
        assert!(view.is_mapped());
        assert_eq!(view.as_slice(), &data[10..30]);
        assert_eq!(view.len(), 20);
        drop(view);

        assert!(map_stored_range(&path, 250, 20).unwrap().is_none());
        assert!(map_stored_range(&path, u64::MAX, 1).unwrap().is_none());
        std::fs::remove_dir_all(&dir).ok();
    }
}
