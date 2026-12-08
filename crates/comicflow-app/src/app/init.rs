//! Application construction from launch options.

use super::*;

impl ComicFlowApp {
    pub(crate) fn new(
        cc: &eframe::CreationContext<'_>,
        options: LaunchOptions,
        process_started: Instant,
    ) -> Self {
        let settings_path = options
            .settings_path
            .clone()
            .unwrap_or_else(Settings::default_path);
        let mut settings = Settings::load_from(&settings_path);
        // Command-line overrides keep automated HDR screenshots deterministic.
        if let Some(value) = &options.hdr_operator {
            settings.hdr_operator = value.clone();
        }
        if let Some(value) = options.hdr_exposure {
            settings.hdr_exposure = value;
        }
        if let Some(value) = options.hdr_gamma {
            settings.hdr_gamma = value;
        }
        if let Some(value) = options.hdr_saturation {
            settings.hdr_saturation = value;
        }
        if let Some(value) = options.hdr_contrast {
            settings.hdr_contrast = value;
        }
        if let Some(value) = options.hdr_auto {
            settings.hdr_auto_exposure = value;
        }
        settings.sanitize();
        decode::set_interpolation(&settings.interpolation);
        let (cache_bytes, cache_spill_ram) =
            page_cache_config(settings.cache_mb, settings.mmap_cache);
        let tone = ToneMapSettings::from_settings(&settings);
        let hdr_mode = options.hdr_mode.clone();
        let render_state = cc.wgpu_render_state.clone();
        let hdr = render_state
            .as_ref()
            .and_then(|state| hdr_output_for(state, &hdr_mode));
        if let Some(state) = render_state.as_ref() {
            tracing::info!(
                mode = hdr_mode,
                color_space = ?state.surface_color_space(),
                headroom = hdr.as_ref().map(|hdr| hdr.headroom),
                sdr_white_scale = hdr.as_ref().map(|hdr| hdr.sdr_white_scale),
                native = hdr.is_some(),
                "HDR output"
            );
            let scale = hdr.as_ref().map_or(1.0, |hdr| hdr.sdr_white_scale);
            state.renderer.write().set_hdr_sdr_white_scale(scale);
        }

        let font_path = crate::fonts::install(&cc.egui_ctx);
        theme::install(&cc.egui_ctx, &settings.theme);
        theme::set_accent(&cc.egui_ctx, &settings.accent);
        if let Some(percent) = options.ui_scale {
            cc.egui_ctx
                .set_zoom_factor((percent / 100.0).clamp(0.5, 3.0));
        }

        let renderer_info = cc
            .wgpu_render_state
            .as_ref()
            .map(|state| {
                let info = state.adapter.get_info();
                format!(
                    "{:?} · {} · {:?}",
                    info.backend, info.name, info.device_type
                )
            })
            .unwrap_or_else(|| "wgpu render state 없음".to_owned());

        let max_texture_dim = cc
            .wgpu_render_state
            .as_ref()
            .map(|state| state.device.limits().max_texture_dimension_2d)
            .unwrap_or(8192);
        let texture_limit = (cc.egui_ctx.input(|input| input.max_texture_side) as u32)
            .min(max_texture_dim)
            .max(256);

        let force_home = options.home;
        let show_settings = options.show_settings;
        let show_shortcuts = options.show_shortcuts;
        let show_bookmarks = options.show_bookmarks;
        let show_jump = options.show_jump;
        let start_slideshow = options.slideshow;

        let view_mode = if options.continuous
            || (settings.continuous && !force_home && !options.paths.is_empty())
        {
            ViewMode::Continuous
        } else {
            ViewMode::Page
        };
        let spread = !force_home && (options.spread || settings.spread);
        let direction = if options.rtl {
            ReadingDirection::Rtl
        } else {
            ReadingDirection::from_setting(&settings.direction)
        };
        let show_thumbnails = !force_home && (options.thumbnails || settings.thumbnail_sidebar);
        let checkerboard = !options.solid_background && settings.bg_mode == "checker";
        let fit_mode = FitMode::from_setting(&settings.fit_mode);

        let mut app = Self {
            smoke_deadline: options
                .smoke_seconds
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                .map(|duration| Instant::now() + duration),
            started: Instant::now(),
            font_path,
            renderer_info,
            icons: Icons::new(&cc.egui_ctx),
            texture_limit,
            source: None,
            current: 0,
            page: None,
            page_stale: false,
            secondary: None,
            page_loading: false,
            loading_since: None,
            placeholder_same_source: false,
            status_format: String::new(),
            status_size: Size::default(),
            status_zoom: 1.0,
            status_raw: false,
            status_float: false,
            status_valid: false,
            pending_open: None,
            open_serial: 0,
            open_samples: Vec::new(),
            nav_started_at: None,
            nav_recorded: false,
            nav_samples: Vec::new(),
            preview_samples: Vec::new(),
            skip_preview: None,
            startup_previewed: false,
            startup_decode_ms: 0.0,
            load_error: None,
            view_mode,
            spread,
            cover_single: settings.cover_alone,
            direction,
            checkerboard,
            show_thumbnails,
            show_info: false,
            continuous: ContinuousState::default(),
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
            wheel_accum: 0.0,
            redecode_target: None,
            redecode_inflight: None,
            redecode_plateau: HashMap::new(),
            last_redecode_ms: None,
            initial_zoom_percent: options.zoom_percent,
            cache: PageCache::new_with_spill(cache_bytes, cache_spill_ram),
            thumbnails: ThumbnailCache::new(THUMB_CACHE_ENTRIES),
            loader: Loader::with_repaint(
                2,
                Some(Arc::new(crate::thumb_cache::ThumbDiskCache::new())),
                Some(Arc::new({
                    // Wake the UI the moment a decode/preview is ready instead
                    // of waiting for the 50 ms poll fallback.
                    let ctx = cc.egui_ctx.clone();
                    move || ctx.request_repaint()
                })),
            ),
            generation: 0,
            page_inflight: HashSet::new(),
            thumb_inflight: HashSet::new(),
            thumb_failed: HashSet::new(),
            anim_pages: HashSet::new(),
            animation: None,
            anim_inflight: None,
            toast: None,
            elevation_warning_pending: crate::win32::is_elevated(),
            settings,
            settings_path,
            settings_dirty_at: None,
            settings_window: None,
            shortcuts_open: false,
            shortcuts_window: None,
            bookmarks_open: false,
            jump_dialog: chrome::JumpDialog::default(),
            fullscreen: options.fullscreen,
            pending_fullscreen: options.fullscreen,
            pending_fullscreen_at: Instant::now() + Duration::from_millis(500),
            ui_visible: true,
            ui_pinned_hidden: false,
            ui_hide_at: None,
            cursor_hidden: false,
            slideshow: false,
            slideshow_next_at: Instant::now(),
            fit_mode,
            view_scale: 1.0,
            context_menu: None,
            overlay_click_at: None,
            dialog_rx: None,
            folder_queue: std::collections::VecDeque::new(),
            folder_queue_since: None,
            folder_dwell_until: None,
            folder_key_held_since: None,
            folder_key_repeated: false,
            folder_open_from_repeat: false,
            body_rect: {
                // `content_rect` is still an uninitialized 10000x10000 box here;
                // the viewport's inner rect is the reliable startup size.
                let viewport = cc.egui_ctx.input(|i| i.viewport().inner_rect);
                let content = cc.egui_ctx.content_rect();
                let mut rect = viewport
                    .filter(|rect| rect.is_positive() && rect.height() < 5000.0)
                    .or_else(|| {
                        (content.is_positive()
                            && content.width() < 5000.0
                            && content.height() < 5000.0)
                            .then_some(content)
                    })
                    .unwrap_or_else(|| {
                        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 650.0))
                    });
                // Rough allowance for the top/bottom bars before the first frame
                // measures the real canvas.
                rect.max.y = (rect.max.y - 110.0).max(rect.min.y + 200.0);
                rect
            },
            pixels_per_point: cc.egui_ctx.pixels_per_point(),
            hdr_open: options.show_hdr,
            hdr_working: tone,
            hdr_pending_at: None,
            hdr_cycle_at: options
                .hdr_cycle_ms
                .map(|ms| Instant::now() + Duration::from_millis(ms)),
            hdr,
            hdr_mode,
            hdr_pinned: options.hdr_pinned,
            render_state,
            info_log: options.info_log.clone(),
            info_logged: false,
            ui_scale: options.ui_scale,
            dark_title_attempted: false,
            dark_title: false,
            hwnd: 0,
            title_bar_dark: None,
            stress_total: options.stress_reopen.unwrap_or(0),
            stress_remaining: options.stress_reopen.unwrap_or(0),
            stress_next_at: Instant::now() + Duration::from_millis(600),
            stress_nav_total: options.stress_nav.unwrap_or(0),
            stress_nav_remaining: options.stress_nav.unwrap_or(0),
            stress_nav_next_at: Instant::now() + Duration::from_millis(600),
            stress_open_total: options.stress_open.unwrap_or(0),
            stress_open_remaining: options.stress_open.unwrap_or(0),
            stress_open_next_at: Instant::now() + Duration::from_millis(600),
            stress_folder_total: options.stress_folder.unwrap_or(0),
            stress_folder_remaining: options.stress_folder.unwrap_or(0),
            stress_folder_next_at: Instant::now() + Duration::from_millis(900),
            startup_paths: options.paths.clone(),
            startup_overrides: StartupOverrides::default(),
            soak_deadline: options
                .soak_minutes
                .filter(|minutes| *minutes > 0.0)
                .and_then(|minutes| Duration::try_from_secs_f64(minutes * 60.0).ok())
                .map(|duration| Instant::now() + duration),
            home_after_at: options
                .home_after
                .filter(|seconds| *seconds > 0.0)
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                .map(|duration| process_started + duration),
            next_folder_at: options
                .next_folder_after
                .filter(|seconds| *seconds > 0.0)
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                .map(|duration| process_started + duration),
            trim_after_at: options
                .trim_after
                .filter(|seconds| *seconds > 0.0)
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                .map(|duration| process_started + duration),
            last_input_at: Instant::now(),
            idle_trimmed: false,
            soak_next_at: Instant::now(),
            soak_step: 0,
            stress_scroll_total: options.stress_scroll.unwrap_or(0),
            stress_scroll_remaining: options.stress_scroll.unwrap_or(0),
            stress_scroll_next_at: Instant::now() + Duration::from_millis(700),
            perf_log: options.perf_log,
            perf_samples: Vec::new(),
            perf_written: false,
            soak_stats: options.soak_stats,
            soak_stats_seeded: false,
            latency_report: options.latency_report,
            process_started,
            startup_log: options.startup_log,
            first_frame_logged: false,
            screenshot_path: options.screenshot,
            screenshot_delay: Duration::from_millis(options.screenshot_delay_ms.unwrap_or(900)),
            screenshot_requested: false,
            screenshot_done: Arc::new(AtomicBool::new(false)),
            last_title: None,
            window_show_at: options
                .monitor
                .map(|_| Instant::now() + Duration::from_millis(300)),
        };

        if !force_home && !options.paths.is_empty() {
            // Enumerating a large folder, listing a solid archive or mounting a
            // slow network path must not delay the first window. The scan runs
            // on the open worker while the canvas shows a spinner. CLI view
            // flags are applied together with the source so the saved settings
            // in `poll_pending_open` cannot discard them.
            app.startup_overrides = StartupOverrides {
                continuous: options.continuous,
                spread: options.spread,
                rtl: options.rtl,
                thumbnails: options.thumbnails,
                solid: options.solid_background,
                slideshow: start_slideshow,
            };
            app.page_loading = true;
            app.open_paths_async(&cc.egui_ctx, options.paths.clone(), options.page);
        } else if start_slideshow {
            app.start_slideshow(&cc.egui_ctx);
        }

        if show_settings {
            let mut dialog = chrome::SettingsDialog::new(&app.settings);
            if let Some(tab) = &options.settings_tab {
                dialog.select_tab(tab);
            }
            app.settings_window = Some(SettingsWindow::new(
                dialog,
                child_window_position(&cc.egui_ctx),
            ));
        }
        if show_shortcuts {
            app.shortcuts_open = true;
        }
        if show_bookmarks {
            app.bookmarks_open = true;
        }
        if show_jump {
            let current = app.current;
            app.jump_dialog.request(current);
        }
        if let Some(at) = app.window_show_at {
            cc.egui_ctx
                .request_repaint_after(at.saturating_duration_since(Instant::now()));
        }
        app
    }
}
