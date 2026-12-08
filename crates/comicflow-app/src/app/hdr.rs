//! Split from app.rs: HDR output, tone mapping and info log.

use super::*;
use eframe::egui;
use std::time::{Duration, Instant};

impl ComicFlowApp {
    pub(super) fn toggle_hdr_panel(&mut self, ctx: &egui::Context) {
        if !self.hdr_open {
            self.hdr_working = ToneMapSettings::from_settings(&self.settings);
        }
        self.hdr_open = !self.hdr_open;
        ctx.request_repaint();
    }

    pub(super) fn hdr_page_meta(
        &self,
    ) -> Option<(String, u8, bool, bool, Size, ImageInfo, ToneMapInfo)> {
        let index = self.display_indices().first().copied()?;
        let page = self
            .page_by_index(index)
            .or_else(|| self.continuous.pages.get(&index))?;
        Some((
            page.format.clone(),
            page.bits,
            page.is_float,
            page.is_raw,
            page.full_size,
            page.info.clone(),
            page.tonemap,
        ))
    }

    pub(super) fn hdr_panel(&mut self, ctx: &egui::Context) {
        if !self.hdr_open {
            return;
        }
        let meta = self.hdr_page_meta();
        let mut open = self.hdr_open;
        let mut working = self.hdr_working;
        let mut changed = false;
        let is_raw = meta.as_ref().is_some_and(|value| value.3);
        let title = if is_raw {
            "RAW 현상"
        } else {
            "HDR 톤매핑"
        };

        egui::Window::new(title)
            .id(egui::Id::unique("comicflow_hdr_panel"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-16.0, 64.0))
            .default_width(360.0)
            .show(ctx, |ui| {
                ui.set_min_width(340.0);
                ui.set_max_width(380.0);
                if let Some((format, bits, is_float, is_raw, full_size, info, stats)) = &meta {
                    let mut parts = vec![format.clone(), format!("{bits}-bit")];
                    if *is_raw {
                        parts.push(format!("RAW {}×{}", full_size.w, full_size.h));
                    }
                    if *is_float {
                        if stats.dynamic_range > 0.0 {
                            parts.push(format!("DR {:.1} EV", stats.dynamic_range));
                        }
                        if stats.auto_ev != 0.0 {
                            parts.push(format!("자동 {:+.1} EV", stats.auto_ev));
                        }
                    }
                    ui.label(
                        egui::RichText::new(parts.join(" · "))
                            .size(11.0)
                            .color(theme::muted()),
                    );
                    let summary = info.summary();
                    if !summary.is_empty() {
                        ui.label(
                            egui::RichText::new(summary)
                                .size(10.0)
                                .color(theme::muted()),
                        );
                    }
                    if !info.note.is_empty() {
                        ui.label(
                            egui::RichText::new(&info.note)
                                .size(10.0)
                                .color(theme::muted()),
                        );
                    }
                    if !is_float {
                        let message = if info.note.contains("미리보기") {
                            "RAW 내장 JPEG 미리보기라 선형 float 데이터가 없습니다."
                        } else {
                            "일반 8/16-bit 이미지 페이지입니다. HDR/RAW float 페이지가 아닙니다."
                        };
                        ui.label(
                            egui::RichText::new(message)
                                .size(10.0)
                                .color(theme::danger()),
                        );
                    }
                } else {
                    ui.label(
                        egui::RichText::new("HDR 또는 RAW 페이지를 열어 주세요.")
                            .size(11.0)
                            .color(theme::muted()),
                    );
                }

                if meta.as_ref().is_some_and(|value| value.2)
                    && let Some(hdr) = &self.hdr
                {
                    ui.label(
                        egui::RichText::new(format!(
                            "HDR 디스플레이 출력 중 · 헤드룸 {:.1}배 · 톤 곡선·감마·채도·대비 대신 노출과 소프트 숄더를 사용합니다.",
                            hdr.headroom
                        ))
                        .size(10.0)
                        .color(theme::accent()),
                    );
                }

                ui.separator();
                let enabled = meta.as_ref().is_some_and(|value| value.2);
                ui.add_enabled_ui(enabled, |ui| {
                    egui::Grid::new("hdr_panel_grid")
                        .num_columns(2)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("톤 곡선");
                            egui::ComboBox::from_id_salt("hdr_panel_operator")
                                .selected_text(working.operator.label())
                                .show_ui(ui, |ui| {
                                    for operator in [
                                        tonemap::Operator::Aces,
                                        tonemap::Operator::Hable,
                                        tonemap::Operator::Reinhard,
                                        tonemap::Operator::Linear,
                                    ] {
                                        if ui
                                            .selectable_label(
                                                working.operator == operator,
                                                operator.label(),
                                            )
                                            .clicked()
                                        {
                                            working.operator = operator;
                                            changed = true;
                                        }
                                    }
                                });
                            ui.end_row();

                            ui.label("자동 노출");
                            if ui
                                .checkbox(&mut working.auto_exposure, "장면 밝기에 맞춤")
                                .changed()
                            {
                                changed = true;
                            }
                            ui.end_row();

                            ui.label("노출");
                            chrome::control_baseline(ui, |ui| {
                                if ui
                                    .add(
                                        egui::Slider::new(&mut working.exposure, -5.0..=5.0)
                                            .step_by(0.1)
                                            .suffix(" EV")
                                            .fixed_decimals(1),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.end_row();

                            ui.label("감마");
                            chrome::control_baseline(ui, |ui| {
                                if ui
                                    .add(
                                        egui::Slider::new(&mut working.gamma, 0.5..=2.0)
                                            .step_by(0.01)
                                            .fixed_decimals(2),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.end_row();

                            ui.label("채도");
                            chrome::control_baseline(ui, |ui| {
                                if ui
                                    .add(
                                        egui::Slider::new(&mut working.saturation, 0.0..=2.0)
                                            .step_by(0.01)
                                            .fixed_decimals(2),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.end_row();

                            ui.label("대비");
                            chrome::control_baseline(ui, |ui| {
                                if ui
                                    .add(
                                        egui::Slider::new(&mut working.contrast, 0.5..=1.8)
                                            .step_by(0.01)
                                            .fixed_decimals(2),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.end_row();
                        });

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("기본값").clicked() {
                            working = ToneMapSettings::default();
                            changed = true;
                        }
                        if ui.button("자동 맞춤").clicked() {
                            working.auto_exposure = true;
                            working.exposure = 0.0;
                            changed = true;
                        }
                    });
                });

                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(
                        "HDR/RAW는 선형 32-bit float로 디코딩한 뒤 SDR 화면에 맞춰 톤매핑합니다. \
                         변경 사항은 90 ms 디바운스 후 적용됩니다.",
                    )
                    .size(10.0)
                    .color(theme::muted()),
                );
            });

        self.hdr_open = open;
        if changed && working != self.hdr_working {
            self.hdr_working = working;
            self.hdr_pending_at = Some(Instant::now());
            ctx.request_repaint_after(Duration::from_millis(90));
        }
    }

    /// Apply HDR panel changes after the 90 ms debounce window.
    pub(super) fn update_hdr_settings(&mut self, ctx: &egui::Context) {
        let Some(changed_at) = self.hdr_pending_at else {
            return;
        };
        let due = changed_at + Duration::from_millis(90);
        let now = Instant::now();
        if now < due {
            ctx.request_repaint_after(due.duration_since(now));
            return;
        }
        self.hdr_pending_at = None;

        let working = self.hdr_working;
        self.settings.hdr_operator = working.operator.key().to_owned();
        self.settings.hdr_exposure = f64::from(working.exposure);
        self.settings.hdr_gamma = f64::from(working.gamma);
        self.settings.hdr_saturation = f64::from(working.saturation);
        self.settings.hdr_contrast = f64::from(working.contrast);
        self.settings.hdr_auto_exposure = working.auto_exposure;
        self.mark_dirty();
        self.retone_visible(ctx);
    }

    /// Request the SDR or scRGB swapchain for the current output mode.
    ///
    /// eframe forwards this config to the painter after the app update, so the
    /// surface is reconfigured before the frame is painted. Unsupported HDR
    /// requests fall back to SDR inside egui-wgpu.
    pub(super) fn sync_hdr_surface_config(&self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let Some(mut config) = frame.wgpu_surface_config() else {
            return;
        };
        let (format, color_space) = match hdr_surface_request(&self.hdr_mode) {
            Some((format, color_space)) => (Some(format), color_space),
            None => (None, wgpu::SurfaceColorSpace::Auto),
        };
        if config.format == format && config.color_space == color_space {
            return;
        }
        config.format = format;
        config.color_space = color_space;
        tracing::info!(
            mode = self.hdr_mode,
            ?format,
            ?color_space,
            "HDR surface request"
        );
        frame.set_wgpu_surface_config(config);
        // Reconfigure before the next paint so the HDR path updates promptly.
        ctx.request_repaint();
    }

    /// Re-check the current monitor's HDR state. The patched egui-wgpu updates
    /// `RenderState::display_hdr_info` once a second for the main window, so
    /// moving between an SDR and an HDR monitor switches the image path without
    /// restarting the app.
    pub(super) fn refresh_hdr_output(&mut self, ctx: &egui::Context) {
        let Some(state) = self.render_state.as_ref() else {
            return;
        };
        let next = hdr_output_for(state, &self.hdr_mode);
        let changed = match (&self.hdr, &next) {
            (None, None) => false,
            (Some(current), Some(next)) => {
                (current.headroom - next.headroom).abs() > 0.05
                    || (current.sdr_white_scale - next.sdr_white_scale).abs() > 0.01
            }
            _ => true,
        };
        if changed {
            let was_enabled = self.hdr.is_some();
            let enabled = next.is_some();
            let scale = next.as_ref().map_or(1.0, |hdr| hdr.sdr_white_scale);
            let headroom = next.as_ref().map_or(1.0, |hdr| hdr.headroom);
            self.hdr = next;
            if let Some(state) = self.render_state.as_ref() {
                state.renderer.write().set_hdr_sdr_white_scale(scale);
            }
            tracing::info!(
                enabled,
                mode = self.hdr_mode,
                format = ?state.surface_format(),
                color_space = ?state.surface_color_space(),
                headroom,
                "HDR output path"
            );
            self.retone_visible(ctx);
            if self.source.is_some() && was_enabled != enabled {
                self.show_toast(
                    ctx,
                    if enabled {
                        "HDR 디스플레이 감지 · HDR 출력"
                    } else {
                        "SDR 디스플레이 · 톤매핑"
                    },
                );
            }
        }

        // Keep the winit HDR probe alive only while it can actually change the
        // presentation path. An ordinary SDR page on an SDR monitor used to
        // wake the app (and the GPU) once a second forever.
        let float_page_visible = self
            .display_indices()
            .first()
            .copied()
            .is_some_and(|index| {
                self.page_by_index(index).is_some_and(|page| page.is_float)
                    || self
                        .continuous
                        .pages
                        .get(&index)
                        .is_some_and(|page| page.is_float)
            });
        let needs_probe = self.hdr_mode == "on" || self.hdr.is_some() || float_page_visible;
        if needs_probe && self.source.is_some() && ctx.input(|input| input.focused) {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    /// Re-tonemap visible float pages from the CPU cache without re-decoding.
    pub(super) fn retone_visible(&mut self, ctx: &egui::Context) {
        let tone = ToneMapSettings::from_settings(&self.settings);
        let mut indices: Vec<usize> = if self.view_mode == ViewMode::Continuous {
            self.continuous.pages.keys().copied().collect()
        } else {
            self.display_indices()
        };
        let current = self.current;
        if !indices.contains(&current) {
            indices.push(current);
        }
        let mut protect = self.protected_cache_indices();
        protect.extend(indices.iter().copied());
        for index in indices {
            let mut decoded = match self.cache.take(index) {
                Some(decoded) => Some(decoded),
                None if index == current => {
                    // Never decode on the UI thread for a tone-mapping change.
                    // The normal loader path will re-upload the page with the
                    // current settings when the result arrives.
                    self.request_page(index);
                    continue;
                }
                None => None,
            };
            let Some(decoded_page) = decoded.as_ref() else {
                continue;
            };
            if !decoded_page.image.pixels.is_float() {
                if let Some(decoded) = decoded.take() {
                    self.cache.insert(index, decoded, &protect);
                }
                continue;
            }
            let stats = decoded_page.stats;
            let is_primary = index == current;
            let is_secondary = self.secondary_index() == Some(index);
            let continuous_index = index;
            let result = upload_page(
                ctx,
                index,
                &decoded_page.image,
                stats,
                self.texture_limit,
                tone,
                self.hdr.as_ref(),
                self.settings.smooth_scaling,
            );
            match result {
                Ok(page) => {
                    if self.view_mode == ViewMode::Continuous {
                        self.continuous.pages.insert(continuous_index, page);
                    } else if is_primary {
                        self.page = Some(page);
                    } else if is_secondary {
                        self.secondary = Some(page);
                    }
                }
                Err(error) => {
                    if is_primary {
                        self.load_error = Some(error);
                    }
                }
            }
            if let Some(decoded) = decoded.take() {
                self.cache.insert(index, decoded, &protect);
            }
        }
        ctx.request_repaint();
    }

    /// Write page/EXIF/HDR details once, for automated M6 checks.
    pub(super) fn write_info_log(&mut self, ctx: &egui::Context) {
        if self.info_logged || self.started.elapsed() < Duration::from_millis(600) {
            return;
        }
        let Some(path) = self.info_log.clone() else {
            return;
        };
        let Some(index) = self.display_indices().first().copied() else {
            return;
        };
        let Some(page) = self
            .page_by_index(index)
            .or_else(|| self.continuous.pages.get(&index))
        else {
            return;
        };
        let stats = page.tonemap;
        let info = &page.info;
        let content = ctx.viewport_rect();
        let ui_scale = self
            .ui_scale
            .map(|percent| format!("{percent:.0}"))
            .unwrap_or_else(|| "auto".to_owned());
        let cache_stats = self.cache.stats();
        let animation = self
            .animation
            .as_ref()
            .filter(|playing| playing.index == page.index)
            .map(|playing| {
                format!(
                    "{} {}f {}ms",
                    playing.animation.format,
                    playing.animation.frames.len(),
                    playing.animation.total_duration_ms()
                )
            })
            .unwrap_or_else(|| "none".to_owned());
        let text = format!(
            "format={}\nanimation={}\nsource={}x{}\ndecoded={}x{}\nfull={}x{}\nbits={}\nraw={}\npreview={}\ncamera={}\nlens={}\niso={}\nshutter={}\naperture={}\ncaptured={}\nnote={}\nauto_ev={:.3}\ntotal_ev={:.3}\ndynamic_range={:.3}\npeak={:.4}\noperator={}\nui_scale={}\npixels_per_point={:.3}\nviewport={:.0}x{:.0}\ndark_title={}\nshell_menu={}\nrenderer={}\nfont={}\ncache_pages={}\ncache_mb={:.1}\ncache_hits={}\ncache_misses={}\ncache_evictions={}\n",
            page.format,
            animation,
            page.source_size.w,
            page.source_size.h,
            page.tex_size.w,
            page.tex_size.h,
            page.full_size.w,
            page.full_size.h,
            page.bits,
            page.is_raw,
            page.is_preview,
            info.camera,
            info.lens,
            info.iso,
            info.shutter,
            info.aperture,
            info.captured,
            info.note,
            stats.auto_ev,
            stats.total_ev,
            stats.dynamic_range,
            stats.peak,
            stats.operator,
            ui_scale,
            ctx.pixels_per_point(),
            content.width(),
            content.height(),
            self.dark_title,
            win32::shell_menu_installed(),
            self.renderer_info,
            self.font_path.as_deref().unwrap_or(""),
            self.cache.len(),
            self.cache.bytes() as f64 / (1024.0 * 1024.0),
            cache_stats.hits,
            cache_stats.misses,
            cache_stats.evictions,
        );
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, text);
        self.info_logged = true;
    }
}
