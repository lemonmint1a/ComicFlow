//! Settings dialog tabs and action reporting.

use comicflow_core::settings::{self, Settings};
use eframe::egui;

use crate::loader::page_cache_bytes;
use crate::theme;

use super::{ACCENT_CHOICES, SettingsAction};

pub struct SettingsDialog {
    pub working: Settings,
    pub initial_accent: String,
    pub initial_theme: String,
    pub shell_installed: bool,
    tab: Tab,
    color: [u8; 3],
    confirm_clear: bool,
    pending_shell: Option<bool>,
    pending_default_apps: bool,
    pending_trim: bool,
    pending_clear_recent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    View,
    Comic,
    Hdr,
    Misc,
}

impl SettingsDialog {
    pub fn new(settings: &Settings) -> Self {
        let color = theme::parse_hex(&settings.bg_color)
            .map(|color| [color.r(), color.g(), color.b()])
            .unwrap_or([0xEF, 0xEB, 0xE4]);
        Self {
            working: settings.clone(),
            initial_accent: settings.accent.clone(),
            initial_theme: settings.theme.clone(),
            shell_installed: crate::win32::shell_menu_installed(),
            tab: Tab::View,
            color,
            confirm_clear: false,
            pending_shell: None,
            pending_default_apps: false,
            pending_trim: false,
            pending_clear_recent: false,
        }
    }

    /// Select a tab by name (`view`, `comic`, `hdr`, `misc`).
    pub fn select_tab(&mut self, name: &str) {
        self.tab = match name.to_ascii_lowercase().as_str() {
            "comic" => Tab::Comic,
            "hdr" => Tab::Hdr,
            "misc" | "windows" => Tab::Misc,
            _ => Tab::View,
        };
    }

    /// Contents of the settings window. The window chrome (title bar, close
    /// button) is provided by the native viewport, so this only draws the tabs,
    /// scrolled settings and the action buttons.
    pub fn show_contents(&mut self, ui: &mut egui::Ui) -> SettingsAction {
        let mut action = SettingsAction::None;

        // Reserve the action row as a bottom panel before anything else. A fixed
        // guess at the scroll height used to leave the row hanging past the
        // window edge (and clipped); a panel always keeps its own space, and the
        // scroll area fills whatever is left.
        egui::Panel::bottom("settings_actions")
            .frame(egui::Frame::NONE)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.separator();
                control_baseline(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("단축키 보기").clicked() {
                            action = SettingsAction::Shortcuts;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let save = egui::Button::new(
                                egui::RichText::new("저장")
                                    .color(theme::on_accent())
                                    .family(crate::fonts::bold_family())
                                    .strong(),
                            )
                            .fill(theme::accent_solid())
                            .stroke(egui::Stroke::NONE)
                            .corner_radius(9.0)
                            .min_size(egui::vec2(76.0, 30.0));
                            if ui.add(save).clicked() {
                                action = SettingsAction::Apply;
                            }
                            let cancel = egui::Button::new(egui::RichText::new("취소"))
                                .fill(theme::panel_3())
                                .stroke(egui::Stroke::new(1.0, theme::border()))
                                .corner_radius(9.0)
                                .min_size(egui::vec2(68.0, 30.0));
                            if ui.add(cancel).clicked() {
                                action = SettingsAction::Cancel;
                            }
                        });
                    });
                });
            });

        control_baseline(ui, |ui| {
            ui.horizontal(|ui| {
                tab_button(ui, &mut self.tab, Tab::View, "보기");
                tab_button(ui, &mut self.tab, Tab::Comic, "만화");
                tab_button(ui, &mut self.tab, Tab::Hdr, "HDR / RAW");
                tab_button(ui, &mut self.tab, Tab::Misc, "기타");
            });
        });
        ui.separator();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| match self.tab {
                Tab::View => self.view_tab(ui),
                Tab::Comic => self.comic_tab(ui),
                Tab::Hdr => self.hdr_tab(ui),
                Tab::Misc => self.misc_tab(ui),
            });

        if let Some(install) = self.pending_shell.take()
            && action == SettingsAction::None
        {
            action = SettingsAction::Shell(install);
        }
        if self.pending_default_apps && action == SettingsAction::None {
            self.pending_default_apps = false;
            action = SettingsAction::DefaultApps;
        }
        if self.pending_trim && action == SettingsAction::None {
            self.pending_trim = false;
            action = SettingsAction::TrimMemory;
        }
        if self.pending_clear_recent && action == SettingsAction::None {
            self.pending_clear_recent = false;
            action = SettingsAction::ClearRecent;
        }
        action
    }

    fn view_tab(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.working;
        egui::Grid::new("settings_view")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label("테마");
                control_baseline(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (key, label) in [("light", "밝게"), ("dark", "어둡게")] {
                            if ui.selectable_label(s.theme == key, label).clicked()
                                && s.theme != key
                            {
                                s.theme = key.to_owned();
                                // Follow the theme with the canvas colour unless the
                                // user picked their own.
                                if s.bg_color == settings::DEFAULT_CANVAS
                                    || s.bg_color == settings::DARK_CANVAS
                                {
                                    s.bg_color = if key == "dark" {
                                        settings::DARK_CANVAS.to_owned()
                                    } else {
                                        settings::DEFAULT_CANVAS.to_owned()
                                    };
                                }
                                theme::install(ui.ctx(), key);
                                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                            }
                        }
                    });
                });
                ui.end_row();

                ui.label("강조 색상");
                control_baseline(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (key, label) in ACCENT_CHOICES {
                            let selected = s.accent == key;
                            let color = theme::parse_hex(settings::accent(key).accent)
                                .unwrap_or(theme::accent());
                            let (rect, response) = ui
                                .allocate_exact_size(egui::vec2(32.0, 32.0), egui::Sense::click());
                            let painter = ui.painter();
                            painter.circle_filled(rect.center(), 11.0, color);
                            if selected {
                                painter.circle_stroke(
                                    rect.center(),
                                    14.5,
                                    egui::Stroke::new(2.0, theme::text()),
                                );
                            } else if response.hovered() {
                                painter.circle_stroke(
                                    rect.center(),
                                    14.5,
                                    egui::Stroke::new(1.0, theme::border()),
                                );
                            }
                            if response.clicked() {
                                s.accent = key.to_owned();
                                theme::set_accent(ui.ctx(), key);
                                // The main viewer lives in the root viewport; make it
                                // repaint so the accent preview is visible there too.
                                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                            }
                            response.on_hover_text(label);
                        }
                    });
                });
                ui.end_row();

                ui.label("기본 맞춤");
                combo(
                    ui,
                    "fit_mode",
                    &mut s.fit_mode,
                    &[
                        ("화면에 맞춤", "fit"),
                        ("폭에 맞춤", "width"),
                        ("높이에 맞춤", "height"),
                        ("원본 크기", "original"),
                    ],
                );
                ui.end_row();

                ui.label("");
                ui.checkbox(&mut s.allow_upscale, "작은 이미지도 화면에 맞게 확대");
                ui.end_row();

                ui.label("보간 필터");
                combo(
                    ui,
                    "interpolation",
                    &mut s.interpolation,
                    &[
                        ("Nearest", "nearest"),
                        ("Bilinear", "bilinear"),
                        ("Bicubic", "bicubic"),
                        ("Lanczos", "lanczos"),
                    ],
                );
                s.smooth_scaling = s.interpolation != "nearest";
                ui.end_row();

                ui.label("두 페이지 간격");
                control_baseline(ui, |ui| {
                    ui.add(egui::Slider::new(&mut s.page_gap, 0..=80).suffix(" px"));
                });
                ui.end_row();

                ui.label("배경");
                combo(
                    ui,
                    "bg_mode",
                    &mut s.bg_mode,
                    &[("단색", "solid"), ("체커보드", "checker")],
                );
                ui.end_row();

                ui.label("배경색");
                ui.horizontal(|ui| {
                    // The theme switch rewrites the canvas colour; keep the
                    // picker in sync with the working settings.
                    if let Some(parsed) = theme::parse_hex(&s.bg_color) {
                        let rgb = [parsed.r(), parsed.g(), parsed.b()];
                        if self.color != rgb {
                            self.color = rgb;
                        }
                    }
                    if ui.color_edit_button_srgb(&mut self.color).changed() {
                        s.bg_color = format!(
                            "#{:02x}{:02x}{:02x}",
                            self.color[0], self.color[1], self.color[2]
                        );
                    }
                    ui.label(
                        egui::RichText::new(format!(
                            "#{:02X}{:02X}{:02X}",
                            self.color[0], self.color[1], self.color[2]
                        ))
                        .monospace()
                        .size(12.0)
                        .color(theme::muted()),
                    );
                });
                ui.end_row();

                ui.label("체커 크기");
                control_baseline(ui, |ui| {
                    ui.add(egui::Slider::new(&mut s.checker_size, 8..=64).suffix(" px"));
                });
                ui.end_row();

                ui.label("");
                ui.checkbox(
                    &mut s.click_navigation,
                    "화면 좌/우 클릭으로 이전/다음 페이지",
                );
                ui.end_row();

                ui.label("클릭 넘김 영역");
                control_baseline(ui, |ui| {
                    ui.add(egui::Slider::new(&mut s.click_nav_zone, 10..=45).suffix(" %"))
                        .on_hover_text(
                            "화면 좌우에서 이 비율만큼 클릭하면 이전/다음 페이지로 넘깁니다.\n\
                             나머지 가운데 영역은 전체 화면에서 툴바 숨김 토글에 쓰입니다.",
                        );
                });
                ui.end_row();

                ui.label("파일 정보 위치");
                combo(
                    ui,
                    "info_pos",
                    &mut s.info_overlay_position,
                    &[
                        ("왼쪽 위", "top_left"),
                        ("오른쪽 위", "top_right"),
                        ("왼쪽 아래", "bottom_left"),
                        ("오른쪽 아래", "bottom_right"),
                    ],
                );
                ui.end_row();

                ui.label("");
                ui.checkbox(&mut s.hide_ui_fullscreen, "전체 화면에서 툴바 자동 숨김")
                    .on_hover_text(
                        "전체 화면에서 마우스를 멈추면 툴바를 숨깁니다.\n\
                         화면 가운데를 클릭하면 다시 클릭할 때까지 툴바를 고정해서 숨깁니다.",
                    );
                ui.end_row();

                ui.label("");
                ui.checkbox(&mut s.show_status, "상태 정보 표시");
                ui.end_row();

                ui.label("썸네일 크기");
                control_baseline(ui, |ui| {
                    ui.add(egui::Slider::new(&mut s.thumbnail_size, 88..=220).suffix(" px"));
                });
                ui.end_row();
            });
    }

    fn comic_tab(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.working;
        egui::Grid::new("settings_comic")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label("읽기 방향");
                combo(
                    ui,
                    "direction",
                    &mut s.direction,
                    &[
                        ("왼쪽 → 오른쪽 (일반)", "ltr"),
                        ("오른쪽 → 왼쪽 (일본 만화)", "rtl"),
                    ],
                );
                ui.end_row();

                ui.label("");
                ui.checkbox(&mut s.spread, "두 페이지를 한 화면에 표시");
                ui.end_row();

                ui.label("");
                ui.checkbox(&mut s.cover_alone, "첫 페이지(표지)는 단독으로 표시");
                ui.end_row();

                ui.label("");
                ui.checkbox(&mut s.continuous, "폴더를 열 때 연속 보기(웹툰) 사용");
                ui.end_row();

                ui.label("연속 보기 간격");
                control_baseline(ui, |ui| {
                    ui.add(egui::Slider::new(&mut s.webtoon_gap, 0..=80).suffix(" px"));
                });
                ui.end_row();

                ui.label("파일 정렬");
                combo(
                    ui,
                    "sort_mode",
                    &mut s.sort_mode,
                    &[
                        ("이름순 (자연 정렬)", "name"),
                        ("수정일순", "date"),
                        ("파일 크기순", "size"),
                    ],
                );
                ui.end_row();

                ui.label("");
                ui.checkbox(&mut s.remember_zoom, "페이지를 넘겨도 확대 배율 유지");
                ui.end_row();

                ui.label("");
                ui.checkbox(&mut s.resume_last, "마지막으로 보던 페이지부터 열기");
                ui.end_row();
            });
    }

    fn hdr_tab(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.working;
        egui::Grid::new("settings_hdr")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label("HDR 출력");
                combo(
                    ui,
                    "hdr_output",
                    &mut s.hdr_output,
                    &[
                        ("자동 (HDR 감지)", "auto"),
                        ("켜기 (강제 HDR)", "on"),
                        ("끄기 (항상 톤매핑)", "off"),
                    ],
                );
                ui.end_row();

                ui.label("");
                ui.label(
                    egui::RichText::new(
                        "HDR 출력 모드는 적용 즉시 전환됩니다. 실행 인자(--hdr)나 \
                         COMICFLOW_HDR가 있으면 그 값이 우선합니다.",
                    )
                    .size(10.0)
                    .color(theme::muted()),
                );
                ui.end_row();

                ui.label("기본 톤 곡선");
                combo(
                    ui,
                    "hdr_operator",
                    &mut s.hdr_operator,
                    &[
                        ("ACES (권장)", "aces"),
                        ("Filmic", "hable"),
                        ("Reinhard", "reinhard"),
                        ("Linear / 클리핑", "linear"),
                    ],
                );
                ui.end_row();

                ui.label("");
                ui.checkbox(&mut s.hdr_auto_exposure, "HDR/RAW 자동 노출");
                ui.end_row();

                ui.label("감마");
                control_baseline(ui, |ui| {
                    ui.add(
                        egui::Slider::new(&mut s.hdr_gamma, 0.5..=2.0)
                            .step_by(0.05)
                            .fixed_decimals(2),
                    );
                });
                ui.end_row();

                ui.label("채도");
                control_baseline(ui, |ui| {
                    ui.add(
                        egui::Slider::new(&mut s.hdr_saturation, 0.0..=2.0)
                            .step_by(0.05)
                            .fixed_decimals(2),
                    );
                });
                ui.end_row();

                ui.label("대비");
                control_baseline(ui, |ui| {
                    ui.add(
                        egui::Slider::new(&mut s.hdr_contrast, 0.5..=1.8)
                            .step_by(0.05)
                            .fixed_decimals(2),
                    );
                });
                ui.end_row();

                // `max_tonemap_pixels`, `raw_half_size` and
                // `raw_highlight_mode` were exposed here but never consumed by
                // the decoder or tone mapper. Keep the persisted fields for
                // forward compatibility, but do not pretend they do anything.
            });

        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "HDR/RAW float 페이지는 HDR 출력이 '자동'이고 Windows HDR과 디스플레이 \
                 헤드룸이 확인될 때 네이티브 HDR(scRGB)로 표시됩니다. 그 외에는 아래 \
                 톤 곡선으로 SDR에 맞춰 표시합니다.",
            )
            .size(11.0)
            .color(theme::muted()),
        );
    }

    fn misc_tab(&mut self, ui: &mut egui::Ui) {
        let effective_mb = page_cache_bytes(self.working.cache_mb, None) / (1024 * 1024);
        let s = &mut self.working;
        egui::Grid::new("settings_misc")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label("페이지 캐시");
                control_baseline(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::Slider::new(&mut s.cache_mb, 64..=2048)
                                .step_by(64.0)
                                .suffix(" MB"),
                        );
                        ui.label(
                            egui::RichText::new(format!("실효 최대 {effective_mb} MB"))
                                .size(11.0)
                                .color(theme::muted()),
                        );
                    });
                });
                ui.end_row();

                ui.label("mmap 캐시");
                ui.checkbox(&mut s.mmap_cache, "임시 파일 사용 (메모리 절약)")
                    .on_hover_text(
                        "RAM 한도를 넘는 페이지를 %TEMP%의 삭제 예약 파일로 옮깁니다. \
                         페이지 캐시는 유지되지만 임시 디스크를 사용합니다.",
                    );
                ui.end_row();

                ui.label("미리 읽을 페이지 수");
                control_baseline(ui, |ui| {
                    ui.add(egui::Slider::new(&mut s.prefetch, 0..=6));
                });
                ui.end_row();

                ui.label("유휴 캐시 해제");
                control_baseline(ui, |ui| {
                    ui.add(
                        egui::Slider::new(&mut s.idle_cache_sec, 0..=600).custom_formatter(
                            |value, _| {
                                if value <= 0.0 {
                                    "끔".to_owned()
                                } else {
                                    format!("{value:.0}초")
                                }
                            },
                        ),
                    )
                    .on_hover_text(
                        "입력이 없을 때 페이지 캐시를 비우고 working set을 반환합니다. \
                         0이면 끔. 다음 페이지는 다시 디코드합니다.",
                    );
                });
                ui.end_row();

                ui.label("슬라이드쇼 간격");
                control_baseline(ui, |ui| {
                    ui.add(egui::Slider::new(&mut s.slideshow_sec, 2..=60).suffix(" 초"));
                });
                ui.end_row();

                ui.label("최근 항목 수");
                control_baseline(ui, |ui| {
                    ui.add(egui::Slider::new(&mut s.recent_max, 0..=40));
                });
                ui.end_row();
            });

        ui.add_space(8.0);
        control_baseline(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("메모리 정리").clicked() {
                    self.pending_trim = true;
                }
                ui.label(
                    egui::RichText::new("페이지/썸네일 캐시를 비우고 working set을 반환합니다")
                        .size(11.0)
                        .color(theme::muted()),
                );
            });
        });

        ui.add_space(8.0);
        control_baseline(ui, |ui| {
            ui.horizontal(|ui| {
                if self.confirm_clear {
                    ui.colored_label(theme::danger(), "최근 항목과 이어보기 위치를 지울까요?");
                    if ui.button("지우기").clicked() {
                        s.clear_progress();
                        self.confirm_clear = false;
                        // Apply now like 메모리 정리: waiting for Save made the
                        // same tab's buttons behave inconsistently.
                        self.pending_clear_recent = true;
                    }
                    if ui.button("취소").clicked() {
                        self.confirm_clear = false;
                    }
                } else if ui.button("최근 항목 지우기").clicked() {
                    self.confirm_clear = true;
                }
            });
        });

        ui.add_space(10.0);
        ui.separator();
        ui.label(
            egui::RichText::new("WINDOWS 기본 앱")
                .size(11.0)
                .color(theme::muted()),
        );
        control_baseline(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("기본 프로그램 설정...").clicked() {
                    self.pending_default_apps = true;
                }
                ui.label(
                    egui::RichText::new("이미지 · HDR · RAW · CBZ/CBR/CB7 · PDF")
                        .size(11.0)
                        .color(theme::muted()),
                );
            });
        });
        ui.label(
            egui::RichText::new(
                "Windows 10/11은 앱이 기본 프로그램을 직접 지정하는 것을 허용하지 않습니다. \
                 버튼을 누르면 ComicFlow가 Windows 기본 앱 목록에 등록되고 설정 화면이 열립니다. \
                 거기서 ComicFlow를 선택하세요. 일반 ZIP/RAR/7Z는 이 목록에서 제외됩니다.",
            )
            .size(11.0)
            .color(theme::muted()),
        );
        ui.add_space(10.0);
        ui.separator();
        ui.label(
            egui::RichText::new("WINDOWS 탐색기")
                .size(11.0)
                .color(theme::muted()),
        );
        control_baseline(ui, |ui| {
            ui.horizontal(|ui| {
                let label = if self.shell_installed {
                    "탐색기 메뉴 제거"
                } else {
                    "탐색기 메뉴 등록"
                };
                if ui.button(label).clicked() {
                    self.pending_shell = Some(!self.shell_installed);
                }
                ui.label(
                    egui::RichText::new(if self.shell_installed {
                        "등록됨 · 폴더/바탕/파일 우클릭"
                    } else {
                        "등록 안 됨"
                    })
                    .size(11.0)
                    .color(theme::muted()),
                );
            });
        });
        ui.label(
            egui::RichText::new(
                "HKCU\\Software\\Classes에만 기록하며 관리자 권한이 필요 없습니다. \
                 폴더, 폴더 배경, 지원 파일 형식에 'ComicFlow로 열기'가 추가됩니다.",
            )
            .size(11.0)
            .color(theme::muted()),
        );
        ui.add_space(10.0);
        ui.separator();
        ui.label(
            egui::RichText::new(format!(
                "ComicFlow {}\n만화·웹툰을 위한 Windows 이미지 뷰어\n\
                 일반 이미지 · HDR/RAW · CBZ/CBR/CB7/PDF\n\
                 HDR 이미지는 SDR 모니터용으로 톤매핑됩니다.",
                comicflow_core::VERSION
            ))
            .size(11.0)
            .color(theme::muted()),
        );
    }
}

fn tab_button(ui: &mut egui::Ui, current: &mut Tab, tab: Tab, label: &str) {
    if ui.selectable_label(*current == tab, label).clicked() {
        *current = tab;
    }
}

/// Lay out one settings control on a fixed 32 pt baseline.
///
/// egui starts a horizontal row at `interact_size.y` (18 pt) and grows it when
/// a taller widget is added, so items added before a tall control stay a few
/// pixels above it. Sliders are the visible case: their rail is 18 pt while the
/// built-in value box is ~31 pt, which left the value box ~6 px below the label.
/// Reserving the full control height up front keeps the label, rail and value
/// box on one line without inflating plain checkbox rows.
pub(crate) fn control_baseline<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = 32.0;
        add(ui)
    })
    .inner
}

fn combo(ui: &mut egui::Ui, id: &str, value: &mut String, items: &[(&str, &str)]) {
    let selected = items
        .iter()
        .find(|(_, key)| *key == value.as_str())
        .map(|(label, _)| *label)
        .unwrap_or(value.as_str());
    egui::ComboBox::from_id_salt(id)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for (label, key) in items {
                ui.selectable_value(value, (*key).to_owned(), *label);
            }
        });
}
