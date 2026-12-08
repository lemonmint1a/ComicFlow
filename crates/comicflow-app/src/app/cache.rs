//! Split from app.rs: page/thumbnail requests, cache policy and loader polling.

use super::*;
use eframe::egui;

impl ComicFlowApp {
    /// Display a cheap preview while the full page is still decoding. The
    /// preview is not cached and does not complete navigation latency.
    pub(super) fn accept_preview(
        &mut self,
        ctx: &egui::Context,
        index: usize,
        decoded: DecodedPage,
    ) {
        let is_primary = index == self.current;
        let is_secondary = self.secondary_index() == Some(index);
        if !is_primary && !is_secondary {
            return;
        }
        let decode_ms = decoded.stats.decode_ms;
        let result = upload_page(
            ctx,
            index,
            &decoded.image,
            decoded.stats,
            self.texture_limit,
            ToneMapSettings::from_settings(&self.settings),
            self.hdr.as_ref(),
            self.settings.smooth_scaling,
        );
        if let Ok(page) = result {
            if is_primary {
                self.page = Some(page);
                self.page_stale = false;
                // The full decode is still running.
                self.page_loading = true;
                self.load_error = None;
                if !self.first_frame_logged {
                    self.startup_previewed = true;
                    self.startup_decode_ms = decode_ms;
                }
                self.record_preview_latency();
            } else {
                self.secondary = Some(page);
            }
        }
    }

    pub(super) fn accept_page(&mut self, ctx: &egui::Context, index: usize, decoded: DecodedPage) {
        let is_primary = index == self.current;
        let is_secondary = self.secondary_index() == Some(index);
        if decoded.image.may_animate {
            self.anim_pages.insert(index);
        }
        if is_primary {
            self.skip_preview = None;
        }
        let decode_ms = decoded.stats.decode_ms;

        if is_primary || is_secondary {
            match upload_page(
                ctx,
                index,
                &decoded.image,
                decoded.stats,
                self.texture_limit,
                ToneMapSettings::from_settings(&self.settings),
                self.hdr.as_ref(),
                self.settings.smooth_scaling,
            ) {
                Ok(page) => {
                    if is_primary {
                        self.page = Some(page);
                        self.page_stale = false;
                        self.page_loading = false;
                        self.load_error = None;
                        if !self.first_frame_logged && !self.startup_previewed {
                            self.startup_decode_ms = decode_ms;
                        }
                        self.record_nav_latency();
                        self.request_animation(index);
                    } else {
                        self.secondary = Some(page);
                    }
                }
                Err(error) => {
                    if is_primary {
                        self.page_loading = false;
                        self.load_error = Some(error);
                    }
                }
            }
        }
        let mut protect = self.protected_cache_indices();
        if !protect.contains(&index) {
            protect.push(index);
        }
        self.cache.insert(index, decoded, &protect);
        if is_primary {
            self.prefetch_neighbors();
        }
    }

    pub(super) fn accept_redecoded_page(
        &mut self,
        ctx: &egui::Context,
        index: usize,
        target: u64,
        decoded: DecodedPage,
    ) {
        if self.source.is_none() || self.view_mode != ViewMode::Page {
            return;
        }
        let is_primary = index == self.current;
        let is_secondary = self.secondary_index() == Some(index);
        if !is_primary && !is_secondary {
            return;
        }
        let previous_area = if is_primary {
            self.page.as_ref()
        } else {
            self.secondary.as_ref()
        }
        .map(|page| u64::from(page.tex_size.w) * u64::from(page.tex_size.h))
        .unwrap_or(0);
        match upload_page(
            ctx,
            index,
            &decoded.image,
            decoded.stats,
            self.texture_limit,
            ToneMapSettings::from_settings(&self.settings),
            self.hdr.as_ref(),
            self.settings.smooth_scaling,
        ) {
            Ok(page) => {
                let tex_size = page.tex_size;
                let new_area = u64::from(tex_size.w) * u64::from(tex_size.h);
                if new_area <= previous_area {
                    // The decoder's internal scale (notably JPEG DCT) cannot
                    // reach this target. Remember this page's plateau so the
                    // same request is not repeated every frame.
                    self.redecode_plateau.insert(index, (target, new_area));
                } else {
                    self.last_redecode_ms = Some(page.stats.decode_ms);
                    if is_primary {
                        self.page = Some(page);
                        self.page_stale = false;
                        self.load_error = None;
                    } else {
                        self.secondary = Some(page);
                    }
                    // Even when the area grew, a result below the requested
                    // target means another identical request cannot improve it.
                    if new_area < target {
                        self.redecode_plateau.insert(index, (target, new_area));
                    } else {
                        self.redecode_plateau.remove(&index);
                    }
                    // Keep the page cache in sync. Otherwise a tone-mapping
                    // change (retone_visible) restores the old low-resolution
                    // cache entry over the sharper GPU page.
                    let mut protect = self.protected_cache_indices();
                    if !protect.contains(&index) {
                        protect.push(index);
                    }
                    self.cache.insert(index, decoded, &protect);
                }
                tracing::debug!(
                    index,
                    tex = ?tex_size,
                    previous_area,
                    "high-resolution redecode completed"
                );
            }
            Err(error) => {
                if is_primary {
                    self.load_error = Some(error);
                }
            }
        }
    }

    /// Keep the continuous layout metadata in sync for a page whose pixels
    /// came from the cache instead of a fresh decode.
    ///
    /// A tall page above the viewport is often decoded after the placeholder
    /// slot was laid out with the 1.4 aspect guess. Replacing that guess then
    /// pushes everything below it down, so preserve the reader's position by
    /// shifting the scroll offset by the same amount.
    pub(super) fn update_continuous_size(&mut self, index: usize, source: Size) {
        if source.w == 0 {
            return;
        }
        let new_aspect = source.h as f32 / source.w as f32;
        let new_width = Some(source.w as f32);
        let old_aspect = self.continuous.slots.get(index).copied();
        let old_width = self.continuous.widths.get(index).copied().flatten();
        if old_aspect == Some(new_aspect) && old_width == new_width {
            return;
        }

        let width = self.continuous.content_width;
        let gap = self.settings.webtoon_gap as f32;
        let upscale = self.settings.webtoon_upscale;
        let zoom = self.zoom.clamp(0.25, 4.0);
        let layout = |state: &ContinuousState| {
            (width > 0.0).then(|| {
                continuous_layout(&state.slots, &state.widths, width, gap, upscale, zoom).0
            })
        };
        let before = if self.view_mode == ViewMode::Continuous {
            layout(&self.continuous)
        } else {
            None
        };

        if let Some(slot) = self.continuous.slots.get_mut(index) {
            *slot = new_aspect;
        }
        if let Some(slot) = self.continuous.widths.get_mut(index) {
            *slot = new_width;
        }

        let Some(before) = before else {
            return;
        };
        let Some(after) = layout(&self.continuous) else {
            return;
        };
        let (Some((before_y, _, before_h)), Some((_, _, after_h))) =
            (before.get(index), after.get(index))
        else {
            return;
        };
        // A slot's own `y` depends only on the pages before it, so comparing
        // `before_y` with `after_y` never detects its height change. Use the
        // height delta and the slot's position relative to the viewport.
        if self.continuous.entered
            && self.continuous.scroll_to_index.is_none()
            && let Some(adjusted) = adjusted_continuous_scroll(
                self.continuous
                    .pending_scroll
                    .unwrap_or(self.continuous.scroll_offset),
                *before_y,
                *before_h,
                *after_h,
            )
        {
            // `ScrollArea` keeps its own offset; only `pending_scroll` is
            // passed through `vertical_scroll_offset` and actually moves the
            // viewport. Updating `scroll_offset` alone was overwritten at the
            // end of the frame by the old `viewport.min.y`.
            self.continuous.pending_scroll = Some(adjusted);
            self.continuous.scroll_offset = adjusted;
        }
    }

    pub(super) fn accept_continuous_page(
        &mut self,
        _ctx: &egui::Context,
        index: usize,
        decoded: DecodedPage,
    ) {
        self.update_continuous_size(index, decoded.stats.source);
        if index == self.current {
            self.page_loading = false;
            self.load_error = None;
            if !self.first_frame_logged {
                // Continuous mode bypasses `accept_page`; record the same
                // startup metric when its first streamed page arrives.
                self.startup_previewed = false;
                self.startup_decode_ms = decoded.stats.decode_ms;
            }
        }
        let mut protect = self.protected_cache_indices();
        if !protect.contains(&index) {
            protect.push(index);
        }
        self.cache.insert(index, decoded, &protect);
    }

    pub(super) fn show_cached(&mut self, ctx: &egui::Context, index: usize) {
        let Some(decoded) = self.cache.take(index) else {
            return;
        };
        if decoded.image.may_animate {
            self.anim_pages.insert(index);
        }
        match upload_page(
            ctx,
            index,
            &decoded.image,
            decoded.stats,
            self.texture_limit,
            ToneMapSettings::from_settings(&self.settings),
            self.hdr.as_ref(),
            self.settings.smooth_scaling,
        ) {
            Ok(page) => {
                if index == self.current {
                    self.page = Some(page);
                    self.page_stale = false;
                    self.page_loading = false;
                    self.load_error = None;
                    self.record_nav_latency();
                    self.request_animation(index);
                } else if self.secondary_index() == Some(index) {
                    self.secondary = Some(page);
                }
                let mut protect = self.protected_cache_indices();
                if !protect.contains(&index) {
                    protect.push(index);
                }
                self.cache.insert(index, decoded, &protect);
            }
            Err(error) => {
                if index == self.current {
                    self.page_loading = false;
                    self.load_error = Some(error);
                }
            }
        }
    }

    pub(super) fn request_page(&mut self, index: usize) {
        self.request_page_with_priority(index, LoadPriority::Foreground);
    }

    pub(super) fn request_page_prefetch(&mut self, index: usize) {
        self.request_page_with_priority(index, LoadPriority::Prefetch);
    }

    pub(super) fn request_page_with_priority(&mut self, index: usize, priority: LoadPriority) {
        if !self.page_inflight.insert(index) {
            return;
        }
        let Some(source) = self.source.clone() else {
            self.page_inflight.remove(&index);
            return;
        };
        // Page textures are uploaded as 2048px tiles, so the decode is not
        // limited by the single-GPU-texture dimension. Keeping the old
        // `max_texture_dim` cap shrank a tall webtoon's width (and its text)
        // even though the upload path could handle the full image.
        let (max_pixels, max_side) = if self.view_mode == ViewMode::Continuous {
            (CONTINUOUS_MAX_PIXELS, CONTINUOUS_MAX_SIDE)
        } else {
            (self.fit_pixel_budget(), CONTINUOUS_MAX_SIDE)
        };
        self.loader.request(
            LoadKind::Page,
            self.generation,
            priority,
            index,
            source,
            max_pixels,
            max_side,
        );
    }

    pub(super) fn request_animation(&mut self, index: usize) {
        if self.anim_inflight == Some(index) {
            return;
        }
        // The page decode records whether the encoded bytes carry an animation
        // track, so renamed animated files are played too.
        if !self.anim_pages.contains(&index) {
            return;
        }
        let Some(source) = self.source.clone() else {
            return;
        };
        self.anim_inflight = Some(index);
        self.loader.request(
            LoadKind::Animation,
            self.generation,
            LoadPriority::Foreground,
            index,
            source,
            FIT_MAX_PIXELS,
            self.texture_limit,
        );
    }

    pub(super) fn request_thumbnail(&mut self, index: usize) {
        if self.thumbnails.contains(index)
            || self.thumb_failed.contains(&index)
            || self.thumb_inflight.contains(&index)
            || self.thumb_inflight.len() >= MAX_THUMB_INFLIGHT
        {
            return;
        }
        let Some(source) = self.source.clone() else {
            return;
        };
        self.thumb_inflight.insert(index);
        self.loader.request(
            LoadKind::Thumbnail,
            self.generation,
            LoadPriority::Thumbnail,
            index,
            source,
            THUMB_MAX_PIXELS,
            THUMB_MAX_SIDE,
        );
    }

    /// Indices the cache must not evict: the visible page and the prefetch
    /// window around it. Without this, a full byte budget evicts the pages that
    /// were just prefetched for the next/previous turn.
    pub(super) fn protected_cache_indices(&self) -> Vec<usize> {
        let depth = self.settings.prefetch.max(0) as usize;
        // Spread navigation advances by two pages, so protecting only
        // current±1 left the page just prefetched for the next turn outside
        // the protected window.
        let step = if self.spread { 2 } else { 1 };
        let span = depth.saturating_mul(step).saturating_add(step);
        let mut protect = Vec::with_capacity(span.saturating_mul(2).saturating_add(1));
        protect.push(self.current);
        if let Some(source) = self.source.as_ref() {
            let len = source.len();
            for offset in 1..=span {
                if self.current >= offset {
                    protect.push(self.current - offset);
                }
                if self.current.saturating_add(offset) < len {
                    protect.push(self.current + offset);
                }
            }
        }
        protect
    }

    pub(super) fn prefetch_neighbors(&mut self) {
        let Some(source) = self.source.as_ref() else {
            return;
        };
        let len = source.len();
        let current = self.current;
        let step = if self.spread { 2 } else { 1 };
        let depth = self.settings.prefetch.max(0) as usize;
        if depth == 0 {
            return;
        }
        let mut requests = Vec::new();

        for level in 1..=depth {
            for direction in [1isize, -1] {
                let offset = direction * (level * step) as isize;
                let Some(index) = current.checked_add_signed(offset) else {
                    continue;
                };
                if index >= len || self.cache.contains(index) || self.page_inflight.contains(&index)
                {
                    continue;
                }
                // RAW/HDR neighbours are expensive (hundreds of MB while
                // demosaicing). Decode them on demand instead of prefetching.
                if self.is_heavy_page(index) {
                    continue;
                }
                requests.push(index);
            }
        }

        for index in requests {
            self.request_page_prefetch(index);
        }
    }

    /// RAW, HDR and WIC (AVIF) pages are decoded on demand. AVIF still goes
    /// through Windows codecs, which allocate several hundred MB of transient
    /// decoder memory, so speculative neighbours are not worth the peak. HEIC
    /// uses the pure-Rust decoder (~130 MB) and is prefetched normally.
    pub(super) fn is_heavy_page(&self, index: usize) -> bool {
        let Some(name) = self
            .source
            .as_ref()
            .and_then(|source| source.page_name(index))
        else {
            return false;
        };
        let ext = formats::ext_of(name);
        formats::is_raw_name_ext(&ext)
            || matches!(
                ext.as_str(),
                ".exr"
                    | ".hdr"
                    | ".rgbe"
                    | ".pic"
                    | ".pfm"
                    | ".jxr"
                    | ".wdp"
                    | ".hdp"
                    | ".avif"
                    | ".avifs"
            )
    }

    /// Release decoded-page and thumbnail caches, then ask Windows to trim the
    /// working set. The visible page textures stay on screen; the next page turn
    /// simply decodes again.
    pub(super) fn trim_memory(&mut self, ctx: &egui::Context) {
        let (cache_bytes, spill_ram) =
            page_cache_config(self.settings.cache_mb, self.settings.mmap_cache);
        self.cache = PageCache::new_with_spill(cache_bytes, spill_ram);
        self.thumbnails = ThumbnailCache::new(THUMB_CACHE_ENTRIES);
        if self.view_mode == ViewMode::Page {
            self.continuous.pages.clear();
            self.continuous.visible.clear();
            self.continuous.failed.clear();
        } else {
            // Keep only the pages currently drawn in continuous mode.
            let visible = self.continuous.visible.clone();
            let current = self.current;
            self.continuous
                .pages
                .retain(|index, _| visible.contains(index) || *index == current);
        }
        crate::win32::trim_working_set();
        self.show_toast(ctx, "메모리 정리됨");
        ctx.request_repaint();
    }

    /// Release only the decoded-page cache after the configured idle period.
    /// Visible page textures and the sidebar stay on screen.
    pub(super) fn release_page_cache(&mut self) {
        let (cache_bytes, spill_ram) =
            page_cache_config(self.settings.cache_mb, self.settings.mmap_cache);
        self.cache = PageCache::new_with_spill(cache_bytes, spill_ram);
        crate::win32::trim_working_set();
    }

    pub(super) fn update_idle_cache(&mut self, ctx: &egui::Context) {
        let active = ctx.input(|input| !input.events.is_empty());
        if active {
            self.last_input_at = Instant::now();
            self.idle_trimmed = false;
        }
        let seconds = self.settings.idle_cache_sec;
        if seconds <= 0 || self.idle_trimmed {
            return;
        }
        if self.last_input_at.elapsed() >= Duration::from_secs(seconds as u64)
            && self.page_inflight.is_empty()
            && self.anim_inflight.is_none()
            && !self.continuous.loading
            && self.cache.bytes() > 0
        {
            self.release_page_cache();
            self.idle_trimmed = true;
        } else if self.cache.bytes() > 0 {
            // Wake at the actual expiry time. The old one-second cap kept the
            // event loop (and the GPU) awake for the entire idle timeout.
            let remaining =
                Duration::from_secs(seconds as u64).saturating_sub(self.last_input_at.elapsed());
            ctx.request_repaint_after(remaining);
        }
    }

    /// Track how long the current "loading" state has been visible so painting
    /// can delay the dim/label until the turn is clearly not instant.
    pub(super) fn update_loading_state(&mut self) {
        if self.page_loading {
            if self.loading_since.is_none() {
                self.loading_since = Some(Instant::now());
            }
        } else {
            self.loading_since = None;
        }
    }

    pub(super) fn poll_loader(&mut self, ctx: &egui::Context) {
        while let Some(result) = self.loader.try_recv() {
            let current_generation = result.generation == self.generation;
            match result.kind {
                LoadKind::Page => {
                    // A result from the previous source must not remove the
                    // new source's in-flight marker for the same page index.
                    if !current_generation {
                        continue;
                    }
                    let is_preview = matches!(&result.result, Ok(Loaded::Preview(_)));
                    if !is_preview {
                        self.page_inflight.remove(&result.index);
                    }
                    if !self.page_wanted(result.index) {
                        continue;
                    }
                    if is_preview && self.skip_preview == Some(result.index) {
                        // The startup preview is already displayed; only the
                        // full-resolution result is still useful.
                        self.skip_preview = None;
                        continue;
                    }
                    match result.result {
                        Ok(Loaded::Preview(decoded)) => {
                            if self.view_mode == ViewMode::Page {
                                self.accept_preview(ctx, result.index, decoded);
                            }
                        }
                        Ok(Loaded::Page(decoded)) => {
                            if self.view_mode == ViewMode::Continuous {
                                self.accept_continuous_page(ctx, result.index, decoded);
                                continue;
                            }
                            self.accept_page(ctx, result.index, decoded);
                        }
                        Ok(_) => {}
                        Err(message) => {
                            if self.view_mode == ViewMode::Continuous
                                && self.continuous.visible.contains(&result.index)
                            {
                                self.continuous.failed.insert(result.index);
                                self.show_toast(ctx, format!("페이지 로드 실패: {message}"));
                            }
                            if result.index == self.current {
                                self.page_loading = false;
                                self.load_error = Some(message);
                            } else if self.secondary_index() == Some(result.index) {
                                self.secondary = None;
                            }
                        }
                    }
                }
                LoadKind::Redecode => {
                    let Some((_expected_index, target)) = take_matching_redecode(
                        &mut self.redecode_inflight,
                        current_generation,
                        result.index,
                    ) else {
                        continue;
                    };
                    if self.source.is_none()
                        || self.view_mode != ViewMode::Page
                        || (result.index != self.current
                            && self.secondary_index() != Some(result.index))
                    {
                        continue;
                    }
                    match result.result {
                        Ok(Loaded::Page(decoded)) => {
                            self.accept_redecoded_page(ctx, result.index, target, decoded);
                        }
                        Ok(_) => {}
                        Err(message) => {
                            self.load_error = Some(message);
                        }
                    }
                }
                LoadKind::Animation => {
                    if !current_generation {
                        continue;
                    }
                    if self.anim_inflight == Some(result.index) {
                        self.anim_inflight = None;
                    }
                    if result.index != self.current {
                        continue;
                    }
                    match result.result {
                        Ok(Loaded::Animation(Some(animation))) => {
                            self.start_animation(ctx, result.index, animation);
                        }
                        Ok(Loaded::Animation(None)) => {}
                        Ok(_) => {}
                        Err(message) => {
                            self.show_toast(ctx, format!("애니메이션 디코드 실패: {message}"));
                        }
                    }
                }
                LoadKind::Thumbnail => {
                    if !current_generation {
                        continue;
                    }
                    self.thumb_inflight.remove(&result.index);
                    match result.result {
                        Ok(Loaded::Thumbnail(image)) => {
                            match upload_thumbnail(ctx, result.index, &image) {
                                Ok(texture) => self.thumbnails.insert(result.index, texture),
                                Err(_) => {
                                    self.thumb_failed.insert(result.index);
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(_) => {
                            self.thumb_failed.insert(result.index);
                        }
                    }
                }
            }
        }

        if self.page_loading
            || !self.page_inflight.is_empty()
            || self.redecode_inflight.is_some()
            || !self.thumb_inflight.is_empty()
            || self.anim_inflight.is_some()
            || self.continuous.loading
        {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }
}

/// Consume a Redecode result only when it belongs to the current generation
/// and to the request tracked by `redecode_inflight`.
///
/// A delayed result from the previous folder can have the same page index as
/// the new folder's request. Checking generation and the expected index before
/// touching the `Option` keeps the new request alive in that case.
fn take_matching_redecode(
    inflight: &mut Option<(usize, u64)>,
    current_generation: bool,
    result_index: usize,
) -> Option<(usize, u64)> {
    if !current_generation {
        return None;
    }
    let (expected_index, target) = (*inflight)?;
    if expected_index != result_index {
        return None;
    }
    *inflight = None;
    Some((expected_index, target))
}

/// Re-anchor the continuous viewport after one slot's height changes.
///
/// `before_y` is the slot's top coordinate, which does not change when its own
/// content is measured. If the slot is entirely above the viewport, shift the
/// scroll by the height delta; if the viewport starts inside the slot, keep the
/// same fractional position within it.
fn adjusted_continuous_scroll(
    base: f32,
    before_y: f32,
    before_h: f32,
    after_h: f32,
) -> Option<f32> {
    let delta = after_h - before_h;
    if delta.abs() <= 0.5 || before_h <= 0.0 {
        return None;
    }
    if before_y + before_h <= base {
        Some((base + delta).max(0.0))
    } else if before_y < base {
        let ratio = (base - before_y) / before_h;
        Some((before_y + ratio * after_h).max(0.0))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{adjusted_continuous_scroll, take_matching_redecode};

    #[test]
    fn stale_generation_does_not_consume_the_live_request() {
        let mut inflight = Some((0, 8_000_000));
        assert_eq!(take_matching_redecode(&mut inflight, false, 0), None);
        assert_eq!(inflight, Some((0, 8_000_000)));
    }

    #[test]
    fn continuous_scroll_tracks_the_changed_slot_height() {
        // The slot is entirely above the viewport: shift by its height delta.
        assert_eq!(
            adjusted_continuous_scroll(200.0, 0.0, 100.0, 150.0),
            Some(250.0)
        );
        // The viewport starts halfway through the slot: preserve that ratio.
        assert_eq!(
            adjusted_continuous_scroll(50.0, 0.0, 100.0, 200.0),
            Some(100.0)
        );
        // A slot below the viewport does not move it.
        assert_eq!(adjusted_continuous_scroll(200.0, 300.0, 100.0, 200.0), None);
        // An unchanged/decrease under the threshold is ignored.
        assert_eq!(adjusted_continuous_scroll(200.0, 0.0, 100.0, 100.2), None);
    }

    #[test]
    fn matching_result_consumes_only_its_request() {
        let mut inflight = Some((7, 4_000_000));
        assert_eq!(
            take_matching_redecode(&mut inflight, true, 7),
            Some((7, 4_000_000))
        );
        assert_eq!(inflight, None);
    }

    #[test]
    fn another_page_does_not_consume_the_request() {
        let mut inflight = Some((3, 2_000_000));
        assert_eq!(take_matching_redecode(&mut inflight, true, 4), None);
        assert_eq!(inflight, Some((3, 2_000_000)));
    }
}
