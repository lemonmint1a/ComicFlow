//! Split from app.rs: user commands: view toggles, dialogs, fullscreen, bookmarks and settings apply.

use super::*;
use eframe::egui;

impl ComicFlowApp {
    /// Zoom range for the active view. Page mode allows deep pixel-peeping;
    /// the continuous layout is bounded to the range it actually renders, so
    /// zooming past 4x then back produced a dead travel zone.
    pub(super) fn zoom_limits(&self) -> (f32, f32) {
        match self.view_mode {
            ViewMode::Continuous => (0.25, 4.0),
            ViewMode::Page => (0.05, 64.0),
        }
    }

    pub(super) fn clamp_zoom(&mut self) {
        let (min, max) = self.zoom_limits();
        self.zoom = self.zoom.clamp(min, max);
    }

    pub(super) fn zoom_by(&mut self, factor: f32) {
        let (min, max) = self.zoom_limits();
        self.zoom = (self.zoom * factor).clamp(min, max);
    }

    pub(super) fn toggle_view_mode(&mut self, ctx: &egui::Context) {
        self.view_mode = match self.view_mode {
            ViewMode::Page => ViewMode::Continuous,
            ViewMode::Continuous => ViewMode::Page,
        };
        self.clamp_zoom();
        self.settings.continuous = self.view_mode == ViewMode::Continuous;
        self.mark_dirty();
        self.animation = None;
        match self.view_mode {
            ViewMode::Continuous => {
                self.continuous.entered = false;
                self.continuous.scroll_to_index = Some(self.current);
                self.ensure_continuous_slots();
                self.show_toast(ctx, "연속 보기");
            }
            ViewMode::Page => {
                // Continuous textures are not drawn in page mode; release them
                // now instead of waiting for the next source change.
                self.continuous.pages.clear();
                self.continuous.visible.clear();
                self.continuous.failed.clear();
                self.continuous.loading = false;
                self.show_toast(ctx, "한 페이지 보기");
                self.update_loader_window();
                if self.page.as_ref().map(|page| page.index) != Some(self.current) {
                    self.page_loading = true;
                    if self.cache.contains(self.current) {
                        self.show_cached(ctx, self.current);
                    } else {
                        self.request_page(self.current);
                    }
                }
                self.request_secondary(ctx);
                self.prefetch_neighbors();
                self.request_animation(self.current);
            }
        }
    }

    pub(super) fn toggle_spread(&mut self, ctx: &egui::Context) {
        self.spread = !self.spread;
        self.settings.spread = self.spread;
        self.mark_dirty();
        if self.spread {
            // Spread mode pairs pages from an even index. Moving from an odd
            // page changes the primary index, so the new pair (not just the
            // secondary page) has to be requested; otherwise the canvas has no
            // image for the primary slot and keeps the old page as a
            // placeholder until the next navigation.
            self.current = self.normalize_index(self.current);
            self.secondary = None;
            self.go_to(ctx, self.current);
            self.show_toast(ctx, "두 페이지 스프레드");
        } else {
            self.secondary = None;
            self.update_loader_window();
            self.show_toast(ctx, "한 페이지");
        }
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
        self.remember_current();
    }

    pub(super) fn toggle_direction(&mut self, ctx: &egui::Context) {
        self.direction = match self.direction {
            ReadingDirection::Ltr => ReadingDirection::Rtl,
            ReadingDirection::Rtl => ReadingDirection::Ltr,
        };
        self.settings.direction = self.direction.as_setting().to_owned();
        self.mark_dirty();
        let label = match self.direction {
            ReadingDirection::Ltr => "왼쪽 → 오른쪽",
            ReadingDirection::Rtl => "오른쪽 → 왼쪽",
        };
        self.show_toast(ctx, format!("읽기 방향: {label}"));
    }

    pub(super) fn toggle_thumbnails(&mut self, ctx: &egui::Context) {
        self.show_thumbnails = !self.show_thumbnails;
        self.settings.thumbnail_sidebar = self.show_thumbnails;
        if !self.show_thumbnails {
            // Drop the sidebar texture cache; it is rebuilt lazily when shown.
            self.thumbnails = ThumbnailCache::new(THUMB_CACHE_ENTRIES);
            self.thumb_inflight.clear();
        }
        self.mark_dirty();
        self.show_toast(
            ctx,
            if self.show_thumbnails {
                "썸네일 패널 켬"
            } else {
                "썸네일 패널 끔"
            },
        );
    }

    pub(super) fn toggle_checkerboard(&mut self, ctx: &egui::Context) {
        self.checkerboard = !self.checkerboard;
        self.settings.bg_mode = if self.checkerboard {
            "checker".to_owned()
        } else {
            "solid".to_owned()
        };
        self.mark_dirty();
        self.show_toast(
            ctx,
            if self.checkerboard {
                "체커보드 배경"
            } else {
                "단색 배경"
            },
        );
    }

    pub(super) fn set_fit(&mut self, ctx: &egui::Context, mode: FitMode) {
        self.fit_mode = mode;
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
        self.settings.fit_mode = mode.as_setting().to_owned();
        self.mark_dirty();
        self.show_toast(ctx, mode.label());
    }

    pub(super) fn set_interpolation(&mut self, ctx: &egui::Context, key: &'static str) {
        if self.settings.interpolation == key {
            return;
        }
        self.settings.interpolation = key.to_owned();
        self.settings.smooth_scaling = key != "nearest";
        decode::set_interpolation(key);
        self.refilter_pages(ctx);
        self.mark_dirty();
        self.show_toast(ctx, format!("보간 필터 · {}", interpolation_label(key)));
    }

    /// Existing cached pages were decoded with the previous resampler. Drop
    /// them and request the current page again so a filter change is visible
    /// immediately instead of only after leaving and returning to the page.
    fn refilter_pages(&mut self, ctx: &egui::Context) {
        if self.source.is_none() {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        self.loader.set_generation(self.generation);
        let (cache_bytes, spill_ram) =
            page_cache_config(self.settings.cache_mb, self.settings.mmap_cache);
        self.cache = PageCache::new_with_spill(cache_bytes, spill_ram);
        self.page = None;
        self.secondary = None;
        self.animation = None;
        self.page_stale = false;
        self.page_loading = true;
        self.page_inflight.clear();
        // The generation bump also makes in-flight thumbnail/redecode results
        // stale; clear their markers so the new generation can request the same
        // index again.
        self.thumb_inflight.clear();
        self.anim_inflight = None;
        self.redecode_target = None;
        self.redecode_inflight = None;
        self.redecode_plateau.clear();
        self.last_redecode_ms = None;
        self.continuous.pages.clear();
        self.continuous.failed.clear();
        self.continuous.entered = false;
        self.request_page(self.current);
        if self.view_mode == ViewMode::Page {
            self.request_secondary(ctx);
        } else {
            self.continuous.scroll_to_index = Some(self.current);
        }
        ctx.request_repaint();
    }

    pub(super) fn open_settings(&mut self, ctx: &egui::Context) {
        if let Some(win) = &self.settings_window {
            // Safe way to bring an existing child window forward: never
            // enumerate native windows from the UI thread (that deadlocked
            // when the winit thread was waiting on this thread).
            ctx.send_viewport_cmd_to(win.id, egui::ViewportCommand::Focus);
        } else {
            self.settings_window = Some(SettingsWindow::new(
                chrome::SettingsDialog::new(&self.settings),
                child_window_position(ctx),
            ));
        }
        ctx.request_repaint();
    }

    pub(super) fn open_shortcuts(&mut self, ctx: &egui::Context) {
        if let Some(win) = &self.shortcuts_window {
            ctx.send_viewport_cmd_to(win.id, egui::ViewportCommand::Focus);
        }
        self.shortcuts_open = true;
        ctx.request_repaint();
    }

    pub(super) fn open_file_dialog(&mut self, ctx: &egui::Context, folder: bool) {
        self.spawn_open_dialog(ctx, folder, false);
    }

    pub(super) fn open_files_dialog(&mut self, ctx: &egui::Context) {
        self.spawn_open_dialog(ctx, false, true);
    }

    /// Native dialogs block the calling thread. Keep them off the render
    /// thread so the window stays responsive while the user browses a slow
    /// network location.
    fn spawn_open_dialog(&mut self, ctx: &egui::Context, folder: bool, multiple: bool) {
        if self.dialog_rx.is_some() {
            return;
        }
        let directory = self.last_dir();
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("comicflow-file-dialog".to_owned())
            .spawn(move || {
                let dialog = rfd::FileDialog::new().set_directory(directory);
                let paths = if folder {
                    dialog
                        .set_title("폴더 열기")
                        .pick_folder()
                        .into_iter()
                        .collect::<Vec<_>>()
                } else if multiple {
                    dialog
                        .set_title("여러 파일 열기")
                        .add_filter("지원하는 모든 파일", &file_filter_extensions())
                        .add_filter("모든 파일", &["*"])
                        .pick_files()
                        .unwrap_or_default()
                } else {
                    dialog
                        .set_title("이미지 / 만화 열기")
                        .add_filter("지원하는 모든 파일", &file_filter_extensions())
                        .add_filter("모든 파일", &["*"])
                        .pick_file()
                        .into_iter()
                        .collect::<Vec<_>>()
                };
                let _ = tx.send(paths);
            });
        match spawned {
            Ok(_) => {
                self.dialog_rx = Some(rx);
                ctx.request_repaint();
            }
            Err(error) => self.show_toast(ctx, format!("파일 대화상자를 열지 못했습니다: {error}")),
        }
    }

    pub(super) fn poll_open_dialog(&mut self, ctx: &egui::Context) {
        let Some(receiver) = self.dialog_rx.as_ref() else {
            return;
        };
        match receiver.try_recv() {
            Ok(paths) => {
                self.dialog_rx = None;
                if !paths.is_empty() {
                    self.open_paths_async(ctx, paths, None);
                }
            }
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
            Err(TryRecvError::Disconnected) => {
                self.dialog_rx = None;
            }
        }
    }

    pub(super) fn last_dir(&self) -> PathBuf {
        if !self.settings.last_dir.is_empty() {
            PathBuf::from(&self.settings.last_dir)
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        }
    }

    // --------------------------------------------------------------- slideshow
    pub(super) fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        if self.fullscreen {
            self.exit_fullscreen(ctx);
        } else {
            self.enter_fullscreen(ctx);
        }
    }

    pub(super) fn enter_fullscreen(&mut self, ctx: &egui::Context) {
        if self.source.is_none() {
            return;
        }
        self.fullscreen = true;
        self.ui_visible = true;
        self.ui_pinned_hidden = false;
        self.ui_hide_at = Some(Instant::now() + OVERLAY_HIDE_DELAY);
        self.set_cursor_visible(ctx, true);
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
        self.show_toast(
            ctx,
            "전체 화면 · 가운데 클릭: 툴바 고정 숨김 · F11/Esc 종료",
        );
    }

    pub(super) fn exit_fullscreen(&mut self, ctx: &egui::Context) {
        if !self.fullscreen {
            return;
        }
        self.fullscreen = false;
        self.ui_visible = true;
        self.ui_pinned_hidden = false;
        self.ui_hide_at = None;
        self.overlay_click_at = None;
        self.set_cursor_visible(ctx, true);
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
    }

    pub(super) fn show_overlay(&mut self, ctx: &egui::Context) {
        self.ui_visible = true;
        self.ui_hide_at = Some(Instant::now() + OVERLAY_HIDE_DELAY);
        self.set_cursor_visible(ctx, true);
    }

    pub(super) fn set_cursor_visible(&mut self, ctx: &egui::Context, visible: bool) {
        if self.cursor_hidden == !visible {
            return;
        }
        self.cursor_hidden = !visible;
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(visible));
    }

    pub(super) fn update_overlay(&mut self, ctx: &egui::Context) {
        if !self.fullscreen {
            self.overlay_click_at = None;
            return;
        }
        if let Some((at, was_hidden)) = self.overlay_click_at {
            if at.elapsed() >= CENTER_CLICK_DELAY {
                self.overlay_click_at = None;
                self.toggle_overlay_pin(ctx, was_hidden);
            } else {
                ctx.request_repaint_after(CENTER_CLICK_DELAY.saturating_sub(at.elapsed()));
            }
        }
        if self.ui_pinned_hidden {
            // The bars stay hidden until the next centre click, but the cursor
            // should still auto-hide after inactivity. Any pointer movement
            // reveals it again so the centre is easy to find.
            self.ui_visible = false;
            let pointer_moved = ctx.input(|input| {
                input.pointer.delta() != egui::Vec2::ZERO || input.pointer.any_click()
            });
            if pointer_moved {
                self.set_cursor_visible(ctx, true);
                self.ui_hide_at = Some(Instant::now() + OVERLAY_HIDE_DELAY);
                ctx.request_repaint_after(OVERLAY_HIDE_DELAY);
            } else if let Some(at) = self.ui_hide_at {
                if Instant::now() >= at {
                    self.set_cursor_visible(ctx, false);
                    self.ui_hide_at = None;
                } else {
                    ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
                }
            } else if !self.cursor_hidden {
                // Once the cursor is hidden there is no pointer to reveal;
                // re-arming the timer here scheduled a repaint every 2.2 s
                // forever while the pinned toolbar stayed hidden.
                self.ui_hide_at = Some(Instant::now() + OVERLAY_HIDE_DELAY);
                ctx.request_repaint_after(OVERLAY_HIDE_DELAY);
            }
            return;
        }
        let activity = ctx.input(|input| {
            input.pointer.delta() != egui::Vec2::ZERO
                || input.pointer.any_click()
                || input.smooth_scroll_delta != egui::Vec2::ZERO
        });
        if activity {
            self.show_overlay(ctx);
        }
        if self.settings_window.is_some()
            || self.shortcuts_open
            || self.bookmarks_open
            || self.jump_dialog.open
            || self.context_menu.is_some()
            || self.hdr_open
        {
            self.show_overlay(ctx);
            return;
        }
        if let Some(pointer) = ctx.input(|input| input.pointer.hover_pos())
            && (pointer.y < 72.0 || pointer.y > ctx.content_rect().bottom() - 72.0)
        {
            self.show_overlay(ctx);
            return;
        }
        if !self.settings.hide_ui_fullscreen {
            self.ui_visible = true;
            self.set_cursor_visible(ctx, true);
            self.ui_hide_at = None;
            return;
        }
        if self.ui_visible {
            let Some(at) = self.ui_hide_at else {
                self.ui_hide_at = Some(Instant::now() + OVERLAY_HIDE_DELAY);
                ctx.request_repaint_after(OVERLAY_HIDE_DELAY);
                return;
            };
            if Instant::now() >= at {
                self.ui_visible = false;
                self.ui_hide_at = None;
                self.set_cursor_visible(ctx, false);
            } else {
                ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
            }
        }
    }

    /// Hide/show the fullscreen toolbars from a click in the middle of the
    /// viewer. Hiding pins them away so page turns, wheel input and pointer
    /// movement no longer reveal them; showing again restores auto-hide.
    pub(super) fn toggle_overlay_pin(&mut self, ctx: &egui::Context, was_hidden: bool) {
        if !self.fullscreen {
            return;
        }
        // The click already made the bars visible (`show_overlay`), so use the
        // state captured before that click rather than the current visibility.
        if !was_hidden {
            self.ui_pinned_hidden = true;
            self.ui_visible = false;
            self.ui_hide_at = None;
            // Keep the pointer visible so the centre stays easy to hit.
            self.set_cursor_visible(ctx, true);
            self.show_toast(ctx, "툴바 숨김 · 가운데 클릭으로 다시 표시");
        } else {
            self.ui_pinned_hidden = false;
            self.show_overlay(ctx);
        }
        ctx.request_repaint();
    }

    /// A centre click in fullscreen toggles the pinned toolbars. Clicks on the
    /// toolbars, menus or dialogs are left to those widgets.
    pub(super) fn handle_overlay_click(&mut self, ctx: &egui::Context) {
        if !self.fullscreen || self.source.is_none() {
            return;
        }
        if self.settings_window.is_some()
            || self.shortcuts_open
            || self.bookmarks_open
            || self.jump_dialog.open
            || self.context_menu.is_some()
            || self.hdr_open
        {
            return;
        }
        let clicked = ctx.input(|input| {
            input.pointer.primary_clicked()
                && !input
                    .pointer
                    .button_double_clicked(egui::PointerButton::Primary)
        });
        if !clicked {
            return;
        }
        let Some(pointer) = ctx.input(|input| input.pointer.interact_pos()) else {
            return;
        };
        let rect = ctx.content_rect();
        if !rect.is_positive() || !rect.contains(pointer) {
            return;
        }
        // Leave the fullscreen top/bottom bars (and the toast) to their own
        // widgets; only the middle of the viewer toggles them.
        // (`is_pointer_over_egui` cannot help here: in fullscreen the whole
        // window is one egui area.)
        // The thumbnail panel is inside the content rect and can overlap the
        // centre zone, especially in a narrow window. Do not queue a toolbar
        // action for a click on the sidebar.
        if self.show_thumbnails && pointer.x >= rect.right() - self.settings.sidebar_width as f32 {
            return;
        }
        let band = 72.0_f32.min(rect.height() * 0.25);
        if click_zone(pointer.x, rect, self.settings.click_nav_zone) != ClickZone::Center
            || pointer.y < rect.top() + band
            || pointer.y > rect.bottom() - band
        {
            return;
        }
        // Defer the pin toggle until the double-click window has passed. If
        // this click is the first half of a double-click, the canvas handler
        // clears the pending action before it fires. Remember the state before
        // the click reveals the bars, since update_overlay runs in this frame.
        let was_hidden = !self.ui_visible || self.ui_pinned_hidden;
        self.overlay_click_at = Some((Instant::now(), was_hidden));
        ctx.request_repaint_after(CENTER_CLICK_DELAY);
    }

    // --------------------------------------------------------------- bookmarks
    pub(super) fn bookmarks_for_current(&self) -> Vec<usize> {
        self.source_key()
            .map(|key| self.settings.bookmarks_for(&key))
            .unwrap_or_default()
    }

    pub(super) fn current_bookmarked(&self) -> bool {
        self.source_key()
            .map(|key| self.settings.is_bookmarked(&key, self.current))
            .unwrap_or(false)
    }

    pub(super) fn toggle_bookmark(&mut self, ctx: &egui::Context) {
        let Some(key) = self.source_key() else {
            return;
        };
        let added = self.settings.toggle_bookmark(&key, self.current);
        self.mark_dirty();
        self.show_toast(
            ctx,
            if added {
                "북마크에 추가했습니다."
            } else {
                "북마크를 해제했습니다."
            },
        );
    }

    pub(super) fn clear_bookmarks(&mut self, ctx: &egui::Context) {
        if let Some(key) = self.source_key() {
            self.settings.clear_bookmarks(&key);
            self.mark_dirty();
            self.show_toast(ctx, "북마크를 모두 지웠습니다.");
        }
    }

    // ---------------------------------------------------------------- settings
    /// Match the native title bar to the active palette (light or dark).
    pub(super) fn apply_title_bar_theme(&mut self) {
        let wanted = theme::is_dark();
        if self.title_bar_dark == Some(wanted) || self.hwnd == 0 {
            return;
        }
        self.dark_title = win32::set_dark_title_bar(self.hwnd, wanted);
        self.title_bar_dark = Some(wanted);
    }

    pub(super) fn apply_settings(&mut self, ctx: &egui::Context, next: Settings) {
        let previous = std::mem::replace(&mut self.settings, next);
        self.settings.sanitize();
        let filter_changed = previous.interpolation != self.settings.interpolation;
        decode::set_interpolation(&self.settings.interpolation);
        theme::install(ctx, &self.settings.theme);
        theme::set_accent(ctx, &self.settings.accent);
        self.apply_title_bar_theme();

        if page_cache_bytes(previous.cache_mb) != page_cache_bytes(self.settings.cache_mb)
            || previous.mmap_cache != self.settings.mmap_cache
        {
            let (cache_bytes, spill_ram) =
                page_cache_config(self.settings.cache_mb, self.settings.mmap_cache);
            self.cache = PageCache::new_with_spill(cache_bytes, spill_ram);
        }
        self.checkerboard = self.settings.bg_mode == "checker";
        self.show_thumbnails = self.settings.thumbnail_sidebar;
        self.cover_single = self.settings.cover_alone;
        self.fit_mode = FitMode::from_setting(&self.settings.fit_mode);
        self.direction = ReadingDirection::from_setting(&self.settings.direction);
        self.spread = self.settings.spread;

        if previous.hdr_output != self.settings.hdr_output {
            if self.hdr_pinned {
                self.show_toast(
                    ctx,
                    "HDR 출력 모드가 저장되었습니다 · 실행 인자/환경 변수가 우선합니다.",
                );
            } else {
                self.hdr_mode = self.settings.hdr_output.clone();
                self.show_toast(ctx, "HDR 출력 모드를 적용했습니다.");
                ctx.request_repaint();
            }
        }

        if self.slideshow && self.settings.slideshow_sec != previous.slideshow_sec {
            let seconds = self.settings.slideshow_sec.max(2) as u64;
            self.slideshow_next_at = Instant::now() + Duration::from_secs(seconds);
        }

        if self.source.is_some() {
            let want_continuous = self.settings.continuous && self.page_count() > 1;
            if want_continuous != (self.view_mode == ViewMode::Continuous) {
                self.toggle_view_mode(ctx);
            } else if self.spread != previous.spread {
                self.current = self.normalize_index(self.current);
                self.secondary = None;
                if self.view_mode == ViewMode::Page {
                    self.go_to(ctx, self.current);
                }
            }
            if previous.direction != self.settings.direction {
                ctx.request_repaint();
            }
            if previous.bg_mode != self.settings.bg_mode
                || previous.bg_color != self.settings.bg_color
                || previous.checker_size != self.settings.checker_size
            {
                ctx.request_repaint();
            }
            let previous_tone = ToneMapSettings::from_settings(&previous);
            let next_tone = ToneMapSettings::from_settings(&self.settings);
            if previous_tone != next_tone {
                self.hdr_working = next_tone;
                self.retone_visible(ctx);
            }
            if filter_changed {
                self.refilter_pages(ctx);
            }
        }
        self.mark_dirty();
    }

    pub(super) fn handle_welcome_action(&mut self, ctx: &egui::Context, action: WelcomeAction) {
        match action {
            WelcomeAction::None => {}
            WelcomeAction::OpenFolder => self.open_file_dialog(ctx, true),
            WelcomeAction::OpenFile => self.open_file_dialog(ctx, false),
            WelcomeAction::OpenFiles => self.open_files_dialog(ctx),
            WelcomeAction::OpenRecent(index) => {
                let Some(entry) = self.settings.recent.get(index).cloned() else {
                    return;
                };
                let page = Some(entry.page.max(0) as usize + 1);
                self.open_paths_async(ctx, vec![PathBuf::from(entry.path)], page);
            }
            WelcomeAction::ClearRecent => {
                self.settings.clear_progress();
                self.mark_dirty();
                self.show_toast(ctx, "최근 항목을 지웠습니다.");
            }
            WelcomeAction::RemoveRecent(index) => {
                if index < self.settings.recent.len() {
                    self.settings.recent.remove(index);
                    self.mark_dirty();
                    self.show_toast(ctx, "최근 항목에서 제거했습니다.");
                }
            }
            WelcomeAction::Settings => self.open_settings(ctx),
            WelcomeAction::Shortcuts => self.open_shortcuts(ctx),
        }
    }

    pub(super) fn apply_context_action(&mut self, ctx: &egui::Context, action: ContextAction) {
        match action {
            ContextAction::Prev => self.prev_page(ctx),
            ContextAction::Next => self.next_page(ctx),
            ContextAction::Fit(mode) => self.set_fit(ctx, mode),
            ContextAction::Spread => self.toggle_spread(ctx),
            ContextAction::Continuous => self.toggle_view_mode(ctx),
            ContextAction::Direction => self.toggle_direction(ctx),
            ContextAction::ToggleBookmark => self.toggle_bookmark(ctx),
            ContextAction::Bookmarks => self.bookmarks_open = true,
            ContextAction::Thumbs => self.toggle_thumbnails(ctx),
            ContextAction::Info => {
                self.show_info = !self.show_info;
                ctx.request_repaint();
            }
            ContextAction::Slideshow => self.toggle_slideshow(ctx),
            ContextAction::Jump => {
                let current = self.current;
                self.jump_dialog.request(current);
            }
            ContextAction::Fullscreen => self.toggle_fullscreen(ctx),
            ContextAction::Settings => self.open_settings(ctx),
            ContextAction::Shortcuts => self.open_shortcuts(ctx),
            ContextAction::Home => self.go_home(ctx),
            ContextAction::Interpolation(key) => self.set_interpolation(ctx, key),
            ContextAction::Checker => self.toggle_checkerboard(ctx),
            ContextAction::Hdr => self.toggle_hdr_panel(ctx),
        }
    }
}
