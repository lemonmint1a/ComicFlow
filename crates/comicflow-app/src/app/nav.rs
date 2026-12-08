//! Split from app.rs: paging, folder navigation and slideshow flow.

use super::*;
use eframe::egui;

impl ComicFlowApp {
    pub(super) fn go_home(&mut self, ctx: &egui::Context) {
        self.stop_slideshow(ctx);
        if self.fullscreen {
            self.exit_fullscreen(ctx);
        }
        self.generation = self.generation.wrapping_add(1);
        self.source = None;
        self.page = None;
        self.page_stale = false;
        self.secondary = None;
        self.animation = None;
        self.anim_inflight = None;
        self.page_loading = false;
        self.loading_since = None;
        self.placeholder_same_source = false;
        self.status_valid = false;
        self.pending_open = None;
        self.startup_overrides = StartupOverrides::default();
        self.open_serial = self.open_serial.wrapping_add(1);
        self.folder_queue.clear();
        self.folder_queue_since = None;
        self.folder_dwell_until = None;
        self.folder_key_held_since = None;
        self.folder_key_repeated = false;
        self.folder_open_from_repeat = false;
        self.load_error = None;
        self.current = 0;
        self.last_input_at = Instant::now();
        self.idle_trimmed = false;
        let (cache_bytes, spill_ram) =
            page_cache_config(self.settings.cache_mb, self.settings.mmap_cache);
        self.cache = PageCache::new_with_spill(cache_bytes, spill_ram);
        self.thumbnails = ThumbnailCache::new(THUMB_CACHE_ENTRIES);
        self.continuous = ContinuousState::default();
        self.page_inflight.clear();
        self.thumb_inflight.clear();
        self.thumb_failed.clear();
        self.anim_pages.clear();
        self.redecode_target = None;
        self.redecode_inflight = None;
        self.redecode_plateau.clear();
        self.last_redecode_ms = None;
        self.skip_preview = None;
        self.context_menu = None;
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
        self.mark_dirty();
        ctx.request_repaint();
    }

    pub(super) fn display_indices(&self) -> Vec<usize> {
        let len = self.page_count();
        if len == 0 {
            return Vec::new();
        }
        let current = self.current.min(len - 1);
        if !self.spread {
            return vec![current];
        }
        if self.cover_single && current == 0 {
            return vec![0];
        }
        let start = if self.cover_single {
            1 + current.saturating_sub(1) / 2 * 2
        } else {
            current / 2 * 2
        }
        .min(len - 1);
        let mut pages = vec![start];
        if start + 1 < len {
            pages.push(start + 1);
        }
        pages
    }

    pub(super) fn secondary_index(&self) -> Option<usize> {
        self.display_indices().get(1).copied()
    }

    pub(super) fn normalize_index(&self, index: usize) -> usize {
        let len = self.page_count();
        if len == 0 {
            return 0;
        }
        let index = index.min(len - 1);
        if !self.spread {
            return index;
        }
        if self.cover_single {
            if index == 0 {
                0
            } else {
                1 + (index - 1) / 2 * 2
            }
        } else {
            index / 2 * 2
        }
        .min(len - 1)
    }

    pub(super) fn request_secondary(&mut self, ctx: &egui::Context) {
        if let Some(index) = self.secondary_index() {
            if self.cache.contains(index) {
                self.show_cached(ctx, index);
            } else {
                self.request_page(index);
            }
        } else {
            self.secondary = None;
        }
    }

    pub(super) fn go_to(&mut self, ctx: &egui::Context, index: usize) {
        let Some(source) = self.source.as_ref() else {
            return;
        };
        if source.is_empty() {
            return;
        }

        let index = self.normalize_index(index);
        if index != self.current {
            self.nav_started_at = Some(Instant::now());
            self.nav_recorded = false;
            self.last_input_at = Instant::now();
            self.idle_trimmed = false;
            self.current = index;
            if !self.settings.remember_zoom {
                self.zoom = 1.0;
                self.pan = egui::Vec2::ZERO;
            }
            self.wheel_accum = 0.0;
            self.redecode_target = None;
            self.redecode_inflight = None;
            self.redecode_plateau.clear();
            self.last_redecode_ms = None;
            self.initial_zoom_percent = None;
            self.page_loading = true;
            self.placeholder_same_source = true;
            self.load_error = None;
            self.animation = None;
            self.secondary = None;
            self.remember_current();
            if self.fullscreen && !self.ui_pinned_hidden {
                self.show_overlay(ctx);
            }
        }

        self.update_loader_window();
        if self.view_mode == ViewMode::Continuous {
            self.continuous.scroll_to_index = Some(index);
            self.request_page(index);
            return;
        }

        self.page_loading = !self.cache.contains(self.current)
            && self.page.as_ref().map(|page| page.index) != Some(self.current);
        let pages = self.display_indices();
        for page_index in pages {
            if self.cache.contains(page_index) {
                self.show_cached(ctx, page_index);
            } else {
                self.request_page(page_index);
            }
        }
        if self.display_indices().len() < 2 {
            self.secondary = None;
        }
        self.prefetch_neighbors();
    }

    pub(super) fn next_page(&mut self, ctx: &egui::Context) {
        let len = self.page_count();
        if len == 0 {
            return;
        }
        match next_page_index(self.current, len, self.spread, self.cover_single) {
            Some(next) => self.go_to(ctx, next),
            None => self.show_toast(ctx, "마지막 페이지입니다."),
        }
    }

    pub(super) fn prev_page(&mut self, ctx: &egui::Context) {
        let len = self.page_count();
        if len == 0 {
            return;
        }
        match previous_page_index(self.current, len, self.spread, self.cover_single) {
            Some(previous) => self.go_to(ctx, previous),
            None => self.show_toast(ctx, "첫 번째 페이지입니다."),
        }
    }

    /// BandiView-style `[` / `]`: previous/next sibling folder.
    ///
    /// Presses are queued rather than replacing an in-flight open. Otherwise a
    /// fast `]` cancels the previous folder's page decode and that folder is
    /// never shown — the "sometimes it just skips ahead" behavior.
    pub(super) fn navigate_folder(&mut self, ctx: &egui::Context, step: isize) {
        if self.source.is_none() {
            return;
        }
        if self.source_kind() != "folder" {
            self.show_toast(ctx, "폴더 보기에서만 이전/다음 폴더로 이동할 수 있습니다.");
            return;
        }
        if self.folder_queue.len() >= FOLDER_QUEUE_MAX {
            self.folder_queue.pop_front();
        }
        self.folder_queue.push_back(step);
        self.folder_queue_since.get_or_insert_with(Instant::now);
        self.advance_folder_queue(ctx);
    }

    /// Start the next queued folder switch once the current folder has had a
    /// chance to display its first image.
    pub(super) fn advance_folder_queue(&mut self, ctx: &egui::Context) {
        if self.folder_queue.is_empty() {
            self.folder_queue_since = None;
            return;
        }
        if self.pending_open.is_some() {
            ctx.request_repaint_after(Duration::from_millis(32));
            return;
        }
        let now = Instant::now();
        if let Some(until) = self.folder_dwell_until {
            if now < until {
                ctx.request_repaint_after(until.duration_since(now));
                return;
            }
            self.folder_dwell_until = None;
        }
        let since = *self.folder_queue_since.get_or_insert(now);
        // With no preview yet, `page_loading` stays true until the full first
        // page lands. Wait for it so the folder is visible, but not forever.
        if self.page_loading && !self.placeholder_same_source && since.elapsed() < FOLDER_NAV_WAIT {
            ctx.request_repaint_after(Duration::from_millis(32));
            return;
        }
        let Some(step) = self.folder_queue.pop_front() else {
            self.folder_queue_since = None;
            return;
        };
        self.folder_queue_since = if self.folder_queue.is_empty() {
            None
        } else {
            Some(now)
        };
        self.start_folder_open(ctx, step);
    }

    /// Drop everything still queued by a held `[`/`]`. A single tap (which may
    /// be waiting for the current folder's first page) is left alone.
    pub(super) fn stop_folder_queue(&mut self) {
        self.folder_queue.clear();
        self.folder_queue_since = None;
        self.folder_dwell_until = None;
        if self.folder_open_from_repeat && self.pending_open.take().is_some() {
            // The worker result will be ignored; the displayed folder stays.
            self.open_serial = self.open_serial.wrapping_add(1);
        }
        self.folder_open_from_repeat = false;
    }

    pub(super) fn start_folder_open(&mut self, ctx: &egui::Context, step: isize) {
        let Some(path) = self.source.as_ref().and_then(|source| source.path()) else {
            return;
        };
        let sort = SortMode::from_setting(&self.settings.sort_mode);
        let resume = self.settings.resume_last;
        let base = path.to_path_buf();
        self.folder_open_from_repeat = self.folder_key_repeated;
        // Resolve the sibling on the worker as well: the parent listing on a
        // large SMB share is the slowest part of `[`/`]` navigation.
        self.begin_open(ctx, base.display().to_string(), None, resume, move || {
            let missing = if step < 0 {
                "이전 폴더가 없습니다."
            } else {
                "다음 폴더가 없습니다."
            };
            let target = source::sibling_folder(&base, step).ok_or_else(|| missing.to_owned())?;
            source::open_paths_with_sort(&[target], sort).map_err(|error| error.to_string())
        });
    }

    pub(super) fn page_count(&self) -> usize {
        self.source.as_ref().map(|source| source.len()).unwrap_or(0)
    }

    pub(super) fn toggle_slideshow(&mut self, ctx: &egui::Context) {
        if self.slideshow {
            self.stop_slideshow(ctx);
        } else {
            self.start_slideshow(ctx);
        }
    }

    pub(super) fn start_slideshow(&mut self, ctx: &egui::Context) {
        if self.page_count() < 2 {
            return;
        }
        self.slideshow = true;
        let seconds = self.settings.slideshow_sec.max(2) as u64;
        self.slideshow_next_at = Instant::now() + Duration::from_secs(seconds);
        self.show_toast(ctx, format!("슬라이드쇼 · {seconds}초"));
        ctx.request_repaint_after(Duration::from_secs(seconds));
    }

    pub(super) fn stop_slideshow(&mut self, ctx: &egui::Context) {
        if self.slideshow {
            self.slideshow = false;
            self.show_toast(ctx, "슬라이드쇼 정지");
        }
    }

    pub(super) fn update_slideshow(&mut self, ctx: &egui::Context) {
        if !self.slideshow {
            return;
        }
        if self.page_count() < 2 {
            self.slideshow = false;
            return;
        }
        let now = Instant::now();
        if now >= self.slideshow_next_at {
            // In spread mode the last visible pair starts at len-2 (len-1 for
            // an odd page count), so comparing `current` with `len-1` missed
            // the wrap and only showed the end-of-book toast forever.
            match next_page_index(
                self.current,
                self.page_count(),
                self.spread,
                self.cover_single,
            ) {
                Some(next) => self.go_to(ctx, next),
                None => self.go_to(ctx, 0),
            }
            let seconds = self.settings.slideshow_sec.max(2) as u64;
            self.slideshow_next_at = now + Duration::from_secs(seconds);
        }
        ctx.request_repaint_after(self.slideshow_next_at.saturating_duration_since(now));
    }

    // -------------------------------------------------------------- fullscreen
}

/// Next page index, or `None` when the current page is the end of the source.
fn next_page_index(current: usize, len: usize, spread: bool, cover_single: bool) -> Option<usize> {
    if len == 0 || current >= len {
        return None;
    }
    let next = if !spread {
        current.saturating_add(1)
    } else if cover_single && current == 0 {
        1
    } else {
        current.saturating_add(2)
    };
    (next < len).then_some(next)
}

/// Previous page index, or `None` when the current page is the start of the source.
fn previous_page_index(
    current: usize,
    len: usize,
    spread: bool,
    cover_single: bool,
) -> Option<usize> {
    if len == 0 || current == 0 || current >= len {
        return None;
    }
    let previous = if !spread {
        current - 1
    } else if cover_single {
        if current <= 1 { 0 } else { current - 2 }
    } else {
        current.saturating_sub(2)
    };
    Some(previous)
}

#[cfg(test)]
mod tests {
    use super::{next_page_index, previous_page_index};

    #[test]
    fn page_boundaries_are_reported() {
        assert_eq!(next_page_index(4, 5, false, false), None);
        assert_eq!(previous_page_index(0, 5, false, false), None);
        assert_eq!(next_page_index(3, 5, false, false), Some(4));
        assert_eq!(previous_page_index(1, 5, false, false), Some(0));
    }

    #[test]
    fn spread_navigation_uses_pair_boundaries() {
        assert_eq!(next_page_index(0, 5, true, true), Some(1));
        assert_eq!(next_page_index(1, 5, true, true), Some(3));
        assert_eq!(next_page_index(3, 5, true, true), None);
        assert_eq!(previous_page_index(1, 5, true, true), Some(0));
        assert_eq!(previous_page_index(2, 5, true, false), Some(0));
    }
}
