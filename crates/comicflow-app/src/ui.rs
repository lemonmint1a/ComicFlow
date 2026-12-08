//! M5 chrome widgets: welcome screen, settings/shortcut/bookmark/jump dialogs.
//!
//! These are plain egui helpers. The app owns all state transitions; the
//! dialogs only edit a working copy and report the requested action.

use std::path::Path;

use comicflow_core::formats;
use comicflow_core::settings::{self, Settings};
use eframe::egui;

use crate::icons::Icons;
use crate::theme;

mod settings_dialog;

pub use settings_dialog::SettingsDialog;
pub(crate) use settings_dialog::control_baseline;

pub const ACCENT_CHOICES: [(&str, &str); 6] = [
    ("blue", "블루"),
    ("violet", "바이올렛"),
    ("green", "그린"),
    ("orange", "오렌지"),
    ("pink", "핑크"),
    ("cyan", "시안"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    None,
    Apply,
    Cancel,
    Shortcuts,
    TrimMemory,
    ClearRecent,
    Shell(bool),
    DefaultApps,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WelcomeAction {
    None,
    OpenFolder,
    OpenFile,
    OpenFiles,
    OpenRecent(usize),
    RemoveRecent(usize),
    ClearRecent,
    Settings,
    Shortcuts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookmarkAction {
    None,
    Jump(usize),
    ToggleCurrent,
    ClearAll,
    Close,
}

/// Contents of the shortcut reference window.
pub fn shortcuts_contents(ui: &mut egui::Ui) {
    ui.label(
        egui::RichText::new("만화를 빠르게 넘기고 화면을 내 방식대로 맞출 수 있습니다.")
            .size(12.0)
            .color(theme::muted()),
    );
    ui.add_space(6.0);
    let sections: [(&str, &[(&str, &str)]); 4] = [
        (
            "페이지",
            &[
                ("휠 아래 / Space", "다음 페이지"),
                ("휠 위 / Backspace", "이전 페이지"),
                ("← →", "이전 / 다음 페이지"),
                ("[ / ]", "이전 / 다음 폴더"),
                ("Home / End", "처음 / 마지막"),
                ("Ctrl+← / Ctrl+→", "처음 / 마지막"),
                ("G / Ctrl+G", "페이지 번호로 이동"),
            ],
        ),
        (
            "보기",
            &[
                ("F / W / H", "화면 / 폭 / 높이 맞춤"),
                ("1 / 0", "원본 크기 / 맞춤"),
                ("Ctrl+휠", "커서 기준 확대·축소"),
                ("+ / -", "확대 / 축소"),
                ("드래그", "확대 상태에서 이동"),
                ("전체 화면 가운데 클릭", "툴바 고정 숨김 / 다시 표시"),
            ],
        ),
        (
            "만화",
            &[
                ("D / V", "두 페이지 / 연속 보기"),
                ("L", "읽기 방향 (LTR ↔ RTL)"),
                ("T", "썸네일 패널"),
                ("I", "파일/EXIF 정보"),
                ("B", "현재 페이지 북마크"),
                ("Ctrl+B", "북마크 목록"),
                ("S", "슬라이드쇼 시작/정지"),
            ],
        ),
        (
            "HDR / 기타",
            &[
                ("F11 / 더블클릭", "전체 화면"),
                ("Esc", "전체 화면 종료 / 슬라이드쇼 정지"),
                ("Ctrl+O", "파일 열기"),
                ("Ctrl+Shift+O", "폴더 열기"),
                ("Ctrl+,", "설정"),
                ("Ctrl+H", "HDR/RAW 톤매핑"),
                ("? / F1", "이 단축키 창"),
            ],
        ),
    ];
    ui.columns(2, |columns| {
        shortcut_section(&mut columns[0], sections[0]);
        shortcut_section(&mut columns[0], sections[1]);
        shortcut_section(&mut columns[1], sections[2]);
        shortcut_section(&mut columns[1], sections[3]);
    });
}

fn shortcut_section(ui: &mut egui::Ui, section: (&str, &[(&str, &str)])) {
    let (title, rows) = section;
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new(title.to_uppercase())
            .size(10.0)
            .family(crate::fonts::bold_family())
            .strong()
            .color(theme::accent()),
    );
    egui::Grid::new(format!("shortcuts_{title}"))
        .num_columns(2)
        .spacing([14.0, 6.0])
        .show(ui, |ui| {
            for (keys, description) in rows {
                ui.label(
                    egui::RichText::new(*keys)
                        .size(11.0)
                        .family(crate::fonts::bold_family())
                        .strong()
                        .color(theme::text()),
                );
                ui.label(
                    egui::RichText::new(*description)
                        .size(11.0)
                        .color(theme::muted()),
                );
                ui.end_row();
            }
        });
}

/// Modal page-jump prompt.
#[derive(Default)]
pub struct JumpDialog {
    pub open: bool,
    text: String,
    focus: bool,
}

impl JumpDialog {
    pub fn request(&mut self, current: usize) {
        self.open = true;
        self.text = (current + 1).to_string();
        self.focus = true;
    }

    pub fn show(&mut self, ctx: &egui::Context, total: usize) -> Option<usize> {
        if !self.open {
            return None;
        }
        let mut result = None;
        let mut open = true;
        egui::Window::new("페이지 이동")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!("1 – {total}"));
                let output = egui::TextEdit::singleline(&mut self.text)
                    .desired_width(120.0)
                    .hint_text("페이지 번호")
                    .show(ui);
                let response = output.response;
                if self.focus {
                    response.request_focus();
                    let length = self.text.chars().count();
                    let mut state = output.state;
                    state
                        .cursor
                        .set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(0),
                            egui::text::CCursor::new(length),
                        )));
                    state.store(ui.ctx(), response.id);
                    self.focus = false;
                }
                let submitted = ui.input(|input| input.key_pressed(egui::Key::Enter))
                    && (response.has_focus() || response.lost_focus());
                let value = self.text.trim().parse::<usize>().ok();
                if (submitted || ui.button("이동").clicked())
                    && let Some(value) = value
                    && (1..=total).contains(&value)
                {
                    result = Some(value - 1);
                }
            });
        if !open {
            self.open = false;
        }
        if result.is_some() {
            self.open = false;
        }
        result
    }
}

/// Bookmark list window.
pub fn bookmarks_window(
    ctx: &egui::Context,
    open: &mut bool,
    pages: &[usize],
    current: usize,
    bookmarked: bool,
) -> BookmarkAction {
    let mut action = BookmarkAction::None;
    egui::Window::new("북마크")
        .open(open)
        .collapsible(false)
        .resizable(false)
        .default_width(280.0)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            let toggle = if bookmarked {
                "현재 페이지 북마크 해제"
            } else {
                "현재 페이지 북마크"
            };
            if ui.button(toggle).clicked() {
                action = BookmarkAction::ToggleCurrent;
            }
            ui.separator();
            if pages.is_empty() {
                ui.label(
                    egui::RichText::new("저장된 북마크가 없습니다.")
                        .size(12.0)
                        .color(theme::muted()),
                );
            } else {
                ui.label(
                    egui::RichText::new(format!("북마크 {}개", pages.len()))
                        .size(11.0)
                        .color(theme::muted()),
                );
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for page in pages {
                            let mut label = format!("{}페이지", page + 1);
                            if *page == current {
                                label.push_str("  (현재)");
                            }
                            if ui.selectable_label(*page == current, label).clicked() {
                                action = BookmarkAction::Jump(*page);
                            }
                        }
                    });
                ui.separator();
                if ui.button("북마크 모두 지우기").clicked() {
                    action = BookmarkAction::ClearAll;
                }
            }
        });
    if !*open {
        action = BookmarkAction::Close;
    }
    action
}

const RECENT_CARD_HEIGHT: f32 = 60.0;

/// Welcome / home screen.
pub fn welcome(ui: &mut egui::Ui, settings: &Settings, icons: &Icons) -> WelcomeAction {
    let mut action = WelcomeAction::None;
    let viewport = ui.max_rect();
    // The home screen is a gallery: let it grow with the window instead of
    // sitting in a fixed narrow column. Wide windows switch the recent list to
    // two columns so the rows do not turn into long empty strips.
    let column_width = (viewport.width() - 96.0).clamp(320.0, 1240.0);
    paint_vertical_gradient(
        ui.painter(),
        viewport,
        theme::shade(theme::bg(), 0.04),
        theme::bg(),
    );

    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(24.0);
        let (mark, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
        icons.paint_logo(ui.painter(), mark);
        ui.label(
            egui::RichText::new("ComicFlow")
                .size(15.0)
                .family(crate::fonts::bold_family())
                .strong(),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(20.0);
            if icons
                .button(ui, "settings", 36.0, false, true, "설정 (Ctrl+,)")
                .clicked()
            {
                action = WelcomeAction::Settings;
            }
            if icons
                .button(ui, "book_open", 36.0, false, true, "단축키 (? / F1)")
                .clicked()
            {
                action = WelcomeAction::Shortcuts;
            }
        });
    });
    // Short windows get a tighter top gap so the recent list still has room.
    let compact = viewport.height() < 780.0;
    ui.add_space(if compact { 8.0 } else { 14.0 });

    ui.vertical_centered(|ui| {
        let button_width = 150.0 + 138.0 + 118.0 + 20.0;
        ui.allocate_ui_with_layout(
            egui::vec2(column_width, 44.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.add_space(((column_width - button_width) * 0.5).max(0.0));
                if icons
                    .pill_button(
                        ui,
                        "폴더 열기",
                        Some("folder_open"),
                        150.0,
                        44.0,
                        true,
                        true,
                    )
                    .clicked()
                {
                    action = WelcomeAction::OpenFolder;
                }
                if icons
                    .pill_button(ui, "파일 열기", Some("file"), 138.0, 44.0, false, true)
                    .clicked()
                {
                    action = WelcomeAction::OpenFile;
                }
                if icons
                    .pill_button(ui, "여러 파일", Some("image"), 118.0, 44.0, false, true)
                    .clicked()
                {
                    action = WelcomeAction::OpenFiles;
                }
            },
        );
        ui.add_space(22.0);

        let (drop_rect, _) =
            ui.allocate_exact_size(egui::vec2(column_width, 90.0), egui::Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(drop_rect, 14.0, theme::panel_2());
        paint_dashed_rect(painter, drop_rect.shrink(0.5), theme::border_light());
        let icon_tile = egui::Rect::from_center_size(
            egui::pos2(drop_rect.left() + 48.0, drop_rect.center().y),
            egui::vec2(52.0, 52.0),
        );
        painter.rect_filled(icon_tile, 15.0, theme::accent().gamma_multiply(0.16));
        icons.paint(painter, icon_tile.shrink(14.0), "image", theme::accent());
        painter.text(
            egui::pos2(drop_rect.left() + 90.0, drop_rect.center().y - 10.0),
            egui::Align2::LEFT_CENTER,
            "여기에 폴더나 만화 파일을 끌어다 놓으세요",
            egui::FontId::proportional(13.0),
            theme::text_dim(),
        );
        painter.text(
            egui::pos2(drop_rect.left() + 90.0, drop_rect.center().y + 12.0),
            egui::Align2::LEFT_CENTER,
            formats::format_chips().join("  ·  "),
            egui::FontId::proportional(10.0),
            theme::muted(),
        );
        ui.add_space(22.0);

        ui.allocate_ui_with_layout(
            egui::vec2(column_width, 30.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.label(
                    egui::RichText::new("최근 항목")
                        .size(13.0)
                        .family(crate::fonts::bold_family())
                        .strong()
                        .color(theme::text_dim()),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !settings.recent.is_empty()
                        && ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("지우기")
                                        .size(11.0)
                                        .color(theme::muted()),
                                )
                                .frame(false),
                            )
                            .clicked()
                    {
                        action = WelcomeAction::ClearRecent;
                    }
                });
            },
        );
        ui.add_space(6.0);

        if settings.recent.is_empty() {
            egui::Frame::new()
                .fill(theme::panel_2())
                .corner_radius(18.0)
                .inner_margin(egui::Margin::symmetric(18, 24))
                .show(ui, |ui| {
                    ui.set_width(column_width - 36.0);
                    ui.vertical_centered(|ui| {
                        let (icon, _) =
                            ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
                        icons.paint(ui.painter(), icon, "book_open", theme::muted());
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new("아직 최근 항목이 없습니다")
                                .size(14.0)
                                .family(crate::fonts::bold_family())
                                .strong()
                                .color(theme::text_dim()),
                        );
                        ui.label(
                            egui::RichText::new("폴더나 만화 파일을 열면 여기에 표시됩니다.")
                                .size(11.0)
                                .color(theme::muted()),
                        );
                    });
                });
        } else {
            let columns = if column_width >= 980.0 { 2 } else { 1 };
            let gap = 14.0;
            let card_width = (column_width - gap * (columns - 1) as f32) / columns as f32;
            // Use the height that is left below the drop zone instead of a fixed
            // 300 pt window into the list. Capped so the list never pushes the
            // shortcut hint off the bottom edge.
            let list_height = (ui.available_height() - 64.0).clamp(120.0, viewport.height() * 0.62);
            egui::ScrollArea::vertical()
                .max_height(list_height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (row_index, row) in settings.recent.chunks(columns).enumerate() {
                        let (row_rect, _) = ui.allocate_exact_size(
                            egui::vec2(column_width, RECENT_CARD_HEIGHT + 6.0),
                            egui::Sense::hover(),
                        );
                        for (column, entry) in row.iter().enumerate() {
                            let index = row_index * columns + column;
                            let card = egui::Rect::from_min_size(
                                egui::pos2(
                                    row_rect.left() + column as f32 * (card_width + gap),
                                    row_rect.top(),
                                ),
                                egui::vec2(card_width, RECENT_CARD_HEIGHT),
                            );
                            let response = ui.interact(
                                card,
                                ui.scope_id().with(("recent", index)),
                                egui::Sense::click(),
                            );
                            let delete_rect = egui::Rect::from_center_size(
                                egui::pos2(card.right() - 30.0, card.center().y),
                                egui::vec2(26.0, 26.0),
                            );
                            let delete = ui.interact(
                                delete_rect,
                                ui.scope_id().with(("recent_delete", index)),
                                egui::Sense::click(),
                            );
                            // The delete widget sits on top of the card, so the
                            // card itself is not `hovered()` while the pointer
                            // is over the X. Include both states or the progress
                            // badge keeps covering the (already clickable) X.
                            let card_hovered = response.hovered() || delete.hovered();
                            paint_recent_card(
                                ui.painter(),
                                card,
                                entry,
                                icons,
                                card_hovered,
                                delete.hovered(),
                            );
                            if delete.clicked() {
                                action = WelcomeAction::RemoveRecent(index);
                            } else if response.clicked() {
                                action = WelcomeAction::OpenRecent(index);
                            }
                            delete.on_hover_text("최근 항목에서 제거");
                            response.on_hover_ui(|ui| {
                                // Keep the full path readable without letting a
                                // long network path cover the whole list.
                                ui.set_max_width(420.0);
                                let mut job = egui::text::LayoutJob::single_section(
                                    entry.path.clone(),
                                    egui::TextFormat {
                                        font_id: egui::FontId::proportional(11.0),
                                        color: theme::text(),
                                        ..Default::default()
                                    },
                                );
                                job.wrap = egui::text::TextWrapping {
                                    max_width: 400.0,
                                    max_rows: 4,
                                    break_anywhere: true,
                                    overflow_character: Some('…'),
                                };
                                ui.label(job);
                            });
                        }
                    }
                });
        }

        ui.add_space(14.0);
        ui.label(
            egui::RichText::new(
                "휠 · 페이지 이동      [ / ] · 폴더 이동      D · 두 페이지      \
                 L · 읽기 방향      F11 · 전체 화면      ? · 단축키",
            )
            .size(10.0)
            .color(theme::muted()),
        );
        ui.add_space(6.0);
    });

    action
}

/// Recent-item card. Text is elided by measured pixel width (not a character
/// count), so wide CJK names cannot spill out of the card.
fn paint_recent_card(
    painter: &egui::Painter,
    rect: egui::Rect,
    entry: &settings::RecentEntry,
    icons: &Icons,
    hovered: bool,
    delete_hovered: bool,
) {
    painter.rect_filled(
        rect,
        12.0,
        if hovered {
            theme::panel_3()
        } else {
            theme::panel_2()
        },
    );
    let (icon, color) = recent_icon(entry);
    let tile = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 32.0, rect.center().y),
        egui::vec2(40.0, 40.0),
    );
    painter.rect_filled(tile, 13.0, theme::panel_3());
    icons.paint(painter, tile.shrink(10.0), icon, color);

    let name = Path::new(&entry.path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| entry.path.clone());
    let name_font = egui::FontId::proportional(13.0);
    let path_font = egui::FontId::proportional(11.0);
    // Leave the right edge clear for the progress badge / remove button.
    let text_width = (rect.width() - 128.0).max(24.0);
    painter.text(
        egui::pos2(rect.left() + 62.0, rect.top() + 19.0),
        egui::Align2::LEFT_CENTER,
        elide_to_width(painter, &name, &name_font, text_width),
        name_font,
        theme::text(),
    );
    painter.text(
        egui::pos2(rect.left() + 62.0, rect.top() + 40.0),
        egui::Align2::LEFT_CENTER,
        elide_to_width(
            painter,
            &format!("{}  ·  {}", relative_time(entry.time), entry.path),
            &path_font,
            text_width,
        ),
        path_font,
        theme::muted(),
    );
    if hovered {
        // Hovering swaps the progress badge for a per-item remove button. Both
        // sit in the same reserved spot, so the text never has to reflow.
        let center = egui::pos2(rect.right() - 30.0, rect.center().y);
        painter.circle_filled(
            center,
            11.0,
            if delete_hovered {
                theme::hover()
            } else {
                theme::panel_3()
            },
        );
        icons.paint(
            painter,
            egui::Rect::from_center_size(center, egui::vec2(14.0, 14.0)),
            "close",
            if delete_hovered {
                theme::danger()
            } else {
                theme::muted()
            },
        );
    } else if entry.total > 1 || entry.page > 0 {
        // Show the resume point for every multi-page source, including
        // archives opened on their first page. A single-page entry has nothing
        // useful to resume, so it keeps no badge.
        let text = if entry.total > 0 {
            format!("{}/{}", entry.page + 1, entry.total)
        } else {
            format!("{}", entry.page + 1)
        };
        paint_badge(
            painter,
            egui::pos2(rect.right() - 30.0, rect.center().y),
            &text,
            theme::panel_3(),
            theme::text_dim(),
        );
    }
}

fn recent_icon(entry: &settings::RecentEntry) -> (&'static str, egui::Color32) {
    // Do not call `formats::classify()` here: it performs `Path::is_dir()`
    // every frame, which blocks the home screen for an offline SMB path.
    let ext = formats::ext_of(&entry.path);
    match entry.kind.as_str() {
        "zip" | "rar" | "7z" => ("archive", theme::text()),
        "pdf" => ("page", theme::text()),
        "raw" => ("raw", theme::orange()),
        "hdr" => ("hdr", theme::green()),
        "image" => ("image", theme::text()),
        // FolderSource is also used for a single image, so use the extension
        // when the stored kind is the generic "folder".
        _ if formats::is_raw_name_ext(&ext) => ("raw", theme::orange()),
        _ if formats::HDR_EXTS.contains(&ext.as_str()) => ("hdr", theme::green()),
        _ if formats::is_image_name(&entry.path) => ("image", theme::text()),
        _ => ("folder", theme::yellow()),
    }
}

fn paint_vertical_gradient(
    painter: &egui::Painter,
    rect: egui::Rect,
    top: egui::Color32,
    bottom: egui::Color32,
) {
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    painter.add(egui::Shape::mesh(mesh));
}

fn paint_dashed_rect(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.0, color);
    let dash = 7.0;
    let gap = 5.0;
    let draw_edge = |from: egui::Pos2, to: egui::Pos2, horizontal: bool| {
        let length = if horizontal {
            to.x - from.x
        } else {
            to.y - from.y
        };
        let mut offset = 0.0;
        while offset < length {
            let end = (offset + dash).min(length);
            let (a, b) = if horizontal {
                (
                    egui::pos2(from.x + offset, from.y),
                    egui::pos2(from.x + end, from.y),
                )
            } else {
                (
                    egui::pos2(from.x, from.y + offset),
                    egui::pos2(from.x, from.y + end),
                )
            };
            painter.line_segment([a, b], stroke);
            offset += dash + gap;
        }
    };
    draw_edge(rect.left_top(), rect.right_top(), true);
    draw_edge(rect.left_bottom(), rect.right_bottom(), true);
    draw_edge(rect.left_top(), rect.left_bottom(), false);
    draw_edge(rect.right_top(), rect.right_bottom(), false);
}

fn paint_badge(
    painter: &egui::Painter,
    center: egui::Pos2,
    text: &str,
    fill: egui::Color32,
    color: egui::Color32,
) {
    let font = egui::FontId::proportional(10.0);
    let galley = painter.layout_no_wrap(text.to_owned(), font, color);
    let size = galley.size();
    let rect = egui::Rect::from_center_size(center, egui::vec2(size.x + 18.0, 22.0));
    painter.rect_filled(rect, 9.0, fill);
    painter.galley(rect.center() - size * 0.5, galley, color);
}

fn relative_time(timestamp: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let delta = (now - timestamp).max(0);
    if delta < 60 {
        "방금 전".to_owned()
    } else if delta < 3600 {
        format!("{}분 전", delta / 60)
    } else if delta < 86_400 {
        format!("{}시간 전", delta / 3600)
    } else {
        format!("{}일 전", delta / 86_400)
    }
}

/// Truncate `text` to `max_width`, measured with `width_of`, and append `…`.
fn truncate_to_width(text: &str, max_width: f32, mut width_of: impl FnMut(&str) -> f32) -> String {
    if width_of(text) <= max_width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push('…');
        if width_of(&candidate) <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut result: String = chars[..lo].iter().collect();
    result.push('…');
    result
}

/// Pixel-accurate elide for painted text (handles CJK and proportional fonts).
fn elide_to_width(
    painter: &egui::Painter,
    text: &str,
    font: &egui::FontId,
    max_width: f32,
) -> String {
    truncate_to_width(text, max_width, |value| {
        painter
            .layout_no_wrap(value.to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
            .size()
            .x
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed_width(text: &str) -> f32 {
        text.chars().count() as f32 * 10.0
    }

    #[test]
    fn truncates_to_measured_width() {
        assert_eq!(truncate_to_width("abcdef", 60.0, fixed_width), "abcdef");
        assert_eq!(truncate_to_width("abcdef", 59.0, fixed_width), "abcd…");
        assert_eq!(truncate_to_width("abcdef", 30.0, fixed_width), "ab…");
        assert_eq!(truncate_to_width("abcdef", 10.0, fixed_width), "…");
        // Width is measured, not the character count, so wide glyphs behave
        // the same as narrow ones.
        assert_eq!(
            truncate_to_width("한글테스트", 40.0, fixed_width),
            "한글테…"
        );
    }
}
