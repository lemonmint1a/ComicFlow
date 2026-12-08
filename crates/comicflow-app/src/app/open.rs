//! Split from app.rs: source opening, settings persistence and loader window setup.

use super::*;
use eframe::egui;

/// Stable settings/cache key for a source path.
///
/// `FolderSource` canonicalizes its directory, which yields `\\?\` verbatim
/// paths on Windows. Every place that stores or looks up the key must use the
/// same cleaned form or `resume_last` silently misses.
fn source_key_for(source: &dyn Source) -> Option<String> {
    source
        .path()
        .map(|path| clean_path(path).display().to_string())
}

impl ComicFlowApp {
    pub(super) fn source_key(&self) -> Option<String> {
        self.source.as_deref().and_then(source_key_for)
    }

    pub(super) fn source_kind(&self) -> &'static str {
        self.source
            .as_ref()
            .map(|source| source.kind())
            .unwrap_or("folder")
    }

    pub(super) fn mark_dirty(&mut self) {
        self.settings_dirty_at = Some(Instant::now());
    }

    /// Limit background decoding to the current page and its prefetch window.
    pub(super) fn update_loader_window(&self) {
        let len = self.page_count();
        if len == 0 {
            return;
        }
        let step = if self.spread { 2 } else { 1 };
        let depth = self.settings.prefetch.max(0) as usize;
        let min = if depth == 0 {
            self.current
        } else {
            self.current.saturating_sub(step)
        };
        let max = if depth == 0 {
            self.current
        } else {
            (self.current + depth * step + step).min(len - 1)
        };
        self.loader.set_wanted_range(min, max);
        self.loader.set_focus(self.current);
    }

    /// Decode at roughly twice the on-screen pixel area (1.4x linear). The
    /// viewport is usually far smaller than `FIT_MAX_PIXELS`, and `maybe_redecode`
    /// upgrades the current page when the user zooms in.
    pub(super) fn fit_pixel_budget(&self) -> u64 {
        let width = self.body_rect.width();
        let height = self.body_rect.height();
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return FIT_MAX_PIXELS;
        }
        let panel = if self.show_thumbnails {
            self.settings.sidebar_width as f32
        } else {
            0.0
        };
        let width = (width - panel).max(160.0);
        let secondary = self.spread
            && !(self.cover_single && self.current == 0)
            && self.current + 1 < self.page_count();
        let pages = if secondary { 2.0 } else { 1.0 };
        let ppp = f64::from(self.pixels_per_point.max(0.5));
        let pixels = f64::from(width) * f64::from(height) * ppp * ppp * 2.0 / pages;
        (pixels as u64).clamp(1_000_000, FIT_MAX_PIXELS)
    }

    /// True when a completed page is still inside the viewer's prefetch window.
    pub(super) fn page_wanted(&self, index: usize) -> bool {
        let len = self.page_count();
        if len == 0 {
            return false;
        }
        if index == self.current || self.secondary_index() == Some(index) {
            return true;
        }
        if self.view_mode == ViewMode::Continuous {
            return self.continuous.visible.contains(&index);
        }
        let step = if self.spread { 2 } else { 1 };
        let depth = self.settings.prefetch.max(1) as usize;
        let min = self.current.saturating_sub(step);
        let max = (self.current + depth * step + step).min(len - 1);
        index >= min && index <= max
    }

    pub(super) fn flush_settings(&mut self, ctx: &egui::Context) {
        let Some(at) = self.settings_dirty_at else {
            return;
        };
        let elapsed = at.elapsed();
        if elapsed < SETTINGS_SAVE_DELAY {
            ctx.request_repaint_after(SETTINGS_SAVE_DELAY - elapsed);
            return;
        }
        self.settings_dirty_at = None;
        if let Err(error) = self.settings.save_to(&self.settings_path) {
            self.show_toast(ctx, format!("설정 저장 실패: {error}"));
        }
    }

    pub(super) fn remember_current(&mut self) {
        let Some(key) = self.source_key() else {
            return;
        };
        let kind = self.source_kind();
        let page = self.current;
        let total = self.page_count();
        self.settings.remember_page(&key, kind, page, total);
        self.mark_dirty();
    }

    /// Kept for embedders/tools that need a synchronous open before the first
    /// frame; the application now scans on the worker thread.
    #[allow(dead_code)]
    pub(super) fn open_paths_blocking(
        &mut self,
        ctx: &egui::Context,
        paths: Vec<PathBuf>,
        explicit_page: Option<usize>,
    ) -> bool {
        let sort = SortMode::from_setting(&self.settings.sort_mode);
        match source::open_paths_with_sort(&paths, sort) {
            Ok((source, default_index)) => {
                let source: Arc<dyn Source> = Arc::from(source);
                if source.is_empty() {
                    self.load_error = Some("볼 수 있는 페이지가 없습니다".to_owned());
                    return false;
                }
                let key = source_key_for(&*source);
                let resume = self.settings.resume_last && !opens_single_page_file(&paths);
                let start = explicit_page
                    .map(|page| page.saturating_sub(1))
                    .or_else(|| {
                        if resume {
                            key.as_deref()
                                .and_then(|key| self.settings.get_last_page(key))
                        } else {
                            None
                        }
                    })
                    .unwrap_or(default_index)
                    .min(source.len() - 1);

                let tone = ToneMapSettings::from_settings(&self.settings);
                // Slow formats (AVIF/HEIC/RAW/PDF) can show an embedded
                // thumbnail or a low-res render immediately; the loader
                // replaces it with the full page. Fast paths return None and
                // keep the blocking decode. `is_preview` on the decoded image
                // only means "downscaled", so track the source explicitly.
                let mut first_is_preview = false;
                let first = if self.view_mode == ViewMode::Page {
                    // Cached previews cover every format now. Without a cache
                    // entry, only slow formats (WIC/RAW/PDF) synthesize one;
                    // JPEG/PNG/WebP go straight to the full decode below so the
                    // startup path never reads a page twice.
                    let preview = self
                        .loader
                        .cached_preview(&*source, start)
                        .or_else(|| self.loader.preview(&*source, start))
                        .and_then(|(image, stats)| {
                            upload_page(
                                ctx,
                                start,
                                &image,
                                stats,
                                self.texture_limit,
                                tone,
                                self.hdr.as_ref(),
                                self.settings.smooth_scaling,
                            )
                            .ok()
                            .map(|page| (page, DecodedPage { image, stats }))
                        });
                    match preview {
                        Some(pair) => {
                            first_is_preview = true;
                            Some(pair)
                        }
                        None => load_page_from_source(
                            ctx,
                            &*source,
                            start,
                            self.fit_pixel_budget(),
                            CONTINUOUS_MAX_SIDE,
                            self.texture_limit,
                            tone,
                            self.hdr.as_ref(),
                            self.settings.smooth_scaling,
                        )
                        .ok(),
                    }
                } else {
                    None
                };
                // The blocking startup decode bypasses the worker pool, so fill
                // the preview cache here for instant painting on the next start.
                if !first_is_preview && let Some((_, decoded)) = first.as_ref() {
                    self.loader.store_preview(&*source, start, &decoded.image);
                }
                self.install_source(ctx, source, start, first, first_is_preview);
                true
            }
            Err(error) => {
                self.load_error = Some(error.to_string());
                self.show_toast(ctx, format!("열기 실패: {error}"));
                false
            }
        }
    }

    /// Open a new source at runtime, keeping the current window/chrome state.
    /// The scan runs on a worker thread: on a network share enumerating a large
    /// folder can take hundreds of milliseconds, and blocking the UI there made
    /// every folder change feel like a loading screen.
    pub(super) fn open_paths_async(
        &mut self,
        ctx: &egui::Context,
        paths: Vec<PathBuf>,
        explicit_page: Option<usize>,
    ) -> bool {
        let sort = SortMode::from_setting(&self.settings.sort_mode);
        // A single explicitly clicked image opens that image, not the folder's
        // saved resume page.
        let resume = self.settings.resume_last && !opens_single_page_file(&paths);
        // An explicit open (dialog/drop/recent) supersedes a queued `[`/`]` walk.
        self.folder_queue.clear();
        self.folder_queue_since = None;
        self.folder_dwell_until = None;
        self.folder_open_from_repeat = false;
        let label = paths
            .first()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        self.begin_open(ctx, label, explicit_page, resume, move || {
            source::open_paths_with_sort(&paths, sort).map_err(|error| error.to_string())
        });
        true
    }

    /// Start a background source open and replace any older in-flight request.
    pub(super) fn begin_open<F>(
        &mut self,
        ctx: &egui::Context,
        label: String,
        explicit_page: Option<usize>,
        resume: bool,
        work: F,
    ) where
        F: FnOnce() -> Result<(Box<dyn Source>, usize), String> + Send + 'static,
    {
        self.open_serial = self.open_serial.wrapping_add(1);
        let serial = self.open_serial;
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("comicflow-open".to_owned())
            .spawn(move || {
                let _ = tx.send(work());
            });
        match spawned {
            Ok(_) => {
                self.pending_open = Some(PendingOpen {
                    serial,
                    rx,
                    explicit_page,
                    resume,
                    label,
                    started: Instant::now(),
                });
                self.load_error = None;
                ctx.request_repaint();
            }
            Err(error) => {
                self.startup_overrides = StartupOverrides::default();
                self.page_loading = self.page.is_none();
                self.show_toast(ctx, format!("열기 실패: {error}"));
            }
        }
    }

    pub(super) fn poll_pending_open(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_open.as_ref() else {
            return;
        };
        let serial = pending.serial;
        let explicit_page = pending.explicit_page;
        let resume = pending.resume;
        let started = pending.started;
        let received = pending.rx.try_recv();
        match received {
            Ok(Ok((source, default_index))) => {
                self.pending_open = None;
                self.folder_open_from_repeat = false;
                if serial != self.open_serial {
                    return;
                }
                self.record_open_latency(started);
                let overrides = self.startup_overrides;
                self.startup_overrides = StartupOverrides::default();
                let source: Arc<dyn Source> = Arc::from(source);
                if source.is_empty() {
                    self.page_loading = false;
                    self.load_error = Some("볼 수 있는 페이지가 없습니다".to_owned());
                    self.show_toast(ctx, "볼 수 있는 페이지가 없습니다");
                    return;
                }
                // Apply CLI overrides together with the saved defaults. The
                // asynchronous open used to overwrite `--continuous`,
                // `--spread`, `--rtl`, `--thumbs` and `--solid` here.
                self.view_mode =
                    if overrides.continuous || (self.settings.continuous && source.len() > 1) {
                        ViewMode::Continuous
                    } else {
                        ViewMode::Page
                    };
                self.spread = overrides.spread || self.settings.spread;
                self.cover_single = self.settings.cover_alone;
                self.direction = if overrides.rtl {
                    ReadingDirection::Rtl
                } else {
                    ReadingDirection::from_setting(&self.settings.direction)
                };
                self.show_thumbnails = overrides.thumbnails || self.settings.thumbnail_sidebar;
                self.fit_mode = FitMode::from_setting(&self.settings.fit_mode);
                self.checkerboard = !overrides.solid && self.settings.bg_mode == "checker";

                let key = source_key_for(&*source);
                let start = explicit_page
                    .map(|page| page.saturating_sub(1))
                    .or_else(|| {
                        if resume {
                            key.as_deref()
                                .and_then(|key| self.settings.get_last_page(key))
                        } else {
                            None
                        }
                    })
                    .unwrap_or(default_index)
                    .min(source.len() - 1);
                // Do not consult the disk thumbnail cache here: `key_for()`
                // stats the source path and `load()` decodes a file, both on
                // the UI thread. The worker preview job fills the screen a
                // moment later without an SMB round-trip in this frame.
                self.install_source(ctx, source, start, None, false);
                if overrides.slideshow {
                    // `--slideshow` used to run before the asynchronous open
                    // completed, when `page_count()` was still zero.
                    self.start_slideshow(ctx);
                }
            }
            Ok(Err(message)) => {
                self.pending_open = None;
                self.folder_open_from_repeat = false;
                self.startup_overrides = StartupOverrides::default();
                self.record_open_latency(started);
                // A missing sibling or unreadable folder ends the queued walk.
                self.folder_queue.clear();
                self.folder_queue_since = None;
                self.load_error = Some(message.clone());
                self.show_toast(ctx, message);
                self.page_loading = self.page.is_none();
                ctx.request_repaint();
            }
            Err(TryRecvError::Empty) => {
                // The previous page is still on screen; check again soon.
                ctx.request_repaint_after(Duration::from_millis(16));
            }
            Err(TryRecvError::Disconnected) => {
                self.pending_open = None;
                self.folder_open_from_repeat = false;
                self.startup_overrides = StartupOverrides::default();
                self.page_loading = self.page.is_none();
                ctx.request_repaint();
            }
        }
    }

    pub(super) fn install_source(
        &mut self,
        ctx: &egui::Context,
        source: Arc<dyn Source>,
        start: usize,
        first_page: Option<(PageImage, DecodedPage)>,
        first_is_preview: bool,
    ) {
        self.generation = self.generation.wrapping_add(1);
        // Publish the new generation immediately. Old-source jobs are otherwise
        // still considered current until the next frame and keep both workers
        // busy while the new folder's first page waits.
        self.loader.set_generation(self.generation);
        self.page_inflight.clear();
        self.thumb_inflight.clear();
        self.thumb_failed.clear();
        self.anim_pages.clear();
        self.animation = None;
        self.anim_inflight = None;
        let (cache_bytes, spill_ram) =
            page_cache_config(self.settings.cache_mb, self.settings.mmap_cache);
        self.cache = PageCache::new_with_spill(cache_bytes, spill_ram);
        self.thumbnails = ThumbnailCache::new(THUMB_CACHE_ENTRIES);
        self.continuous = ContinuousState::default();
        self.secondary = None;
        self.load_error = None;
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
        self.wheel_accum = 0.0;
        self.redecode_target = None;
        self.redecode_inflight = None;
        self.redecode_plateau.clear();
        self.last_redecode_ms = None;
        // `--zoom` is consumed by the first canvas frame. Clearing it here
        // discarded the option before the first page was painted.
        self.toast = None;
        self.context_menu = None;

        self.source = Some(Arc::clone(&source));
        self.current = self.normalize_index(start.min(source.len() - 1));
        self.skip_preview = None;
        self.placeholder_same_source = false;
        self.status_valid = false;
        self.last_input_at = Instant::now();
        self.idle_trimmed = false;
        self.update_loader_window();
        let first_decode_ms = first_page
            .as_ref()
            .map(|(_, decoded)| decoded.stats.decode_ms)
            .unwrap_or(0.0);
        if let Some((page, decoded)) = first_page {
            if page.index == self.current {
                self.page = Some(page);
                self.page_stale = false;
            } else if self.page.is_some() {
                self.page_stale = true;
            }
            // A cheap preview is provisional: keep it out of the page cache so
            // a later revisit cannot display it instead of the full page. A
            // full decode that merely downscaled (JPEG divisor > 1) is cached.
            if !first_is_preview {
                let protect = self.protected_cache_indices();
                self.cache.insert(self.current, decoded, &protect);
            }
        } else if self.page.is_some() {
            // Keep the previous page as a placeholder while the new source's
            // first page decodes. It is never treated as the current page.
            self.page_stale = true;
        } else {
            self.page_stale = false;
        }
        let current_ready = !self.page_stale
            && self
                .page
                .as_ref()
                .is_some_and(|page| page.index == self.current);
        let shows_preview = first_is_preview && current_ready;
        self.startup_previewed = shows_preview;
        self.startup_decode_ms = first_decode_ms;
        if shows_preview {
            // The foreground job emits a preview before decoding; it is already
            // on screen, so drop that duplicate upload.
            self.skip_preview = Some(self.current);
        }
        self.page_loading = self.view_mode == ViewMode::Page && !current_ready;
        if !current_ready || shows_preview {
            // Measure the full page from the moment this source was installed.
            // The async scan time is reported separately as the open latency;
            // `first_frame_ms` covers the process-start case.
            self.nav_started_at = Some(Instant::now());
            self.nav_recorded = false;
        }

        if let Some(key) = source_key_for(&*source) {
            self.settings.last_dir = source
                .path()
                .and_then(|path| {
                    if path.is_dir() {
                        Some(path.to_path_buf())
                    } else {
                        path.parent().map(Path::to_path_buf)
                    }
                })
                .map(|path| clean_path(&path).display().to_string())
                .unwrap_or_default();
            self.settings
                .add_recent(&key, source.kind(), self.current, source.len());
            self.settings.set_last_page(&key, self.current);
            self.mark_dirty();
        }

        if self.view_mode == ViewMode::Continuous {
            self.ensure_continuous_slots();
            self.continuous.scroll_to_index = Some(self.current);
        } else {
            // A retained placeholder is not the current page; request the new
            // page. Only a genuinely ready full page skips the page request and
            // asks for the animation track instead.
            if current_ready && !shows_preview {
                self.request_animation(self.current);
            } else {
                self.request_page(self.current);
            }
            self.prefetch_neighbors();
            self.request_secondary(ctx);
        }
        // Warm the parent listing in the background so the first `[`/`]`
        // press does not pay for a large SMB directory enumeration.
        if source.kind() == "folder"
            && let Some(path) = source.path()
        {
            source::siblings::prewarm_parent(path);
        }
        // Rapid `[`/`]` presses are queued; give this folder's preview a frame
        // or two on screen before moving to the next one.
        if !self.folder_queue.is_empty() {
            self.folder_dwell_until = Some(Instant::now() + FOLDER_NAV_DWELL);
        }
        ctx.request_repaint();
    }
}

/// True when the open request names one image/page file rather than a folder,
/// archive or PDF. Such a request must start at that file even when
/// `resume_last` has a saved page for the surrounding folder.
fn opens_single_page_file(paths: &[PathBuf]) -> bool {
    paths.len() == 1
        && matches!(
            formats::classify(&paths[0]),
            formats::Kind::Image | formats::Kind::Hdr | formats::Kind::Raw | formats::Kind::Unknown
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_image_files_ignore_the_folder_resume_point() {
        let dir = std::env::temp_dir().join(format!(
            "comicflow-single-file-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let image = dir.join("page.png");
        let archive = dir.join("book.cbz");
        std::fs::write(&image, b"not decoded").unwrap();
        std::fs::write(&archive, b"not an archive").unwrap();

        assert!(opens_single_page_file(std::slice::from_ref(&image)));
        assert!(!opens_single_page_file(std::slice::from_ref(&archive)));
        assert!(!opens_single_page_file(std::slice::from_ref(&dir)));
        assert!(!opens_single_page_file(&[image, archive]));

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn source_key_has_no_windows_verbatim_prefix() {
        let dir = std::env::temp_dir().join(format!(
            "comicflow-open-key-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("001.jpg"), b"not decoded").unwrap();

        let (source, _) =
            source::open_paths_with_sort(std::slice::from_ref(&dir), SortMode::Name).unwrap();
        let key = source_key_for(&*source).expect("folder key");
        assert!(!key.starts_with(r"\\?\"), "verbatim key: {key}");
        assert_eq!(key, source_key_for(&*source).unwrap());

        std::fs::remove_dir_all(dir).ok();
    }
}
