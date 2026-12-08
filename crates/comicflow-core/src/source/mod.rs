//! Page sources: folder, explicit list, ZIP/CBZ, RAR/CBR, 7z/CB7, PDF.
//!
//! M1 implements folders. Archives and PDF arrive in M2.

pub mod external_archive;
pub mod folder;
pub mod list;
#[cfg(feature = "pdf")]
pub mod pdf_source;
pub mod siblings;
pub mod zip_source;

pub use external_archive::ExternalArchiveSource;
pub use folder::{FolderSource, PageEntry};
pub use list::ListSource;
#[cfg(feature = "pdf")]
pub use pdf_source::PdfSource;
pub use siblings::sibling_folder;
pub use zip_source::ZipSource;

use crate::decode::{DecodeStats, ImageData};
use crate::formats::{self, Kind};
use memmap2::Mmap;
use std::fmt;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};

/// Error returned by a source while reading a page.
#[derive(Debug, Clone)]
pub struct SourceError {
    message: String,
    /// The input exceeded a resource limit. Callers must not retry the same
    /// page through a fallback that would allocate just as much memory.
    resource_limit: bool,
}

impl SourceError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            resource_limit: false,
        }
    }

    pub(crate) fn resource_limit(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            resource_limit: true,
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn is_resource_limit(&self) -> bool {
        self.resource_limit
    }
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SourceError {}

impl From<std::io::Error> for SourceError {
    fn from(value: std::io::Error) -> Self {
        Self::new(value.to_string())
    }
}

/// Largest file that is still read into a heap buffer. Larger pages are mapped
/// read-only so decoding does not copy the encoded bytes into private memory.
const MMAP_THRESHOLD: u64 = 4 * 1024 * 1024;

/// Upper bound for one page's encoded bytes read from an archive. Archive
/// headers declare sizes that a malicious file can make arbitrarily large, so
/// reads are capped instead of trusting the declared size. 512 MiB is far
/// above a real comic page while still bounding RAM, disk and temp-file use.
pub(crate) const MAX_PAGE_BYTES: u64 = 512 * 1024 * 1024;

/// Encoded page bytes, either owned or a read-only file mapping.
///
/// The `File` handle is kept alongside the mapping on purpose. Closing it
/// immediately after `Mmap::map` released the `FILE_SHARE_READ` lock, which
/// let another process truncate or rewrite the file while the decoder still
/// held an immutable `&[u8]` into it.
pub enum PageBytes {
    Owned(Vec<u8>),
    Mapped {
        map: Mmap,
        _file: File,
    },
    /// A slice of a larger mapping (for example a stored ZIP entry).
    MappedRange {
        map: Mmap,
        start: usize,
        len: usize,
        _file: File,
    },
}

impl PageBytes {
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Mapped { map, .. } => map,
            Self::MappedRange {
                map, start, len, ..
            } => &map[*start..(*start + *len)],
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Owned(bytes) => bytes.len(),
            Self::Mapped { map, .. } => map.len(),
            Self::MappedRange { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_mapped(&self) -> bool {
        matches!(self, Self::Mapped { .. } | Self::MappedRange { .. })
    }
}

impl AsRef<[u8]> for PageBytes {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

/// True only for a local fixed disk. Network shares and removable drives are
/// read into a buffer instead of being mapped: a dropped SMB/USB connection
/// turns an in-page fault into `STATUS_IN_PAGE_ERROR` and terminates the
/// process, and a remote writer can invalidate the immutable slice.
#[cfg(windows)]
pub(crate) fn is_local_fixed_drive(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};
    use windows::core::PCWSTR;

    // FolderSource canonicalizes its directory, so paths arrive as
    // `\\?\C:\...`. Relative paths reach this function from direct callers as
    // well; resolve those first. A plain `starts_with(r"\\")` check would treat
    // every verbatim local path as a network share and disable mmap for all
    // large local pages.
    let resolved = if path.is_absolute() {
        std::borrow::Cow::Borrowed(path)
    } else if let Ok(absolute) = std::path::absolute(path) {
        std::borrow::Cow::Owned(absolute)
    } else {
        return false;
    };

    let text = resolved.to_string_lossy();
    if text.starts_with(r"\\?\UNC\") {
        return false; // UNC share in verbatim form.
    }
    let normalized = text.strip_prefix(r"\\?\").unwrap_or(&text);
    if normalized.starts_with(r"\\") {
        return false; // UNC share or device path.
    }

    // GetDriveTypeW only looks at the drive letter in the textual path. A
    // removable or network volume mounted inside `C:\Mounts\USB` still reports
    // `DRIVE_FIXED` for `C:`, so resolve the actual volume mount point first.
    let wide: Vec<u16> = resolved
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut volume = vec![0u16; 32_768];
    if unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut volume) }.is_err() {
        return false;
    }
    const DRIVE_FIXED: u32 = 3;
    unsafe { GetDriveTypeW(PCWSTR(volume.as_ptr())) == DRIVE_FIXED }
}

#[cfg(not(windows))]
pub(crate) fn is_local_fixed_drive(_path: &Path) -> bool {
    true
}

fn page_too_large() -> SourceError {
    SourceError::resource_limit(format!(
        "파일 크기가 허용 한도({} MB)를 초과했습니다",
        MAX_PAGE_BYTES / (1024 * 1024)
    ))
}

/// Read a file through a bounded buffer. `fs::read` trusts the length reported
/// before the open and reads until EOF, so a file that grows after the check
/// (TOCTOU) could still allocate more than the page cap.
fn read_file_capped(path: &Path, limit: u64) -> Result<Vec<u8>, SourceError> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(SourceError::new(format!(
            "파일이 아닙니다: {}",
            path.display()
        )));
    }
    if meta.len() > limit {
        return Err(page_too_large());
    }
    let mut bytes = Vec::with_capacity(meta.len().min(limit) as usize);
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(page_too_large());
    }
    Ok(bytes)
}

/// Read a file directly, mapping large local files instead of copying them.
pub fn read_file_view(path: &Path) -> Result<PageBytes, SourceError> {
    // Use the link metadata so a symlink whose target lives on an SMB share is
    // never mapped as if it were a local fixed-drive file.
    let link_meta = fs::symlink_metadata(path)?;
    if link_meta.file_type().is_symlink() {
        // Following a link can change the volume and the size at any point;
        // copy it into a bounded buffer instead of mapping it.
        return Ok(PageBytes::Owned(read_file_capped(path, MAX_PAGE_BYTES)?));
    }
    if !link_meta.file_type().is_file() {
        return Err(SourceError::new(format!(
            "파일이 아닙니다: {}",
            path.display()
        )));
    }
    if link_meta.len() > MAX_PAGE_BYTES {
        return Err(page_too_large());
    }
    let mmap_enabled =
        std::env::var_os("COMICFLOW_NO_MMAP_SOURCE").is_none() && is_local_fixed_drive(path);
    if mmap_enabled && link_meta.len() >= MMAP_THRESHOLD {
        // Resolve junctions/mount points as well; the drive letter in the
        // textual path can still lead to a network volume.
        let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if !is_local_fixed_drive(&resolved) {
            return Ok(PageBytes::Owned(read_file_capped(path, MAX_PAGE_BYTES)?));
        }
        #[cfg(windows)]
        let opened = {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 0x0000_0001;
            fs::OpenOptions::new()
                .read(true)
                // Do not let another process truncate or rewrite the file
                // while the immutable mapping is alive.
                .share_mode(FILE_SHARE_READ)
                .open(path)
        };
        #[cfg(not(windows))]
        let opened = File::open(path);
        // A writer that opened the file without sharing still allows a normal
        // read; only the mapping needs the exclusive share mode.
        let Ok(file) = opened else {
            return Ok(PageBytes::Owned(read_file_capped(path, MAX_PAGE_BYTES)?));
        };
        // Re-check the handle that will actually be mapped. The path metadata
        // above can be stale if the file was replaced or resized.
        let file_meta = file.metadata()?;
        if !file_meta.is_file() {
            return Err(SourceError::new(format!(
                "파일이 아닙니다: {}",
                path.display()
            )));
        }
        if file_meta.len() > MAX_PAGE_BYTES {
            return Err(page_too_large());
        }
        // SAFETY: the mapping is read-only and lives as long as the returned
        // view. The file handle is kept in `PageBytes::Mapped` so Windows keeps
        // the read-only share lock for the mapping's entire lifetime.
        let map = unsafe { Mmap::map(&file)? };
        Ok(PageBytes::Mapped { map, _file: file })
    } else {
        Ok(PageBytes::Owned(read_file_capped(path, MAX_PAGE_BYTES)?))
    }
}

/// Page ordering used when opening a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortMode {
    Name,
    Date,
    Size,
}

impl SortMode {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "date" => Self::Date,
            "size" => Self::Size,
            _ => Self::Name,
        }
    }
}

/// A browsable collection of pages.
///
/// Implementations must be `Send + Sync` because pages are decoded on a worker
/// pool while the UI keeps reading metadata.
pub trait Source: Send + Sync {
    /// Stable identity used by caches. Changes when the source is replaced.
    fn uid(&self) -> &str;

    /// Name shown in the title bar and recent list.
    fn display_name(&self) -> &str;

    /// Number of pages.
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Filesystem path used as the recent-list key, when the source has one.
    fn path(&self) -> Option<&Path> {
        None
    }

    /// Short kind label shared with the Python recent entries.
    fn kind(&self) -> &'static str {
        "folder"
    }

    /// Page label, usually the file name inside the container.
    fn page_name(&self, index: usize) -> Option<&str>;

    /// Filesystem path for sources that map pages to files.
    fn page_path(&self, _index: usize) -> Option<&Path> {
        None
    }

    /// Read the raw encoded bytes for a page.
    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError>;

    /// Encoded bytes for a page. File-backed sources override this to map large
    /// pages instead of copying them into the heap.
    fn read_page_view(&self, index: usize) -> Result<PageBytes, SourceError> {
        self.read_page(index).map(PageBytes::Owned)
    }

    /// Render a page entirely inside the source (used by PDF).
    ///
    /// Returning `Ok(None)` means the page must be read via [`Source::read_page`].
    fn render_page(
        &self,
        _index: usize,
        _max_pixels: u64,
        _max_side: u32,
    ) -> Result<Option<(ImageData, DecodeStats)>, SourceError> {
        Ok(None)
    }
}

/// Open a folder, image, archive or PDF and return the source plus the first
/// index to show.
pub fn open_paths(paths: &[PathBuf]) -> Result<(Box<dyn Source>, usize), SourceError> {
    open_paths_with_sort(paths, SortMode::Name)
}

/// Open paths with the folder ordering selected in settings.
pub fn open_paths_with_sort(
    paths: &[PathBuf],
    sort: SortMode,
) -> Result<(Box<dyn Source>, usize), SourceError> {
    if paths.is_empty() {
        return Err(SourceError::new("열 경로가 없습니다"));
    }
    // Explorer's Ctrl+A drop includes `Thumbs.db`, `desktop.ini`, README and
    // other non-image files. Ignore unknown files instead of aborting the
    // whole selection on the first one.
    let usable: Vec<PathBuf> = paths
        .iter()
        .filter(|path| !path.is_file() || formats::classify(path) != Kind::Unknown)
        .cloned()
        .collect();
    if usable.is_empty() {
        return Err(SourceError::new(
            "선택한 항목에 볼 수 있는 이미지가 없습니다",
        ));
    }
    let paths = usable.as_slice();
    if paths.len() > 1 {
        // A multi-selection of plain images is one flat page list. Archives,
        // PDFs and folders cannot be represented by ListSource, so concatenate
        // their pages instead of returning "선택한 파일에 이미지가 없습니다".
        if paths
            .iter()
            .all(|path| path.is_file() && formats::is_image_name(path))
        {
            return Ok((Box::new(ListSource::new(paths)?), 0));
        }
        let mut parts = Vec::with_capacity(paths.len());
        for path in paths {
            parts.push(open_single(path, sort, true)?.0);
        }
        if parts.len() == 1 {
            return Ok((parts.pop().expect("one source"), 0));
        }
        return Ok((Box::new(MultiSource::new(parts)), 0));
    }

    open_single(&paths[0], sort, false)
}

fn open_single(
    path: &Path,
    sort: SortMode,
    image_as_page: bool,
) -> Result<(Box<dyn Source>, usize), SourceError> {
    if path.is_dir() {
        return Ok((Box::new(FolderSource::open_with_sort(path, sort)?), 0));
    }
    if !path.is_file() {
        return Err(SourceError::new(format!(
            "경로를 찾을 수 없습니다: {}",
            path.display()
        )));
    }

    match formats::classify(path) {
        Kind::Zip => Ok((Box::new(ZipSource::open(path)?), 0)),
        Kind::Rar | Kind::SevenZip => Ok((Box::new(ExternalArchiveSource::open(path)?), 0)),
        #[cfg(feature = "pdf")]
        Kind::Pdf => Ok((Box::new(PdfSource::open(path)?), 0)),
        #[cfg(not(feature = "pdf"))]
        Kind::Pdf => Err(SourceError::new("이 빌드에서는 PDF를 지원하지 않습니다")),
        Kind::Image | Kind::Hdr | Kind::Raw => {
            if image_as_page {
                // A single image in a multi-selection contributes exactly that
                // image, not its whole folder.
                Ok((Box::new(ListSource::new(&[path.to_path_buf()])?), 0))
            } else {
                let (source, index) = FolderSource::from_file_with_sort(path, sort)?;
                Ok((Box::new(source), index))
            }
        }
        _ => Err(SourceError::new(format!(
            "지원하지 않는 경로입니다: {}",
            path.display()
        ))),
    }
}

/// Concatenate several independent sources (folders, archives, PDFs) into one
/// page list. This is what a multi-file Explorer drop needs; the old code sent
/// every multi-path selection to ListSource, which only accepts image files.
struct MultiSource {
    uid: String,
    display: String,
    parts: Vec<(Box<dyn Source>, usize)>,
    len: usize,
}

impl MultiSource {
    fn new(parts: Vec<Box<dyn Source>>) -> Self {
        let mut offset = 0usize;
        let mapped: Vec<(Box<dyn Source>, usize)> = parts
            .into_iter()
            .map(|source| {
                let start = offset;
                offset = offset.saturating_add(source.len());
                (source, start)
            })
            .collect();
        let display = format!("여러 항목 {}개", mapped.len());
        let uid = format!(
            "multi:{}:{}",
            mapped.len(),
            mapped
                .first()
                .map(|(source, _)| source.uid())
                .unwrap_or_default()
        );
        Self {
            uid,
            display,
            parts: mapped,
            len: offset,
        }
    }

    fn locate(&self, index: usize) -> Option<(&dyn Source, usize)> {
        if index >= self.len {
            return None;
        }
        self.parts
            .iter()
            .rev()
            .find(|(_, start)| index >= *start)
            .map(|(source, start)| (source.as_ref(), index - start))
    }
}

impl Source for MultiSource {
    fn uid(&self) -> &str {
        &self.uid
    }

    fn display_name(&self) -> &str {
        &self.display
    }

    fn path(&self) -> Option<&Path> {
        // A multi-source has several distinct paths. Returning the first one
        // made the recent list and bookmark/last-page keys collide across all
        // dropped folders and overwrite each other's progress.
        None
    }

    fn kind(&self) -> &'static str {
        "multi"
    }

    fn len(&self) -> usize {
        self.len
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        let (source, local) = self.locate(index)?;
        source.page_name(local)
    }

    fn page_path(&self, index: usize) -> Option<&Path> {
        let (source, local) = self.locate(index)?;
        source.page_path(local)
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
        let (source, local) = self
            .locate(index)
            .ok_or_else(|| SourceError::new("페이지 범위를 벗어났습니다"))?;
        source.read_page(local)
    }

    fn read_page_view(&self, index: usize) -> Result<PageBytes, SourceError> {
        let (source, local) = self
            .locate(index)
            .ok_or_else(|| SourceError::new("페이지 범위를 벗어났습니다"))?;
        source.read_page_view(local)
    }

    fn render_page(
        &self,
        index: usize,
        max_pixels: u64,
        max_side: u32,
    ) -> Result<Option<(ImageData, DecodeStats)>, SourceError> {
        let (source, local) = self
            .locate(index)
            .ok_or_else(|| SourceError::new("페이지 범위를 벗어났습니다"))?;
        source.render_page(local, max_pixels, max_side)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "comicflow-view-{label}-{}-{:?}.bin",
            std::process::id(),
            std::thread::current().id()
        ))
    }

    #[test]
    fn maps_large_files_and_reads_small_ones() {
        let small = temp_path("small");
        fs::write(&small, vec![7u8; 1024]).unwrap();
        let view = read_file_view(&small).unwrap();
        assert!(!view.is_mapped());
        assert_eq!(view.as_slice(), &vec![7u8; 1024][..]);
        drop(view);
        let _ = fs::remove_file(&small);

        let large = temp_path("large");
        fs::write(&large, vec![9u8; (MMAP_THRESHOLD + 1024) as usize]).unwrap();
        let view = read_file_view(&large).unwrap();
        assert!(view.is_mapped());
        assert_eq!(view.len() as u64, MMAP_THRESHOLD + 1024);
        assert_eq!(view.as_slice()[0], 9);
        drop(view);
        let _ = fs::remove_file(&large);
    }

    #[test]
    fn multiple_folders_are_concatenated() {
        let root = std::env::temp_dir().join(format!(
            "comicflow-multi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let a = root.join("a");
        let b = root.join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(
            a.join("01.png"),
            include_bytes!("../../tests/assets/tiny.png"),
        )
        .unwrap();
        std::fs::write(
            b.join("01.png"),
            include_bytes!("../../tests/assets/tiny.png"),
        )
        .unwrap();

        let (source, start) = open_paths_with_sort(&[a, b], SortMode::Name).unwrap();
        assert_eq!(start, 0);
        assert_eq!(source.len(), 2);
        assert!(source.path().is_none());
        assert_eq!(source.page_name(0), Some("01.png"));
        assert_eq!(source.page_name(1), Some("01.png"));
        assert_eq!(source.page_name(2), None);
        assert!(source.read_page(2).is_err());
        assert!(!source.read_page(1).unwrap().is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn multi_selection_ignores_non_image_files() {
        let root = std::env::temp_dir().join(format!(
            "comicflow-drop-mixed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("page10.png");
        let b = root.join("page2.png");
        let junk = root.join("Thumbs.db");
        std::fs::write(&a, include_bytes!("../../tests/assets/tiny.png")).unwrap();
        std::fs::write(&b, include_bytes!("../../tests/assets/tiny.png")).unwrap();
        std::fs::write(&junk, b"junk").unwrap();

        let (source, _) = open_paths_with_sort(&[a, junk, b], SortMode::Name).unwrap();
        assert_eq!(source.len(), 2);
        assert_eq!(source.page_name(0), Some("page2.png"));
        assert_eq!(source.page_name(1), Some("page10.png"));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn multi_image_selection_has_no_recent_path() {
        let root = std::env::temp_dir().join(format!(
            "comicflow-list-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("a.png");
        let b = root.join("b.png");
        std::fs::write(&a, include_bytes!("../../tests/assets/tiny.png")).unwrap();
        std::fs::write(&b, include_bytes!("../../tests/assets/tiny.png")).unwrap();

        let single = ListSource::new(std::slice::from_ref(&a)).unwrap();
        assert_eq!(single.path(), Some(a.as_path()));

        let multiple = ListSource::new(&[a, b]).unwrap();
        assert!(multiple.path().is_none());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn mapped_range_exposes_only_the_requested_slice() {
        let path = temp_path("range");
        fs::write(&path, b"0123456789").unwrap();
        let file = fs::File::open(&path).unwrap();
        // SAFETY: read-only test mapping of a file that is not modified.
        let map = unsafe { Mmap::map(&file).unwrap() };
        let view = PageBytes::MappedRange {
            map,
            start: 2,
            len: 4,
            _file: file,
        };
        assert_eq!(view.as_slice(), b"2345");
        assert_eq!(view.len(), 4);
        assert!(!view.is_empty());
        assert!(view.is_mapped());
        drop(view);
        let _ = fs::remove_file(&path);
    }

    #[cfg(windows)]
    #[test]
    fn verbatim_local_paths_are_not_treated_as_unc() {
        let c_fixed = is_local_fixed_drive(Path::new(r"C:\"));
        assert_eq!(
            is_local_fixed_drive(Path::new(r"\\?\C:\comic\page.jpg")),
            c_fixed
        );
        assert!(!is_local_fixed_drive(Path::new(
            r"\\?\UNC\server\share\page.jpg"
        )));
        assert!(!is_local_fixed_drive(Path::new(r"\\server\share\page.jpg")));
    }

    #[cfg(windows)]
    #[test]
    fn mapped_view_keeps_writers_blocked() {
        let path = temp_path("share-lock");
        fs::write(&path, vec![5u8; (MMAP_THRESHOLD + 1024) as usize]).unwrap();
        let view = read_file_view(&path).unwrap();
        assert!(view.is_mapped());
        // The mapping must hold FILE_SHARE_READ for its whole lifetime.
        let writer = fs::OpenOptions::new().write(true).open(&path);
        assert!(
            writer.is_err(),
            "a writer opened the file while the mapping was alive"
        );
        drop(view);
        let _ = fs::remove_file(&path);
    }

    #[cfg(windows)]
    #[test]
    fn symlinked_large_files_are_not_mapped() {
        let target = temp_path("symlink-target");
        let _ = fs::remove_file(&target);
        fs::write(&target, vec![3u8; (MMAP_THRESHOLD + 1024) as usize]).unwrap();
        let link = temp_path("symlink-link");
        let _ = fs::remove_file(&link);
        // Creating a symlink needs Developer Mode or elevation. Skip the
        // assertion when the environment forbids it.
        if std::os::windows::fs::symlink_file(&target, &link).is_err() {
            let _ = fs::remove_file(&target);
            return;
        }
        let view = read_file_view(&link).unwrap();
        assert!(
            !view.is_mapped(),
            "a symlink may resolve to a network target and must stay buffered"
        );
        assert_eq!(view.len() as u64, MMAP_THRESHOLD + 1024);
        drop(view);
        let _ = fs::remove_file(&link);
        let _ = fs::remove_file(&target);
    }

    /// Manual SMB/UNC probe. Run with an ignored test so `cargo test` does not
    /// require a network share:
    ///
    /// ```text
    /// COMICFLOW_MMAP_PROBE=\\nas\share\big.jpg
    /// COMICFLOW_MMAP_EXPECT=0   # 0 = must be heap-buffered, 1 = may be mapped
    /// cargo test -p comicflow-core manual_mmap_probe -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "manual probe; set COMICFLOW_MMAP_PROBE"]
    fn manual_mmap_probe() {
        let Some(path) = std::env::var_os("COMICFLOW_MMAP_PROBE") else {
            eprintln!("COMICFLOW_MMAP_PROBE를 설정하세요");
            return;
        };
        let path = PathBuf::from(path);
        let view = read_file_view(&path).expect("probe 파일을 읽지 못했습니다");
        println!(
            "mmap-probe path={} size={} mapped={}",
            path.display(),
            view.len(),
            view.is_mapped()
        );
        if let Ok(expected) = std::env::var("COMICFLOW_MMAP_EXPECT") {
            let expected = expected == "1";
            assert_eq!(
                view.is_mapped(),
                expected,
                "mapped={} expected={expected} path={}",
                view.is_mapped(),
                path.display()
            );
        }
        // A probe file must be large enough to exercise the mmap threshold.
        assert!(
            view.len() as u64 >= MMAP_THRESHOLD,
            "probe 파일은 {} MiB 이상이어야 합니다",
            MMAP_THRESHOLD / (1024 * 1024)
        );
    }
}
