//! Split from app.rs: pointer and global keyboard input.

use super::*;
use eframe::egui;
use std::time::Instant;

impl ComicFlowApp {
    /// Track whether `[`/`]` is being held. Auto-repeat may buffer several
    /// folders; releasing the key must stop the walk immediately instead of
    /// draining the queue after the user let go.
    pub(super) fn update_folder_key_state(&mut self, ui: &egui::Ui) {
        let (pressed, down) = ui.input(|input| {
            let pressed = input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key,
                        pressed: true,
                        ..
                    } if matches!(key, egui::Key::OpenBracket | egui::Key::CloseBracket)
                )
            });
            let down =
                input.key_down(egui::Key::OpenBracket) || input.key_down(egui::Key::CloseBracket);
            (pressed, down)
        });
        if pressed && self.folder_key_held_since.is_none() {
            self.folder_key_held_since = Some(Instant::now());
            self.folder_key_repeated = false;
        }
        if down {
            if self
                .folder_key_held_since
                .is_some_and(|since| since.elapsed() >= FOLDER_KEY_REPEAT_DELAY)
            {
                self.folder_key_repeated = true;
            }
            return;
        }
        if let Some(since) = self.folder_key_held_since.take() {
            let held = since.elapsed();
            if held >= FOLDER_KEY_REPEAT_DELAY || self.folder_key_repeated {
                self.stop_folder_queue();
            }
            self.folder_key_repeated = false;
        }
    }

    pub(super) fn handle_pointer_input(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        rect: egui::Rect,
        fit: f32,
    ) {
        let zone = response.interact_pointer_pos().map(|pointer| {
            click_zone(pointer.x, rect, self.settings.click_nav_zone).for_direction(self.direction)
        });
        let turns_page = self.settings.click_navigation
            && matches!(zone, Some(ClickZone::Prev | ClickZone::Next));

        if response.double_clicked() && !turns_page {
            // The first click was deferred by `handle_overlay_click`; cancel
            // that pin action before handling the fullscreen toggle.
            self.overlay_click_at = None;
            // With click navigation on, a double-click on a page-turn edge is
            // just two page turns; only the middle double-click toggles
            // fullscreen. Otherwise the first click turns the page and the
            // second one surprises the reader by entering fullscreen.
            self.toggle_fullscreen(ui.ctx());
        } else if response.clicked()
            && self.settings.click_navigation
            && let Some(zone) = zone
        {
            match zone {
                ClickZone::Prev => self.prev_page(ui.ctx()),
                ClickZone::Next => self.next_page(ui.ctx()),
                ClickZone::Center => {}
            }
        }

        if response.dragged() {
            self.pan += response.drag_delta();
        }

        if response.hovered() {
            // egui already turns Ctrl/Cmd + wheel into `zoom_delta` and leaves
            // `smooth_scroll_delta` at zero, so reading the scroll delta alone
            // made Ctrl+wheel do nothing. Use the same zoom API so pinch
            // gestures work too.
            let (scroll, zoom) =
                ui.input(|input| (input.smooth_scroll_delta.y, input.zoom_delta()));
            if (zoom - 1.0).abs() > 0.0001 {
                let old_scale = fit * self.zoom;
                let (min_zoom, max_zoom) = self.zoom_limits();
                let new_zoom = (self.zoom * zoom).clamp(min_zoom, max_zoom);
                let pointer = response.hover_pos().unwrap_or(rect.center());
                let center = rect.center() + self.pan;
                let anchor = (pointer - center) / old_scale;
                self.pan = pointer - rect.center() - anchor * (fit * new_zoom);
                self.zoom = new_zoom;
            } else if scroll.abs() > 0.01 {
                self.wheel_accum += scroll;
                if self.wheel_accum <= -WHEEL_STEP {
                    self.wheel_accum = 0.0;
                    self.next_page(ui.ctx());
                } else if self.wheel_accum >= WHEEL_STEP {
                    self.wheel_accum = 0.0;
                    self.prev_page(ui.ctx());
                }
            }
        }
    }

    pub(super) fn handle_global_keys(&mut self, ui: &egui::Ui) {
        let ctx = ui.ctx();
        self.update_folder_key_state(ui);
        let escape = ui.input(|input| input.key_pressed(egui::Key::Escape));
        if escape {
            if self.jump_dialog.open {
                self.jump_dialog = chrome::JumpDialog::default();
            } else if self.bookmarks_open {
                self.bookmarks_open = false;
            } else if self.shortcuts_open {
                self.close_shortcuts_window(ctx);
            } else if self.settings_window.is_some() {
                self.close_settings_window(ctx);
            } else if self.context_menu.is_some() {
                self.context_menu = None;
            } else if self.fullscreen {
                self.exit_fullscreen(ctx);
            } else if self.slideshow {
                self.stop_slideshow(ctx);
            } else if let Some(id) = ctx.memory(|memory| memory.focused()) {
                // Nothing to close: drop widget focus so single-key shortcuts
                // work again after tabbing to a button or editing a value.
                ctx.memory_mut(|memory| memory.surrender_focus(id));
            }
            return;
        }

        if self.settings_window.is_some()
            || self.shortcuts_open
            || self.bookmarks_open
            || self.jump_dialog.open
        {
            return;
        }

        if ctx.text_edit_focused() {
            // A real text field owns printable keys.
            return;
        }
        let pressed = |key: egui::Key| ui.input(|input| input.key_pressed(key));
        // egui 0.37 makes click widgets focusable. Navigation/activation keys
        // must reach the focused widget (sliders use the arrows; Space/Enter
        // activate a button). Other shortcuts below still run. Escape or a
        // canvas click releases focus.
        let focused_widget = ctx.memory(|memory| memory.focused());
        if focused_widget.is_some()
            && (pressed(egui::Key::ArrowLeft)
                || pressed(egui::Key::ArrowRight)
                || pressed(egui::Key::ArrowUp)
                || pressed(egui::Key::ArrowDown)
                || pressed(egui::Key::PageUp)
                || pressed(egui::Key::PageDown)
                || pressed(egui::Key::Home)
                || pressed(egui::Key::End)
                || pressed(egui::Key::Space)
                || pressed(egui::Key::Enter)
                || pressed(egui::Key::Tab))
        {
            return;
        }
        // Do not surrender focus on an idle frame: doing so made Tab focus
        // last exactly one frame, which broke keyboard slider/button use.
        // Escape above and canvas clicks already release focus.

        let modifiers = ui.input(|input| input.modifiers);

        if modifiers.ctrl {
            if pressed(egui::Key::O) {
                let folder = modifiers.shift;
                self.open_file_dialog(ctx, folder);
            }
            if pressed(egui::Key::Comma) {
                self.open_settings(ctx);
            }
            if pressed(egui::Key::G) {
                let current = self.current;
                self.jump_dialog.request(current);
            }
            if pressed(egui::Key::B) {
                self.bookmarks_open = true;
            }
            if pressed(egui::Key::H) {
                self.toggle_hdr_panel(ctx);
            }
            if pressed(egui::Key::ArrowLeft) {
                self.go_to(ctx, 0);
            }
            if pressed(egui::Key::ArrowRight) {
                let last = self.page_count().saturating_sub(1);
                self.go_to(ctx, last);
            }
            if pressed(egui::Key::Plus) || pressed(egui::Key::Equals) {
                self.zoom_by(1.25);
            }
            if pressed(egui::Key::Minus) {
                self.zoom_by(1.0 / 1.25);
            }
            return;
        }

        if pressed(egui::Key::F1) || pressed(egui::Key::Questionmark) {
            self.open_shortcuts(ctx);
            return;
        }
        if pressed(egui::Key::F11) {
            self.toggle_fullscreen(ctx);
            return;
        }

        if self.source.is_none() {
            return;
        }

        if pressed(egui::Key::ArrowRight)
            || pressed(egui::Key::ArrowDown)
            || pressed(egui::Key::PageDown)
            || pressed(egui::Key::Space)
        {
            self.next_page(ctx);
        }
        if pressed(egui::Key::ArrowLeft)
            || pressed(egui::Key::ArrowUp)
            || pressed(egui::Key::PageUp)
            || pressed(egui::Key::Backspace)
        {
            self.prev_page(ctx);
        }
        if pressed(egui::Key::OpenBracket) {
            self.navigate_folder(ctx, -1);
        }
        if pressed(egui::Key::CloseBracket) {
            self.navigate_folder(ctx, 1);
        }
        if pressed(egui::Key::Home) {
            self.go_to(ctx, 0);
        }
        if pressed(egui::Key::End) {
            let last = self.page_count().saturating_sub(1);
            self.go_to(ctx, last);
        }
        if pressed(egui::Key::D) {
            self.toggle_spread(ctx);
        }
        if pressed(egui::Key::V) || pressed(egui::Key::C) {
            self.toggle_view_mode(ctx);
        }
        if pressed(egui::Key::L) {
            self.toggle_direction(ctx);
        }
        if pressed(egui::Key::T) {
            self.toggle_thumbnails(ctx);
        }
        if pressed(egui::Key::I) {
            self.show_info = !self.show_info;
            ctx.request_repaint();
        }
        if pressed(egui::Key::B) {
            self.toggle_bookmark(ctx);
        }
        if pressed(egui::Key::S) {
            self.toggle_slideshow(ctx);
        }
        if pressed(egui::Key::G) {
            let current = self.current;
            self.jump_dialog.request(current);
        }

        if pressed(egui::Key::F) {
            self.set_fit(ctx, FitMode::Fit);
        }
        if pressed(egui::Key::W) {
            self.set_fit(ctx, FitMode::Width);
        }
        if pressed(egui::Key::H) {
            self.set_fit(ctx, FitMode::Height);
        }
        if pressed(egui::Key::Num1) {
            self.set_fit(ctx, FitMode::Original);
        }
        if pressed(egui::Key::Num0) {
            self.set_fit(ctx, FitMode::Fit);
        }

        if pressed(egui::Key::Plus) || pressed(egui::Key::Equals) {
            self.zoom_by(1.25);
        }
        if pressed(egui::Key::Minus) {
            self.zoom_by(1.0 / 1.25);
        }
    }
}
