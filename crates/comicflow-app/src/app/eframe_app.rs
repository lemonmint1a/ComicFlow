//! eframe application loop and shutdown.

use super::*;

impl eframe::App for ComicFlowApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let Some(at) = self.window_show_at else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at.duration_since(now));
            return;
        }
        self.window_show_at = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.sync_hdr_surface_config(&ctx, frame);
        self.pixels_per_point = ctx.pixels_per_point();
        self.loader.set_generation(self.generation);
        if !self.dark_title_attempted {
            self.dark_title_attempted = true;
            if let Ok(handle) = frame.window_handle()
                && let RawWindowHandle::Win32(win32_handle) = handle.as_raw()
            {
                self.hwnd = win32_handle.hwnd.get();
            }
        }
        self.apply_title_bar_theme();
        self.poll_loader(&ctx);
        self.poll_pending_open(&ctx);
        self.refresh_hdr_output(&ctx);
        self.update_loading_state();
        self.advance_folder_queue(&ctx);
        self.update_idle_cache(&ctx);
        self.update_animation(&ctx);
        self.record_perf(&ctx);

        if self.stress_remaining > 0 {
            self.run_stress_reopen(&ctx);
        }
        if self.stress_nav_remaining > 0 {
            self.run_stress_nav(&ctx);
        }
        if self.stress_open_remaining > 0 {
            self.run_stress_open(&ctx);
        }
        if self.stress_folder_total > 0 && !self.perf_written {
            self.run_stress_folder(&ctx);
        }
        if self.soak_deadline.is_some() {
            self.update_soak(&ctx);
        }
        if let Some(at) = self.home_after_at
            && Instant::now() >= at
        {
            self.home_after_at = None;
            if self.source.is_some() {
                self.go_home(&ctx);
            }
        }
        if let Some(at) = self.next_folder_at
            && Instant::now() >= at
        {
            self.next_folder_at = None;
            if self.source.is_some() {
                self.navigate_folder(&ctx, 1);
            }
        }
        if let Some(at) = self.trim_after_at
            && Instant::now() >= at
        {
            self.trim_after_at = None;
            if self.source.is_some() {
                self.trim_memory(&ctx);
            }
        }

        if self.screenshot_path.is_some() {
            self.update_screenshot(&ctx);
        }

        if let Some(deadline) = self.smoke_deadline {
            if Instant::now() >= deadline {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        if self.pending_fullscreen {
            let now = Instant::now();
            if now >= self.pending_fullscreen_at {
                self.pending_fullscreen = false;
                self.enter_fullscreen(&ctx);
            } else {
                ctx.request_repaint_after(self.pending_fullscreen_at.duration_since(now));
            }
        }

        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .filter(|path| !path.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() {
            self.open_paths_async(&ctx, dropped, None);
        }

        self.poll_open_dialog(&ctx);
        self.handle_overlay_click(&ctx);
        self.update_overlay(&ctx);
        self.update_slideshow(&ctx);
        self.handle_global_keys(ui);
        self.sync_title(&ctx);
        self.top_bar(ui);
        self.bottom_bar(ui);
        self.thumbnails_panel(ui);
        self.body(ui);
        // Record after the first page/preview has actually been uploaded and
        // painted this frame. It used to run before `poll_loader`, so a static
        // first image waited for an unrelated repaint (often the 700 ms
        // settings save) and inflated `first_frame_ms`.
        self.log_first_frame();
        self.info_overlay(&ctx);
        self.context_menu_window(&ctx);
        self.show_dialogs(&ctx);
        if let Some(at) = self.hdr_cycle_at
            && Instant::now() >= at
        {
            self.hdr_cycle_at = None;
            self.hdr_open = true;
            self.hdr_working.operator = tonemap::Operator::Hable;
            self.hdr_working.exposure = 2.0;
            self.hdr_pending_at = Some(Instant::now());
            ctx.request_repaint_after(Duration::from_millis(90));
        }
        self.hdr_panel(&ctx);
        self.update_hdr_settings(&ctx);
        self.write_info_log(&ctx);
        // Do not hide a startup error or slideshow toast behind the warning.
        // The pending flag survives until the existing toast has gone away.
        if self.elevation_warning_pending && self.toast.is_none() {
            self.elevation_warning_pending = false;
            self.show_toast_for(&ctx, ELEVATION_WARNING, ELEVATION_WARNING_DURATION);
        }
        self.toast_ui(ui);
        self.flush_settings(&ctx);
    }

    fn on_exit(&mut self) {
        self.loader.shutdown();
        if self.perf_log.is_some() && !self.perf_written {
            self.write_perf_log();
            self.perf_written = true;
        }
        self.write_latency_report();
        let _ = self.settings.save_to(&self.settings_path);
    }
}
