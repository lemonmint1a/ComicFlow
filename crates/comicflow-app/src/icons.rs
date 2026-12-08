//! Line icons shared with the Python build.
//!
//! `tools/make_icons.py` renders the same SVG paths into a white-on-transparent
//! atlas. Buttons tint the texture with the live theme colour, so one texture
//! covers normal, disabled, accent and filled states.

use eframe::egui;

use crate::theme;

pub struct Icons {
    atlas: egui::TextureHandle,
    atlas_size: [usize; 2],
    logo: egui::TextureHandle,
}

const ATLAS_COLS: usize = 8;
const ATLAS_CELL: usize = 48;

/// Keep this list in sync with `ICONS` in `tools/make_icons.py`.
const NAMES: [&str; 32] = [
    "folder_open",
    "file",
    "chevron_left",
    "chevron_right",
    "prev",
    "next",
    "fit",
    "direction",
    "spread",
    "continuous",
    "hdr",
    "bookmark",
    "bookmark_filled",
    "thumbs",
    "fullscreen",
    "settings",
    "play",
    "pause",
    "page",
    "archive",
    "image",
    "raw",
    "book_open",
    "clock",
    "trash",
    "close",
    "rotate",
    "original",
    "panel_right",
    "folder",
    "sun",
    "monitor",
];

impl Icons {
    pub fn new(ctx: &egui::Context) -> Self {
        let atlas = texture_from_png(
            ctx,
            "comicflow_icons",
            include_bytes!("../assets/icons.png"),
        );
        let logo = texture_from_png(ctx, "comicflow_logo", include_bytes!("../assets/icon.png"));
        let atlas_size = [
            ATLAS_COLS * ATLAS_CELL,
            NAMES.len().div_ceil(ATLAS_COLS) * ATLAS_CELL,
        ];
        Self {
            atlas,
            atlas_size,
            logo,
        }
    }

    pub fn paint(
        &self,
        painter: &egui::Painter,
        rect: egui::Rect,
        name: &str,
        tint: egui::Color32,
    ) {
        if !rect.is_positive() {
            return;
        }
        let index = NAMES
            .iter()
            .position(|candidate| *candidate == name)
            .unwrap_or(20);
        let col = index % ATLAS_COLS;
        let row = index / ATLAS_COLS;
        let (w, h) = (self.atlas_size[0], self.atlas_size[1]);
        let uv = egui::Rect::from_min_max(
            egui::pos2(
                (col * ATLAS_CELL) as f32 / w as f32,
                (row * ATLAS_CELL) as f32 / h as f32,
            ),
            egui::pos2(
                ((col + 1) * ATLAS_CELL) as f32 / w as f32,
                ((row + 1) * ATLAS_CELL) as f32 / h as f32,
            ),
        );
        painter.image(self.atlas.id(), rect, uv, tint);
    }

    pub fn paint_logo(&self, painter: &egui::Painter, rect: egui::Rect) {
        painter.image(
            self.logo.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }

    /// Logo tile that acts as the home button in the viewer toolbar.
    pub fn logo_button(&self, ui: &mut egui::Ui, size: f32, tooltip: &str) -> egui::Response {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::click());
        if response.hovered() {
            ui.painter().rect_filled(rect, 10.0, theme::panel_3());
        }
        self.paint_logo(ui.painter(), rect.shrink(size * 0.13));
        response.on_hover_text(tooltip)
    }

    /// Square icon button used by the toolbar and compact layouts.
    #[allow(clippy::too_many_arguments)]
    pub fn button(
        &self,
        ui: &mut egui::Ui,
        name: &str,
        size: f32,
        selected: bool,
        enabled: bool,
        tooltip: &str,
    ) -> egui::Response {
        let sense = if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        };
        let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), sense);
        let hovered = enabled && response.hovered();
        if selected || hovered {
            let fill = if selected {
                theme::accent_soft()
            } else {
                theme::panel_3()
            };
            ui.painter().rect_filled(rect, 10.0, fill);
        }
        let tint = if !enabled {
            theme::muted().gamma_multiply(0.6)
        } else if selected {
            theme::accent_ink()
        } else {
            theme::text_dim()
        };
        self.paint(ui.painter(), rect.shrink(size * 0.24), name, tint);
        response.on_hover_text(tooltip)
    }

    /// Narrow chevron-down button used for split buttons (fit / rotate menus).
    pub fn menu_arrow_button(
        &self,
        ui: &mut egui::Ui,
        width: f32,
        height: f32,
        tooltip: &str,
    ) -> egui::Response {
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
        let hovered = response.hovered();
        if hovered {
            ui.painter().rect_filled(rect, 10.0, theme::panel_3());
        }
        let center = rect.center();
        let stroke = egui::Stroke::new(
            1.6,
            if hovered {
                theme::text()
            } else {
                theme::muted()
            },
        );
        let half_width = 4.0;
        let half_height = 2.2;
        ui.painter().line_segment(
            [
                center + egui::vec2(-half_width, -half_height),
                center + egui::vec2(0.0, half_height),
            ],
            stroke,
        );
        ui.painter().line_segment(
            [
                center + egui::vec2(0.0, half_height),
                center + egui::vec2(half_width, -half_height),
            ],
            stroke,
        );
        response.on_hover_text(tooltip)
    }

    /// Rounded label used for format/HDR/progress badges.
    pub fn badge(
        ui: &mut egui::Ui,
        text: &str,
        fill: egui::Color32,
        color: egui::Color32,
    ) -> egui::Response {
        let font = egui::FontId::proportional(10.0);
        let galley = ui
            .painter()
            .layout_no_wrap(text.to_owned(), font.clone(), color);
        let width = galley.size().x + 18.0;
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 9.0, fill);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            text,
            font,
            color,
        );
        response
    }

    /// Primary/secondary welcome button with an optional leading icon.
    #[allow(clippy::too_many_arguments)]
    pub fn pill_button(
        &self,
        ui: &mut egui::Ui,
        label: &str,
        icon: Option<&str>,
        width: f32,
        height: f32,
        primary: bool,
        enabled: bool,
    ) -> egui::Response {
        let sense = if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        };
        let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), sense);
        let hovered = enabled && response.hovered();
        let fill = if !enabled {
            theme::panel_2()
        } else if primary {
            if hovered {
                theme::shade(theme::accent_solid(), 0.08)
            } else {
                theme::accent_solid()
            }
        } else if hovered {
            theme::hover()
        } else {
            theme::panel_3()
        };
        let stroke = if primary {
            egui::Stroke::NONE
        } else {
            egui::Stroke::new(1.0, theme::border())
        };
        ui.painter()
            .rect(rect, 12.0, fill, stroke, egui::StrokeKind::Inside);
        let on = if primary {
            theme::on_accent()
        } else {
            theme::text()
        };
        let mut text_left = rect.left() + 18.0;
        if let Some(icon) = icon {
            self.paint(
                ui.painter(),
                egui::Rect::from_center_size(
                    egui::pos2(rect.left() + 28.0, rect.center().y),
                    egui::vec2(18.0, 18.0),
                ),
                icon,
                on,
            );
            text_left = rect.left() + 46.0;
        }
        ui.painter().text(
            egui::pos2(text_left, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(14.0),
            on,
        );
        if enabled {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        }
    }

    /// Icon + label pair for the viewer source title.
    pub fn title_with_icon(&self, ui: &mut egui::Ui, text: &str, icon: &str, max_width: f32) {
        let text_width = ui
            .painter()
            .layout_no_wrap(
                text.to_owned(),
                egui::FontId::proportional(15.0),
                theme::text(),
            )
            .size()
            .x;
        let width = text_width.min(max_width) + 40.0;
        let response = ui.allocate_ui_with_layout(
            egui::vec2(width, 20.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                self.paint(ui.painter(), rect, icon, theme::text());
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(text)
                            .size(15.0)
                            .family(crate::fonts::bold_family())
                            .strong(),
                    )
                    .truncate(),
                );
            },
        );
        response.response.on_hover_text(text);
    }
}

fn texture_from_png(ctx: &egui::Context, name: &str, bytes: &[u8]) -> egui::TextureHandle {
    let image = image::load_from_memory(bytes)
        .unwrap_or_else(|error| panic!("embedded {name}.png: {error}"))
        .to_rgba8();
    let (width, height) = image.dimensions();
    let pixels: Vec<egui::Color32> = image
        .pixels()
        .map(|pixel| egui::Color32::from_rgba_unmultiplied(pixel[0], pixel[1], pixel[2], pixel[3]))
        .collect();
    ctx.load_texture(
        name,
        egui::ColorImage::new([width as usize, height as usize], pixels),
        egui::TextureOptions::LINEAR,
    )
}
