//! Split from app.rs: page painting, tiles, continuous canvas and animation.

use super::*;
use eframe::egui;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedecodeTimerDecision {
    /// Keep an equivalent timer for the same page.
    Keep,
    /// A new debounce deadline was installed.
    Reset,
    /// The other page owns the pending timer; do not disturb it.
    Blocked,
}

/// Per-page debounce so a spread's two pages do not erase each other's timer.
fn update_redecode_timer(
    timer: &mut Option<(usize, u64, Instant)>,
    index: usize,
    target: u64,
    now: Instant,
    is_primary: bool,
) -> RedecodeTimerDecision {
    match *timer {
        Some((timer_index, existing, _))
            if timer_index == index && existing.abs_diff(target) <= target / 8 =>
        {
            RedecodeTimerDecision::Keep
        }
        Some((timer_index, _, _)) if timer_index != index && !is_primary => {
            RedecodeTimerDecision::Blocked
        }
        _ => {
            *timer = Some((index, target, now + REDECODE_DELAY));
            RedecodeTimerDecision::Reset
        }
    }
}

impl ComicFlowApp {
    pub(super) fn page_by_index(&self, index: usize) -> Option<&PageImage> {
        self.page
            .as_ref()
            .filter(|page| !self.page_stale && page.index == index)
            .or_else(|| self.secondary.as_ref().filter(|page| page.index == index))
    }

    pub(super) fn background_color(&self) -> egui::Color32 {
        theme::parse_hex(&self.settings.bg_color).unwrap_or(theme::panel_2())
    }

    pub(super) fn canvas(&mut self, ui: &mut egui::Ui) {
        let available = ui.available_size();
        // The canvas has its own keyboard shortcuts and pointer handling; it
        // must not become a focusable widget, otherwise Tab focus makes the
        // focused-widget guard swallow Space/arrow navigation.
        let (rect, response) =
            ui.allocate_exact_size(available, egui::Sense::CLICK | egui::Sense::DRAG);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, egui::CornerRadius::ZERO, theme::bg());

        let pages = self.display_indices();
        let Some(primary_index) = pages.first().copied() else {
            return;
        };
        let Some((primary_source, primary_tex)) = self
            .page_by_index(primary_index)
            .map(|page| (page.source_size, page.tex_size))
        else {
            // No current page yet: keep the previous one as a dim placeholder
            // and show the loading overlay.
            self.paint_placeholder(&painter, rect);
            self.paint_loading(ui, &painter, rect);
            return;
        };
        let secondary_meta = pages
            .get(1)
            .and_then(|index| self.page_by_index(*index))
            .map(|page| (page.index, page.source_size));

        let mut max_height = primary_source.h.max(1) as f32;
        if let Some((_, source)) = secondary_meta {
            max_height = max_height.max(source.h.max(1) as f32);
        }
        if max_height <= 0.0 {
            return;
        }
        // Normalize both pages to the taller page's height before fitting.
        // Scaling each page by its own native height made the shorter page
        // look tiny (or the taller one enormous) in a spread.
        let mut source_width =
            max_height * primary_source.w as f32 / primary_source.h.max(1) as f32;
        if let Some((_, source)) = secondary_meta {
            source_width += max_height * source.w as f32 / source.h.max(1) as f32;
        }
        if source_width <= 0.0 {
            return;
        }

        let gap_count = if secondary_meta.is_some() { 1.0 } else { 0.0 };
        let page_gap = self.settings.page_gap as f32;
        let available_width = (rect.width() - page_gap * gap_count).max(1.0);
        let base_fit = match self.fit_mode {
            FitMode::Fit => (available_width / source_width).min(rect.height() / max_height),
            FitMode::Width => available_width / source_width,
            FitMode::Height => rect.height() / max_height,
            FitMode::Original => 1.0,
        };
        let fit = if self.fit_mode == FitMode::Original || self.settings.allow_upscale {
            base_fit.clamp(0.0001, 16.0)
        } else {
            base_fit.min(1.0).clamp(0.0001, 16.0)
        };

        if let Some(percent) = self.initial_zoom_percent.take() {
            self.zoom = ((percent / 100.0) / fit).clamp(0.05, 64.0);
            self.pan = egui::Vec2::ZERO;
        }

        self.handle_pointer_input(ui, &response, rect, fit);

        let view_scale = fit * self.zoom;
        self.view_scale = view_scale;
        let draw_width = source_width * view_scale + page_gap * gap_count;
        let draw_height = max_height * view_scale;
        let draw_size = egui::vec2(draw_width, draw_height);

        let max_x = (draw_size.x - rect.width()).max(0.0) * 0.5;
        let max_y = (draw_size.y - rect.height()).max(0.0) * 0.5;
        self.pan.x = self.pan.x.clamp(-max_x, max_x);
        self.pan.y = self.pan.y.clamp(-max_y, max_y);

        let image_rect = egui::Rect::from_center_size(rect.center() + self.pan, draw_size);
        // The page sits on the desk like paper: a soft shadow separates a white
        // page from a light canvas without drawing a hard frame around it.
        painter.add(
            egui::epaint::RectShape::filled(image_rect, 2.0, theme::page_shadow())
                .with_blur_width(if theme::is_dark() { 20.0 } else { 16.0 }),
        );
        if self.checkerboard {
            paint_checkerboard(
                &painter,
                image_rect,
                painter.clip_rect(),
                self.settings.checker_size as f32,
                self.background_color(),
            );
        } else {
            painter.rect_filled(
                image_rect,
                egui::CornerRadius::ZERO,
                self.background_color(),
            );
        }
        // Two-page spreads get a soft gutter in the middle, so the pair reads
        // as one open book instead of two floating pictures.
        if gap_count > 0.0 && page_gap > 1.0 {
            let gutter = egui::Rect::from_center_size(
                egui::pos2(image_rect.center().x, image_rect.center().y),
                egui::vec2(page_gap, image_rect.height()),
            );
            painter.add(
                egui::epaint::RectShape::filled(gutter, 0.0, theme::spine_shadow())
                    .with_blur_width(page_gap),
            );
        }

        let visual_count = {
            let Some(primary) = self.page_by_index(primary_index) else {
                return;
            };
            let secondary = pages.get(1).and_then(|index| self.page_by_index(*index));
            let animation = self
                .animation
                .as_ref()
                .filter(|animation| animation.index == primary_index);

            let mut visual: Vec<(usize, &PageImage)> = vec![(primary_index, primary)];
            if let Some(secondary) = secondary {
                visual.push((secondary.index, secondary));
            }
            if self.direction == ReadingDirection::Rtl {
                visual.reverse();
            }

            let mut cursor = image_rect.left();
            for (index, page) in &visual {
                let page_height = max_height * view_scale;
                let page_width =
                    page_height * page.source_size.w as f32 / page.source_size.h.max(1) as f32;
                let page_rect = egui::Rect::from_min_size(
                    egui::pos2(cursor, image_rect.center().y - page_height * 0.5),
                    egui::vec2(page_width, page_height),
                );
                if *index == primary_index
                    && let Some(animation) = animation
                {
                    painter.image(
                        animation.texture.id(),
                        page_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                } else {
                    paint_page_tiles(&painter, page, page_rect, egui::Color32::WHITE);
                }
                // A hairline edge: the last cue that this is a sheet of paper on
                // the desk, and it also frames transparent pages.
                painter.rect_stroke(
                    page_rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(1.0, theme::page_edge()),
                    egui::StrokeKind::Inside,
                );
                cursor += page_width + if visual.len() > 1 { page_gap } else { 0.0 };
            }

            self.paint_status(ui, &painter, rect, primary, animation, view_scale);
            visual.len()
        };

        self.maybe_redecode(ui.ctx(), primary_index, primary_source, primary_tex, fit);
        if visual_count > 1
            && self.redecode_inflight.is_none()
            && let Some(secondary_index) = pages.get(1).copied()
            && self
                .redecode_target
                .is_none_or(|(timer_index, _, _)| timer_index == secondary_index)
            && let Some(page) = self.page_by_index(secondary_index)
        {
            // The initial spread decode splits the pixel budget across two
            // pages, so both need the same zoom-triggered upgrade. A pending
            // primary timer still wins; a pending secondary timer must be
            // allowed through so its debounce can actually complete.
            let (source, tex_size) = (page.source_size, page.tex_size);
            self.maybe_redecode(ui.ctx(), secondary_index, source, tex_size, fit);
        }
        self.paint_loading(ui, &painter, rect);
    }

    pub(super) fn paint_status(
        &self,
        ui: &egui::Ui,
        painter: &egui::Painter,
        rect: egui::Rect,
        primary: &PageImage,
        animation: Option<&AnimationPlayback>,
        view_scale: f32,
    ) {
        if !self.settings.show_status {
            return;
        }
        let status_bar = egui::Rect::from_min_max(
            egui::pos2(rect.left(), rect.bottom() - 26.0),
            egui::pos2(rect.right(), rect.bottom()),
        );
        let _ = status_bar;

        let scale_text = if primary.stats.divisor > 1 {
            format!("1/{} 스케일", primary.stats.divisor)
        } else if primary.stats.resampled {
            "리샘플".to_owned()
        } else {
            "원본".to_owned()
        };
        let zoom_percent = view_scale * 100.0;
        let frame_ms = ui.ctx().input(|input| input.stable_dt) * 1000.0;
        let hdr_text = if primary.is_float {
            let label = if primary.is_hdr {
                "HDR 출력"
            } else {
                primary.tonemap.operator
            };
            format!(
                " · {label} · EV {:+.1} · DR {:.1}",
                primary.tonemap.total_ev, primary.tonemap.dynamic_range
            )
        } else {
            String::new()
        };
        let raw_text = if primary.is_raw {
            format!(" · RAW {}×{}", primary.full_size.w, primary.full_size.h)
        } else {
            String::new()
        };
        let exif = primary.info.summary();
        let exif_text = if exif.is_empty() {
            String::new()
        } else {
            format!(" · {exif}")
        };
        let animation_text = animation
            .map(|animation| {
                format!(
                    " · 애니메이션 {}/{}",
                    animation.frame_index + 1,
                    animation.animation.frames.len()
                )
            })
            .unwrap_or_default();
        let compact = rect.width() < 900.0;
        let latency_text = if self.perf_log.is_some() {
            format!(
                " · nav p95 {:.1}ms · preview p95 {:.1}ms",
                p95_ms(&self.nav_samples),
                p95_ms(&self.preview_samples)
            )
        } else {
            String::new()
        };
        let status = if compact {
            format!(
                "{} / {} · {:.0}% · {} · {}bit{}{} · {:.1} ms{}",
                primary.index + 1,
                self.page_count(),
                zoom_percent,
                primary.format,
                primary.bits,
                raw_text,
                hdr_text,
                frame_ms,
                latency_text,
            )
        } else {
            format!(
                "{} / {} · {:.0}% · {} · {}bit · {}×{} → {}×{} · 디코드 {:.0} ms · {}{}{}{}{} · {:.1} ms/frame{}",
                primary.index + 1,
                self.page_count(),
                zoom_percent,
                primary.format,
                primary.bits,
                primary.source_size.w,
                primary.source_size.h,
                primary.tex_size.w,
                primary.tex_size.h,
                primary.stats.decode_ms,
                scale_text,
                raw_text,
                hdr_text,
                exif_text,
                animation_text,
                frame_ms,
                latency_text,
            )
        };
        // A paper chip keeps the reading data legible over any artwork, and
        // keeps the bottom of the canvas free of a full-width band.
        let font = egui::FontId::proportional(12.0);
        let galley = painter.layout_no_wrap(status, font.clone(), theme::text_dim());
        let pad = egui::vec2(10.0, 5.0);
        let pill_size = galley.size() + pad * 2.0;
        let pill = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 12.0, rect.bottom() - 12.0 - pill_size.y),
            pill_size,
        );
        painter.rect_filled(pill, 9.0, theme::panel_2());
        painter.rect_stroke(
            pill,
            9.0,
            egui::Stroke::new(1.0, theme::border()),
            egui::StrokeKind::Inside,
        );
        painter.galley(pill.min + pad, galley, theme::text_dim());
        if rect.width() > 1520.0 {
            painter.text(
                egui::pos2(rect.right() - 14.0, rect.bottom() - 12.0),
                egui::Align2::RIGHT_BOTTOM,
                "휠/←→: 페이지 · Ctrl+휠: 줌 · 드래그: 이동 · D: 스프레드 · V: 연속 · B: 북마크 · S: 슬라이드쇼",
                egui::FontId::proportional(11.0),
                theme::muted(),
            );
        }
    }

    /// Draw the previous page as a placeholder while the next page or
    /// source decodes. It uses the same fit/zoom/pan as the normal page path so
    /// switching does not shrink the image to fit the window and then jump back
    /// when the new page arrives.
    pub(super) fn paint_placeholder(&self, painter: &egui::Painter, rect: egui::Rect) {
        let Some(page) = self.page.as_ref().or(self.secondary.as_ref()) else {
            return;
        };
        let source = page.source_size;
        if source.w == 0 || source.h == 0 || page.tiles.is_empty() {
            return;
        }
        let available_width = rect.width().max(1.0);
        let base_fit = match self.fit_mode {
            FitMode::Fit => {
                (available_width / source.w as f32).min(rect.height() / source.h as f32)
            }
            FitMode::Width => available_width / source.w as f32,
            FitMode::Height => rect.height() / source.h as f32,
            FitMode::Original => 1.0,
        };
        let fit = if self.fit_mode == FitMode::Original || self.settings.allow_upscale {
            base_fit.clamp(0.0001, 16.0)
        } else {
            base_fit.min(1.0).clamp(0.0001, 16.0)
        };
        let view_scale = fit * self.zoom;
        let draw_size = egui::vec2(source.w as f32 * view_scale, source.h as f32 * view_scale);
        if !draw_size.x.is_finite() || !draw_size.y.is_finite() || draw_size.x <= 0.0 {
            return;
        }
        let image_rect = egui::Rect::from_center_size(rect.center() + self.pan, draw_size);
        // Keep the previous page undimmed for a moment: a fast turn should look
        // like a direct swap, not a loading screen. Only a genuinely slow decode
        // fades it out and shows the label.
        let tint = if self.loading_placeholder_dimmed() {
            egui::Color32::from_gray(180)
        } else {
            egui::Color32::WHITE
        };
        paint_page_tiles(painter, page, image_rect, tint);
    }

    pub(super) fn loading_placeholder_dimmed(&self) -> bool {
        let delay = if self.placeholder_same_source {
            LOADING_DIM_DELAY_SAME_SOURCE
        } else {
            LOADING_DIM_DELAY
        };
        self.loading_since
            .is_some_and(|since| since.elapsed() >= delay)
    }

    pub(super) fn paint_loading(&self, _ui: &egui::Ui, painter: &egui::Painter, rect: egui::Rect) {
        if self.page_loading {
            // A current page (even a provisional preview) is content: do not
            // cover it with a centered label.
            let has_current = self
                .page
                .as_ref()
                .is_some_and(|page| page.index == self.current && !self.page_stale);
            // Slow same-source turns may show the centered label once the
            // placeholder has dimmed. A folder switch never takes over the
            // canvas: the previous page stays visible and a corner hint is
            // enough until the new page is ready.
            let show_center = self.page.is_none()
                || (self.placeholder_same_source
                    && !has_current
                    && self.loading_placeholder_dimmed());
            if show_center {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "불러오는 중…",
                    egui::FontId::proportional(18.0),
                    theme::text(),
                );
            }
        }
        let scanning = self
            .pending_open
            .as_ref()
            .is_some_and(|pending| pending.started.elapsed() >= LOADING_HINT_DELAY);
        let switching = self.page_loading
            && !self.placeholder_same_source
            && self
                .loading_since
                .is_some_and(|since| since.elapsed() >= LOADING_HINT_DELAY)
            && self
                .page
                .as_ref()
                .is_none_or(|page| page.index != self.current || self.page_stale);
        if scanning || switching {
            let label = self
                .pending_open
                .as_ref()
                .map(|pending| {
                    Path::new(&pending.label)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "소스".to_owned())
                })
                .unwrap_or_else(|| "새 폴더".to_owned());
            painter.text(
                egui::pos2(rect.right() - 14.0, rect.top() + 12.0),
                egui::Align2::RIGHT_TOP,
                format!("{label} 여는 중…"),
                egui::FontId::proportional(12.0),
                theme::muted(),
            );
        }
        // Stack the loading label and redecode badge instead of drawing both
        // in the same top-right corner during a source switch + zoom.
        let status_y = rect.top() + 12.0 + if scanning || switching { 17.0 } else { 0.0 };
        if let Some(error) = &self.load_error {
            painter.text(
                egui::pos2(rect.center().x, rect.top() + 20.0),
                egui::Align2::CENTER_TOP,
                error,
                egui::FontId::proportional(14.0),
                theme::danger(),
            );
        }
        if self.redecode_target.is_some() || self.redecode_inflight.is_some() {
            painter.text(
                egui::pos2(rect.right() - 14.0, status_y),
                egui::Align2::RIGHT_TOP,
                "고해상도 준비 중…",
                egui::FontId::proportional(12.0),
                theme::accent(),
            );
        } else if let Some(ms) = self.last_redecode_ms {
            painter.text(
                egui::pos2(rect.right() - 14.0, status_y),
                egui::Align2::RIGHT_TOP,
                format!("고해상도 디코드 {ms:.0} ms"),
                egui::FontId::proportional(12.0),
                theme::muted(),
            );
        }
    }

    // -------------------------------------------------------------- HDR panel
    pub(super) fn maybe_redecode(
        &mut self,
        ctx: &egui::Context,
        index: usize,
        source: Size,
        tex_size: Size,
        fit: f32,
    ) {
        let current_area = u64::from(tex_size.w) * u64::from(tex_size.h);
        if current_area == 0 {
            return;
        }

        let ppp = ctx.pixels_per_point();
        let view_scale = fit * self.zoom;
        let needed_w = f64::from(source.w) * f64::from(view_scale) * f64::from(ppp);
        let needed_h = f64::from(source.h) * f64::from(view_scale) * f64::from(ppp);
        let needed_area = (needed_w * needed_h) as u64;

        // Re-decodes are also tiled on upload; only interactive pixel area
        // should cap their resolution.
        let max_side = CONTINUOUS_MAX_SIDE;
        let mut divisor_cap = 1u32;
        while divisor_cap < 8 {
            let area_ok =
                source.area() / u64::from(divisor_cap * divisor_cap) <= INTERACTIVE_MAX_PIXELS;
            let side_ok = source.w / divisor_cap <= max_side && source.h / divisor_cap <= max_side;
            if area_ok && side_ok {
                break;
            }
            divisor_cap *= 2;
        }
        let achievable_area = source.area() / u64::from(divisor_cap * divisor_cap);
        let at_max_level = current_area as f64 >= achievable_area as f64 * 0.95;

        let wants_more = !at_max_level
            && needed_area > current_area * 13 / 10
            && current_area < source.area().min(INTERACTIVE_MAX_PIXELS);

        if !wants_more {
            // Only clear this page's own debounce. Clearing unconditionally
            // erased the secondary page's timer every frame in spread mode.
            if self
                .redecode_target
                .is_some_and(|(timer_index, _, _)| timer_index == index)
            {
                self.redecode_target = None;
            }
            return;
        }

        let target = needed_area.clamp(current_area + 1, INTERACTIVE_MAX_PIXELS);

        // JPEG DCT scaling cannot always deliver the requested target: e.g.
        // 15 MP source -> 1/2 scale is 3.75 MP even when 8 MP was requested.
        // After one such result, stop re-queuing the same request. A larger
        // zoom target or a different decoder output clears the plateau.
        if let Some(&(plateau_target, plateau_area)) = self.redecode_plateau.get(&index) {
            if current_area == plateau_area
                && target <= plateau_target.saturating_add(plateau_target / 8)
            {
                if self
                    .redecode_target
                    .is_some_and(|(timer_index, _, _)| timer_index == index)
                {
                    self.redecode_target = None;
                }
                return;
            }
            self.redecode_plateau.remove(&index);
        }

        // Keep at most one background redecode alive. Wait for it to finish
        // before considering a newer zoom target; this avoids a queue of
        // increasingly expensive decodes.
        if let Some((inflight_index, _)) = self.redecode_inflight {
            if inflight_index == index {
                if self
                    .redecode_target
                    .is_some_and(|(timer_index, _, _)| timer_index == index)
                {
                    self.redecode_target = None;
                }
                return;
            }
            self.redecode_inflight = None;
        }

        let now = Instant::now();
        let is_primary = index == self.current;
        match update_redecode_timer(&mut self.redecode_target, index, target, now, is_primary) {
            RedecodeTimerDecision::Keep => {}
            RedecodeTimerDecision::Reset => ctx.request_repaint_after(REDECODE_DELAY),
            // A secondary page must not replace the primary page's pending
            // debounce; the primary is drawn first and owns the next result.
            RedecodeTimerDecision::Blocked => return,
        }

        let Some((timer_index, target, at)) = self.redecode_target else {
            return;
        };
        if timer_index != index {
            return;
        }
        if Instant::now() < at {
            ctx.request_repaint_after(at.duration_since(Instant::now()));
            return;
        }

        let Some(source) = self.source.clone() else {
            self.redecode_target = None;
            return;
        };
        self.redecode_target = None;
        self.redecode_inflight = Some((index, target));
        tracing::debug!(
            index,
            target,
            current_area,
            needed_area,
            "queued high-resolution redecode"
        );
        self.loader.request(
            LoadKind::Redecode,
            self.generation,
            LoadPriority::Redecode,
            index,
            source,
            target,
            CONTINUOUS_MAX_SIDE,
        );
    }

    pub(super) fn start_animation(
        &mut self,
        ctx: &egui::Context,
        index: usize,
        animation: Animation,
    ) {
        let Some(frame) = animation.frames.first() else {
            return;
        };
        let Some(color) = color_image_from_rgba(
            &frame.rgba,
            animation.size.w as usize,
            animation.size.h as usize,
        ) else {
            self.show_toast(ctx, "손상된 애니메이션 프레임입니다".to_owned());
            return;
        };
        let texture_options = if self.settings.smooth_scaling {
            egui::TextureOptions::LINEAR
        } else {
            egui::TextureOptions::NEAREST
        };
        let texture = ctx.load_texture(
            format!("anim:{index}:{}x{}", animation.size.w, animation.size.h),
            color,
            texture_options,
        );
        let delay = Duration::from_millis(u64::from(frame.delay_ms.max(20)));
        if let Some(page) = &mut self.page
            && page.index == index
        {
            page.format = animation.format.clone();
        }
        self.animation = Some(AnimationPlayback {
            index,
            animation,
            frame_index: 0,
            loops_done: 0,
            finished: false,
            next_at: Instant::now() + delay,
            texture,
        });
        self.show_toast(
            ctx,
            format!(
                "{} 애니메이션 · {}프레임",
                self.animation
                    .as_ref()
                    .map(|animation| animation.animation.format.as_str())
                    .unwrap_or("IMG"),
                self.animation
                    .as_ref()
                    .map(|animation| animation.animation.frames.len())
                    .unwrap_or(0)
            ),
        );
        ctx.request_repaint_after(delay);
    }

    pub(super) fn update_animation(&mut self, ctx: &egui::Context) {
        let smooth = self.settings.smooth_scaling;
        let Some(animation) = &mut self.animation else {
            return;
        };
        let now = Instant::now();
        if animation.finished {
            return;
        }
        if now >= animation.next_at {
            let last = animation.animation.frames.len().saturating_sub(1);
            if animation.frame_index >= last {
                if let Some(limit) = animation.animation.loop_count {
                    animation.loops_done += 1;
                    if animation.loops_done >= limit {
                        // Keep the final frame instead of falling back to the
                        // static first-frame page texture.
                        animation.finished = true;
                        animation.next_at = now;
                        ctx.request_repaint();
                        return;
                    }
                }
                animation.frame_index = 0;
            } else {
                animation.frame_index += 1;
            }
            let frame = &animation.animation.frames[animation.frame_index];
            let Some(color) = color_image_from_rgba(
                &frame.rgba,
                animation.animation.size.w as usize,
                animation.animation.size.h as usize,
            ) else {
                // A truncated frame must stop playback, not abort the process
                // inside epaint's ColorImage::new assertion.
                self.animation = None;
                self.show_toast(ctx, "손상된 애니메이션 프레임입니다".to_owned());
                return;
            };
            animation.texture.set(
                color,
                if smooth {
                    egui::TextureOptions::LINEAR
                } else {
                    egui::TextureOptions::NEAREST
                },
            );
            animation.next_at = now + Duration::from_millis(u64::from(frame.delay_ms.max(20)));
        }
        ctx.request_repaint_after(animation.next_at.saturating_duration_since(now));
    }

    pub(super) fn ensure_continuous_slots(&mut self) {
        let len = self.page_count();
        if self.continuous.slots.len() != len {
            self.continuous.slots.resize(len, 1.4);
            self.continuous.widths.resize(len, None);
        }
    }

    /// Decode pages around the viewport, but keep their textures out of GPU
    /// memory until they are actually on screen.
    pub(super) fn request_continuous_pages(&mut self, visible: &[usize]) {
        for &index in visible {
            if self.continuous.pages.contains_key(&index)
                || self.continuous.failed.contains(&index)
                || self.page_inflight.contains(&index)
                || self.cache.contains(index)
            {
                continue;
            }
            // Foreground jobs also generate a 480px disk preview, but
            // `poll_loader` discards previews in continuous mode. Use the
            // prefetch lane so a scroll does not spend time writing thumbnails
            // that are immediately thrown away.
            self.request_page_prefetch(index);
        }
    }

    /// Upload textures for pages that intersect the viewport. Pages just outside
    /// stay in the CPU cache and are uploaded when they scroll back in.
    pub(super) fn ensure_continuous_visuals(&mut self, ctx: &egui::Context, visible: &[usize]) {
        let mut protect = self.protected_cache_indices();
        protect.extend_from_slice(visible);
        for &index in visible {
            if self.continuous.pages.contains_key(&index)
                || self.continuous.failed.contains(&index)
                || self.page_inflight.contains(&index)
            {
                continue;
            }
            if let Some(decoded) = self.cache.take(index) {
                self.update_continuous_size(index, decoded.stats.source);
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
                        self.continuous.pages.insert(index, page);
                    }
                    Err(error) => {
                        self.continuous.failed.insert(index);
                        self.show_toast(ctx, format!("타일 업로드 실패: {error}"));
                    }
                }
                self.cache.insert(index, decoded, &protect);
            } else {
                self.request_page(index);
            }
        }
    }

    pub(super) fn continuous_canvas(&mut self, ui: &mut egui::Ui) {
        self.ensure_continuous_slots();
        let ctx = ui.ctx().clone();
        if self.stress_scroll_remaining > 0 {
            let now = Instant::now();
            if now >= self.stress_scroll_next_at {
                self.continuous.pending_scroll = Some(self.continuous.scroll_offset + 40.0);
                self.stress_scroll_remaining -= 1;
                self.stress_scroll_next_at = now + Duration::from_millis(16);
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }
        let available = ui.available_size();
        // Ctrl+wheel and pinch reach egui as `zoom_delta`; without this the
        // continuous view ignored the shortcut shown in the status bar.
        let zoom_delta = ctx.input(|input| input.zoom_delta());
        if (zoom_delta - 1.0).abs() > 0.0001 {
            let old_zoom = self.zoom.clamp(0.25, 4.0);
            let new_zoom = (old_zoom * zoom_delta).clamp(0.25, 4.0);
            if (new_zoom - old_zoom).abs() > 0.0001 {
                let view_rect = ui.max_rect();
                let anchor_view = ctx
                    .input(|input| input.pointer.hover_pos())
                    .map(|pointer| (pointer.y - view_rect.top()).clamp(0.0, view_rect.height()))
                    .unwrap_or(view_rect.height() * 0.5);
                let current_offset = self
                    .continuous
                    .pending_scroll
                    .unwrap_or(self.continuous.scroll_offset);
                let anchor_content = current_offset + anchor_view;
                self.continuous.pending_scroll =
                    Some((anchor_content * (new_zoom / old_zoom) - anchor_view).max(0.0));
                self.zoom = new_zoom;
            }
        }
        if let Some(percent) = self.initial_zoom_percent.take() {
            self.zoom = (percent / 100.0).clamp(0.25, 4.0);
        }
        let zoom = self.zoom.clamp(0.25, 4.0);
        let width = ((available.x - CONTINUOUS_MARGIN * 2.0).max(240.0) * zoom).max(240.0);

        if let Some(page) = &self.page
            && page.index == self.current
            && self
                .continuous
                .slots
                .get(self.current)
                .copied()
                .unwrap_or(1.0)
                == 1.4
        {
            let aspect = page.source_size.h as f32 / page.source_size.w.max(1) as f32;
            if let Some(slot) = self.continuous.slots.get_mut(self.current) {
                *slot = aspect;
            }
            // Keep the natural-width table in sync with the aspect table.
            // Otherwise a page decoded after its slot was filled keeps the old
            // natural width and the next layout uses a stale column width.
            if let Some(width) = self.continuous.widths.get_mut(self.current) {
                *width = Some(page.source_size.w as f32);
            }
        }

        let (layout, total_height) = continuous_layout(
            &self.continuous.slots,
            &self.continuous.widths,
            width,
            self.settings.webtoon_gap as f32,
            self.settings.webtoon_upscale,
            zoom,
        );
        self.continuous.content_width = width;
        self.view_scale = self.zoom.clamp(0.25, 4.0);

        if let Some(index) = self.continuous.scroll_to_index.take()
            && let Some(slot) = layout.get(index)
        {
            self.continuous.pending_scroll = Some(slot.0);
        }
        if !self.continuous.entered {
            self.continuous.pending_scroll =
                Some(layout.get(self.current).map(|slot| slot.0).unwrap_or(0.0));
            self.continuous.entered = true;
        }

        let scroll_top = self
            .continuous
            .pending_scroll
            .unwrap_or(self.continuous.scroll_offset);
        let prefetch = visible_indices(&layout, scroll_top, available.y, available.y * 0.5);
        self.request_continuous_pages(&prefetch);
        let render = visible_indices(&layout, scroll_top, available.y, 0.0);
        self.ensure_continuous_visuals(&ctx, &render);
        if self.continuous.pages.contains_key(&self.current)
            && self
                .page
                .as_ref()
                .is_some_and(|page| page.index == self.current)
        {
            // The streamed texture supersedes the single-page fallback; release
            // its GPU copy so a tall webtoon is not held twice.
            self.page = None;
        }
        self.continuous.visible = prefetch;
        self.continuous.loading = render.iter().any(|index| {
            !self.continuous.pages.contains_key(index) && !self.continuous.failed.contains(index)
        });

        // Keep only on-screen textures (plus current) in GPU memory.
        let keep: HashSet<usize> = render.iter().copied().collect();
        self.continuous
            .pages
            .retain(|index, _| keep.contains(index) || *index == self.current);

        let pending = self.continuous.pending_scroll.take();
        let pages = &self.continuous.pages;
        let fallback = self.page.as_ref();
        let current = self.current;
        let checkerboard = self.checkerboard;
        let background = self.background_color();
        let checker_size = self.settings.checker_size as f32;
        let mut scroll = egui::ScrollArea::both()
            .auto_shrink([false, false])
            // Mouse drag pans the webtoon as well as a touch screen would;
            // the old vertical-only area had no way to move horizontally.
            .scroll_source(egui::containers::scroll_area::ScrollSource {
                drag: egui::containers::scroll_area::DragScroll::Always,
                ..Default::default()
            });
        if let Some(offset) = pending {
            scroll = scroll.vertical_scroll_offset(offset);
        }

        let output = scroll.show_viewport(ui, |ui, viewport| {
            let (content_rect, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width().max(width), total_height),
                egui::Sense::hover(),
            );
            let painter = ui.painter();
            let clip = painter.clip_rect();

            for (index, (y, draw_width, height)) in layout.iter().enumerate() {
                let left = content_rect.center().x - draw_width * 0.5;
                let page_rect = egui::Rect::from_min_size(
                    egui::pos2(left, content_rect.top() + *y),
                    egui::vec2(*draw_width, *height),
                );
                if !page_rect.intersects(clip) {
                    continue;
                }
                if checkerboard {
                    paint_checkerboard(painter, page_rect, clip, checker_size, background);
                } else {
                    painter.rect_filled(page_rect, 4.0, background);
                }

                if let Some(page) = pages.get(&index) {
                    paint_page_tiles(painter, page, page_rect, egui::Color32::WHITE);
                } else if index == current
                    && let Some(page) = fallback
                {
                    paint_page_tiles(painter, page, page_rect, egui::Color32::WHITE);
                } else {
                    painter.rect_filled(page_rect, 4.0, theme::panel_2());
                    painter.text(
                        page_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        format!("{}", index + 1),
                        egui::FontId::proportional(28.0),
                        theme::muted(),
                    );
                }

                painter.text(
                    egui::pos2(page_rect.right() - 10.0, page_rect.top() + 10.0),
                    egui::Align2::RIGHT_TOP,
                    format!("{}", index + 1),
                    egui::FontId::proportional(12.0),
                    theme::muted(),
                );
            }
            viewport
        });

        let viewport = output.inner;
        self.continuous.scroll_offset = viewport.min.y;

        if let Some(index) = index_at(&layout, viewport.min.y + 2.0)
            && index != self.current
        {
            self.current = index;
            self.animation = None;
            self.redecode_target = None;
            self.redecode_inflight = None;
            self.redecode_plateau.clear();
            self.remember_current();
            if self.fullscreen && !self.ui_pinned_hidden {
                self.show_overlay(&ctx);
            }
        }

        let prefetch = visible_indices(
            &layout,
            self.continuous.scroll_offset,
            available.y,
            available.y * 0.5,
        );
        if let (Some(first), Some(last)) = (prefetch.first(), prefetch.last()) {
            self.loader
                .set_wanted_range(first.saturating_sub(1), last.saturating_add(1));
        }
        self.loader.set_focus(self.current);
        self.request_continuous_pages(&prefetch);
        let render = visible_indices(&layout, self.continuous.scroll_offset, available.y, 0.0);
        self.ensure_continuous_visuals(&ctx, &render);
        self.continuous.visible = prefetch;
        self.continuous.loading = render.iter().any(|index| {
            !self.continuous.pages.contains_key(index) && !self.continuous.failed.contains(index)
        });

        if self.continuous.loading {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        if self.settings.show_status {
            let frame_ms = ui.ctx().input(|input| input.stable_dt) * 1000.0;
            let rect = ui.max_rect();
            let latency = if self.perf_log.is_some() {
                format!(
                    " · nav p95 {:.1}ms · preview p95 {:.1}ms",
                    p95_ms(&self.nav_samples),
                    p95_ms(&self.preview_samples)
                )
            } else {
                String::new()
            };
            let text = format!(
                "연속 · {} / {} · 스크롤 {:.0}px · {:.1} ms/frame{}",
                self.current + 1,
                self.page_count(),
                self.continuous.scroll_offset,
                frame_ms,
                latency
            );
            let bar = egui::Rect::from_min_max(
                egui::pos2(rect.left(), rect.bottom() - 22.0),
                egui::pos2(rect.right(), rect.bottom()),
            );
            ui.painter()
                .rect_filled(bar, egui::CornerRadius::ZERO, theme::status_scrim());
            ui.painter().text(
                egui::pos2(rect.left() + 12.0, rect.bottom() - 6.0),
                egui::Align2::LEFT_BOTTOM,
                text,
                egui::FontId::proportional(12.0),
                theme::muted(),
            );
        }
    }

    pub(super) fn sync_title(&mut self, ctx: &egui::Context) {
        let title = match &self.source {
            Some(source) => {
                let pages = self
                    .display_indices()
                    .into_iter()
                    .filter_map(|index| source.page_name(index))
                    .collect::<Vec<_>>()
                    .join(" + ");
                let suffix = if pages.is_empty() {
                    String::new()
                } else {
                    format!(" · {pages}")
                };
                format!(
                    "{} — {}/{} — ComicFlow{}",
                    source.display_name(),
                    self.current + 1,
                    source.len(),
                    suffix
                )
            }
            None => "ComicFlow".to_owned(),
        };

        if self.last_title.as_deref() != Some(title.as_str()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = Some(title);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RedecodeTimerDecision, update_redecode_timer};
    use std::time::Instant;

    #[test]
    fn spread_pages_do_not_cancel_each_others_redecode_timer() {
        let now = Instant::now();
        let mut timer = None;
        assert_eq!(
            update_redecode_timer(&mut timer, 2, 8_000_000, now, true),
            RedecodeTimerDecision::Reset
        );
        assert_eq!(timer.map(|(index, _, _)| index), Some(2));

        // Secondary page must leave the primary timer alone.
        assert_eq!(
            update_redecode_timer(&mut timer, 3, 8_000_000, now, false),
            RedecodeTimerDecision::Blocked
        );
        assert_eq!(timer.map(|(index, _, _)| index), Some(2));

        // A primary request may replace a secondary timer (primary wins).
        assert_eq!(
            update_redecode_timer(&mut timer, 3, 8_000_000, now, false),
            RedecodeTimerDecision::Blocked
        );
        timer = Some((3, 8_000_000, now));
        assert_eq!(
            update_redecode_timer(&mut timer, 2, 8_000_000, now, true),
            RedecodeTimerDecision::Reset
        );
        assert_eq!(timer.map(|(index, _, _)| index), Some(2));

        // After the primary, the secondary can schedule its own debounce.
        timer = None;
        assert_eq!(
            update_redecode_timer(&mut timer, 3, 8_000_000, now, false),
            RedecodeTimerDecision::Reset
        );

        // An equivalent target for the same page keeps its existing deadline.
        assert_eq!(
            update_redecode_timer(&mut timer, 3, 8_000_001, now, false),
            RedecodeTimerDecision::Keep
        );
    }
}
