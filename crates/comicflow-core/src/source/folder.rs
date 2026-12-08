//! Folder source: one image file per page, Explorer-style natural order.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use super::{PageBytes, SortMode, Source, SourceError, read_file_view};
use crate::formats;

/// Revisiting a folder (especially over SMB) should not re-enumerate every
/// page. The listing is advisory and expires quickly so newly added files still
/// appear during a session.
const SCAN_TTL: Duration = Duration::from_secs(15);
const SCAN_CACHE_MAX: usize = 8;
const SCAN_CACHE_MAX_ENTRIES: usize = 20_000;
/// A directory with hundreds of thousands of files makes the page list and
/// thumbnail sidebar unusable. Match the archive/PDF cap; the user can still
/// open an individual image or a subfolder.
const MAX_FOLDER_PAGES: usize = 100_000;

type ScanKey = (PathBuf, SortMode);
type ScanValue = (Instant, Arc<Vec<PageEntry>>);

fn scan_cache() -> &'static Mutex<HashMap<ScanKey, ScanValue>> {
    static CACHE: OnceLock<Mutex<HashMap<ScanKey, ScanValue>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Metadata for one page inside a folder.
#[derive(Debug, Clone)]
pub struct PageEntry {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// A directory of image files.
#[derive(Debug)]
pub struct FolderSource {
    uid: String,
    display: String,
    dir: PathBuf,
    pages: Vec<PageEntry>,
}

impl FolderSource {
    /// Scan `dir` once, keep supported image files and sort them naturally.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self, SourceError> {
        Self::open_with_sort(dir, SortMode::Name)
    }

    /// Scan `dir` and order pages by name, modification time or size.
    pub fn open_with_sort(dir: impl AsRef<Path>, sort: SortMode) -> Result<Self, SourceError> {
        let input = dir.as_ref();
        if !input.is_dir() {
            return Err(SourceError::new(format!(
                "폴더가 아닙니다: {}",
                input.display()
            )));
        }

        let dir = fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
        if let Some(pages) = cached_scan(&dir, sort) {
            return Ok(Self::from_pages(dir, pages));
        }

        let mut pages = Vec::new();
        // Name sorting is by far the common case and needs no per-file stat.
        let needs_metadata = matches!(sort, SortMode::Date | SortMode::Size);

        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            // Follow links: a symlinked page is still a page the user
            // deliberately put in the folder. `read_file_view` bounds the
            // target size and rejects non-local mappings.
            //
            // `file_type()` comes from the directory enumeration. Using
            // `metadata()` for every entry turned a folder scan into one SMB
            // stat round-trip per file; only links (and SMB providers that do
            // not return a file type) need the extra call.
            let mut cached_meta: Option<fs::Metadata> = None;
            let is_file = match entry.file_type() {
                Ok(file_type) if file_type.is_file() => true,
                Ok(file_type) if file_type.is_symlink() => {
                    cached_meta = entry.metadata().ok();
                    cached_meta.as_ref().is_some_and(|meta| meta.is_file())
                }
                Ok(_) => false,
                Err(_) => {
                    // Some SMB/DFS servers omit the directory-entry attributes.
                    // The clicked file must still enter the page list, or the
                    // start index falls back to the first page.
                    cached_meta = entry.metadata().ok();
                    cached_meta.as_ref().is_some_and(|meta| meta.is_file())
                }
            };
            if !is_file || !formats::is_image_name(&path) {
                continue;
            }
            if pages.len() >= MAX_FOLDER_PAGES {
                return Err(SourceError::resource_limit(format!(
                    "폴더의 이미지가 너무 많습니다 (최대 {MAX_FOLDER_PAGES}개)"
                )));
            }

            let (size, modified) = if needs_metadata {
                let metadata = cached_meta.or_else(|| entry.metadata().ok());
                (
                    metadata.as_ref().map(|meta| meta.len()).unwrap_or(0),
                    metadata.and_then(|meta| meta.modified().ok()),
                )
            } else {
                (0, None)
            };
            let name = entry.file_name().to_string_lossy().into_owned();

            pages.push(PageEntry {
                path,
                name,
                size,
                modified,
            });
        }

        match sort {
            SortMode::Name => pages.sort_by(|a, b| formats::natural_cmp(&a.name, &b.name)),
            SortMode::Date => pages.sort_by(|a, b| {
                a.modified
                    .cmp(&b.modified)
                    .then_with(|| formats::natural_cmp(&a.name, &b.name))
            }),
            SortMode::Size => pages.sort_by(|a, b| {
                a.size
                    .cmp(&b.size)
                    .then_with(|| formats::natural_cmp(&a.name, &b.name))
            }),
        }

        remember_scan(&dir, sort, &pages);
        Ok(Self::from_pages(dir, pages))
    }

    fn from_pages(dir: PathBuf, pages: Vec<PageEntry>) -> Self {
        let display = dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.display().to_string());

        Self {
            uid: format!("folder:{}", dir.display()),
            display,
            dir,
            pages,
        }
    }

    /// Open the parent folder and start at the given file.
    pub fn from_file(path: impl AsRef<Path>) -> Result<(Self, usize), SourceError> {
        Self::from_file_with_sort(path, SortMode::Name)
    }

    /// Open the parent folder with a specific ordering and start at the file.
    pub fn from_file_with_sort(
        path: impl AsRef<Path>,
        sort: SortMode,
    ) -> Result<(Self, usize), SourceError> {
        let input = path.as_ref();
        if !input.is_file() {
            return Err(SourceError::new(format!(
                "파일이 아닙니다: {}",
                input.display()
            )));
        }

        let parent = input.parent().unwrap_or_else(|| Path::new("."));
        let source = Self::open_with_sort(parent, sort)?;

        let target = fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
        let index = find_start_index(&source.pages, input, &target);

        Ok((source, index))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn entries(&self) -> &[PageEntry] {
        &self.pages
    }

    pub fn entry(&self, index: usize) -> Option<&PageEntry> {
        self.pages.get(index)
    }
}

/// Locate the page the user asked for inside the scanned folder.
///
/// Compare against the already-enumerated paths first. Canonicalizing every
/// page here would issue one round trip per file, which is painful when the
/// folder lives on a network share. The original input name is checked before
/// the canonicalized one: on SMB/DFS shares `canonicalize` may return a short
/// (8.3) or differently cased name, and using only that name would miss the
/// clicked page and silently start at the first file instead.
fn find_start_index(pages: &[PageEntry], input: &Path, target: &Path) -> usize {
    pages
        .iter()
        .position(|page| page.path == target || page.path == input)
        .or_else(|| find_page_by_name(pages, input.file_name()))
        .or_else(|| find_page_by_name(pages, target.file_name()))
        .unwrap_or(0)
}

fn find_page_by_name(pages: &[PageEntry], name: Option<&std::ffi::OsStr>) -> Option<usize> {
    name.and_then(|name| {
        pages
            .iter()
            .position(|page| same_file_name(&page.name, name))
    })
}

fn same_file_name(scanned: &str, target: &std::ffi::OsStr) -> bool {
    let target = target.to_string_lossy();
    if scanned == target {
        return true;
    }
    scanned.to_lowercase() == target.to_lowercase()
}

fn cached_scan(dir: &Path, sort: SortMode) -> Option<Vec<PageEntry>> {
    let cache = scan_cache().lock().ok()?;
    let (at, pages) = cache.get(&(dir.to_path_buf(), sort))?;
    if at.elapsed() >= SCAN_TTL {
        return None;
    }
    Some((**pages).clone())
}

fn remember_scan(dir: &Path, sort: SortMode, pages: &[PageEntry]) {
    if pages.len() > SCAN_CACHE_MAX_ENTRIES {
        return;
    }
    let Ok(mut cache) = scan_cache().lock() else {
        return;
    };
    if cache.len() >= SCAN_CACHE_MAX {
        cache.retain(|_, (at, _)| at.elapsed() < SCAN_TTL);
        if cache.len() >= SCAN_CACHE_MAX {
            cache.clear();
        }
    }
    cache.insert(
        (dir.to_path_buf(), sort),
        (Instant::now(), Arc::new(pages.to_vec())),
    );
}

impl Source for FolderSource {
    fn uid(&self) -> &str {
        &self.uid
    }

    fn display_name(&self) -> &str {
        &self.display
    }

    fn path(&self) -> Option<&Path> {
        Some(&self.dir)
    }

    fn kind(&self) -> &'static str {
        "folder"
    }

    fn len(&self) -> usize {
        self.pages.len()
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        self.pages.get(index).map(|page| page.name.as_str())
    }

    fn page_path(&self, index: usize) -> Option<&Path> {
        self.pages.get(index).map(|page| page.path.as_path())
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
        let page = self
            .pages
            .get(index)
            .ok_or_else(|| SourceError::new("페이지 범위를 벗어났습니다"))?;
        // `vec![0; len]` + `read_to_end` trusted the declared file length and
        // bypassed the shared 512 MiB page cap used by every other source.
        read_file_view(&page.path).map(|view| view.as_slice().to_vec())
    }

    fn read_page_view(&self, index: usize) -> Result<PageBytes, SourceError> {
        let page = self
            .pages
            .get(index)
            .ok_or_else(|| SourceError::new("페이지 범위를 벗어났습니다"))?;
        read_file_view(&page.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "comicflow-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn scans_and_sorts_naturally() {
        let dir = temp_dir("folder");
        for name in ["page10.jpg", "page2.jpg", "page1.jpg", "notes.txt"] {
            fs::write(dir.join(name), b"x").unwrap();
        }

        let source = FolderSource::open(&dir).unwrap();
        let names: Vec<&str> = (0..source.len())
            .map(|index| source.page_name(index).unwrap())
            .collect();

        assert_eq!(names, ["page1.jpg", "page2.jpg", "page10.jpg"]);
        assert_eq!(source.page_name(0), Some("page1.jpg"));
        assert!(source.page_path(0).is_some());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn from_file_selects_start_index() {
        let dir = temp_dir("from_file");
        for name in ["01.jpg", "02.jpg", "03.jpg"] {
            fs::write(dir.join(name), b"x").unwrap();
        }

        let (source, index) = FolderSource::from_file(dir.join("02.jpg")).unwrap();
        assert_eq!(index, 1);
        assert_eq!(source.len(), 3);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn start_index_prefers_the_name_the_user_opened() {
        let pages = vec![
            PageEntry {
                path: PathBuf::from(r"\\?\UNC\server\share\dir\long name.jpg"),
                name: "long name.jpg".to_owned(),
                size: 0,
                modified: None,
            },
            PageEntry {
                path: PathBuf::from(r"\\?\UNC\server\share\dir\other.jpg"),
                name: "other.jpg".to_owned(),
                size: 0,
                modified: None,
            },
        ];
        // Some SMB shares canonicalize to a short or differently cased name.
        let input = Path::new(r"\\server\share\dir\long name.jpg");
        let target = Path::new(r"\\?\UNC\server\share\dir\LONGNA~1.JPG");
        assert_eq!(find_start_index(&pages, input, target), 0);

        // If the caller supplied the short name, the canonical long name is
        // still usable as a fallback.
        let input = Path::new(r"\\server\share\dir\LONGNA~1.JPG");
        let target = Path::new(r"\\?\UNC\server\share\dir\long name.jpg");
        assert_eq!(find_start_index(&pages, input, target), 0);
    }

    #[test]
    fn start_index_falls_back_to_the_first_page() {
        let pages = vec![PageEntry {
            path: PathBuf::from(r"\\?\UNC\server\share\dir\other.jpg"),
            name: "other.jpg".to_owned(),
            size: 0,
            modified: None,
        }];
        let input = Path::new(r"\\server\share\dir\missing.jpg");
        let target = Path::new(r"\\?\UNC\server\share\dir\missing.jpg");
        assert_eq!(find_start_index(&pages, input, target), 0);
    }

    #[test]
    fn empty_folder_is_allowed() {
        let dir = temp_dir("empty");
        let source = FolderSource::open(&dir).unwrap();
        assert!(source.is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn sorts_by_size_when_requested() {
        let dir = temp_dir("sizes");
        fs::write(dir.join("a.jpg"), b"12345").unwrap();
        fs::write(dir.join("b.jpg"), b"1").unwrap();
        fs::write(dir.join("c.jpg"), b"123").unwrap();

        let source = FolderSource::open_with_sort(&dir, SortMode::Size).unwrap();
        let names: Vec<&str> = (0..source.len())
            .map(|index| source.page_name(index).unwrap())
            .collect();
        assert_eq!(names, ["b.jpg", "c.jpg", "a.jpg"]);
        assert_eq!(source.kind(), "folder");
        assert!(source.path().is_some());

        fs::remove_dir_all(&dir).ok();
    }
}
