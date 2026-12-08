//! Decoded-page LRU cache with an optional delete-on-close mmap spill tier.

use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use comicflow_core::decode::{DecodeStats, ImageData, ImageInfo, PixelData, Size};
use memmap2::{MmapMut, MmapOptions};

use super::DecodedPage;

/// Budget for decoded pages. Rust v3 treats `cache_mb` as the actual budget in
/// MiB, clamped to 64..1024 MB and capped at a quarter of currently available
/// physical memory. `available` is injected so the policy is testable.
pub fn page_cache_bytes(cache_mb: i64, available: Option<usize>) -> usize {
    const MIN: usize = 64 * 1024 * 1024;
    const MAX: usize = 1024 * 1024 * 1024;
    let requested = (cache_mb.max(32) as usize)
        .saturating_mul(1024 * 1024)
        .clamp(MIN, MAX);
    let ceiling = available.map(|bytes| (bytes / 4).max(MIN)).unwrap_or(MAX);
    requested.min(ceiling)
}

/// A safety cap so a folder of tiny pages cannot grow the index without bound.
/// The real limit is the byte budget. 512 entries lets the 512 MB ceiling be
/// reached even for fit-sized pages (~1.5 MB), while tiny pages stay cheap.
const PAGE_CACHE_MAX_ENTRIES: usize = 512;

/// Hit/miss/eviction counters for diagnostics (`--perf-log`, status output).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub spills: u64,
    pub restores: u64,
    /// Temporary-file creation failures (disk full, bad `COMICFLOW_SPILL_DIR`).
    pub spill_errors: u64,
}

const SPILL_MAGIC: &[u8; 4] = b"CFMM";
const SPILL_HEADER: usize = 32;
static SPILL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PixelKind {
    Rgb8 = 1,
    Rgba8 = 2,
    Rgb16 = 3,
    Rgba16 = 4,
    RgbF32 = 5,
    RgbaF32 = 6,
}

impl PixelKind {
    fn of(pixels: &PixelData) -> Self {
        match pixels {
            PixelData::Rgb8(_) => Self::Rgb8,
            PixelData::Rgba8(_) => Self::Rgba8,
            PixelData::Rgb16(_) => Self::Rgb16,
            PixelData::Rgba16(_) => Self::Rgba16,
            PixelData::RgbF32(_) => Self::RgbF32,
            PixelData::RgbaF32(_) => Self::RgbaF32,
        }
    }

    fn from_u32(value: u32) -> Option<Self> {
        match value {
            1 => Some(Self::Rgb8),
            2 => Some(Self::Rgba8),
            3 => Some(Self::Rgb16),
            4 => Some(Self::Rgba16),
            5 => Some(Self::RgbF32),
            6 => Some(Self::RgbaF32),
            _ => None,
        }
    }
}

/// A decoded page moved out of the process heap into a delete-on-close
/// temporary file mapping. Only the pixel bytes go to disk; metadata stays in
/// RAM so restoring does not need a serialization format for strings.
struct SpillEntry {
    map: MmapMut,
    kind: PixelKind,
    width: u32,
    height: u32,
    len: usize,
    format: String,
    is_preview: bool,
    full_size: Size,
    is_raw: bool,
    may_animate: bool,
    info: ImageInfo,
    stats: DecodeStats,
}

impl SpillEntry {
    fn create(page: &DecodedPage, spill_dir: Option<&Path>) -> io::Result<Self> {
        let kind = PixelKind::of(&page.image.pixels);
        let len = page.image.pixels.bytes();
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty page"));
        }
        let total = SPILL_HEADER + len;
        let (file, _path) = create_temp_file(total, spill_dir)?;
        let mut map = unsafe { MmapOptions::new().len(total).map_mut(&file) }?;
        drop(file);
        #[cfg(not(windows))]
        let _ = std::fs::remove_file(&_path);

        let header = &mut map[..SPILL_HEADER];
        header[..4].copy_from_slice(SPILL_MAGIC);
        header[4..8].copy_from_slice(&1u32.to_le_bytes());
        header[8..12].copy_from_slice(&(kind as u32).to_le_bytes());
        header[12..16].copy_from_slice(&page.image.size.w.to_le_bytes());
        header[16..20].copy_from_slice(&page.image.size.h.to_le_bytes());
        header[20..24].copy_from_slice(&u32::from(page.image.may_animate).to_le_bytes());
        header[24..32].copy_from_slice(&(len as u64).to_le_bytes());
        write_pixels(&mut map[SPILL_HEADER..], &page.image.pixels);

        Ok(Self {
            map,
            kind,
            width: page.image.size.w,
            height: page.image.size.h,
            len,
            format: page.image.format.clone(),
            is_preview: page.image.is_preview,
            full_size: page.image.full_size,
            is_raw: page.image.is_raw,
            may_animate: page.image.may_animate,
            info: page.image.info.clone(),
            stats: page.stats,
        })
    }

    fn restore(&self) -> Option<DecodedPage> {
        let header = self.map.get(..SPILL_HEADER)?;
        if &header[..4] != SPILL_MAGIC {
            return None;
        }
        let version = u32::from_le_bytes(header[4..8].try_into().ok()?);
        if version != 1 {
            return None;
        }
        let kind = PixelKind::from_u32(u32::from_le_bytes(header[8..12].try_into().ok()?))?;
        let len = u64::from_le_bytes(header[24..32].try_into().ok()?) as usize;
        if kind != self.kind || len != self.len {
            return None;
        }
        let bytes = self.map.get(SPILL_HEADER..SPILL_HEADER + len)?;
        let pixels = read_pixels(kind, bytes);
        Some(DecodedPage {
            image: ImageData {
                size: Size::new(self.width, self.height),
                pixels,
                format: self.format.clone(),
                is_preview: self.is_preview,
                orientation_applied: false,
                full_size: self.full_size,
                is_raw: self.is_raw,
                may_animate: self.may_animate,
                info: self.info.clone(),
            },
            stats: self.stats,
        })
    }
}

fn write_pixels(dst: &mut [u8], pixels: &PixelData) {
    match pixels {
        PixelData::Rgb8(data) | PixelData::Rgba8(data) => dst.copy_from_slice(data),
        PixelData::Rgb16(data) | PixelData::Rgba16(data) => {
            for (chunk, value) in dst.as_chunks_mut::<2>().0.iter_mut().zip(data) {
                chunk.copy_from_slice(&value.to_le_bytes());
            }
        }
        PixelData::RgbF32(data) | PixelData::RgbaF32(data) => {
            for (chunk, value) in dst.as_chunks_mut::<4>().0.iter_mut().zip(data) {
                chunk.copy_from_slice(&value.to_le_bytes());
            }
        }
    }
}

fn read_pixels(kind: PixelKind, bytes: &[u8]) -> PixelData {
    match kind {
        PixelKind::Rgb8 => PixelData::Rgb8(bytes.to_vec()),
        PixelKind::Rgba8 => PixelData::Rgba8(bytes.to_vec()),
        PixelKind::Rgb16 => PixelData::Rgb16(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|chunk| u16::from_le_bytes(*chunk))
                .collect(),
        ),
        PixelKind::Rgba16 => PixelData::Rgba16(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|chunk| u16::from_le_bytes(*chunk))
                .collect(),
        ),
        PixelKind::RgbF32 => PixelData::RgbF32(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|chunk| f32::from_le_bytes(*chunk))
                .collect(),
        ),
        PixelKind::RgbaF32 => PixelData::RgbaF32(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|chunk| f32::from_le_bytes(*chunk))
                .collect(),
        ),
    }
}

fn create_temp_file(len: usize, spill_dir: Option<&Path>) -> io::Result<(std::fs::File, PathBuf)> {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};

    let base = spill_dir
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("COMICFLOW_SPILL_DIR").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);

    // The name must not be predictable: another same-user process could
    // pre-create it and make every spill fail (disabling the cache tier), or
    // read the decoded page while it is mapped.
    for _ in 0..8 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(SPILL_SEQUENCE.fetch_add(1, Ordering::Relaxed));
        let token = hasher.finish();
        let path = base.join(format!(
            "comicflow-cache-{}-{token:016x}.mmap",
            std::process::id(),
        ));
        #[cfg(windows)]
        let opened = {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                // The mmap safety contract requires the file not to be
                // modified while mapped. Deny every other handle.
                .share_mode(0)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
                .open(&path)
        };
        #[cfg(not(windows))]
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path);

        match opened {
            Ok(file) => {
                file.set_len(len as u64)?;
                return Ok((file, path));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "스필 임시 파일을 생성하지 못했습니다",
    ))
}

enum CacheEntry {
    Memory(DecodedPage),
    Spilled(SpillEntry),
}

/// Byte-budget LRU cache for decoded CPU pages.
///
/// With `max_ram_bytes` set, the least recently used pages are moved to
/// delete-on-close temporary-file mappings once the in-RAM tier is full. This
/// keeps `cache_mb` large without growing private commit by the same amount.
pub struct PageCache {
    entries: HashMap<usize, CacheEntry>,
    order: VecDeque<usize>,
    bytes: usize,
    ram_bytes: usize,
    max_bytes: usize,
    max_ram_bytes: usize,
    max_entries: usize,
    stats: CacheStats,
    /// Where delete-on-close spill files are created (`None` = temp dir).
    spill_dir: Option<PathBuf>,
    /// A failed spill (disk full, bad path) disables the tier until the cache
    /// is recreated, so every insert does not retry the same failing I/O.
    spill_disabled: bool,
}

impl PageCache {
    /// Plain in-memory cache (tests and embedders). The app uses
    /// [`PageCache::new_with_spill`] so it can opt into the mmap tier.
    #[allow(dead_code)]
    pub fn new(max_bytes: usize) -> Self {
        Self::new_with_spill(max_bytes, None)
    }

    pub fn new_with_spill(max_bytes: usize, max_ram_bytes: Option<usize>) -> Self {
        Self::new_with_spill_in(max_bytes, max_ram_bytes, None)
    }

    /// Like [`PageCache::new_with_spill`] but writes spill files to `spill_dir`
    /// instead of the process temp directory (tests/diagnostics).
    pub fn new_with_spill_in(
        max_bytes: usize,
        max_ram_bytes: Option<usize>,
        spill_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            ram_bytes: 0,
            max_bytes,
            max_ram_bytes: max_ram_bytes.unwrap_or(usize::MAX),
            max_entries: PAGE_CACHE_MAX_ENTRIES,
            stats: CacheStats::default(),
            spill_dir,
            spill_disabled: false,
        }
    }

    pub fn contains(&self, index: usize) -> bool {
        self.entries.contains_key(&index)
    }

    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    pub fn take(&mut self, index: usize) -> Option<DecodedPage> {
        let Some(entry) = self.entries.remove(&index) else {
            self.stats.misses = self.stats.misses.saturating_add(1);
            return None;
        };
        self.order.retain(|item| *item != index);
        match entry {
            CacheEntry::Memory(page) => {
                let nbytes = page.image.nbytes();
                self.bytes = self.bytes.saturating_sub(nbytes);
                self.ram_bytes = self.ram_bytes.saturating_sub(nbytes);
                self.stats.hits = self.stats.hits.saturating_add(1);
                Some(page)
            }
            CacheEntry::Spilled(spilled) => {
                self.bytes = self.bytes.saturating_sub(spilled.len);
                match spilled.restore() {
                    Some(page) => {
                        self.stats.hits = self.stats.hits.saturating_add(1);
                        self.stats.restores = self.stats.restores.saturating_add(1);
                        Some(page)
                    }
                    None => {
                        self.stats.misses = self.stats.misses.saturating_add(1);
                        None
                    }
                }
            }
        }
    }

    /// Insert a decoded page. Entries in `protect` (the current page and its
    /// prefetch window) are never evicted, so prefetched neighbours survive a
    /// full cache. Byte budget is authoritative; `max_entries` is only a guard.
    pub fn insert(&mut self, index: usize, page: DecodedPage, protect: &[usize]) {
        let nbytes = page.image.nbytes();
        if let Some(previous) = self.entries.insert(index, CacheEntry::Memory(page)) {
            match previous {
                CacheEntry::Memory(previous) => {
                    let previous_bytes = previous.image.nbytes();
                    self.bytes = self.bytes.saturating_sub(previous_bytes);
                    self.ram_bytes = self.ram_bytes.saturating_sub(previous_bytes);
                }
                CacheEntry::Spilled(previous) => {
                    self.bytes = self.bytes.saturating_sub(previous.len);
                }
            }
            self.order.retain(|item| *item != index);
        }
        self.bytes = self.bytes.saturating_add(nbytes);
        self.ram_bytes = self.ram_bytes.saturating_add(nbytes);
        self.order.push_back(index);

        // Evict first: a page removed for the total budget never needs a spill.
        self.evict_over_budget(protect);
        self.spill_over_ram(protect);
    }

    fn spill_over_ram(&mut self, protect: &[usize]) {
        let mut attempts = self.entries.len();
        while self.ram_bytes > self.max_ram_bytes && attempts > 0 {
            attempts -= 1;
            if !self.spill_one(protect) {
                break;
            }
        }
    }

    fn spill_one(&mut self, protect: &[usize]) -> bool {
        if self.spill_disabled {
            return false;
        }
        let candidate = self.order.iter().copied().find(|index| {
            !protect.contains(index)
                && matches!(self.entries.get(index), Some(CacheEntry::Memory(_)))
        });
        let Some(index) = candidate else {
            return false;
        };
        let Some(entry) = self.entries.remove(&index) else {
            return false;
        };
        let CacheEntry::Memory(page) = entry else {
            return false;
        };
        let nbytes = page.image.nbytes();
        match SpillEntry::create(&page, self.spill_dir.as_deref()) {
            Ok(spilled) => {
                self.entries.insert(index, CacheEntry::Spilled(spilled));
                self.ram_bytes = self.ram_bytes.saturating_sub(nbytes);
                self.stats.spills = self.stats.spills.saturating_add(1);
                true
            }
            Err(_) => {
                // Keep the page in RAM and stop trying: a full or invalid
                // spill volume would otherwise add failed I/O on every insert.
                self.entries.insert(index, CacheEntry::Memory(page));
                self.stats.spill_errors = self.stats.spill_errors.saturating_add(1);
                self.spill_disabled = true;
                false
            }
        }
    }

    fn evict_over_budget(&mut self, protect: &[usize]) {
        let mut attempts = self.order.len();
        while (self.bytes > self.max_bytes || self.entries.len() > self.max_entries) && attempts > 0
        {
            attempts -= 1;
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if protect.contains(&oldest) {
                self.order.push_back(oldest);
                continue;
            }
            let Some(entry) = self.entries.remove(&oldest) else {
                continue;
            };
            match entry {
                CacheEntry::Memory(page) => {
                    let nbytes = page.image.nbytes();
                    self.bytes = self.bytes.saturating_sub(nbytes);
                    self.ram_bytes = self.ram_bytes.saturating_sub(nbytes);
                }
                CacheEntry::Spilled(spilled) => {
                    self.bytes = self.bytes.saturating_sub(spilled.len);
                }
            }
            self.stats.evictions = self.stats.evictions.saturating_add(1);
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn ram_bytes(&self) -> usize {
        self.ram_bytes
    }
}

/// Small LRU for thumbnail textures. Texture memory is not part of the CPU
/// page cache, so this has its own count/byte budget.
pub struct ThumbnailCache {
    entries: HashMap<usize, eframe::egui::TextureHandle>,
    order: VecDeque<usize>,
    max_entries: usize,
}

impl ThumbnailCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            max_entries: max_entries.max(1),
        }
    }

    pub fn get(&self, index: usize) -> Option<&eframe::egui::TextureHandle> {
        self.entries.get(&index)
    }

    pub fn contains(&self, index: usize) -> bool {
        self.entries.contains_key(&index)
    }

    pub fn insert(&mut self, index: usize, texture: eframe::egui::TextureHandle) {
        if self.entries.insert(index, texture).is_some() {
            self.order.retain(|item| *item != index);
        }
        self.order.push_back(index);
        while self.entries.len() > self.max_entries {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }
}
