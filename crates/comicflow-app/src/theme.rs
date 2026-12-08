//! Light-first palette, with the original dark theme kept as an option.
//!
//! The viewer is a gallery, so the chrome is near-white and the canvas is a
//! soft neutral: a white page still reads as paper, and the bars stay calm
//! instead of competing with the artwork. Text and semantic colours are tuned
//! for 4.5:1 against the surfaces they are drawn on (see the tests at the
//! bottom of this file).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use comicflow_core::settings;
use eframe::egui;

/// One complete UI palette. Values are compile-time constants so switching
/// themes never allocates; the active one is selected by [`palette`].
#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// Canvas behind the page (the "desk").
    pub bg: egui::Color32,
    /// Toolbars and the thumbnail sidebar.
    pub panel: egui::Color32,
    /// Cards, dialogs and other raised surfaces.
    pub panel_2: egui::Color32,
    /// Chips, inactive buttons, thumbnail wells.
    pub panel_3: egui::Color32,
    /// Hovered widget fill.
    pub hover: egui::Color32,
    pub toast_bg: egui::Color32,
    /// Text drawn on the toast; the toast stays dark in both themes.
    pub toast_text: egui::Color32,
    pub border: egui::Color32,
    /// Slightly stronger border for overlays on top of the canvas.
    pub border_light: egui::Color32,
    pub text: egui::Color32,
    pub text_dim: egui::Color32,
    pub muted: egui::Color32,
    pub green: egui::Color32,
    pub orange: egui::Color32,
    pub yellow: egui::Color32,
    pub danger: egui::Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> egui::Color32 {
    egui::Color32::from_rgb(r, g, b)
}

pub const LIGHT: Palette = Palette {
    dark: false,
    // Warm paper neutrals: a printed page should feel at home, not a cold
    // dashboard. The desk sits a step below the bars so the page reads as
    // paper laid on a surface.
    bg: rgb(0xEF, 0xEB, 0xE4),
    panel: rgb(0xFA, 0xF7, 0xF1),
    panel_2: rgb(0xFF, 0xFF, 0xFF),
    panel_3: rgb(0xED, 0xE8, 0xDF),
    hover: rgb(0xE5, 0xDF, 0xD4),
    toast_bg: rgb(0x23, 0x21, 0x1D),
    toast_text: rgb(0xF7, 0xF3, 0xEA),
    border: rgb(0xE3, 0xDC, 0xD0),
    border_light: rgb(0xD2, 0xC9, 0xBA),
    text: rgb(0x1A, 0x18, 0x15),
    text_dim: rgb(0x3E, 0x3A, 0x33),
    muted: rgb(0x6B, 0x65, 0x5B),
    green: rgb(0x0B, 0x7A, 0x58),
    orange: rgb(0x9A, 0x5B, 0x00),
    yellow: rgb(0x7B, 0x5D, 0x00),
    danger: rgb(0xB3, 0x26, 0x1E),
};

pub const DARK: Palette = Palette {
    dark: true,
    bg: rgb(0x08, 0x08, 0x0A),
    panel: rgb(0x0E, 0x0E, 0x10),
    panel_2: rgb(0x17, 0x17, 0x1A),
    panel_3: rgb(0x20, 0x20, 0x24),
    hover: rgb(0x2A, 0x2A, 0x31),
    toast_bg: rgb(0x2B, 0x2B, 0x30),
    toast_text: rgb(0xF2, 0xF2, 0xF5),
    border: rgb(0x26, 0x26, 0x2B),
    border_light: rgb(0x34, 0x34, 0x3B),
    text: rgb(0xF2, 0xF2, 0xF5),
    text_dim: rgb(0xC9, 0xC9, 0xCF),
    muted: rgb(0x9A, 0x9A, 0xA8),
    green: rgb(0x3E, 0xD6, 0xA3),
    orange: rgb(0xFF, 0xB1, 0x5C),
    yellow: rgb(0xF4, 0xCF, 0x6A),
    danger: rgb(0xFF, 0x7B, 0x72),
};

static DARK_MODE: AtomicBool = AtomicBool::new(false);
static ACCENT: AtomicU32 = AtomicU32::new(0x3d8bfd);
/// Accent pushed toward the foreground colour until text/icons can use it.
static ACCENT_INK: AtomicU32 = AtomicU32::new(0x3d8bfd);
/// Accent blended into the panel: selection fills, nav pills.
static ACCENT_SOFT: AtomicU32 = AtomicU32::new(0x1e3a63);
/// Accent suitable as a filled button behind light text.
static ACCENT_SOLID: AtomicU32 = AtomicU32::new(0x3d8bfd);

fn pack(color: egui::Color32) -> u32 {
    (u32::from(color.r()) << 16) | (u32::from(color.g()) << 8) | u32::from(color.b())
}

fn unpack(value: u32) -> egui::Color32 {
    rgb(
        ((value >> 16) & 0xff) as u8,
        ((value >> 8) & 0xff) as u8,
        (value & 0xff) as u8,
    )
}

pub fn palette() -> Palette {
    if DARK_MODE.load(Ordering::Relaxed) {
        DARK
    } else {
        LIGHT
    }
}

pub fn is_dark() -> bool {
    DARK_MODE.load(Ordering::Relaxed)
}

macro_rules! token {
    ($name:ident) => {
        pub fn $name() -> egui::Color32 {
            palette().$name
        }
    };
}

token!(bg);
token!(panel);
token!(panel_2);
token!(panel_3);
token!(hover);
token!(toast_bg);
token!(toast_text);
token!(border);
token!(border_light);
token!(text);
token!(text_dim);
token!(muted);
token!(green);
token!(orange);
token!(yellow);
token!(danger);

/// Parse `#rrggbb` (returns `None` for anything else).
pub fn parse_hex(value: &str) -> Option<egui::Color32> {
    let text = value.trim().trim_start_matches('#');
    if text.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(text, 16).ok()?;
    Some(rgb(
        ((value >> 16) & 0xff) as u8,
        ((value >> 8) & 0xff) as u8,
        (value & 0xff) as u8,
    ))
}

pub fn accent() -> egui::Color32 {
    unpack(ACCENT.load(Ordering::Relaxed))
}

/// Accent colour that is readable as text or an icon on panels.
pub fn accent_ink() -> egui::Color32 {
    unpack(ACCENT_INK.load(Ordering::Relaxed))
}

/// Accent tinted into the panel, for selected rows and pills.
pub fn accent_soft() -> egui::Color32 {
    unpack(ACCENT_SOFT.load(Ordering::Relaxed))
}

/// Colour used for soft elevation shadows (cards, overlays).
pub fn shadow() -> egui::Color32 {
    egui::Color32::from_black_alpha(if is_dark() { 90 } else { 26 })
}

/// Slightly stronger shadow for the page itself, so paper separates from the
/// desk even when both are light.
pub fn page_shadow() -> egui::Color32 {
    egui::Color32::from_black_alpha(if is_dark() { 130 } else { 46 })
}

/// Shadow for the gutter between a two-page spread.
pub fn spine_shadow() -> egui::Color32 {
    egui::Color32::from_black_alpha(if is_dark() { 110 } else { 30 })
}

/// Soft hairline around the page itself.
pub fn page_edge() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_white_alpha(18)
    } else {
        egui::Color32::from_black_alpha(22)
    }
}

/// Scrim behind the status line that floats on top of the page.
pub fn status_scrim() -> egui::Color32 {
    let palette = palette();
    if palette.dark {
        egui::Color32::from_black_alpha(140)
    } else {
        let paper = mix(palette.panel, palette.panel_2, 0.5);
        egui::Color32::from_rgba_unmultiplied(paper.r(), paper.g(), paper.b(), 214)
    }
}

/// Accent fill that carries white text with at least 4.5:1 contrast.
pub fn accent_solid() -> egui::Color32 {
    unpack(ACCENT_SOLID.load(Ordering::Relaxed))
}

/// Foreground colour drawn on top of a filled accent surface.
pub fn on_accent() -> egui::Color32 {
    if contrast(accent_solid(), egui::Color32::WHITE) >= 4.5 {
        egui::Color32::WHITE
    } else {
        rgb(0x0B, 0x0B, 0x10)
    }
}

/// Shift a colour toward white (`amount > 0`) or black (`amount < 0`).
pub fn shade(color: egui::Color32, amount: f32) -> egui::Color32 {
    let target = if amount >= 0.0 {
        egui::Color32::WHITE
    } else {
        egui::Color32::BLACK
    };
    mix(color, target, amount.abs())
}

/// Linear blend: `t = 0` returns `a`, `t = 1` returns `b`.
pub fn mix(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let t = t.clamp(0.0, 1.0);
    let channel = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    rgb(
        channel(a.r(), b.r()),
        channel(a.g(), b.g()),
        channel(a.b(), b.b()),
    )
}

fn linear(channel: u8) -> f32 {
    let value = f32::from(channel) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(color: egui::Color32) -> f32 {
    0.2126 * linear(color.r()) + 0.7152 * linear(color.g()) + 0.0722 * linear(color.b())
}

/// WCAG contrast ratio between two opaque colours.
pub fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Darken (on a light surface) or lighten (on a dark one) until the colour
/// reaches `target` contrast against `backdrop`.
fn ensure_contrast(color: egui::Color32, backdrop: egui::Color32, target: f32) -> egui::Color32 {
    if contrast(color, backdrop) >= target {
        return color;
    }
    let towards_black = luminance(backdrop) > 0.5;
    let mut best = color;
    let mut step = 0.04;
    while step <= 1.0 {
        let candidate = if towards_black {
            mix(color, egui::Color32::BLACK, step)
        } else {
            mix(color, egui::Color32::WHITE, step)
        };
        best = candidate;
        if contrast(candidate, backdrop) >= target {
            break;
        }
        step += 0.04;
    }
    best
}

fn refresh_accent() {
    let accent = accent();
    let palette = palette();
    let ink = ensure_contrast(accent, palette.panel, 4.5);
    let tint = if palette.dark { 0.26 } else { 0.12 };
    let solid = ensure_contrast(accent, egui::Color32::WHITE, 4.5);
    ACCENT_INK.store(pack(ink), Ordering::Relaxed);
    ACCENT_SOFT.store(pack(mix(palette.panel, accent, tint)), Ordering::Relaxed);
    ACCENT_SOLID.store(pack(solid), Ordering::Relaxed);
}

/// Switch accent and rebuild the egui visuals (live preview).
pub fn set_accent(ctx: &egui::Context, key: &str) {
    let preset = settings::accent(key);
    if let Some(color) = parse_hex(preset.accent) {
        ACCENT.store(pack(color), Ordering::Relaxed);
    }
    refresh_accent();
    install_visuals(ctx);
}

/// Select the light/dark palette (`"light"` or `"dark"`).
pub fn install(ctx: &egui::Context, mode: &str) {
    DARK_MODE.store(mode == "dark", Ordering::Relaxed);
    refresh_accent();
    install_visuals(ctx);
}

fn install_visuals(ctx: &egui::Context) {
    let palette = palette();
    let accent = accent();
    let accent_ink = accent_ink();
    let accent_soft = accent_soft();

    let mut visuals = if palette.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.panel_fill = palette.panel;
    visuals.window_fill = palette.panel_2;
    visuals.faint_bg_color = palette.panel_3;
    visuals.extreme_bg_color = palette.panel_2;
    visuals.override_text_color = Some(palette.text);
    visuals.window_stroke = egui::Stroke::new(1.0, palette.border);
    visuals.hyperlink_color = accent_ink;
    visuals.warn_fg_color = palette.yellow;
    visuals.error_fg_color = palette.danger;

    visuals.selection.bg_fill = mix(
        palette.panel_2,
        accent,
        if palette.dark { 0.35 } else { 0.22 },
    );
    visuals.selection.stroke = egui::Stroke::new(1.0, palette.text);

    visuals.widgets.noninteractive.bg_fill = palette.panel_2;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, palette.border);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, palette.text);

    visuals.widgets.inactive.weak_bg_fill = palette.panel_3;
    visuals.widgets.inactive.bg_fill = palette.panel_3;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, palette.border);
    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, palette.text);

    visuals.widgets.hovered.weak_bg_fill = palette.hover;
    visuals.widgets.hovered.bg_fill = palette.hover;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, accent);
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, palette.text);

    visuals.widgets.active.weak_bg_fill = accent_soft;
    visuals.widgets.active.bg_fill = accent_soft;
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, accent);
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, palette.text);

    let shadow_alpha = if palette.dark { 60 } else { 26 };
    visuals.window_shadow = egui::epaint::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: egui::Color32::from_black_alpha(shadow_alpha),
    };
    visuals.popup_shadow = visuals.window_shadow;

    ctx.set_theme(if palette.dark {
        egui::ThemePreference::Dark
    } else {
        egui::ThemePreference::Light
    });
    // Both theme slots get the active palette so child viewports (settings,
    // shortcuts) never flip colours when the OS changes its app theme.
    ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
    ctx.set_visuals_of(egui::Theme::Light, visuals);

    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(14.0, 7.0);
    ctx.set_style_of(egui::Theme::Dark, style.clone());
    ctx.set_style_of(egui::Theme::Light, style);
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT_TARGET: f32 = 4.5;

    #[test]
    fn body_text_is_readable_on_every_surface() {
        for palette in [LIGHT, DARK] {
            for surface in [palette.panel, palette.panel_2, palette.panel_3, palette.bg] {
                assert!(
                    contrast(palette.text, surface) >= TEXT_TARGET,
                    "text on {surface:?} ({})",
                    contrast(palette.text, surface)
                );
                assert!(
                    contrast(palette.text_dim, surface) >= TEXT_TARGET,
                    "text_dim on {surface:?} ({})",
                    contrast(palette.text_dim, surface)
                );
                assert!(
                    contrast(palette.muted, surface) >= TEXT_TARGET,
                    "muted on {surface:?} ({})",
                    contrast(palette.muted, surface)
                );
            }
        }
    }

    #[test]
    fn toast_text_is_readable_on_toast_background() {
        for palette in [LIGHT, DARK] {
            let ratio = contrast(palette.toast_text, palette.toast_bg);
            assert!(
                ratio >= TEXT_TARGET,
                "toast text on {:?} ({ratio})",
                palette.dark
            );
        }
    }

    #[test]
    fn semantic_colours_are_readable_on_panels() {
        for palette in [LIGHT, DARK] {
            for color in [
                palette.green,
                palette.orange,
                palette.danger,
                palette.yellow,
            ] {
                assert!(
                    contrast(color, palette.panel) >= TEXT_TARGET,
                    "{color:?} on panel ({})",
                    contrast(color, palette.panel)
                );
            }
        }
    }

    #[test]
    fn accent_ink_reaches_text_contrast() {
        for (key, _) in settings::ACCENTS.iter().map(|preset| (preset.key, ())) {
            let raw = parse_hex(settings::accent(key).accent).expect("hex");
            for palette in [LIGHT, DARK] {
                let ink = ensure_contrast(raw, palette.panel, TEXT_TARGET);
                assert!(
                    contrast(ink, palette.panel) >= TEXT_TARGET,
                    "{key} ink on {:?}",
                    palette.dark
                );
            }
        }
    }

    #[test]
    fn canvas_is_visibly_separated_from_panels() {
        // The light desk must read differently from the toolbar, or the page
        // frame disappears. The dark palette separates with shadows instead.
        assert!(contrast(LIGHT.bg, LIGHT.panel) > 1.05);
        assert!(luminance(DARK.bg) < luminance(DARK.panel));
    }
}
