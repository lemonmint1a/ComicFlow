//! Windows system font registration.
//!
//! egui's bundled fonts do not include Hangul, and its default Latin face is
//! not the one Windows uses for UI text. Load Malgun Gothic for both Latin and
//! Korean text so the UI has one consistent family, and register its bold face
//! as a separate family for `RichText` emphasis.
//!
//! Consolas is kept only for the few genuinely monospaced labels (for example
//! the settings hex color value). It is not used for general UI text.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui;

/// The regular Malgun Gothic face. The bold face is a separate family so
/// `RichText::strong()` can use a real bold font rather than synthetic weight.
const REGULAR_CANDIDATES: &[&str] = &["malgun.ttf", "malgunbd.ttf", "malgunsl.ttf"];
const BOLD_CANDIDATES: &[&str] = &["malgunbd.ttf", "malgun.ttf"];
/// Windows' monospace UI face (used only for fixed-width labels).
const MONO_CANDIDATES: &[&str] = &["consola.ttf"];
const REGULAR_FAMILY: &str = "malgun";
const BOLD_FAMILY_NAME: &str = "malgun-bold";

fn fonts_dir() -> PathBuf {
    let windows = std::env::var_os("WINDIR")
        .or_else(|| std::env::var_os("SystemRoot"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    windows.join("Fonts")
}

fn load(dir: &Path, names: &[&str]) -> Option<(PathBuf, Vec<u8>)> {
    names.iter().find_map(|name| {
        let path = dir.join(name);
        std::fs::read(&path).ok().map(|bytes| (path, bytes))
    })
}

/// Font family for emphasized labels.
pub fn bold_family() -> egui::FontFamily {
    egui::FontFamily::Name(BOLD_FAMILY_NAME.into())
}

/// Installs the Windows UI/Korean/monospace fonts and returns the preferred
/// font path for diagnostics.
pub fn install(ctx: &egui::Context) -> Option<String> {
    let dir = fonts_dir();
    let bold = load(&dir, BOLD_CANDIDATES);
    // If the regular file is unavailable, reuse the bold face so Latin and
    // Hangul still have a usable UI font.
    let regular = load(&dir, REGULAR_CANDIDATES).or_else(|| bold.clone());
    let mono = load(&dir, MONO_CANDIDATES);

    if regular.is_none() && mono.is_none() {
        return None;
    }

    let mut fonts = egui::FontDefinitions::default();
    let mut primary_path = None;
    let mut has_regular = false;
    let mut has_bold = false;

    if let Some((path, bytes)) = regular {
        fonts.font_data.insert(
            REGULAR_FAMILY.to_owned(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        primary_path = Some(path.display().to_string());
        has_regular = true;
    }
    if let Some((_, bytes)) = bold {
        fonts.font_data.insert(
            BOLD_FAMILY_NAME.to_owned(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        has_bold = true;
    }
    if let Some((_, bytes)) = mono {
        fonts.font_data.insert(
            "windows-mono".to_owned(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
    }

    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional)
        && has_regular
    {
        family.insert(0, REGULAR_FAMILY.to_owned());
    }

    // Keep a registered custom bold family even if the bold file is missing;
    // it falls back to the regular UI face (or egui's default fonts).
    let mut bold_fonts = Vec::new();
    if has_bold {
        bold_fonts.push(BOLD_FAMILY_NAME.to_owned());
    }
    if has_regular {
        bold_fonts.push(REGULAR_FAMILY.to_owned());
    }
    // Preserve egui's default fallbacks for emoji and other glyphs that
    // Malgun Gothic does not cover.
    if let Some(default_family) = fonts.families.get(&egui::FontFamily::Proportional) {
        for name in default_family.iter() {
            if name != REGULAR_FAMILY && !bold_fonts.contains(name) {
                bold_fonts.push(name.clone());
            }
        }
    }
    if !bold_fonts.is_empty() {
        fonts.families.insert(bold_family(), bold_fonts);
    }

    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        if fonts.font_data.contains_key("windows-mono") {
            family.insert(0, "windows-mono".to_owned());
        }
        if has_regular {
            family.push(REGULAR_FAMILY.to_owned());
        }
    }

    ctx.set_fonts(fonts);
    primary_path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_fonts_from_the_windows_directory() {
        let dir = fonts_dir();
        assert!(dir.ends_with("Fonts"));
    }

    #[test]
    fn bold_family_has_a_stable_name() {
        assert_eq!(bold_family(), egui::FontFamily::Name("malgun-bold".into()));
    }
}
