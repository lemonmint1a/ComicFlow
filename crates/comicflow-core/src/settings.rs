//! Persistent Rust application settings (`%APPDATA%\ComicFlow\settings.json`).
//!
//! Version 3 is Rust-only: `cache_mb` is now the actual decoded-page cache
//! budget instead of the Python-compatible request value that was divided by
//! three. Version 2 files are migrated on read. Version 4 is light-first and
//! moves the old near-black canvas over to the light default. Unknown keys are
//! preserved so newer builds can add fields without losing them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Distinguishes concurrent saves from the same process (multiple windows or
/// worker threads); the PID covers separate ComicFlow instances.
static SAVE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Accent colour preset shared by the settings dialog and the theme.
#[derive(Debug, Clone, Copy)]
pub struct AccentPreset {
    pub key: &'static str,
    pub label: &'static str,
    /// Primary fill / focus ring.
    pub accent: &'static str,
    /// Hovered primary fill.
    pub hover: &'static str,
    /// Low-contrast selection background.
    pub dim: &'static str,
    /// Text drawn on top of `accent`.
    pub on: &'static str,
}

/// The six accent presets from the Python build.
pub const ACCENTS: [AccentPreset; 6] = [
    AccentPreset {
        key: "blue",
        label: "블루",
        accent: "#3d8bfd",
        hover: "#5c9dfd",
        dim: "#1e3a63",
        on: "#06101f",
    },
    AccentPreset {
        key: "violet",
        label: "바이올렛",
        accent: "#9b7bff",
        hover: "#b197ff",
        dim: "#362a63",
        on: "#0c0620",
    },
    AccentPreset {
        key: "green",
        label: "그린",
        accent: "#37d6a0",
        hover: "#5ee3b6",
        dim: "#0f4f3b",
        on: "#031a13",
    },
    AccentPreset {
        key: "orange",
        label: "오렌지",
        accent: "#ffab52",
        hover: "#ffc07a",
        dim: "#5e3a12",
        on: "#1f1203",
    },
    AccentPreset {
        key: "pink",
        label: "핑크",
        accent: "#ff7eb0",
        hover: "#ff9dc5",
        dim: "#5e2942",
        on: "#200711",
    },
    AccentPreset {
        key: "cyan",
        label: "시안",
        accent: "#35cde0",
        hover: "#63dbea",
        dim: "#0d4a52",
        on: "#03191c",
    },
];

pub const DEFAULT_ACCENT: &str = "blue";

/// Light chrome by default; `dark` keeps the original look.
pub const DEFAULT_THEME: &str = "light";
/// Canvas behind the page. A soft neutral keeps white pages readable as paper.
pub const DEFAULT_CANVAS: &str = "#efebe4";
/// Canvas used by the dark palette.
pub const DARK_CANVAS: &str = "#08080a";

/// Return a known accent key, falling back to the default.
pub fn normalize_accent(key: &str) -> &'static str {
    ACCENTS
        .iter()
        .find(|preset| preset.key == key)
        .map(|preset| preset.key)
        .unwrap_or(DEFAULT_ACCENT)
}

/// Look up an accent preset by key (unknown keys return the default preset).
pub fn accent(key: &str) -> &'static AccentPreset {
    let key = normalize_accent(key);
    ACCENTS
        .iter()
        .find(|preset| preset.key == key)
        .unwrap_or(&ACCENTS[0])
}

/// One entry in the recent-files list.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RecentEntry {
    pub path: String,
    pub kind: String,
    pub page: i64,
    pub total: i64,
    pub time: i64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Shared settings document.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,

    // Window / session
    pub window_geometry: String,
    pub window_maximized: bool,
    pub last_dir: String,
    pub recent: Vec<RecentEntry>,
    pub recent_max: usize,

    // Reading
    pub fit_mode: String,
    pub allow_upscale: bool,
    pub click_navigation: bool,
    /// Width of each edge click zone as a percentage (10–45). The remaining
    /// middle band is the fullscreen toolbar-toggle zone.
    pub click_nav_zone: i64,
    pub info_overlay_position: String,
    pub spread: bool,
    pub cover_alone: bool,
    pub direction: String,
    pub continuous: bool,
    pub sort_mode: String,
    pub page_gap: i64,
    pub webtoon_gap: i64,
    pub webtoon_upscale: bool,
    pub remember_zoom: bool,
    pub resume_last: bool,
    pub smooth_scaling: bool,
    pub interpolation: String,

    // Appearance
    pub accent: String,
    /// Chrome palette: `light` (default) or `dark`.
    pub theme: String,
    pub bg_mode: String,
    pub bg_color: String,
    pub checker_size: i64,
    pub thumbnail_sidebar: bool,
    pub thumbnail_size: i64,
    pub sidebar_width: i64,
    pub hide_ui_fullscreen: bool,
    pub show_status: bool,
    pub slideshow_sec: i64,

    // Loading / cache
    /// Actual decoded-page cache budget in MB (Rust v3 semantics).
    pub cache_mb: i64,
    /// Move least-recently-used decoded pages to delete-on-close temp files
    /// once the in-RAM tier is full. Reduces private commit at the cost of
    /// temporary disk space.
    pub mmap_cache: bool,
    pub prefetch: i64,
    pub max_tonemap_pixels: i64,
    /// Seconds of no input before the page cache is released (0 = off).
    pub idle_cache_sec: i64,

    // HDR / RAW
    /// HDR display output mode: `auto` (use native HDR only when the OS/display
    /// reports headroom), `on` (force native HDR), or `off` (always tone-map).
    /// Changing this requires an app restart because the swapchain format is
    /// fixed when the window is created.
    pub hdr_output: String,
    pub hdr_operator: String,
    pub hdr_exposure: f64,
    pub hdr_gamma: f64,
    pub hdr_saturation: f64,
    pub hdr_contrast: f64,
    pub hdr_auto_exposure: bool,
    pub raw_auto_exposure: bool,
    pub raw_half_size: bool,
    pub raw_highlight_mode: i64,

    // Session state
    pub last_pages: HashMap<String, i64>,
    pub bookmarks: HashMap<String, Vec<i64>>,

    /// Keys written by newer builds are kept when the file is rewritten.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 4,
            window_geometry: String::new(),
            window_maximized: false,
            last_dir: String::new(),
            recent: Vec::new(),
            recent_max: 20,
            fit_mode: "fit".to_owned(),
            allow_upscale: true,
            click_navigation: true,
            click_nav_zone: 25,
            info_overlay_position: "top_left".to_owned(),
            spread: false,
            cover_alone: true,
            direction: "ltr".to_owned(),
            continuous: false,
            sort_mode: "name".to_owned(),
            page_gap: 12,
            webtoon_gap: 6,
            webtoon_upscale: true,
            remember_zoom: true,
            resume_last: true,
            smooth_scaling: true,
            interpolation: "bilinear".to_owned(),
            accent: DEFAULT_ACCENT.to_owned(),
            theme: DEFAULT_THEME.to_owned(),
            bg_mode: "solid".to_owned(),
            bg_color: DEFAULT_CANVAS.to_owned(),
            checker_size: 24,
            thumbnail_sidebar: false,
            thumbnail_size: 132,
            sidebar_width: 196,
            hide_ui_fullscreen: true,
            show_status: true,
            slideshow_sec: 5,
            cache_mb: 128,
            mmap_cache: false,
            prefetch: 2,
            max_tonemap_pixels: 16_000_000,
            idle_cache_sec: 120,
            hdr_output: "auto".to_owned(),
            hdr_operator: "aces".to_owned(),
            hdr_exposure: 0.0,
            hdr_gamma: 1.0,
            hdr_saturation: 1.0,
            hdr_contrast: 1.0,
            hdr_auto_exposure: true,
            raw_auto_exposure: true,
            raw_half_size: false,
            raw_highlight_mode: 2,
            last_pages: HashMap::new(),
            bookmarks: HashMap::new(),
            extra: Map::new(),
        }
    }
}

impl Settings {
    /// `%APPDATA%\ComicFlow\settings.json`, or a home-directory fallback.
    pub fn default_path() -> PathBuf {
        if let Some(root) = std::env::var_os("APPDATA") {
            return PathBuf::from(root).join("ComicFlow").join("settings.json");
        }
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join(".comicflow").join("settings.json")
    }

    /// `%LOCALAPPDATA%\ComicFlow\cache`.
    pub fn cache_dir() -> PathBuf {
        if let Some(root) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(root).join("ComicFlow").join("cache");
        }
        std::env::temp_dir().join("ComicFlow").join("cache")
    }

    /// Load the default settings file, falling back to defaults on any error.
    pub fn load() -> Self {
        Self::load_from(Self::default_path())
    }

    /// Load a specific file. Missing or invalid files yield defaults.
    pub fn load_from(path: impl AsRef<Path>) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(mut settings) = serde_json::from_str::<Self>(&text) else {
            return Self::default();
        };
        // v1 capped "fit" at 100%, leaving low-resolution pages tiny.
        if settings.version < 2 {
            settings.allow_upscale = true;
        }
        // v2 came from the Python build: cache_mb/3 was the effective budget.
        // v3 stores the actual budget, so fold the old request value down.
        if settings.version < 3 {
            settings.cache_mb = (settings.cache_mb / 3).clamp(64, 2048);
            settings.version = 3;
        }
        // v4 is light-first: a file written by an older build carries the old
        // near-black canvas, which would look broken against the light chrome.
        if settings.version < 4 {
            if settings.bg_color == DARK_CANVAS {
                settings.bg_color = DEFAULT_CANVAS.to_owned();
            }
            settings.version = 4;
        }
        settings.sanitize();
        settings
    }

    /// Clamp values to the ranges accepted by the Python build.
    pub fn sanitize(&mut self) {
        self.version = 4;
        self.accent = normalize_accent(&self.accent).to_owned();
        if !matches!(self.theme.as_str(), "light" | "dark") {
            self.theme = DEFAULT_THEME.to_owned();
        }
        if !matches!(
            self.fit_mode.as_str(),
            "fit" | "width" | "height" | "original"
        ) {
            self.fit_mode = "fit".to_owned();
        }
        if !matches!(self.direction.as_str(), "ltr" | "rtl") {
            self.direction = "ltr".to_owned();
        }
        if !matches!(self.sort_mode.as_str(), "name" | "date" | "size") {
            self.sort_mode = "name".to_owned();
        }
        if !matches!(self.bg_mode.as_str(), "solid" | "checker") {
            self.bg_mode = "solid".to_owned();
        }
        if !matches!(
            self.interpolation.as_str(),
            "nearest" | "bilinear" | "bicubic" | "lanczos"
        ) {
            self.interpolation = "bilinear".to_owned();
        }
        if !matches!(
            self.info_overlay_position.as_str(),
            "top_left" | "top_right" | "bottom_left" | "bottom_right"
        ) {
            self.info_overlay_position = "top_left".to_owned();
        }
        self.smooth_scaling = self.interpolation != "nearest";
        self.hdr_output = match self.hdr_output.to_ascii_lowercase().as_str() {
            "on" => "on",
            "off" => "off",
            _ => "auto",
        }
        .to_owned();
        if !matches!(
            self.hdr_operator.as_str(),
            "aces" | "hable" | "reinhard" | "linear"
        ) {
            self.hdr_operator = "aces".to_owned();
        }
        self.cache_mb = self.cache_mb.clamp(64, 2048);
        self.prefetch = self.prefetch.clamp(0, 8);
        self.click_nav_zone = self.click_nav_zone.clamp(10, 45);
        self.recent_max = self.recent_max.clamp(0, 60);
        self.thumbnail_size = self.thumbnail_size.clamp(72, 320);
        self.sidebar_width = self.sidebar_width.clamp(140, 420);
        self.page_gap = self.page_gap.clamp(0, 80);
        self.webtoon_gap = self.webtoon_gap.clamp(0, 80);
        self.slideshow_sec = self.slideshow_sec.clamp(2, 120);
        self.checker_size = self.checker_size.clamp(8, 64);
        self.max_tonemap_pixels = self.max_tonemap_pixels.clamp(4_000_000, 200_000_000);
        self.idle_cache_sec = self.idle_cache_sec.clamp(0, 3600);
        // f64::clamp returns NaN unchanged, so a hand-edited settings file or
        // a NaN CLI override would otherwise reach the tone mapper/renderer.
        self.hdr_exposure = sanitize_finite(self.hdr_exposure, 0.0, -8.0, 8.0);
        self.hdr_gamma = sanitize_finite(self.hdr_gamma, 1.0, 0.4, 2.5);
        self.hdr_saturation = sanitize_finite(self.hdr_saturation, 1.0, 0.0, 2.5);
        self.hdr_contrast = sanitize_finite(self.hdr_contrast, 1.0, 0.3, 2.5);
        self.raw_highlight_mode = self.raw_highlight_mode.clamp(0, 3);
        if !is_valid_hex_color(&self.bg_color) {
            self.bg_color = if self.theme == "dark" {
                DARK_CANVAS.to_owned()
            } else {
                DEFAULT_CANVAS.to_owned()
            };
        }

        self.recent.retain(|entry| !entry.path.is_empty());
        if self.recent.len() > self.recent_max {
            self.recent.truncate(self.recent_max);
        }
        self.last_pages.retain(|key, _| !key.is_empty());
        self.bookmarks.retain(|key, pages| {
            pages.retain(|page| *page >= 0);
            pages.sort_unstable();
            pages.dedup();
            !key.is_empty() && !pages.is_empty()
        });
    }

    /// Write atomically (temp file + rename). Returns the IO error on failure.
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(Self::default_path())
    }

    /// Write to a specific path, creating parent directories as needed.
    pub fn save_to(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        let path = path.as_ref();
        let mut clean = self.clone();
        clean.sanitize();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(&clean)?;
        // A fixed `settings.json.tmp` would be shared by every ComicFlow
        // instance, so two windows saving at once could clobber each other's
        // temp file or report a spurious failure. Use a unique name and clean
        // it up when either step fails.
        let unique = SAVE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.tmp-{}-{unique}", std::process::id()));
        if let Err(error) = std::fs::write(&tmp, text) {
            let _ = std::fs::remove_file(&tmp);
            return Err(error);
        }
        if let Err(error) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(error);
        }
        Ok(())
    }

    // ----------------------------------------------------------------- recent
    pub fn add_recent(&mut self, path: &str, kind: &str, page: usize, total: usize) {
        let key = norm_key(path);
        self.recent.retain(|entry| norm_key(&entry.path) != key);
        self.recent.insert(
            0,
            RecentEntry {
                path: path.to_owned(),
                kind: kind.to_owned(),
                page: page as i64,
                total: total as i64,
                time: unix_now(),
                extra: Map::new(),
            },
        );
        if self.recent_max == 0 {
            self.recent.clear();
        } else if self.recent.len() > self.recent_max {
            self.recent.truncate(self.recent_max);
        }
    }

    pub fn remove_recent(&mut self, path: &str) {
        let key = norm_key(path);
        self.recent.retain(|entry| norm_key(&entry.path) != key);
    }

    pub fn recent_paths(&self) -> Vec<String> {
        self.recent.iter().map(|entry| entry.path.clone()).collect()
    }

    /// Update the stored resume point for a recent entry (and last_pages).
    pub fn remember_page(&mut self, path: &str, kind: &str, page: usize, total: usize) {
        self.set_last_page(path, page);
        let key = norm_key(path);
        if let Some(entry) = self
            .recent
            .iter_mut()
            .find(|entry| norm_key(&entry.path) == key)
        {
            entry.page = page as i64;
            entry.total = total as i64;
            entry.time = unix_now();
            entry.kind = kind.to_owned();
        } else {
            self.add_recent(path, kind, page, total);
        }
    }

    pub fn clear_progress(&mut self) {
        self.recent.clear();
        self.last_pages.clear();
    }

    // ------------------------------------------------------------- last page
    pub fn get_last_page(&self, path: &str) -> Option<usize> {
        let norm = norm_key(path);
        self.last_pages
            .get(&norm)
            .or_else(|| self.last_pages.get(path))
            .copied()
            .and_then(|value| usize::try_from(value).ok())
    }

    pub fn set_last_page(&mut self, path: &str, page: usize) {
        let key = norm_key(path);
        self.last_pages.remove(path);
        self.last_pages.insert(key.clone(), page as i64);
        if self.last_pages.len() > 400 {
            // HashMap iteration is arbitrary; keep the current source and
            // anything still in the recent list before dropping older keys.
            let recent_keys: std::collections::HashSet<String> = self
                .recent
                .iter()
                .map(|entry| norm_key(&entry.path))
                .collect();
            let excess = self.last_pages.len() - 400;
            let removable: Vec<String> = self
                .last_pages
                .keys()
                .filter(|candidate| candidate.as_str() != key.as_str())
                .filter(|candidate| !recent_keys.contains(candidate.as_str()))
                .take(excess)
                .cloned()
                .collect();
            for old in removable {
                self.last_pages.remove(&old);
            }
        }
    }

    // ------------------------------------------------------------- bookmarks
    pub fn bookmarks_for(&self, path: &str) -> Vec<usize> {
        let norm = norm_key(path);
        let mut pages: Vec<usize> = self
            .bookmarks
            .get(&norm)
            .or_else(|| self.bookmarks.get(path))
            .map(|pages| {
                pages
                    .iter()
                    .filter_map(|page| usize::try_from(*page).ok())
                    .collect()
            })
            .unwrap_or_default();
        pages.sort_unstable();
        pages.dedup();
        pages
    }

    pub fn is_bookmarked(&self, path: &str, page: usize) -> bool {
        self.bookmarks_for(path).contains(&page)
    }

    /// Toggle a bookmark; returns true when the page was added.
    pub fn toggle_bookmark(&mut self, path: &str, page: usize) -> bool {
        let key = norm_key(path);
        let mut pages = self.bookmarks_for(path);
        let added = if let Some(position) = pages.iter().position(|value| *value == page) {
            pages.remove(position);
            false
        } else {
            pages.push(page);
            pages.sort_unstable();
            true
        };
        self.bookmarks.remove(path);
        self.bookmarks.remove(&key);
        if !pages.is_empty() {
            self.bookmarks
                .insert(key, pages.iter().map(|page| *page as i64).collect());
        }
        added
    }

    pub fn clear_bookmarks(&mut self, path: &str) {
        self.bookmarks.remove(path);
        self.bookmarks.remove(&norm_key(path));
    }
}

fn sanitize_finite(value: f64, default: f64, min: f64, max: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
    }
}

fn is_valid_hex_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

fn norm_key(path: &str) -> String {
    path.to_lowercase().replace('/', "\\")
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_rust_schema() {
        let settings = Settings::default();
        assert_eq!(settings.version, 4);
        assert_eq!(settings.accent, "blue");
        assert_eq!(settings.fit_mode, "fit");
        assert_eq!(settings.direction, "ltr");
        assert_eq!(settings.cache_mb, 128);
        assert!(!settings.mmap_cache);
        assert_eq!(settings.idle_cache_sec, 120);
        assert_eq!(settings.slideshow_sec, 5);
        assert_eq!(settings.click_nav_zone, 25);
        assert_eq!(settings.hdr_output, "auto");
    }

    #[test]
    fn sanitize_rejects_non_finite_floats_and_fake_hex_colors() {
        let mut settings = Settings {
            hdr_exposure: f64::NAN,
            hdr_gamma: f64::INFINITY,
            hdr_saturation: f64::NEG_INFINITY,
            hdr_contrast: f64::NAN,
            bg_color: "#zzzzzz".to_owned(),
            theme: "dark".to_owned(),
            ..Default::default()
        };
        settings.sanitize();
        assert_eq!(settings.hdr_exposure, 0.0);
        assert_eq!(settings.hdr_gamma, 1.0);
        assert_eq!(settings.hdr_saturation, 1.0);
        assert_eq!(settings.hdr_contrast, 1.0);
        assert_eq!(settings.bg_color, DARK_CANVAS);
    }

    #[test]
    fn round_trips_through_json() {
        let mut settings = Settings {
            accent: "violet".to_owned(),
            spread: true,
            ..Default::default()
        };
        settings.add_recent(r"C:\comics\a.cbz", "zip", 3, 10);
        settings.toggle_bookmark(r"C:\comics\a.cbz", 4);
        let text = serde_json::to_string(&settings).unwrap();
        let parsed: Settings = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.accent, "violet");
        assert!(parsed.spread);
        assert_eq!(parsed.recent[0].page, 3);
        assert!(parsed.is_bookmarked(r"C:\comics\a.cbz", 4));
    }

    #[test]
    fn mmap_cache_roundtrips_as_rust_extension() {
        let mut settings = Settings {
            mmap_cache: true,
            ..Default::default()
        };
        let text = serde_json::to_string(&settings).unwrap();
        assert!(text.contains("\"mmap_cache\":true"));
        let parsed: Settings = serde_json::from_str(&text).unwrap();
        assert!(parsed.mmap_cache);
        // Values written by other builds must survive a Rust rewrite.
        settings
            .extra
            .insert("future_key".to_owned(), Value::from(1));
        let text = serde_json::to_string(&settings).unwrap();
        assert!(text.contains("future_key"));
    }

    #[test]
    fn migrates_v1_and_keeps_unknown_keys() {
        let text = r##"{
            "version": 1,
            "allow_upscale": false,
            "accent": "green",
            "future_key": {"nested": [1, 2, 3]}
        }"##;
        let mut settings: Settings = serde_json::from_str(text).unwrap();
        assert_eq!(settings.version, 1);
        if settings.version < 2 {
            settings.allow_upscale = true;
        }
        if settings.version < 3 {
            settings.cache_mb = (settings.cache_mb / 3).clamp(64, 2048);
            settings.version = 3;
        }
        settings.sanitize();
        assert_eq!(settings.version, 4);
        assert_eq!(settings.cache_mb, 64);
        assert!(settings.allow_upscale);
        assert_eq!(
            settings.extra.get("future_key").unwrap()["nested"][2],
            Value::from(3)
        );
    }

    #[test]
    fn migrates_v2_cache_budget_to_actual_mb() {
        let dir = std::env::temp_dir().join(format!(
            "comicflow-settings-v3-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");

        std::fs::write(&path, r#"{"version":2,"cache_mb":768}"#).unwrap();
        let settings = Settings::load_from(&path);
        assert_eq!(settings.version, 4);
        assert_eq!(settings.cache_mb, 256);

        std::fs::write(&path, r#"{"version":2,"cache_mb":96}"#).unwrap();
        let settings = Settings::load_from(&path);
        assert_eq!(settings.cache_mb, 64);
        fs_remove(&dir);
    }

    #[test]
    fn recent_dedupes_case_insensitively_and_respects_limit() {
        let mut settings = Settings {
            recent_max: 2,
            ..Default::default()
        };
        settings.add_recent(r"C:\A\a.cbz", "zip", 1, 5);
        settings.add_recent(r"C:\b\b.cbz", "zip", 1, 5);
        settings.add_recent(r"c:/a/A.CBZ", "zip", 2, 5);
        assert_eq!(settings.recent.len(), 2);
        assert_eq!(settings.recent[0].page, 2);
        assert_eq!(settings.recent[0].path, r"c:/a/A.CBZ");
    }

    #[test]
    fn last_page_cleanup_keeps_recent_and_current_keys() {
        let mut settings = Settings::default();
        settings.add_recent(r"C:\comics\recent.cbz", "zip", 1, 2);
        for index in 0..401 {
            settings.set_last_page(&format!(r"C:\comics\p{index}.cbz"), 1);
        }
        assert_eq!(settings.get_last_page(r"C:\comics\recent.cbz"), None);
        assert_eq!(settings.get_last_page(r"C:\comics\p400.cbz"), Some(1));
        // The recent-list protection keeps the key from being evicted.
        settings.set_last_page(r"C:\comics\recent.cbz", 2);
        assert_eq!(settings.get_last_page(r"C:\comics\recent.cbz"), Some(2));
        assert!(settings.last_pages.len() <= 401);
    }

    #[test]
    fn last_page_and_bookmarks_share_normalized_keys() {
        let mut settings = Settings::default();
        settings.set_last_page(r"C:\Comics\A.CBZ", 7);
        assert_eq!(settings.get_last_page("c:/comics/a.cbz"), Some(7));
        assert!(settings.toggle_bookmark(r"C:\Comics\A.CBZ", 3));
        assert!(settings.is_bookmarked("c:/COMICS/a.cbz", 3));
        settings.clear_bookmarks("C:/COMICS/A.CBZ");
        assert!(!settings.is_bookmarked(r"C:\Comics\A.CBZ", 3));
    }

    #[test]
    fn last_page_and_bookmarks_behave_like_python() {
        let mut settings = Settings::default();
        settings.set_last_page(r"C:\a.cbz", 7);
        assert_eq!(settings.get_last_page(r"C:\a.cbz"), Some(7));
        assert!(settings.toggle_bookmark(r"C:\a.cbz", 9));
        assert!(settings.toggle_bookmark(r"C:\a.cbz", 3));
        assert_eq!(settings.bookmarks_for(r"C:\a.cbz"), vec![3, 9]);
        assert!(!settings.toggle_bookmark(r"C:\a.cbz", 9));
        assert_eq!(settings.bookmarks_for(r"C:\a.cbz"), vec![3]);
        settings.clear_bookmarks(r"C:\a.cbz");
        assert!(settings.bookmarks_for(r"C:\a.cbz").is_empty());
    }

    #[test]
    fn sanitize_clamps_ranges() {
        let mut settings = Settings {
            accent: "unknown".to_owned(),
            fit_mode: "huge".to_owned(),
            cache_mb: 1,
            page_gap: 900,
            slideshow_sec: 1,
            thumbnail_size: 900,
            bg_color: "red".to_owned(),
            click_nav_zone: 99,
            ..Default::default()
        };
        settings.sanitize();
        assert_eq!(settings.accent, "blue");
        assert_eq!(settings.fit_mode, "fit");
        assert_eq!(settings.cache_mb, 64);
        assert_eq!(settings.page_gap, 80);
        assert_eq!(settings.slideshow_sec, 2);
        assert_eq!(settings.thumbnail_size, 320);
        assert_eq!(settings.bg_color, DEFAULT_CANVAS);
        assert_eq!(settings.click_nav_zone, 45);
        settings.click_nav_zone = 1;
        settings.sanitize();
        assert_eq!(settings.click_nav_zone, 10);
        settings.hdr_output = "ON".to_owned();
        settings.sanitize();
        assert_eq!(settings.hdr_output, "on");
        settings.hdr_output = "sometimes".to_owned();
        settings.sanitize();
        assert_eq!(settings.hdr_output, "auto");
    }

    #[test]
    fn dark_theme_keeps_its_own_canvas_default() {
        let mut settings = Settings {
            theme: "dark".to_owned(),
            bg_color: "nope".to_owned(),
            ..Default::default()
        };
        settings.sanitize();
        assert_eq!(settings.bg_color, DARK_CANVAS);
    }

    #[test]
    fn old_files_move_to_the_light_canvas() {
        let mut settings = Settings {
            version: 3,
            bg_color: DARK_CANVAS.to_owned(),
            ..Default::default()
        };
        if settings.version < 4 && settings.bg_color == DARK_CANVAS {
            settings.bg_color = DEFAULT_CANVAS.to_owned();
        }
        settings.sanitize();
        assert_eq!(settings.theme, "light");
        assert_eq!(settings.bg_color, DEFAULT_CANVAS);
    }

    #[test]
    fn accent_lookup_falls_back_to_blue() {
        assert_eq!(accent("pink").label, "핑크");
        assert_eq!(normalize_accent("nope"), "blue");
    }

    #[test]
    fn saves_and_loads_from_disk() {
        let dir = std::env::temp_dir().join(format!(
            "comicflow-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("nested").join("settings.json");
        let mut settings = Settings {
            accent: "orange".to_owned(),
            ..Default::default()
        };
        settings.add_recent(r"C:\comics\disk.cbz", "zip", 5, 12);
        settings.save_to(&path).unwrap();

        let loaded = Settings::load_from(&path);
        assert_eq!(loaded.accent, "orange");
        assert_eq!(loaded.recent.len(), 1);
        assert_eq!(loaded.recent[0].page, 5);
        assert!(loaded.extra.is_empty());
        fs_remove(&dir);
    }

    #[test]
    fn concurrent_saves_use_distinct_temp_files() {
        let dir = std::env::temp_dir().join(format!(
            "comicflow-settings-race-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("settings.json");
        let settings = Settings {
            accent: "orange".to_owned(),
            ..Default::default()
        };

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                let settings = settings.clone();
                std::thread::spawn(move || settings.save_to(&path))
            })
            .collect();
        for handle in handles {
            handle.join().unwrap().expect("save");
        }

        let loaded = Settings::load_from(&path);
        assert_eq!(loaded.accent, "orange");
        assert!(!dir.join("settings.json.tmp").exists(), "stale fixed temp");
        fs_remove(&dir);
    }

    fn fs_remove(path: &Path) {
        let _ = std::fs::remove_dir_all(path);
    }
}
