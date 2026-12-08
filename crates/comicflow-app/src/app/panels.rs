//! Split from app.rs: panels, top/bottom bars, thumbnail strip, info overlay and dialogs.

use super::*;
use eframe::egui;

impl ComicFlowApp {
    pub(super) fn context_menu_window(&mut self, ctx: &egui::Context) {
        let Some(position) = self.context_menu else {
            return;
        };
        let mut action = None;
        let response = egui::Area::new(egui::Id::unique("canvas_context_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(position)
            .constrain_to(ctx.content_rect())
            .layout(egui::Layout::top_down_justified(egui::Align::Min))
            .show(ctx, |ui| {
                menu_frame().show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.set_min_width(MENU_WIDTH);
                    if menu_item(ui, "이전 페이지", "←") {
                        action = Some(ContextAction::Prev);
                    }
                    if menu_item(ui, "다음 페이지", "→") {
                        action = Some(ContextAction::Next);
                    }
                    ui.separator();
                    menu_submenu(ui, "맞춤", |ui| {
                        for mode in [
                            FitMode::Fit,
                            FitMode::Width,
                            FitMode::Height,
                            FitMode::Original,
                        ] {
                            if fit_menu_item(ui, mode, self.fit_mode == mode, MENU_WIDTH) {
                                action = Some(ContextAction::Fit(mode));
                                ui.close();
                            }
                        }
                    });
                    menu_submenu(ui, "보간 필터", |ui| {
                        for key in ["nearest", "bilinear", "bicubic", "lanczos"] {
                            if ui
                                .selectable_label(
                                    self.settings.interpolation == key,
                                    interpolation_label(key),
                                )
                                .clicked()
                            {
                                action = Some(ContextAction::Interpolation(key));
                                ui.close();
                            }
                        }
                    });
                    if menu_item(
                        ui,
                        if self.checkerboard {
                            "단색 배경"
                        } else {
                            "체커보드 배경"
                        },
                        "",
                    ) {
                        action = Some(ContextAction::Checker);
                    }
                    if menu_item(
                        ui,
                        if self.spread {
                            "한 페이지 보기"
                        } else {
                            "두 페이지 보기"
                        },
                        "D",
                    ) {
                        action = Some(ContextAction::Spread);
                    }
                    if menu_item(
                        ui,
                        if self.view_mode == ViewMode::Continuous {
                            "페이지 보기"
                        } else {
                            "연속 보기"
                        },
                        "V",
                    ) {
                        action = Some(ContextAction::Continuous);
                    }
                    if menu_item(ui, "읽기 방향 전환", "L") {
                        action = Some(ContextAction::Direction);
                    }
                    ui.separator();
                    if menu_item(
                        ui,
                        if self.current_bookmarked() {
                            "현재 페이지 북마크 해제"
                        } else {
                            "현재 페이지 북마크"
                        },
                        "B",
                    ) {
                        action = Some(ContextAction::ToggleBookmark);
                    }
                    if menu_item(ui, "북마크 목록", "Ctrl+B") {
                        action = Some(ContextAction::Bookmarks);
                    }
                    ui.separator();
                    if menu_item(
                        ui,
                        if self.show_thumbnails {
                            "썸네일 숨기기"
                        } else {
                            "썸네일 표시"
                        },
                        "T",
                    ) {
                        action = Some(ContextAction::Thumbs);
                    }
                    if menu_item(
                        ui,
                        if self.show_info {
                            "파일 정보 숨기기"
                        } else {
                            "파일 정보 표시"
                        },
                        "I",
                    ) {
                        action = Some(ContextAction::Info);
                    }
                    if menu_item(
                        ui,
                        if self.slideshow {
                            "슬라이드쇼 정지"
                        } else {
                            "슬라이드쇼 시작"
                        },
                        "S",
                    ) {
                        action = Some(ContextAction::Slideshow);
                    }
                    if menu_item(ui, "페이지 이동", "Ctrl+G") {
                        action = Some(ContextAction::Jump);
                    }
                    ui.separator();
                    if menu_item(ui, "전체 화면", "F11") {
                        action = Some(ContextAction::Fullscreen);
                    }
                    if menu_item(ui, "설정", "Ctrl+,") {
                        action = Some(ContextAction::Settings);
                    }
                    if menu_item(ui, "HDR/RAW 톤매핑", "Ctrl+H") {
                        action = Some(ContextAction::Hdr);
                    }
                    if menu_item(ui, "단축키", "?") {
                        action = Some(ContextAction::Shortcuts);
                    }
                    if menu_item(ui, "홈", "") {
                        action = Some(ContextAction::Home);
                    }
                });
            })
            .response;

        let pointer = ctx.input(|input| input.pointer.interact_pos());
        let clicked_outside = ctx.input(|input| input.pointer.primary_clicked())
            && pointer.is_some_and(|pointer| !response.rect.contains(pointer));
        if action.is_none()
            && (clicked_outside || ctx.input(|input| input.key_pressed(egui::Key::Escape)))
        {
            self.context_menu = None;
            return;
        }

        if let Some(action) = action {
            self.context_menu = None;
            self.apply_context_action(ctx, action);
        }
    }

    pub(super) fn show_dialogs(&mut self, ctx: &egui::Context) {
        // Child viewports raise/focus themselves with `ViewportCommand::Focus`.
        // Do not enumerate native windows by title from this thread: eframe's
        // UI and winit threads can deadlock inside GetWindowText.
        self.show_settings_window(ctx);
        self.show_shortcuts_window(ctx);

        if self.bookmarks_open {
            let pages = self.bookmarks_for_current();
            let current = self.current;
            let bookmarked = self.current_bookmarked();
            let mut open = true;
            match chrome::bookmarks_window(ctx, &mut open, &pages, current, bookmarked) {
                BookmarkAction::None => {}
                BookmarkAction::Jump(index) => {
                    self.bookmarks_open = false;
                    self.go_to(ctx, index);
                }
                BookmarkAction::ToggleCurrent => self.toggle_bookmark(ctx),
                BookmarkAction::ClearAll => self.clear_bookmarks(ctx),
                BookmarkAction::Close => {}
            }
            if !open {
                self.bookmarks_open = false;
            }
        }

        if self.jump_dialog.open
            && let Some(index) = self.jump_dialog.show(ctx, self.page_count())
        {
            self.go_to(ctx, index);
        }
    }

    pub(super) fn show_settings_window(&mut self, ctx: &egui::Context) {
        let Some(win) = self.settings_window.clone() else {
            return;
        };
        let dialog = Arc::clone(&win.dialog);
        let open = Arc::clone(&win.open);
        let actions = Arc::clone(&win.actions);
        let focus_sent = Arc::clone(&win.focus_sent);
        let closing = Arc::clone(&win.closing);
        let mut builder = egui::ViewportBuilder::default()
            .with_title("설정")
            .with_inner_size([640.0, 680.0])
            .with_min_inner_size([480.0, 420.0])
            .with_resizable(true)
            .with_active(true);
        if let Some(position) = win.position {
            builder = builder.with_position(position);
        }
        ctx.show_viewport_deferred(win.id, builder, move |ui, _class| {
            if !open.load(Ordering::Relaxed) {
                // The deferred viewport is destroyed by the root viewport (which
                // stops showing it), so the window has to survive until then.
                // Ask for `Close` exactly once: repeating it re-queues a close
                // event on every frame, which spins this viewport and starves
                // the root's repaint, leaving the window on screen forever.
                if !closing.swap(true, Ordering::Relaxed) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                }
                return;
            }
            if !focus_sent.swap(true, Ordering::Relaxed) {
                // The deferred viewport is created behind the main window on
                // Windows; raise/focus it once so its title bar is usable.
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            let mut pending = SettingsAction::None;
            dialog_panel(ui, |ui| {
                if let Ok(mut dialog) = dialog.lock() {
                    pending = dialog.show_contents(ui);
                }
            });
            let escape = ui.ctx().input(|input| input.key_pressed(egui::Key::Escape));
            let close_requested = ui.ctx().input(|input| input.viewport().close_requested());
            if pending != SettingsAction::None {
                if let Ok(mut queue) = actions.lock() {
                    queue.push(pending);
                }
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                if matches!(pending, SettingsAction::Apply | SettingsAction::Cancel) {
                    open.store(false, Ordering::Relaxed);
                }
            }
            if escape || close_requested {
                if let Ok(mut queue) = actions.lock() {
                    queue.push(SettingsAction::Cancel);
                }
                open.store(false, Ordering::Relaxed);
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
            }
            if !open.load(Ordering::Relaxed) && !closing.swap(true, Ordering::Relaxed) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
            }
        });
        let queued: Vec<SettingsAction> = win
            .actions
            .lock()
            .map(|mut queue| queue.drain(..).collect())
            .unwrap_or_default();
        for action in queued {
            self.handle_settings_action(ctx, action, &win);
        }
        if !win.open.load(Ordering::Relaxed) {
            self.settings_window = None;
        }
    }

    pub(super) fn handle_settings_action(
        &mut self,
        ctx: &egui::Context,
        action: SettingsAction,
        win: &SettingsWindow,
    ) {
        match action {
            SettingsAction::None => {}
            SettingsAction::Apply => {
                let working = win.dialog.lock().ok().map(|dialog| dialog.working.clone());
                if let Some(working) = working {
                    self.apply_settings(ctx, working);
                }
            }
            SettingsAction::Cancel => {
                if let Ok(dialog) = win.dialog.lock() {
                    theme::install(ctx, &dialog.initial_theme);
                    theme::set_accent(ctx, &dialog.initial_accent);
                }
                self.apply_title_bar_theme();
            }
            SettingsAction::Shortcuts => self.open_shortcuts(ctx),
            SettingsAction::TrimMemory => self.trim_memory(ctx),
            SettingsAction::ClearRecent => {
                self.settings.clear_progress();
                self.mark_dirty();
                self.show_toast(ctx, "최근 항목과 이어보기 위치를 지웠습니다.");
            }
            SettingsAction::Shell(install) => {
                let result = if install {
                    win32::install_shell_menu()
                } else {
                    win32::uninstall_shell_menu()
                };
                match result {
                    Ok(count) => self.show_toast(
                        ctx,
                        if install {
                            format!("탐색기 메뉴 등록됨 · {count}개")
                        } else {
                            format!("탐색기 메뉴 제거됨 · {count}개")
                        },
                    ),
                    Err(error) => self.show_toast(ctx, format!("탐색기 메뉴 실패: {error}")),
                }
                if let Ok(mut dialog) = win.dialog.lock() {
                    dialog.shell_installed = win32::shell_menu_installed();
                }
            }
            SettingsAction::DefaultApps => match win32::register_default_program() {
                Ok(count) => match win32::open_default_apps_ui() {
                    Ok(()) => {
                        self.show_toast(ctx, format!("기본 앱 후보 등록됨 · {count}개 형식"));
                    }
                    Err(error) => {
                        self.show_toast(ctx, format!("기본 앱 설정 열기 실패: {error}"));
                    }
                },
                Err(error) => self.show_toast(ctx, format!("기본 앱 등록 실패: {error}")),
            },
        }
    }

    pub(super) fn close_settings_window(&mut self, ctx: &egui::Context) {
        if let Some(win) = &self.settings_window {
            win.open.store(false, Ordering::Relaxed);
            win.closing.store(true, Ordering::Relaxed);
            if let Ok(mut queue) = win.actions.lock() {
                queue.push(SettingsAction::Cancel);
            }
            ctx.send_viewport_cmd_to(win.id, egui::ViewportCommand::Close);
            ctx.request_repaint();
        }
    }

    pub(super) fn show_shortcuts_window(&mut self, ctx: &egui::Context) {
        if !self.shortcuts_open {
            self.shortcuts_window = None;
            return;
        }
        if self.shortcuts_window.is_none() {
            self.shortcuts_window = Some(ShortcutsWindow::new(child_window_position(ctx)));
        }
        let Some(win) = self.shortcuts_window.clone() else {
            return;
        };
        let open = Arc::clone(&win.open);
        let focus_sent = Arc::clone(&win.focus_sent);
        let closing = Arc::clone(&win.closing);
        let mut builder = egui::ViewportBuilder::default()
            .with_title("단축키")
            .with_inner_size([880.0, 680.0])
            .with_min_inner_size([520.0, 420.0])
            .with_resizable(true)
            .with_active(true);
        if let Some(position) = win.position {
            builder = builder.with_position(position);
        }
        ctx.show_viewport_deferred(win.id, builder, move |ui, _class| {
            if !open.load(Ordering::Relaxed) {
                if !closing.swap(true, Ordering::Relaxed) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                }
                return;
            }
            if !focus_sent.swap(true, Ordering::Relaxed) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            dialog_panel(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, chrome::shortcuts_contents);
            });
            let escape = ui.ctx().input(|input| input.key_pressed(egui::Key::Escape));
            let close_requested = ui.ctx().input(|input| input.viewport().close_requested());
            if escape || close_requested {
                open.store(false, Ordering::Relaxed);
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
            }
            if !open.load(Ordering::Relaxed) && !closing.swap(true, Ordering::Relaxed) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
            }
        });
        if !win.open.load(Ordering::Relaxed) {
            self.shortcuts_open = false;
            self.shortcuts_window = None;
        }
    }

    pub(super) fn close_shortcuts_window(&mut self, ctx: &egui::Context) {
        self.shortcuts_open = false;
        if let Some(win) = self.shortcuts_window.take() {
            win.open.store(false, Ordering::Relaxed);
            win.closing.store(true, Ordering::Relaxed);
            ctx.send_viewport_cmd_to(win.id, egui::ViewportCommand::Close);
        }
    }

    pub(super) fn show_toast(&mut self, ctx: &egui::Context, message: impl Into<String>) {
        self.show_toast_for(ctx, message, Duration::from_millis(1800));
    }

    pub(super) fn show_toast_for(
        &mut self,
        ctx: &egui::Context,
        message: impl Into<String>,
        duration: Duration,
    ) {
        self.toast = Some(Toast {
            message: message.into(),
            until: Instant::now() + duration,
        });
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    #[allow(deprecated)]
    pub(super) fn toast_ui(&mut self, ui: &mut egui::Ui) {
        let Some(toast) = &self.toast else {
            return;
        };
        let now = Instant::now();
        if now >= toast.until {
            self.toast = None;
            return;
        }
        let remaining = toast.until.duration_since(now);
        // Python anchors the toast 28 px above the bottom of the viewer and lets
        // it shrink-wrap the message (18x9 padding, 12 px semibold text).
        let anchor_rect = if self.body_rect.is_positive() {
            self.body_rect
        } else {
            ui.ctx().content_rect()
        };
        egui::Area::new(egui::Id::new("comicflow_toast"))
            .constrain_to(anchor_rect)
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -28.0))
            .order(egui::Order::Foreground)
            // The toast is informational only; clicks must reach the viewer or
            // the recent-item cards underneath it.
            .interactable(false)
            .show(ui.ctx(), |ui| {
                // Long messages (the elevated-run warning) must wrap instead of
                // running off the edge of a narrow window.
                ui.set_max_width((anchor_rect.width() - 48.0).clamp(240.0, 560.0));
                egui::Frame::new()
                    .fill(theme::toast_bg())
                    .corner_radius(16.0)
                    .inner_margin(egui::Margin::symmetric(18, 9))
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&toast.message)
                                    .size(12.0)
                                    .family(crate::fonts::bold_family())
                                    .strong()
                                    .color(theme::toast_text()),
                            )
                            .wrap_mode(egui::TextWrapMode::Wrap),
                        );
                    });
            });
        ui.ctx().request_repaint_after(remaining);
    }

    /// Fit dropdown shared by the wide and compact toolbars.
    pub(super) fn fit_popup(&mut self, arrow: &egui::Response) {
        egui::Popup::menu(arrow).frame(menu_frame()).show(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.set_min_width(150.0);
            for mode in [
                FitMode::Fit,
                FitMode::Width,
                FitMode::Height,
                FitMode::Original,
            ] {
                if fit_menu_item(ui, mode, self.fit_mode == mode, 150.0) {
                    self.set_fit(ui.ctx(), mode);
                    ui.close();
                }
            }
        });
    }

    pub(super) fn top_bar(&mut self, ui: &mut egui::Ui) {
        if self.source.is_none() {
            return;
        }
        let ctx = ui.ctx().clone();
        if self.fullscreen {
            if !self.ui_visible {
                return;
            }
            let width = (ctx.content_rect().width() - 24.0).max(420.0);
            egui::Area::new(egui::Id::unique("top_overlay"))
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::LEFT_TOP, egui::vec2(12.0, 12.0))
                .show(&ctx, |ui| {
                    ui.set_width(width);
                    egui::Frame::new()
                        .fill(theme::panel_2())
                        .stroke(egui::Stroke::new(1.0, theme::border()))
                        .corner_radius(12.0)
                        .inner_margin(egui::Margin::symmetric(12, 6))
                        .show(ui, |ui| self.top_bar_contents(ui));
                });
        } else {
            let response = egui::Panel::top("top_bar")
                .frame(
                    egui::Frame::new()
                        .fill(theme::panel())
                        .inner_margin(egui::Margin::symmetric(16, 6)),
                )
                .show(ui, |ui| self.top_bar_contents(ui));
            // Hairline under the toolbar frames the reading area like a page.
            let rect = response.response.rect;
            ui.painter().hline(
                rect.x_range(),
                rect.bottom() - 0.5,
                egui::Stroke::new(1.0, theme::border()),
            );
        }
    }

    pub(super) fn source_icon(&self) -> &'static str {
        match self.source_kind() {
            "zip" | "rar" | "7z" => "archive",
            "pdf" => "page",
            "folder" => "folder",
            _ => "image",
        }
    }

    pub(super) fn top_bar_contents(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        // The full bar needs room for the left toolbar, the title and the
        // right-hand toolbar. Below this width the wrapped compact bar is used
        // so the HDR and other icons never overlap the folder name.
        if ui.available_width() < 1200.0 {
            self.top_bar_compact(ui);
            return;
        }
        ui.horizontal(|ui| {
            if self.icons.logo_button(ui, 38.0, "ComicFlow 홈").clicked() {
                self.go_home(&ctx);
            }
            if self
                .icons
                .button(
                    ui,
                    "folder_open",
                    38.0,
                    false,
                    true,
                    "폴더 열기 (Ctrl+Shift+O)",
                )
                .clicked()
            {
                self.open_file_dialog(&ctx, true);
            }
            if self
                .icons
                .button(ui, "file", 38.0, false, true, "파일 열기 (Ctrl+O)")
                .clicked()
            {
                self.open_file_dialog(&ctx, false);
            }
            let folder_nav = self.source_kind() == "folder";
            if self
                .icons
                .button(ui, "chevron_left", 32.0, false, folder_nav, "이전 폴더 ([)")
                .clicked()
            {
                self.navigate_folder(&ctx, -1);
            }
            if self
                .icons
                .button(
                    ui,
                    "chevron_right",
                    32.0,
                    false,
                    folder_nav,
                    "다음 폴더 (])",
                )
                .clicked()
            {
                self.navigate_folder(&ctx, 1);
            }
            ui.add_space(2.0);
            ui.separator();
            ui.add_space(4.0);

            if let Some(source) = &self.source {
                let name = source.display_name().to_owned();
                let icon = self.source_icon();
                // Let the title use everything left of the right-hand toolbar
                // (about 500 pt including spacing and margins). Long names stay
                // complete on wide windows and only ellipsize as space shrinks.
                let title_width = (ui.available_width() - 532.0).max(160.0);
                self.icons.title_with_icon(ui, &name, icon, title_width);
                ui.add_space(12.0);
            }

            let mut stress = Vec::new();
            if self.stress_total > 0 {
                stress.push(format!(
                    "재로드 {}/{}",
                    self.stress_total - self.stress_remaining,
                    self.stress_total
                ));
            }
            if self.stress_nav_total > 0 {
                stress.push(format!(
                    "이동 {}/{}",
                    self.stress_nav_total - self.stress_nav_remaining,
                    self.stress_nav_total
                ));
            }
            if self.stress_scroll_total > 0 {
                stress.push(format!(
                    "스크롤 {}/{}",
                    self.stress_scroll_total - self.stress_scroll_remaining,
                    self.stress_scroll_total
                ));
            }
            if self.stress_open_total > 0 {
                stress.push(format!(
                    "열기 {}/{}",
                    self.stress_open_total - self.stress_open_remaining,
                    self.stress_open_total
                ));
            }
            if self.soak_deadline.is_some() {
                stress.push("소크 테스트".to_owned());
            }
            if !stress.is_empty() {
                ui.label(
                    egui::RichText::new(stress.join(" · "))
                        .size(11.0)
                        .color(theme::accent()),
                );
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.top_bar_actions(ui, &ctx, 38.0)
            });
        });
    }

    /// Right-aligned action icons shared by the full and compact top bars.
    /// Call inside a right-to-left layout; the first icon is placed rightmost.
    pub(super) fn top_bar_actions(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, size: f32) {
        let arrow = (size * 0.42).round();
        if self
            .icons
            .button(ui, "settings", size, false, true, "설정 (Ctrl+,)")
            .clicked()
        {
            self.open_settings(ctx);
        }
        if self
            .icons
            .button(
                ui,
                "fullscreen",
                size,
                self.fullscreen,
                true,
                "전체 화면 (F11)",
            )
            .clicked()
        {
            self.toggle_fullscreen(ctx);
        }
        if self
            .icons
            .button(
                ui,
                "thumbs",
                size,
                self.show_thumbnails,
                self.page_count() > 1,
                "썸네일 패널 (T)",
            )
            .clicked()
        {
            self.toggle_thumbnails(ctx);
        }
        let bookmarked = self.current_bookmarked();
        if self
            .icons
            .button(
                ui,
                if bookmarked {
                    "bookmark_filled"
                } else {
                    "bookmark"
                },
                size,
                bookmarked,
                true,
                "현재 페이지 북마크 (B)",
            )
            .clicked()
        {
            self.toggle_bookmark(ctx);
        }
        if self
            .icons
            .button(
                ui,
                if self.slideshow { "pause" } else { "play" },
                size,
                self.slideshow,
                self.page_count() > 1,
                "슬라이드쇼 (S)",
            )
            .clicked()
        {
            self.toggle_slideshow(ctx);
        }
        if self
            .icons
            .button(
                ui,
                "continuous",
                size,
                self.view_mode == ViewMode::Continuous,
                true,
                "연속 보기 (V)",
            )
            .clicked()
        {
            self.toggle_view_mode(ctx);
        }
        if self
            .icons
            .button(
                ui,
                "direction",
                size,
                self.direction == ReadingDirection::Rtl,
                true,
                "읽기 방향 (L)",
            )
            .clicked()
        {
            self.toggle_direction(ctx);
        }
        if self
            .icons
            .button(ui, "spread", size, self.spread, true, "두 페이지 보기 (D)")
            .clicked()
        {
            self.toggle_spread(ctx);
        }
        // Python's fit button is a split button: click = fit, arrow = menu.
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let fit_menu = self
                .icons
                .menu_arrow_button(ui, arrow, size, "맞춤 방식 선택");
            self.fit_popup(&fit_menu);
            if self
                .icons
                .button(ui, "fit", size, false, true, "화면 맞춤 (F)")
                .clicked()
            {
                self.set_fit(ctx, FitMode::Fit);
            }
        });
        if self
            .icons
            .button(
                ui,
                "hdr",
                size,
                self.hdr_open,
                true,
                "HDR/RAW 톤매핑 (Ctrl+H)",
            )
            .clicked()
        {
            self.toggle_hdr_panel(ctx);
        }
    }

    /// Two-row toolbar for narrow widths: navigation + title on the first row,
    /// action icons right-aligned on the second. Keeping the actions in their
    /// own right-to-left row prevents them from clustering next to the title
    /// with unused space at the right edge.
    pub(super) fn top_bar_compact(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            if self.icons.logo_button(ui, 32.0, "ComicFlow 홈").clicked() {
                self.go_home(&ctx);
            }
            if self
                .icons
                .button(ui, "folder_open", 32.0, false, true, "폴더 열기")
                .clicked()
            {
                self.open_file_dialog(&ctx, true);
            }
            if self
                .icons
                .button(ui, "file", 32.0, false, true, "파일 열기")
                .clicked()
            {
                self.open_file_dialog(&ctx, false);
            }
            let folder_nav = self.source_kind() == "folder";
            if self
                .icons
                .button(ui, "chevron_left", 28.0, false, folder_nav, "이전 폴더 ([)")
                .clicked()
            {
                self.navigate_folder(&ctx, -1);
            }
            if self
                .icons
                .button(
                    ui,
                    "chevron_right",
                    28.0,
                    false,
                    folder_nav,
                    "다음 폴더 (])",
                )
                .clicked()
            {
                self.navigate_folder(&ctx, 1);
            }
            if let Some(source) = &self.source {
                let name = source.display_name().to_owned();
                let icon = self.source_icon();
                // Leave room for the icon and spacing inside the title block.
                let title_width = (ui.available_width() - 48.0).max(120.0);
                self.icons.title_with_icon(ui, &name, icon, title_width);
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            self.top_bar_actions(ui, &ctx, 32.0);
        });
    }

    pub(super) fn bottom_bar(&mut self, ui: &mut egui::Ui) {
        if self.source.is_none() {
            return;
        }
        let ctx = ui.ctx().clone();
        if self.fullscreen {
            if !self.ui_visible {
                return;
            }
            let width = (ctx.content_rect().width() - 24.0).max(420.0);
            egui::Area::new(egui::Id::unique("bottom_overlay"))
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(12.0, -12.0))
                .show(&ctx, |ui| {
                    ui.set_width(width);
                    egui::Frame::new()
                        .fill(theme::panel_2())
                        .stroke(egui::Stroke::new(1.0, theme::border()))
                        .corner_radius(12.0)
                        .inner_margin(egui::Margin::symmetric(12, 6))
                        .show(ui, |ui| self.bottom_bar_contents(ui));
                });
        } else {
            let response = egui::Panel::bottom("bottom_bar")
                .frame(
                    egui::Frame::new()
                        .fill(theme::panel())
                        .inner_margin(egui::Margin::symmetric(16, 6)),
                )
                .show(ui, |ui| self.bottom_bar_contents(ui));
            let rect = response.response.rect;
            ui.painter().hline(
                rect.x_range(),
                rect.top() + 0.5,
                egui::Stroke::new(1.0, theme::border()),
            );
        }
    }

    pub(super) fn bottom_bar_contents(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let total = self.page_count();
        let current = self.current;
        let error = self.load_error.clone();
        let mode = self.view_mode;
        let page_meta = self
            .page_by_index(current)
            .or_else(|| self.continuous.pages.get(&current))
            .map(|page| {
                (
                    page.format.clone(),
                    page.source_size,
                    page.is_raw,
                    page.is_float,
                    page.is_preview,
                )
            });
        let full_meta = page_meta
            .as_ref()
            .filter(|meta| !meta.4)
            .map(|meta| (meta.0.clone(), meta.1, meta.2, meta.3));
        if let Some((format, size, raw, float)) = &full_meta {
            self.status_format = format.clone();
            self.status_size = *size;
            self.status_raw = *raw;
            self.status_float = *float;
            self.status_zoom = self.view_scale;
            self.status_valid = true;
        }
        let has_full = full_meta.is_some();
        // While a preview or placeholder is displayed, keep the last full
        // page's metadata. Otherwise the badge/resolution text (and therefore
        // the slider x position) changes twice per page turn.
        let (format, size, is_raw, is_float) = if let Some(meta) = full_meta {
            meta
        } else if self.status_valid {
            (
                self.status_format.clone(),
                self.status_size,
                self.status_raw,
                self.status_float,
            )
        } else {
            page_meta
                .map(|meta| (meta.0, meta.1, meta.2, meta.3))
                .unwrap_or_else(|| (String::new(), Size::default(), false, false))
        };
        let resolution = if size.w == 0 || size.h == 0 {
            String::new()
        } else {
            format!("{} × {}", size.w, size.h)
        };
        let zoom_percent = if has_full || !self.status_valid {
            self.view_scale * 100.0
        } else {
            self.status_zoom * 100.0
        };
        let total_text = format!("/ {total}");
        let total_width = text_width(ui, &total_text, 11.0);
        let spread_text = if self.spread && mode == ViewMode::Page {
            let pages = self.display_indices();
            (pages.len() > 1).then(|| format!("{}-{}", pages[0] + 1, pages[1] + 1))
        } else {
            None
        };

        ui.spacing_mut().item_spacing.x = 8.0;
        // Fix the row height before adding items so the badges, labels, slider
        // and page box all share one vertical centre. Otherwise egui grows the
        // row when the 30 px arrow buttons arrive and only the widgets added
        // after them (slider, page number) drop by a few pixels.
        ui.spacing_mut().interact_size.y = 30.0;
        // A single fixed row: wrapping here would change the panel height while
        // a page is loading and make the whole canvas jump. Narrow windows clip
        // the trailing source name instead.
        ui.horizontal(|ui| {
            if !format.is_empty() {
                Icons::badge(ui, &format, theme::panel_3(), theme::text());
            }
            if is_raw {
                Icons::badge(
                    ui,
                    "RAW",
                    theme::mix(theme::orange(), theme::panel(), 0.14),
                    theme::orange(),
                );
            } else if is_float {
                Icons::badge(
                    ui,
                    "HDR",
                    theme::mix(theme::green(), theme::panel(), 0.14),
                    theme::green(),
                );
            }
            if !resolution.is_empty() {
                ui.label(
                    egui::RichText::new(resolution)
                        .size(11.0)
                        .color(theme::muted()),
                );
            }
            let zoom_text = if mode == ViewMode::Continuous {
                format!("연속 보기 · 폭 {zoom_percent:.0}%")
            } else {
                format!("{} · {zoom_percent:.0}%", self.fit_mode.label())
            };
            ui.label(
                egui::RichText::new(zoom_text)
                    .size(11.0)
                    .color(theme::muted()),
            );
            ui.add_space(2.0);

            if self
                .icons
                .button(ui, "prev", 30.0, false, true, "이전 페이지 (←)")
                .clicked()
            {
                self.prev_page(&ctx);
            }
            // Reserve the space after the slider so the page count can be
            // pinned to the right edge instead of sitting next to the slider.
            let mut right_reserve = 30.0 + 8.0 + 58.0 + 8.0 + total_width + 24.0;
            if let Some(text) = &spread_text {
                right_reserve += 8.0 + text_width(ui, text, 11.0);
            }
            if self.slideshow {
                right_reserve += 8.0 + text_width(ui, "▶ 슬라이드쇼", 11.0);
            }
            if let Some(error) = &error {
                right_reserve += 8.0 + text_width(ui, error, 11.0);
            }
            // The slider fills the remaining row width at any window size.
            let slider_width = (ui.available_width() - right_reserve).max(120.0);
            let mut value = current as i64 + 1;
            let slider = egui::Slider::new(&mut value, 1..=total.max(1) as i64)
                .show_value(false)
                .trailing_fill(true);
            // `Slider` sizes its rail from `spacing.slider_width`, not from the
            // space passed to `add_sized`. Without this the allocated row grows
            // with the window while the visible rail stays ~100 px.
            let previous_slider_width = ui.spacing().slider_width;
            ui.spacing_mut().slider_width = slider_width;
            let changed = ui.add_sized([slider_width, 30.0], slider).changed();
            ui.spacing_mut().slider_width = previous_slider_width;
            if changed {
                self.go_to(&ctx, (value.max(1) - 1) as usize);
            }
            if self
                .icons
                .button(ui, "next", 30.0, false, true, "다음 페이지 (→)")
                .clicked()
            {
                self.next_page(&ctx);
            }

            if let Some(text) = &spread_text {
                ui.label(egui::RichText::new(text).size(11.0).color(theme::accent()));
            }
            if self.slideshow {
                ui.label(
                    egui::RichText::new("▶ 슬라이드쇼")
                        .size(11.0)
                        .color(theme::accent()),
                );
            }
            if let Some(error) = &error {
                ui.colored_label(theme::danger(), error);
            }
            // Right-aligned page count. In a right-to-left layout the first
            // item is rightmost, so `/ total` sits after the editable page.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(total_text.as_str())
                        .size(11.0)
                        .color(theme::muted()),
                );
                let mut page_value = current as i64 + 1;
                let page_edit = ui.add_sized(
                    [58.0, 30.0],
                    egui::DragValue::new(&mut page_value)
                        .range(1..=total.max(1) as i64)
                        .speed(0.0)
                        .update_while_editing(false),
                );
                if page_edit.changed() {
                    self.go_to(&ctx, (page_value.max(1) - 1) as usize);
                }
            });
        });
    }

    /// Toggleable file/EXIF overlay. Position comes from
    /// `settings.info_overlay_position`; `I` toggles visibility.
    pub(super) fn info_overlay(&self, ctx: &egui::Context) {
        if !self.show_info
            || self.settings_window.is_some()
            || self.shortcuts_open
            || self.bookmarks_open
            || self.jump_dialog.open
        {
            return;
        }
        let Some(source) = self.source.as_ref() else {
            return;
        };
        let index = self.current;
        let page = self
            .page_by_index(index)
            .or_else(|| self.continuous.pages.get(&index))
            .or(self.page.as_ref());
        let info = page.map(|page| page.info.clone()).unwrap_or_default();
        let page_name = source.page_name(index).unwrap_or("").to_owned();
        let source_name = source.display_name().to_owned();
        let path = source
            .page_path(index)
            .or_else(|| source.path())
            .map(|path| clean_path(path).display().to_string())
            .unwrap_or_default();
        let margin = 16.0;
        let top = if self.fullscreen { 16.0 } else { 64.0 };
        let bottom = if self.fullscreen { -16.0 } else { -52.0 };
        let (anchor, offset) = match self.settings.info_overlay_position.as_str() {
            "top_right" => (egui::Align2::RIGHT_TOP, egui::vec2(-margin, top)),
            "bottom_left" => (egui::Align2::LEFT_BOTTOM, egui::vec2(margin, bottom)),
            "bottom_right" => (egui::Align2::RIGHT_BOTTOM, egui::vec2(-margin, bottom)),
            _ => (egui::Align2::LEFT_TOP, egui::vec2(margin, top)),
        };

        egui::Area::new(egui::Id::unique("file_info_overlay"))
            .order(egui::Order::Foreground)
            .anchor(anchor, offset)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::panel_2())
                    .stroke(egui::Stroke::new(1.0, theme::border()))
                    .corner_radius(10.0)
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: theme::shadow(),
                    })
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_max_width(400.0);
                        ui.label(
                            egui::RichText::new("파일 정보")
                                .size(13.0)
                                .family(crate::fonts::bold_family())
                                .strong()
                                .color(theme::text()),
                        );
                        ui.add_space(4.0);
                        egui::Grid::new("file_info_grid")
                            .num_columns(2)
                            .spacing([12.0, 4.0])
                            .show(ui, |ui| {
                                let row = |ui: &mut egui::Ui, label: &str, value: &str| {
                                    if value.is_empty() {
                                        return;
                                    }
                                    ui.label(
                                        egui::RichText::new(label).size(11.0).color(theme::muted()),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(value)
                                                .size(11.0)
                                                .color(theme::text()),
                                        )
                                        .wrap(),
                                    );
                                    ui.end_row();
                                };
                                row(ui, "파일", &source_name);
                                if !page_name.is_empty() && page_name != source_name {
                                    row(ui, "페이지 파일", &page_name);
                                }
                                if !path.is_empty() {
                                    let short = ellipsize(ui, &path, 10.0, 360.0);
                                    row(ui, "경로", &short);
                                }
                                row(
                                    ui,
                                    "페이지",
                                    &format!("{} / {}", index + 1, self.page_count()),
                                );
                                if let Some(page) = page {
                                    row(
                                        ui,
                                        "형식",
                                        &format!(
                                            "{} · {}-bit{}",
                                            page.format,
                                            page.bits,
                                            if page.is_raw {
                                                " · RAW"
                                            } else if page.is_float {
                                                " · HDR"
                                            } else {
                                                ""
                                            }
                                        ),
                                    );
                                    row(
                                        ui,
                                        "원본",
                                        &format!("{} × {}", page.source_size.w, page.source_size.h),
                                    );
                                    row(
                                        ui,
                                        "표시",
                                        &format!("{} × {}", page.tex_size.w, page.tex_size.h),
                                    );
                                    if page.full_size != page.source_size {
                                        row(
                                            ui,
                                            "센서",
                                            &format!("{} × {}", page.full_size.w, page.full_size.h),
                                        );
                                    }
                                    let scale = if page.stats.divisor > 1 {
                                        format!("1/{}", page.stats.divisor)
                                    } else if page.stats.resampled {
                                        "리샘플".to_owned()
                                    } else {
                                        "원본".to_owned()
                                    };
                                    row(
                                        ui,
                                        "디코드",
                                        &format!("{scale} · {:.0} ms", page.stats.decode_ms),
                                    );
                                }
                                row(ui, "카메라", &info.camera);
                                row(ui, "렌즈", &info.lens);
                                row(ui, "조리개", &info.aperture);
                                row(ui, "셔터", &info.shutter);
                                row(ui, "ISO", &info.iso);
                                row(ui, "촬영일", &info.captured);
                                row(ui, "메모", &info.note);
                            });
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new("I 키로 닫기")
                                .size(10.0)
                                .color(theme::muted()),
                        );
                    });
            });
    }

    pub(super) fn thumbnails_panel(&mut self, ui: &mut egui::Ui) {
        if !self.show_thumbnails || self.source.is_none() {
            return;
        }
        let ctx = ui.ctx().clone();
        let total = self.page_count();
        let current = self.current;
        let thumbnails = &self.thumbnails;
        let row_height = self.settings.thumbnail_size as f32 + 34.0;
        let sidebar_width = self.settings.sidebar_width as f32;
        let accent = theme::accent();
        let mut go = None;
        let mut requests = Vec::new();

        let panel = egui::Panel::right("thumbnails")
            .resizable(true)
            .default_size(sidebar_width)
            .size_range(140.0..=420.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::panel())
                    .inner_margin(egui::Margin::symmetric(8, 8)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("페이지")
                            .size(13.0)
                            .family(crate::fonts::bold_family())
                            .strong(),
                    );
                    ui.label(
                        egui::RichText::new(format!("{total}"))
                            .size(12.0)
                            .color(theme::muted()),
                    );
                });
                ui.add_space(4.0);

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, row_height, total, |ui, row_range| {
                        let width = ui.available_width().max(80.0);
                        for index in row_range {
                            let (rect, response) = ui.allocate_exact_size(
                                egui::vec2(width, row_height),
                                egui::Sense::click(),
                            );

                            let painter = ui.painter();
                            painter.rect_filled(rect.shrink(3.0), 8.0, theme::panel_2());
                            painter.rect_stroke(
                                rect.shrink(3.0),
                                8.0,
                                egui::Stroke::new(1.0, theme::border()),
                                egui::StrokeKind::Inside,
                            );
                            if index == current {
                                // Tint only the card, so the thumbnail stays true
                                // to the page while the row reads as selected.
                                painter.rect_filled(rect.shrink(3.0), 8.0, theme::accent_soft());
                            }
                            if let Some(texture) = thumbnails.get(index) {
                                let size = texture.size_vec2();
                                let available =
                                    egui::vec2(rect.width() - 12.0, rect.height() - 28.0);
                                let scale = (available.x / size.x.max(1.0))
                                    .min(available.y / size.y.max(1.0));
                                let draw_size = size * scale.max(0.01);
                                let image_rect = egui::Rect::from_center_size(
                                    egui::pos2(rect.center().x, rect.top() + rect.height() * 0.46),
                                    draw_size,
                                );
                                painter.image(
                                    texture.id(),
                                    image_rect,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                            } else {
                                painter.text(
                                    egui::pos2(rect.center().x, rect.center().y - 6.0),
                                    egui::Align2::CENTER_CENTER,
                                    format!("{}", index + 1),
                                    egui::FontId::proportional(22.0),
                                    theme::muted(),
                                );
                                if !self.thumb_failed.contains(&index) {
                                    requests.push(index);
                                }
                            }

                            painter.text(
                                egui::pos2(rect.center().x, rect.bottom() - 14.0),
                                egui::Align2::CENTER_CENTER,
                                format!("{}", index + 1),
                                egui::FontId::proportional(11.0),
                                if index == current {
                                    theme::accent_ink()
                                } else {
                                    theme::muted()
                                },
                            );
                            if index == current {
                                painter.rect_stroke(
                                    rect.shrink(2.0),
                                    9.0,
                                    egui::Stroke::new(2.0, accent),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            if response.clicked() {
                                go = Some(index);
                            }
                        }
                    });
            });

        // Persist a user resize so the panel does not snap back next session.
        // Only a pointer gesture is a user intent; a width clamped by a narrow
        // window on an idle repaint must not overwrite the saved preference.
        if ui.ctx().input(|input| input.pointer.any_down()) {
            let width = panel.response.rect.width().round() as i64;
            if width != self.settings.sidebar_width {
                self.settings.sidebar_width = width;
                self.mark_dirty();
            }
        }

        if let Some(index) = go {
            self.go_to(&ctx, index);
        }
        for index in requests {
            self.request_thumbnail(index);
        }
    }

    pub(super) fn body(&mut self, ui: &mut egui::Ui) {
        let response = egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(0))
            .show(ui, |ui| {
                if self.source.is_none() {
                    if self.pending_open.is_some() || self.page_loading {
                        self.empty_state(ui);
                    } else {
                        let action = chrome::welcome(ui, &self.settings, &self.icons);
                        if action != WelcomeAction::None {
                            self.handle_welcome_action(ui.ctx(), action);
                        }
                    }
                } else if self.view_mode == ViewMode::Continuous {
                    self.continuous_canvas(ui);
                } else if self.page.is_some() {
                    self.canvas(ui);
                } else {
                    self.empty_state(ui);
                }
            })
            .response;
        self.body_rect = response.rect;

        if self.source.is_some()
            && ui.input(|input| input.pointer.secondary_clicked())
            && let Some(pointer) = ui.input(|input| input.pointer.interact_pos())
            && response.rect.contains(pointer)
        {
            self.context_menu = Some(pointer);
        }
    }

    pub(super) fn empty_state(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(80.0);
            if self.page_loading {
                ui.spinner();
                ui.label(
                    egui::RichText::new("페이지를 불러오는 중…")
                        .size(15.0)
                        .color(theme::muted()),
                );
            } else {
                ui.label(
                    egui::RichText::new("페이지가 없습니다")
                        .size(24.0)
                        .family(crate::fonts::bold_family())
                        .strong(),
                );
            }

            if let Some(error) = &self.load_error {
                ui.add_space(16.0);
                ui.colored_label(theme::danger(), format!("열기 실패: {error}"));
            }

            ui.add_space(24.0);
            if ui.button("홈으로").clicked() {
                self.go_home(ui.ctx());
            }
        });
    }
}
