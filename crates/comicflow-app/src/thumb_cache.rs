//! Persistent thumbnail and preview cache.
//!
//! Folder revisits should not decode every page again just to fill the
//! sidebar. Thumbnails are stored as small PNGs keyed by the page identity
//! (path, size, mtime, target side), with an atomic write and a size-capped
//! LRU cleanup run in the background.
//!
//! Thumbnails (sidebar, ~320px) and page previews (slow formats, ~480px) live
//! in the same tree but have separate budgets and counters, so a folder full of
//! previews cannot push the sidebar thumbnails out.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use comicflow_core::decode::resample::resize_bilinear;
use comicflow_core::decode::tonemap;
use comicflow_core::decode::{ImageData, PixelData, Size};
use comicflow_core::source::Source;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};

const CACHE_VERSION: &str = "v2";
const THUMB_BYTES: u64 = 48 * 1024 * 1024;
/// Page previews are small JPEGs (a few dozen KB), so this budget covers a
/// whole large folder and makes revisits paint instantly.
const PREVIEW_BYTES: u64 = 128 * 1024 * 1024;
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_THUMB_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PREVIEW_FILE_BYTES: usize = 8 * 1024 * 1024;
const PREVIEW_JPEG_QUALITY: u8 = 84;

/// The sidebar thumbnail edge used for cache keys. Shared with the app so a
/// preview fallback can find the same entry.
pub const THUMB_MAX_SIDE: u32 = 320;

static WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// What a cached image is used for. The kind selects the budget and the
/// `t-`/`p-` filename prefix that keeps both classes independently evictable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheKind {
    /// Sidebar thumbnail.
    Thumbnail,
    /// Cheap first-frame preview for slow formats (AVIF/HEIC/RAW/PDF).
    Preview,
}

impl CacheKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Thumbnail => "t",
            Self::Preview => "p",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Thumbnail => "png",
            Self::Preview => "jpg",
        }
    }

    fn max_file_bytes(self) -> usize {
        match self {
            Self::Thumbnail => MAX_THUMB_FILE_BYTES,
            Self::Preview => MAX_PREVIEW_FILE_BYTES,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KindStats {
    pub hits: u64,
    pub misses: u64,
    pub writes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ThumbCacheStats {
    pub thumbnails: KindStats,
    pub previews: KindStats,
}

#[derive(Default)]
struct Counters {
    hits: AtomicU64,
    misses: AtomicU64,
    writes: AtomicU64,
}

impl Counters {
    fn snapshot(&self) -> KindStats {
        KindStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            writes: self.writes.load(Ordering::Relaxed),
        }
    }
}

pub struct ThumbDiskCache {
    root: PathBuf,
    thumbnails: Counters,
    previews: Counters,
}

impl ThumbDiskCache {
    pub fn new() -> Self {
        let cache = Self::with_root(cache_root());
        let root = cache.root.clone();
        // Keep startup free of directory walks.
        let _ = std::thread::Builder::new()
            .name("comicflow-thumb-clean".to_owned())
            .spawn(move || cleanup(&root));
        cache
    }

    pub fn with_root(root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&root);
        Self {
            root,
            thumbnails: Counters::default(),
            previews: Counters::default(),
        }
    }

    pub fn stats(&self) -> ThumbCacheStats {
        ThumbCacheStats {
            thumbnails: self.thumbnails.snapshot(),
            previews: self.previews.snapshot(),
        }
    }

    fn counters(&self, kind: CacheKind) -> &Counters {
        match kind {
            CacheKind::Thumbnail => &self.thumbnails,
            CacheKind::Preview => &self.previews,
        }
    }

    /// Load a cached image. A missing or corrupt entry is a miss.
    pub fn load(
        &self,
        source: &dyn Source,
        index: usize,
        kind: CacheKind,
        max_side: u32,
    ) -> Option<ImageData> {
        let key = key_for(source, index, max_side)?;
        let decoded = self
            .load_path(&self.path_for(&key, kind), kind)
            // Previews written by older builds were PNGs. Keep reading them so
            // a version drop does not force a network re-read.
            .or_else(|| {
                (kind == CacheKind::Preview)
                    .then(|| self.load_path(&self.path_for_ext(&key, kind, "png"), kind))
                    .flatten()
            });
        let counters = self.counters(kind);
        if decoded.is_some() {
            counters.hits.fetch_add(1, Ordering::Relaxed);
        } else {
            counters.misses.fetch_add(1, Ordering::Relaxed);
            let _ = fs::remove_file(self.path_for(&key, kind));
            // Transparent previews are stored as PNG; a corrupt one must be
            // removed too, not only the JPEG variant.
            if kind == CacheKind::Preview {
                let _ = fs::remove_file(self.path_for_ext(&key, kind, "png"));
            }
        }
        decoded
    }

    fn load_path(&self, path: &Path, kind: CacheKind) -> Option<ImageData> {
        // Never follow a link/reparse point planted inside the cache tree, and
        // never read an arbitrarily large file into memory.
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.file_type().is_file()
            || is_reparse_point(&meta)
            || meta.len() > kind.max_file_bytes() as u64
        {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        let image = image::load_from_memory(&bytes).ok()?;
        let rgba = image.to_rgba8();
        let (width, height) = rgba.dimensions();
        Some(ImageData::new(
            Size::new(width, height),
            PixelData::Rgba8(rgba.into_raw()),
            "PREVIEW",
        ))
    }

    /// True when a usable image is already on disk (no decode).
    pub fn has(&self, source: &dyn Source, index: usize, kind: CacheKind, max_side: u32) -> bool {
        let Some(key) = key_for(source, index, max_side) else {
            return false;
        };
        self.path_for(&key, kind).is_file()
            || (kind == CacheKind::Preview && self.path_for_ext(&key, kind, "png").is_file())
    }

    /// Store only when no usable entry exists yet. Used when a full page decode
    /// can opportunistically fill the preview cache without replacing a better
    /// (embedded-thumbnail) preview.
    pub fn store_if_absent(
        &self,
        source: &dyn Source,
        index: usize,
        kind: CacheKind,
        max_side: u32,
        image: &ImageData,
    ) {
        if self.has(source, index, kind, max_side) {
            return;
        }
        self.store(source, index, kind, max_side, image);
    }

    /// True when a previous attempt proved this page has no embedded preview.
    /// The marker follows the same key, so a changed file invalidates it.
    pub fn is_known_missing(
        &self,
        source: &dyn Source,
        index: usize,
        kind: CacheKind,
        max_side: u32,
    ) -> bool {
        let Some(key) = key_for(source, index, max_side) else {
            return false;
        };
        self.marker_path(&key, kind).is_file()
    }

    /// Remember that this page has no embedded preview for the current key.
    pub fn mark_missing(&self, source: &dyn Source, index: usize, kind: CacheKind, max_side: u32) {
        let Some(key) = key_for(source, index, max_side) else {
            return;
        };
        let path = self.marker_path(&key, kind);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&path, []);
    }

    /// Store the display image. Errors are ignored: the cache is advisory.
    ///
    /// Thumbnails stay lossless PNG. Previews are downscaled to `max_side` and
    /// written as JPEG (or PNG when the page has transparency), which keeps a
    /// whole folder's previews inside the disk budget.
    pub fn store(
        &self,
        source: &dyn Source,
        index: usize,
        kind: CacheKind,
        max_side: u32,
        image: &ImageData,
    ) {
        let Some(key) = key_for(source, index, max_side) else {
            return;
        };
        let (width, height) = (image.size.w, image.size.h);
        if width == 0 || height == 0 {
            return;
        }
        let expected = width as usize * height as usize * 4;
        let (mut rgba, _) = tonemap::display_image(image);
        if rgba.len() < expected {
            return;
        }
        rgba.truncate(expected);

        let (mut out_width, mut out_height) = (width, height);
        if kind == CacheKind::Preview {
            let limit = max_side.max(1);
            let longest = width.max(height);
            if longest > limit {
                let scale = f64::from(limit) / f64::from(longest);
                out_width = ((f64::from(width) * scale).round() as u32).max(1);
                out_height = ((f64::from(height) * scale).round() as u32).max(1);
                let Some(resized) = resize_bilinear(&rgba, width, height, 4, out_width, out_height)
                else {
                    return;
                };
                rgba = resized;
            }
        }

        let Some((extension, encoded)) = encode(kind, &rgba, out_width, out_height) else {
            return;
        };
        if encoded.is_empty() || encoded.len() > kind.max_file_bytes() {
            return;
        }

        let path = self.path_for_ext(&key, kind, extension);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::remove_file(self.marker_path(&key, kind));
        let unique = WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp-{}-{unique}", std::process::id()));
        if fs::write(&tmp, &encoded).is_ok() {
            if fs::rename(&tmp, &path).is_err() {
                let _ = fs::remove_file(&tmp);
            } else {
                self.counters(kind).writes.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            let _ = fs::remove_file(&tmp);
        }
    }

    fn path_for(&self, key: &str, kind: CacheKind) -> PathBuf {
        self.path_for_ext(key, kind, kind.extension())
    }

    fn path_for_ext(&self, key: &str, kind: CacheKind, extension: &str) -> PathBuf {
        // Two-level sharding keeps directory listings small. The kind prefix
        // lets cleanup apply separate budgets without parsing the hash.
        let shard = if key.len() >= 4 { &key[..4] } else { "0000" };
        self.root
            .join(&shard[..2])
            .join(&shard[2..4])
            .join(format!("{}-{key}.{extension}", kind.prefix()))
    }

    fn marker_path(&self, key: &str, kind: CacheKind) -> PathBuf {
        self.path_for(key, kind).with_extension("missing")
    }
}

impl Default for ThumbDiskCache {
    fn default() -> Self {
        Self::new()
    }
}

fn cache_root() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("ComicFlow")
        .join("cache")
        .join("thumbs")
}

/// Stable identity for one cached page image. Archives use the archive
/// metadata plus the entry name; folder pages use the file metadata itself.
fn encode(
    kind: CacheKind,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Option<(&'static str, Vec<u8>)> {
    let mut out = Vec::new();
    match kind {
        CacheKind::Thumbnail => {
            PngEncoder::new(&mut out)
                .write_image(rgba, width, height, ExtendedColorType::Rgba8)
                .ok()?;
            Some(("png", out))
        }
        CacheKind::Preview => {
            // JPEG is much smaller and faster to write. Fall back to PNG only
            // for pages whose pixels actually use transparency.
            let opaque = rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255);
            if opaque {
                let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
                for pixel in rgba.as_chunks::<4>().0 {
                    rgb.extend_from_slice(&pixel[..3]);
                }
                JpegEncoder::new_with_quality(&mut out, PREVIEW_JPEG_QUALITY)
                    .write_image(&rgb, width, height, ExtendedColorType::Rgb8)
                    .ok()?;
                Some(("jpg", out))
            } else {
                PngEncoder::new(&mut out)
                    .write_image(rgba, width, height, ExtendedColorType::Rgba8)
                    .ok()?;
                Some(("png", out))
            }
        }
    }
}

fn key_for(source: &dyn Source, index: usize, max_side: u32) -> Option<String> {
    let page = source.page_name(index)?;
    let page_path = source.page_path(index);
    let (target, meta) = match page_path {
        Some(path) => (path.to_path_buf(), fs::metadata(path).ok()?),
        None => {
            let root = source.path()?;
            (root.to_path_buf(), fs::metadata(root).ok()?)
        }
    };
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    // Folder/list pages are identified by their own path. Including the sort
    // index meant that adding or removing one file invalidated every later
    // thumbnail in the folder. Archives still need the index because a member
    // name alone may not be unique.
    let identity = if page_path.is_some() {
        String::new()
    } else {
        index.to_string()
    };
    let text = format!(
        "{CACHE_VERSION}\0{identity}\0{}\0{}\0{}\0{}\0{max_side}",
        clean_path(&target).display(),
        page,
        meta.len(),
        modified
    );
    Some(blake3::hash(text.as_bytes()).to_hex().to_string())
}

fn clean_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

struct Entry {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

fn cleanup(root: &Path) {
    cleanup_with(root, THUMB_BYTES, PREVIEW_BYTES);
}

/// Enforce one budget per kind. Split out so tests can use tiny budgets.
fn cleanup_with(root: &Path, thumb_budget: u64, preview_budget: u64) {
    let mut thumbs = Vec::new();
    let mut previews = Vec::new();
    collect(root, &mut thumbs, &mut previews);
    prune(&mut thumbs, thumb_budget);
    prune(&mut previews, preview_budget);
}

fn prune(entries: &mut Vec<Entry>, budget: u64) {
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.modified));
    let now = SystemTime::now();
    let mut kept = 0u64;
    for entry in entries.drain(..) {
        let too_old = now
            .duration_since(entry.modified)
            .map(|age| age > MAX_AGE)
            .unwrap_or(false);
        if !too_old && kept + entry.size <= budget {
            kept += entry.size;
        } else {
            let _ = fs::remove_file(&entry.path);
        }
    }
}

/// True for a symlink or any Windows reparse point (including a directory
/// junction), which `metadata()` would otherwise follow outside the cache.
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn collect(dir: &Path, thumbs: &mut Vec<Entry>, previews: &mut Vec<Entry>) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for item in read.flatten() {
        let path = item.path();
        // `DirEntry::metadata()` follows symlinks/junctions. Use the link
        // metadata so a junction inside the cache can never make `prune()`
        // delete files outside the cache root.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse_point(&meta) {
            continue;
        }
        let file_type = meta.file_type();
        if file_type.is_dir() {
            collect(&path, thumbs, previews);
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
        // Remove temp files left behind by a crash during an atomic write.
        if ext.starts_with("tmp-") {
            if SystemTime::now()
                .duration_since(meta.modified().unwrap_or(UNIX_EPOCH))
                .is_ok_and(|age| age > Duration::from_secs(3600))
            {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        if matches!(ext, "png" | "jpg" | "missing") {
            let entry = Entry {
                path: path.clone(),
                size: meta.len(),
                modified: meta.modified().unwrap_or(UNIX_EPOCH),
            };
            // Files written before the split have no prefix; count them as
            // thumbnails so they are cleaned up under a bounded budget.
            let is_preview = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("p-"));
            if is_preview {
                previews.push(entry);
            } else {
                thumbs.push(entry);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use comicflow_core::source::SourceError;

    struct FileSource {
        root: PathBuf,
        page: String,
    }

    impl Source for FileSource {
        fn uid(&self) -> &str {
            "file-source"
        }

        fn display_name(&self) -> &str {
            "file-source"
        }

        fn len(&self) -> usize {
            1
        }

        fn path(&self) -> Option<&Path> {
            Some(&self.root)
        }

        fn page_name(&self, index: usize) -> Option<&str> {
            (index == 0).then_some(self.page.as_str())
        }

        fn page_path(&self, index: usize) -> Option<&Path> {
            (index == 0).then_some(self.root.as_path())
        }

        fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
            Ok(Vec::new())
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "comicflow-thumb-{label}-{}-{}",
            std::process::id(),
            WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn image(size: u32) -> ImageData {
        ImageData::new(
            Size::new(size, size),
            PixelData::Rgba8(vec![200; (size * size * 4) as usize]),
            "test",
        )
    }

    #[test]
    fn roundtrip_and_stats() {
        let dir = temp_dir("roundtrip");
        let page = dir.join("page.jpg");
        fs::write(&page, b"source").unwrap();
        let source = FileSource {
            root: page.clone(),
            page: "page.jpg".to_owned(),
        };
        let cache = ThumbDiskCache::with_root(dir.join("cache"));

        cache.store(&source, 0, CacheKind::Thumbnail, 320, &image(8));
        let loaded = cache
            .load(&source, 0, CacheKind::Thumbnail, 320)
            .expect("cache hit");
        assert_eq!(loaded.size, Size::new(8, 8));
        assert_eq!(loaded.nbytes(), 8 * 8 * 4);
        assert_eq!(cache.stats().thumbnails.writes, 1);
        assert_eq!(cache.stats().thumbnails.hits, 1);
        assert_eq!(cache.stats().previews, KindStats::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_change_invalidates() {
        let dir = temp_dir("invalidate");
        let page = dir.join("page.jpg");
        fs::write(&page, b"one").unwrap();
        let source = FileSource {
            root: page.clone(),
            page: "page.jpg".to_owned(),
        };
        let cache = ThumbDiskCache::with_root(dir.join("cache"));
        cache.store(&source, 0, CacheKind::Thumbnail, 320, &image(4));

        fs::write(&page, b"a different length").unwrap();
        assert!(cache.load(&source, 0, CacheKind::Thumbnail, 320).is_none());
        assert_eq!(cache.stats().thumbnails.misses, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sizes_do_not_collide() {
        let dir = temp_dir("sizes");
        let page = dir.join("page.jpg");
        fs::write(&page, b"source").unwrap();
        let source = FileSource {
            root: page.clone(),
            page: "page.jpg".to_owned(),
        };
        let cache = ThumbDiskCache::with_root(dir.join("cache"));
        cache.store(&source, 0, CacheKind::Thumbnail, 320, &image(4));
        cache.store(&source, 0, CacheKind::Thumbnail, 480, &image(8));

        assert_eq!(
            cache
                .load(&source, 0, CacheKind::Thumbnail, 320)
                .unwrap()
                .size,
            Size::new(4, 4)
        );
        assert_eq!(
            cache
                .load(&source, 0, CacheKind::Thumbnail, 480)
                .unwrap()
                .size,
            Size::new(8, 8)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn kinds_have_separate_paths_and_stats() {
        let dir = temp_dir("kinds");
        let page = dir.join("page.heic");
        fs::write(&page, b"source").unwrap();
        let source = FileSource {
            root: page.clone(),
            page: "page.heic".to_owned(),
        };
        let cache = ThumbDiskCache::with_root(dir.join("cache"));
        cache.store(&source, 0, CacheKind::Thumbnail, 320, &image(4));
        cache.store(&source, 0, CacheKind::Preview, 480, &image(8));

        assert_eq!(
            cache
                .load(&source, 0, CacheKind::Thumbnail, 320)
                .unwrap()
                .size,
            Size::new(4, 4)
        );
        assert_eq!(
            cache
                .load(&source, 0, CacheKind::Preview, 480)
                .unwrap()
                .size,
            Size::new(8, 8)
        );
        let stats = cache.stats();
        assert_eq!(stats.thumbnails.hits, 1);
        assert_eq!(stats.previews.hits, 1);
        assert_eq!(stats.thumbnails.writes, 1);
        assert_eq!(stats.previews.writes, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_marker_roundtrip() {
        let dir = temp_dir("missing");
        let page = dir.join("page.heic");
        fs::write(&page, b"source").unwrap();
        let source = FileSource {
            root: page.clone(),
            page: "page.heic".to_owned(),
        };
        let cache = ThumbDiskCache::with_root(dir.join("cache"));
        cache.mark_missing(&source, 0, CacheKind::Preview, 480);
        assert!(cache.is_known_missing(&source, 0, CacheKind::Preview, 480));
        assert!(!cache.is_known_missing(&source, 0, CacheKind::Preview, 320));

        cache.store(&source, 0, CacheKind::Preview, 480, &image(8));
        assert!(!cache.is_known_missing(&source, 0, CacheKind::Preview, 480));
        let _ = fs::remove_dir_all(&dir);
    }

    fn rgba_image(width: u32, height: u32, color: u8, alpha: u8) -> ImageData {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            data.extend_from_slice(&[color, color, color, alpha]);
        }
        ImageData::new(Size::new(width, height), PixelData::Rgba8(data), "test")
    }

    #[test]
    fn previews_are_downscaled_jpegs() {
        let dir = temp_dir("preview-jpeg");
        let page = dir.join("page.webp");
        fs::write(&page, b"source").unwrap();
        let source = FileSource {
            root: page.clone(),
            page: "page.webp".to_owned(),
        };
        let cache = ThumbDiskCache::with_root(dir.join("cache"));
        cache.store(
            &source,
            0,
            CacheKind::Preview,
            4,
            &rgba_image(8, 4, 120, 255),
        );
        let loaded = cache
            .load(&source, 0, CacheKind::Preview, 4)
            .expect("preview hit");
        // Longest edge is limited to `max_side`.
        assert_eq!(loaded.size, Size::new(4, 2));
        let key = key_for(&source, 0, 4).unwrap();
        assert_eq!(
            cache
                .path_for(&key, CacheKind::Preview)
                .extension()
                .and_then(|ext| ext.to_str()),
            Some("jpg")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn transparent_previews_stay_png() {
        let dir = temp_dir("preview-alpha");
        let page = dir.join("page.png");
        fs::write(&page, b"source").unwrap();
        let source = FileSource {
            root: page.clone(),
            page: "page.png".to_owned(),
        };
        let cache = ThumbDiskCache::with_root(dir.join("cache"));
        let key = key_for(&source, 0, 480).unwrap();
        cache.store(
            &source,
            0,
            CacheKind::Preview,
            480,
            &rgba_image(4, 4, 200, 64),
        );
        assert_eq!(
            cache
                .path_for_ext(&key, CacheKind::Preview, "png")
                .extension()
                .and_then(|ext| ext.to_str()),
            Some("png")
        );
        assert!(
            cache
                .path_for_ext(&key, CacheKind::Preview, "png")
                .is_file()
        );
        assert!(!cache.path_for(&key, CacheKind::Preview).is_file());
        let loaded = cache
            .load(&source, 0, CacheKind::Preview, 480)
            .expect("preview hit");
        assert_eq!(loaded.size, Size::new(4, 4));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_enforces_separate_budgets() {
        let dir = temp_dir("budget");
        let shard = dir.join("cache").join("ab").join("cd");
        fs::create_dir_all(&shard).unwrap();
        let thumb = shard.join("t-aaaa.png");
        let preview = shard.join("p-bbbb.png");
        fs::write(&thumb, b"0123456789").unwrap();
        fs::write(&preview, b"0123456789").unwrap();

        // The thumbnail budget is exceeded (10 > 5); the preview budget is not.
        cleanup_with(&dir.join("cache"), 5, 100);
        assert!(!thumb.exists());
        assert!(preview.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
