//! Split from app.rs: performance logging, stress runs, screenshots and soak bookkeeping.

use super::*;
use eframe::egui;

/// Keep latency diagnostics bounded during ordinary long-running sessions.
const MAX_DIAG_SAMPLES: usize = 4096;

fn push_sample(samples: &mut Vec<f32>, value: f32) {
    if samples.len() >= MAX_DIAG_SAMPLES {
        samples.drain(..MAX_DIAG_SAMPLES / 2);
    }
    samples.push(value);
}

impl ComicFlowApp {
    pub(super) fn log_first_frame(&mut self) {
        if self.first_frame_logged {
            return;
        }
        // With the asynchronous startup open, the first few frames are an
        // empty spinner. Record the metric when content, an error, or the home
        // screen is actually visible, not when the window first blinks.
        let has_page = self
            .page
            .as_ref()
            .is_some_and(|page| page.index == self.current && !self.page_stale)
            || self.continuous.pages.contains_key(&self.current);
        let home_ready = self.source.is_none() && self.pending_open.is_none();
        if !has_page && self.load_error.is_none() && !home_ready {
            return;
        }
        self.first_frame_logged = true;

        let Some(path) = &self.startup_log else {
            return;
        };

        let first_frame_ms = self.process_started.elapsed().as_secs_f64() * 1000.0;
        let decode_ms = self.startup_decode_ms;
        let preview = self.startup_previewed;
        let text = format!(
            "first_frame_ms={first_frame_ms:.1}\ninitial_decode_ms={decode_ms:.1}\nfirst_frame_preview={preview}\n"
        );

        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, text);
    }

    pub(super) fn run_stress_reopen(&mut self, ctx: &egui::Context) {
        if self.stress_remaining == 0 {
            return;
        }
        let now = Instant::now();
        if now < self.stress_next_at {
            ctx.request_repaint_after(self.stress_next_at.duration_since(now));
            return;
        }

        let Some(source) = self.source.clone() else {
            self.stress_remaining = 0;
            return;
        };

        self.page = None;
        match decode::load_source_page(&*source, self.current, FIT_MAX_PIXELS, CONTINUOUS_MAX_SIDE)
        {
            Ok((image, stats)) => {
                match upload_page(
                    ctx,
                    self.current,
                    &image,
                    stats,
                    self.texture_limit,
                    ToneMapSettings::from_settings(&self.settings),
                    self.hdr.as_ref(),
                    self.settings.smooth_scaling,
                ) {
                    Ok(page) => {
                        self.page = Some(page);
                        self.load_error = None;
                    }
                    Err(error) => {
                        self.load_error = Some(error);
                    }
                }
            }
            Err(error) => {
                self.load_error = Some(error);
            }
        }

        self.stress_remaining -= 1;
        self.stress_next_at = Instant::now() + Duration::from_millis(120);
        ctx.request_repaint_after(Duration::from_millis(120));
    }

    pub(super) fn run_stress_nav(&mut self, ctx: &egui::Context) {
        if self.stress_nav_remaining == 0 {
            return;
        }
        let now = Instant::now();
        if now < self.stress_nav_next_at {
            ctx.request_repaint_after(self.stress_nav_next_at.duration_since(now));
            return;
        }

        self.next_page(ctx);
        self.stress_nav_remaining -= 1;
        self.stress_nav_next_at = Instant::now() + Duration::from_millis(60);
        if self.stress_nav_remaining == 0 && self.perf_log.is_some() && !self.perf_written {
            self.write_perf_log();
            self.perf_written = true;
        }
        ctx.request_repaint_after(Duration::from_millis(60));
    }

    pub(super) fn run_stress_open(&mut self, ctx: &egui::Context) {
        if self.stress_open_remaining == 0 {
            return;
        }
        let now = Instant::now();
        if now < self.stress_open_next_at {
            ctx.request_repaint_after(self.stress_open_next_at.duration_since(now));
            return;
        }

        if self.source.is_some() {
            self.go_home(ctx);
        } else if self.startup_paths.is_empty() {
            self.stress_open_remaining = 0;
            return;
        } else {
            let paths = self.startup_paths.clone();
            self.open_paths_async(ctx, paths, None);
            self.stress_open_remaining -= 1;
        }
        self.stress_open_next_at = now + Duration::from_millis(250);
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    /// Walk sibling folders through the same path as `]`. This is the
    /// regression harness for network-drive folder navigation.
    pub(super) fn run_stress_folder(&mut self, ctx: &egui::Context) {
        if self.stress_folder_total == 0 {
            return;
        }
        if self.stress_folder_remaining == 0
            && self.pending_open.is_none()
            && self.folder_queue.is_empty()
        {
            if !self.perf_written && self.perf_log.is_some() {
                self.write_perf_log();
                self.perf_written = true;
            }
            return;
        }
        let now = Instant::now();
        if now < self.stress_folder_next_at {
            ctx.request_repaint_after(self.stress_folder_next_at.duration_since(now));
            return;
        }
        if self.source.is_some() && self.stress_folder_remaining > 0 {
            self.navigate_folder(ctx, 1);
            self.stress_folder_remaining -= 1;
        } else if self.source.is_none() {
            self.stress_folder_remaining = 0;
        }
        self.stress_folder_next_at = now + Duration::from_millis(150);
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    /// Long-run mixed workload: pages, modes, thumbnails, HDR panel, zoom and
    /// periodic source open/close. Memory is sampled externally by test_m8.ps1.
    pub(super) fn update_soak(&mut self, ctx: &egui::Context) {
        let Some(deadline) = self.soak_deadline else {
            return;
        };
        let now = Instant::now();
        if now >= deadline {
            self.soak_deadline = None;
            self.show_toast(ctx, "소크 테스트 완료");
            return;
        }
        if now < self.soak_next_at {
            ctx.request_repaint_after(self.soak_next_at.duration_since(now));
            return;
        }
        self.soak_step += 1;
        self.soak_next_at = now + Duration::from_millis(250);
        let step = self.soak_step;

        if step.is_multiple_of(30) {
            let (textures, texture_bytes) = {
                let manager = ctx.tex_manager();
                let manager = manager.read();
                let bytes = manager
                    .allocated()
                    .map(|(_, meta)| meta.bytes_used())
                    .sum::<usize>();
                (manager.num_allocated(), bytes)
            };
            let renderer_textures = self
                .render_state
                .as_ref()
                .map(|state| state.renderer.read().texture_count())
                .unwrap_or(0);
            let cache_pages = self.cache.len();
            let cache_mb = self.cache.bytes() / (1024 * 1024);
            let continuous_pages = self.continuous.pages.len();
            let page_inflight = self.page_inflight.len();
            let thumb_inflight = self.thumb_inflight.len();
            let nav_samples = self.nav_samples.len();
            let open_samples = self.open_samples.len();
            let texture_mb = texture_bytes / (1024 * 1024);
            tracing::info!(
                step,
                textures,
                texture_mb,
                renderer_textures,
                cache_pages,
                cache_mb,
                continuous_pages,
                page_inflight,
                thumb_inflight,
                nav_samples,
                open_samples,
                "soak stats"
            );

            if let Some(path) = self.soak_stats.clone() {
                if !self.soak_stats_seeded {
                    if let Some(parent) = path.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let header = "step,elapsed_secs,textures,texture_mb,renderer_textures,\
cache_pages,cache_mb,continuous_pages,page_inflight,thumb_inflight,nav_samples,\
open_samples,hdr,view,spread,thumbs\n";
                    let _ = std::fs::write(&path, header);
                    self.soak_stats_seeded = true;
                }
                let view = match self.view_mode {
                    ViewMode::Page => "page",
                    ViewMode::Continuous => "continuous",
                };
                let line = format!(
                    "{step},{:.1},{textures},{texture_mb},{renderer_textures},{cache_pages},\
{cache_mb},{continuous_pages},{page_inflight},{thumb_inflight},{nav_samples},\
{open_samples},{},{view},{},{}\n",
                    self.started.elapsed().as_secs_f64(),
                    u8::from(self.hdr.is_some()),
                    u8::from(self.spread),
                    u8::from(self.show_thumbnails),
                );
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                {
                    let _ = file.write_all(line.as_bytes());
                }
            }
        }
        if step.is_multiple_of(2400)
            && let Ok(stats) = mimalloc::MiMalloc::stats_json()
        {
            tracing::info!(mimalloc = %stats.to_string_lossy(), "soak mimalloc");
        }

        if self.source.is_none() {
            if !self.startup_paths.is_empty() {
                let paths = self.startup_paths.clone();
                self.open_paths_async(ctx, paths, None);
            }
        } else if step.is_multiple_of(120) {
            self.go_home(ctx);
        } else {
            match step % 30 {
                0 | 12 | 20 => self.next_page(ctx),
                3 => {
                    if !self.spread {
                        self.toggle_spread(ctx);
                    }
                }
                5 => {
                    if self.spread {
                        self.toggle_spread(ctx);
                    }
                }
                7 => self.toggle_view_mode(ctx),
                9 => self.toggle_view_mode(ctx),
                14 => self.toggle_thumbnails(ctx),
                16 => self.toggle_thumbnails(ctx),
                18 => self.toggle_hdr_panel(ctx),
                19 => self.toggle_hdr_panel(ctx),
                22 => self.zoom = 2.0,
                24 => {
                    self.zoom = 1.0;
                    self.pan = egui::Vec2::ZERO;
                }
                _ => {}
            }
        }
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    pub(super) fn update_screenshot(&mut self, ctx: &egui::Context) {
        if !self.screenshot_requested
            && self.started.elapsed() >= self.screenshot_delay
            && let Some(path) = self.screenshot_path.clone()
        {
            self.screenshot_requested = true;
            let done = Arc::clone(&self.screenshot_done);
            ctx.request_screenshot(move |frame| {
                save_png(&path, &frame);
                done.store(true, Ordering::SeqCst);
            });
            ctx.request_repaint();
        }

        if self.screenshot_done.load(Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    /// Record the interval from a page-target change to the first displayed page.
    pub(super) fn record_nav_latency(&mut self) {
        if self.nav_recorded {
            return;
        }
        let Some(started) = self.nav_started_at.take() else {
            return;
        };
        self.nav_recorded = true;
        let ms = started.elapsed().as_secs_f32() * 1000.0;
        if (0.0..60_000.0).contains(&ms) {
            push_sample(&mut self.nav_samples, ms);
        }
    }

    /// Time from the navigation target change to the preview being displayed.
    /// The navigation timer stays armed for the full-resolution result.
    pub(super) fn record_preview_latency(&mut self) {
        let Some(started) = self.nav_started_at else {
            return;
        };
        let ms = started.elapsed().as_secs_f32() * 1000.0;
        if (0.0..60_000.0).contains(&ms) {
            push_sample(&mut self.preview_samples, ms);
        }
    }

    /// Time spent scanning/opening a source on the background worker.
    pub(super) fn record_open_latency(&mut self, started: Instant) {
        let ms = started.elapsed().as_secs_f32() * 1000.0;
        if (0.0..60_000.0).contains(&ms) {
            push_sample(&mut self.open_samples, ms);
        }
    }

    pub(super) fn record_perf(&mut self, ctx: &egui::Context) {
        if self.stress_scroll_total == 0 {
            return;
        }
        if self.stress_scroll_remaining == 0 {
            if !self.perf_written {
                self.write_perf_log();
                self.perf_written = true;
            }
            return;
        }
        let ms = ctx.input(|input| input.stable_dt) * 1000.0;
        if ms.is_finite() && ms > 0.0 && ms < 10_000.0 {
            push_sample(&mut self.perf_samples, ms);
        }
    }

    pub(super) fn write_perf_log(&mut self) {
        let Some(path) = self.perf_log.clone() else {
            return;
        };
        let mut samples = self.perf_samples.clone();
        samples.sort_by(|a, b| a.total_cmp(b));
        let percentile = |fraction: f32| -> f32 {
            if samples.is_empty() {
                return 0.0;
            }
            let index = ((samples.len() - 1) as f32 * fraction).round() as usize;
            samples[index]
        };
        let average = if samples.is_empty() {
            0.0
        } else {
            samples.iter().sum::<f32>() / samples.len() as f32
        };
        let stats = self.cache.stats();
        let thumb = self.loader.thumb_cache_stats().unwrap_or_default();
        let mut nav = self.nav_samples.clone();
        nav.sort_by(|a, b| a.total_cmp(b));
        let nav_percentile = |fraction: f32| -> f32 {
            if nav.is_empty() {
                return 0.0;
            }
            let index = ((nav.len() - 1) as f32 * fraction).round() as usize;
            nav[index]
        };
        let nav_average = if nav.is_empty() {
            0.0
        } else {
            nav.iter().sum::<f32>() / nav.len() as f32
        };
        let mut preview = self.preview_samples.clone();
        preview.sort_by(|a, b| a.total_cmp(b));
        let preview_percentile = |fraction: f32| -> f32 {
            if preview.is_empty() {
                return 0.0;
            }
            let index = ((preview.len() - 1) as f32 * fraction).round() as usize;
            preview[index]
        };
        let mut open = self.open_samples.clone();
        open.sort_by(|a, b| a.total_cmp(b));
        let open_percentile = |fraction: f32| -> f32 {
            if open.is_empty() {
                return 0.0;
            }
            let index = ((open.len() - 1) as f32 * fraction).round() as usize;
            open[index]
        };
        let text = format!(
            "samples={}\naverage_ms={average:.2}\np50_ms={:.2}\np95_ms={:.2}\nmax_ms={:.2}\nscroll_px={:.0}\nnav_samples={}\nnav_p50_ms={:.2}\nnav_p95_ms={:.2}\nnav_max_ms={:.2}\nnav_avg_ms={:.2}\npreview_samples={}\npreview_p50_ms={:.2}\npreview_p95_ms={:.2}\npreview_max_ms={:.2}\nopen_samples={}\nopen_p50_ms={:.2}\nopen_p95_ms={:.2}\nopen_max_ms={:.2}\ncache_mb={:.1}\ncache_ram_mb={:.1}\ncache_pages={}\ncache_hits={}\ncache_misses={}\ncache_evictions={}\ncache_spills={}\ncache_restores={}\ncache_spill_errors={}\nthumb_hits={}\nthumb_misses={}\nthumb_writes={}\npreview_cache_hits={}\npreview_cache_misses={}\npreview_cache_writes={}\n",
            samples.len(),
            percentile(0.50),
            percentile(0.95),
            samples.last().copied().unwrap_or(0.0),
            self.continuous.scroll_offset,
            nav.len(),
            nav_percentile(0.50),
            nav_percentile(0.95),
            nav.last().copied().unwrap_or(0.0),
            nav_average,
            preview.len(),
            preview_percentile(0.50),
            preview_percentile(0.95),
            preview.last().copied().unwrap_or(0.0),
            open.len(),
            open_percentile(0.50),
            open_percentile(0.95),
            open.last().copied().unwrap_or(0.0),
            self.cache.bytes() as f64 / (1024.0 * 1024.0),
            self.cache.ram_bytes() as f64 / (1024.0 * 1024.0),
            self.cache.len(),
            stats.hits,
            stats.misses,
            stats.evictions,
            stats.spills,
            stats.restores,
            stats.spill_errors,
            thumb.thumbnails.hits,
            thumb.thumbnails.misses,
            thumb.thumbnails.writes,
            thumb.previews.hits,
            thumb.previews.misses,
            thumb.previews.writes,
        );
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, text);
    }

    /// Append one CSV row with navigation latency and cache counters. Unlike
    /// `--perf-log` (one file per run), this accumulates sessions so regressions
    /// can be tracked over time.
    pub(super) fn write_latency_report(&self) {
        let Some(path) = &self.latency_report else {
            return;
        };
        let mut nav = self.nav_samples.clone();
        nav.sort_by(|a, b| a.total_cmp(b));
        let mut preview = self.preview_samples.clone();
        preview.sort_by(|a, b| a.total_cmp(b));
        let percentile = |samples: &[f32], fraction: f32| -> f32 {
            if samples.is_empty() {
                return 0.0;
            }
            let index = ((samples.len() - 1) as f32 * fraction).round() as usize;
            samples[index]
        };
        let average = |samples: &[f32]| -> f32 {
            if samples.is_empty() {
                0.0
            } else {
                samples.iter().sum::<f32>() / samples.len() as f32
            }
        };
        let stats = self.cache.stats();
        let thumb = self.loader.thumb_cache_stats().unwrap_or_default();
        let source = self
            .source
            .as_ref()
            .map(|source| {
                source
                    .path()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| source.display_name().to_owned())
            })
            .unwrap_or_default();
        let kind = self
            .source
            .as_ref()
            .map(|source| source.kind())
            .unwrap_or("");
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);

        const HEADER: &str = "timestamp,source,kind,pages,current,nav_samples,nav_p50_ms,nav_p95_ms,nav_max_ms,nav_avg_ms,preview_samples,preview_p50_ms,preview_p95_ms,preview_max_ms,cache_pages,cache_mb,cache_ram_mb,cache_hits,cache_misses,cache_evictions,cache_spills,cache_restores,spill_errors,thumb_hits,thumb_misses,thumb_writes,preview_cache_hits,preview_cache_misses,preview_cache_writes";
        let row = format!(
            "{timestamp},{},{},{},{},{},{:.2},{:.2},{:.2},{:.2},{},{:.2},{:.2},{:.2},{},{:.1},{:.1},{},{},{},{},{},{},{},{},{},{},{},{}",
            csv_field(&source),
            csv_field(kind),
            self.page_count(),
            self.current,
            nav.len(),
            percentile(&nav, 0.50),
            percentile(&nav, 0.95),
            nav.last().copied().unwrap_or(0.0),
            average(&nav),
            preview.len(),
            percentile(&preview, 0.50),
            percentile(&preview, 0.95),
            preview.last().copied().unwrap_or(0.0),
            self.cache.len(),
            self.cache.bytes() as f64 / (1024.0 * 1024.0),
            self.cache.ram_bytes() as f64 / (1024.0 * 1024.0),
            stats.hits,
            stats.misses,
            stats.evictions,
            stats.spills,
            stats.restores,
            stats.spill_errors,
            thumb.thumbnails.hits,
            thumb.thumbnails.misses,
            thumb.thumbnails.writes,
            thumb.previews.hits,
            thumb.previews.misses,
            thumb.previews.writes,
        );

        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let needs_header = path.metadata().map(|meta| meta.len() == 0).unwrap_or(true);
        let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        else {
            return;
        };
        use std::io::Write;
        if needs_header {
            let _ = writeln!(file, "{HEADER}");
        }
        let _ = writeln!(file, "{row}");
    }
}
