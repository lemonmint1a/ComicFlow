//! Sibling folder navigation for the `[` / `]` shortcuts.
//!
//! Mirrors the Python build: natural name order, visible directories only,
//! and empty folders are skipped so navigation never lands on a blank source.
//!
//! On a network drive one parent listing can take hundreds of milliseconds, and
//! `[`/`]` would pay that cost on every key press. The parent listing and the
//! per-folder "has images" probe are therefore cached briefly, and
//! [`prewarm_parent`] fills the cache in the background as soon as a folder is
//! opened.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::formats;

/// Directory listings change rarely while the user browses; a short TTL keeps
/// the navigation responsive without hiding newly created folders for long.
const LISTING_TTL: Duration = Duration::from_secs(20);
const LISTING_CACHE_MAX: usize = 16;
const IMAGE_CACHE_TTL: Duration = Duration::from_secs(20);
const IMAGE_CACHE_MAX: usize = 2048;

struct CachedListing {
    at: Instant,
    folders: Arc<Vec<PathBuf>>,
}

fn listing_cache() -> &'static Mutex<HashMap<PathBuf, CachedListing>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedListing>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn image_cache() -> &'static Mutex<HashMap<PathBuf, (Instant, bool)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Instant, bool)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Previous/next sibling folder of `path`, or `None` at the edge.
pub fn sibling_folder(path: impl AsRef<Path>, step: isize) -> Option<PathBuf> {
    if step == 0 {
        return None;
    }
    let path = path.as_ref();
    let current = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    let parent = current.parent()?;
    if parent.as_os_str().is_empty() || same_name(parent, &current) {
        return None;
    }

    let folders = parent_folders(parent)?;
    let index = folders
        .iter()
        .position(|candidate| same_name(candidate, &current))?;
    let direction = if step > 0 { 1 } else { -1 };
    // `step` is the number of non-empty sibling folders to advance. The app
    // currently queues ±1 at a time, but callers may pass ±2 (spread/folder
    // jump) and the magnitude must not be ignored.
    let mut remaining = step.unsigned_abs();
    let mut position = index as isize + direction;
    while position >= 0 && (position as usize) < folders.len() {
        let candidate = &folders[position as usize];
        if folder_has_images(candidate) {
            remaining -= 1;
            if remaining == 0 {
                return Some(candidate.clone());
            }
        }
        position += direction;
    }
    None
}

/// Enumerate and sort the visible child folders of `parent`. The result is
/// shared with the caller and kept in a small TTL cache.
fn parent_folders(parent: &Path) -> Option<Arc<Vec<PathBuf>>> {
    if let Ok(cache) = listing_cache().lock()
        && let Some(entry) = cache.get(parent)
        && entry.at.elapsed() < LISTING_TTL
    {
        return Some(Arc::clone(&entry.folders));
    }

    let mut folders: Vec<PathBuf> = std::fs::read_dir(parent)
        .ok()?
        .flatten()
        // Directory entries already carry their file type on Windows; only a
        // symlink (or an SMB provider that omits attributes) needs the extra
        // `metadata()` round-trip.
        .filter(|entry| match entry.file_type() {
            Ok(file_type) if file_type.is_dir() => true,
            Ok(file_type) if file_type.is_symlink() => {
                entry.metadata().map(|meta| meta.is_dir()).unwrap_or(false)
            }
            Ok(_) => false,
            // SMB/DFS providers can omit directory-entry attributes.
            Err(_) => entry.metadata().map(|meta| meta.is_dir()).unwrap_or(false),
        })
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
        .collect();
    if folders.is_empty() {
        return None;
    }
    formats::natural_sorted(&mut folders);
    let folders = Arc::new(folders);

    if let Ok(mut cache) = listing_cache().lock() {
        if cache.len() >= LISTING_CACHE_MAX {
            cache.retain(|_, entry| entry.at.elapsed() < LISTING_TTL);
            if cache.len() >= LISTING_CACHE_MAX {
                cache.clear();
            }
        }
        cache.insert(
            parent.to_path_buf(),
            CachedListing {
                at: Instant::now(),
                folders: Arc::clone(&folders),
            },
        );
    }
    Some(folders)
}

/// Warm the sibling cache while the user is reading, so the first `[`/`]`
/// press does not pay for the parent directory enumeration.
pub fn prewarm_parent(path: &Path) {
    let Some(parent) = path.parent().map(Path::to_path_buf) else {
        return;
    };
    if parent.as_os_str().is_empty() {
        return;
    }
    // Opening the same folder repeatedly must not spawn one background
    // thread per open. Keep a timestamp rather than a permanent set so a
    // folder revisited after the listing TTL is refreshed, and cap the map
    // so browsing hundreds of folders cannot grow it without bound.
    const PREWARM_CACHE_MAX: usize = 64;
    static PREWARMED: OnceLock<Mutex<HashMap<PathBuf, Instant>>> = OnceLock::new();
    let prewarmed = PREWARMED.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(mut warmed) = prewarmed.lock() else {
        return;
    };
    if warmed
        .get(&parent)
        .is_some_and(|at| at.elapsed() < LISTING_TTL)
    {
        return;
    }
    if warmed.len() >= PREWARM_CACHE_MAX {
        warmed.retain(|_, at| at.elapsed() < LISTING_TTL);
        if warmed.len() >= PREWARM_CACHE_MAX {
            warmed.clear();
        }
    }
    warmed.insert(parent.clone(), Instant::now());
    drop(warmed);
    let _ = std::thread::Builder::new()
        .name("comicflow-sibling-warm".to_owned())
        .spawn(move || {
            let _ = parent_folders(&parent);
        });
}

/// True when a folder contains at least one supported image.
pub fn folder_has_images(path: &Path) -> bool {
    if let Ok(cache) = image_cache().lock()
        && let Some((at, value)) = cache.get(path)
        && at.elapsed() < IMAGE_CACHE_TTL
    {
        return *value;
    }
    let value = scan_for_images(path);
    if let Ok(mut cache) = image_cache().lock() {
        if cache.len() >= IMAGE_CACHE_MAX {
            cache.retain(|_, (at, _)| at.elapsed() < IMAGE_CACHE_TTL);
            if cache.len() >= IMAGE_CACHE_MAX {
                cache.clear();
            }
        }
        cache.insert(path.to_path_buf(), (Instant::now(), value));
    }
    value
}

fn scan_for_images(path: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(path) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let is_file = match entry.file_type() {
            Ok(file_type) if file_type.is_file() => true,
            Ok(file_type) if file_type.is_symlink() => {
                entry.metadata().map(|meta| meta.is_file()).unwrap_or(false)
            }
            Ok(_) => false,
            // SMB/DFS providers can omit directory-entry attributes; fall
            // back to a stat instead of hiding a folder that has images.
            Err(_) => entry.metadata().map(|meta| meta.is_file()).unwrap_or(false),
        };
        if is_file && formats::is_image_name(entry.path()) {
            return true;
        }
    }
    false
}

fn same_name(a: &Path, b: &Path) -> bool {
    a.file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        == b.file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "comicflow-siblings-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn walks_natural_order_and_skips_empty_or_hidden() {
        let root = temp_dir("walk");
        for name in ["vol2", "vol10", "vol1", ".hidden", "empty"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        fs::write(root.join("vol1/01.jpg"), b"x").unwrap();
        fs::write(root.join("vol2/01.jpg"), b"x").unwrap();
        fs::write(root.join("vol10/01.jpg"), b"x").unwrap();

        let next = sibling_folder(root.join("vol1"), 1).unwrap();
        assert_eq!(next.file_name().unwrap(), "vol2");
        let next = sibling_folder(root.join("vol2"), 1).unwrap();
        assert_eq!(next.file_name().unwrap(), "vol10");
        assert!(sibling_folder(root.join("vol10"), 1).is_none());
        assert!(sibling_folder(root.join("vol1"), -1).is_none());

        let previous = sibling_folder(root.join("vol10"), -1).unwrap();
        assert_eq!(previous.file_name().unwrap(), "vol2");

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn step_magnitude_skips_multiple_siblings() {
        let root = temp_dir("step");
        for name in ["a", "b", "c", "d"] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join("01.jpg"), b"x").unwrap();
        }
        let target = sibling_folder(root.join("a"), 2).expect("second sibling");
        assert_eq!(target.file_name().unwrap(), "c");
        assert!(sibling_folder(root.join("c"), 2).is_none());
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn accepts_a_file_path_inside_the_folder() {
        let root = temp_dir("file");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("a/01.jpg"), b"x").unwrap();
        fs::write(root.join("b/01.jpg"), b"x").unwrap();

        let next = sibling_folder(root.join("a/01.jpg"), 1).unwrap();
        assert_eq!(next.file_name().unwrap(), "b");

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn cached_listing_keeps_working_after_the_directory_is_removed() {
        let root = temp_dir("cached");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("a/01.jpg"), b"x").unwrap();
        fs::write(root.join("b/01.jpg"), b"x").unwrap();

        // First call fills the listing and per-folder probes.
        assert!(sibling_folder(root.join("a"), 1).is_some());
        // Even if the shard is already gone the cached walk still resolves.
        fs::remove_dir_all(root.join("b")).ok();
        assert_eq!(
            sibling_folder(root.join("a"), 1)
                .expect("cached sibling")
                .file_name()
                .unwrap(),
            "b"
        );

        fs::remove_dir_all(root).ok();
    }
}
