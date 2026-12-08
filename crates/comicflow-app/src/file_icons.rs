//! Per-extension file-type icons.
//!
//! Windows Default Apps uses the icon from each registered ProgID. Reusing one
//! ProgID for every format made all of them look identical, so this module
//! draws the ComicFlow icon with a `.EXT` badge in the bottom-right corner and
//! caches one ICO per extension under LOCALAPPDATA.

use std::path::PathBuf;
use std::sync::OnceLock;

use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder, ImageFormat, RgbaImage};
use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, FF_DONTCARE, FW_BOLD, GetStockObject, GetTextExtentPoint32W, NULL_PEN,
    OUT_DEFAULT_PRECIS, RoundRect, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::core::w;

const BASE_ICON: &[u8] = include_bytes!("../assets/icon.png");
/// Bump when the badge layout changes so Windows loads freshly drawn icons.
const ICON_LAYOUT: &str = "3";
const ICON_SIZES: &[u32] = &[256, 64, 48, 32];

/// Path of the cached ICO for one extension, generating it when necessary.
pub fn icon_path(ext: &str) -> Result<PathBuf, String> {
    let name = ext.trim_start_matches('.');
    if name.is_empty() || !name.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        return Err(format!("파일 아이콘을 만들 수 없는 확장자입니다: {ext}"));
    }

    let dir = cache_dir()?;
    let path = dir.join(format!("{}.ico", name.to_ascii_lowercase()));
    if path.metadata().map(|meta| meta.len() > 64).unwrap_or(false) {
        return Ok(path);
    }

    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("아이콘 캐시 폴더를 만들지 못했습니다: {error}"))?;
    let text = format!(".{}", name.to_ascii_uppercase());
    let mut images = Vec::with_capacity(ICON_SIZES.len());
    for (size, base) in base_icons()? {
        images.push((*size, encode_png(&draw_badge(base, &text)?)?));
    }
    let ico = encode_ico(&images);
    std::fs::write(&path, ico)
        .map_err(|error| format!("파일 아이콘을 쓰지 못했습니다: {error}"))?;
    Ok(path)
}

/// True when the icon cache for the current layout is usable.
///
/// Checking only `jpg.ico` treated a partially generated cache (or a failed
/// JPEG icon) as complete and skipped re-registration for every extension.
pub fn cache_available() -> bool {
    cache_dir().ok().is_some_and(|dir| {
        ["jpg", "png", "cbz", "pdf"]
            .iter()
            .all(|name| dir.join(format!("{name}.ico")).is_file())
    })
}

/// Remove every generated icon for the current layout.
pub fn cleanup() {
    if let Ok(dir) = cache_dir() {
        // Remove every layout generation, not only the current hash.
        let root = dir.parent().unwrap_or(&dir);
        let _ = std::fs::remove_dir_all(root);
    }
}

fn base_icons() -> Result<&'static [(u32, RgbaImage)], String> {
    static BASES: OnceLock<Vec<(u32, RgbaImage)>> = OnceLock::new();
    if let Some(icons) = BASES.get() {
        return Ok(icons);
    }
    let base = image::load_from_memory_with_format(BASE_ICON, ImageFormat::Png)
        .map_err(|error| format!("기본 아이콘을 읽지 못했습니다: {error}"))?
        .to_rgba8();
    let icons = ICON_SIZES
        .iter()
        .map(|&size| {
            (
                size,
                image::imageops::resize(&base, size, size, image::imageops::FilterType::Lanczos3),
            )
        })
        .collect::<Vec<_>>();
    // A concurrent caller may win the race; both values are identical.
    let _ = BASES.set(icons);
    BASES
        .get()
        .map(Vec::as_slice)
        .ok_or_else(|| "기본 아이콘 캐시를 초기화하지 못했습니다".to_owned())
}

fn cache_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("TEMP").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    let mut hasher = blake3::Hasher::new();
    hasher.update(BASE_ICON);
    hasher.update(ICON_LAYOUT.as_bytes());
    let hash = hasher.finalize().to_hex();
    Ok(base
        .join("ComicFlow")
        .join("file-icons")
        .join(&hash.as_str()[..12]))
}

fn encode_png(rgba: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|error| format!("아이콘 PNG를 만들지 못했습니다: {error}"))?;
    Ok(out)
}

fn encode_ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + images.len() * 16;
    for (size, png) in images {
        let dimension = if *size >= 256 { 0 } else { *size as u8 };
        out.extend_from_slice(&[dimension, dimension, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(png.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += png.len();
    }
    for (_, png) in images {
        out.extend_from_slice(png);
    }
    out
}

fn draw_badge(rgba: &RgbaImage, text: &str) -> Result<RgbaImage, String> {
    unsafe { draw_badge_gdi(rgba, text) }
}

/// Pixel-center test for the same rounded rectangle GDI draws. Keeping the
/// base icon's alpha outside the badge preserves transparent corners.
fn inside_rounded_rect(
    x: i32,
    y: i32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
) -> bool {
    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;
    let (left, top, right, bottom) = (left as f32, top as f32, right as f32, bottom as f32);
    if px < left || px >= right || py < top || py >= bottom {
        return false;
    }
    let radius = radius.max(0) as f32;
    if radius <= 0.0 {
        return true;
    }
    if px >= left + radius && px < right - radius {
        return true;
    }
    if py >= top + radius && py < bottom - radius {
        return true;
    }
    let center_x = if px < left + radius {
        left + radius
    } else {
        right - radius
    };
    let center_y = if py < top + radius {
        top + radius
    } else {
        bottom - radius
    };
    let dx = px - center_x;
    let dy = py - center_y;
    dx * dx + dy * dy <= radius * radius
}

unsafe fn draw_badge_gdi(rgba: &RgbaImage, text: &str) -> Result<RgbaImage, String> {
    let size = i32::try_from(rgba.width()).map_err(|_| "아이콘 크기가 너무 큽니다")?;
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return Err("아이콘 DC를 만들지 못했습니다".to_owned());
    }

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let bitmap =
        match unsafe { CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) } {
            Ok(bitmap) => bitmap,
            Err(error) => {
                unsafe {
                    let _ = DeleteDC(dc);
                }
                return Err(format!("아이콘 비트맵을 만들지 못했습니다: {error}"));
            }
        };
    let old_bitmap = unsafe { SelectObject(dc, bitmap.into()) };
    let pixels = unsafe {
        std::slice::from_raw_parts_mut(bits as *mut u8, size as usize * size as usize * 4)
    };

    // DIB pixels are BGRA; the decoded PNG is RGBA.
    for (source, target) in rgba
        .as_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(pixels.as_chunks_mut::<4>().0.iter_mut())
    {
        target[0] = source[2];
        target[1] = source[1];
        target[2] = source[0];
        target[3] = source[3];
    }

    let wide: Vec<u16> = text.encode_utf16().collect();
    let chars = text.chars().count();
    let factor = match chars {
        0..=4 => 0.27,
        5 => 0.23,
        _ => 0.20,
    };
    let font_height = ((size as f32 * factor).round() as i32).max(6);
    let font = unsafe {
        CreateFontW(
            -font_height,
            0,
            0,
            0,
            FW_BOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 as u32) | (FF_DONTCARE.0 as u32),
            w!("Segoe UI"),
        )
    };
    if font.is_invalid() {
        unsafe {
            let _ = SelectObject(dc, old_bitmap);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
        }
        return Err("아이콘 글꼴을 만들지 못했습니다".to_owned());
    }
    let old_font = unsafe { SelectObject(dc, font.into()) };
    let _ = unsafe { SetBkMode(dc, TRANSPARENT) };
    let _ = unsafe { SetTextColor(dc, COLORREF(0x00FF_FFFF)) };
    let mut text_size = SIZE::default();
    let _ = unsafe { GetTextExtentPoint32W(dc, &wide, &mut text_size) };

    let margin = ((size as f32 * 0.09).round() as i32).max(1);
    let padding = ((size as f32 * 0.035).round() as i32).max(1);
    let right = size - margin;
    let bottom = size - margin;
    let badge_width = (text_size.cx + padding * 2).min(size - margin * 2);
    let badge_height = (text_size.cy + padding * 2).min(size - margin * 2);
    let left = (right - badge_width).max(0);
    let top = (bottom - badge_height).max(0);

    let brush = unsafe { CreateSolidBrush(COLORREF(0x0030_2018)) };
    if brush.is_invalid() {
        unsafe {
            let _ = SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            let _ = SelectObject(dc, old_bitmap);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
        }
        return Err("아이콘 배지를 만들지 못했습니다".to_owned());
    }
    let old_brush = unsafe { SelectObject(dc, brush.into()) };
    let null_pen = unsafe { GetStockObject(NULL_PEN) };
    let old_pen = unsafe { SelectObject(dc, null_pen) };
    let radius = (badge_height / 3).max(2);
    // RoundRect's last two arguments are the corner ellipse width/height,
    // i.e. the diameter. Passing `radius` made GDI draw half the radius the
    // alpha mask below assumed and left transparent crescents in the corners.
    let diameter = radius * 2;
    let _ = unsafe { RoundRect(dc, left, top, right, bottom, diameter, diameter) };

    let mut text_buffer = wide.clone();
    let mut text_rect = RECT {
        left,
        top,
        right,
        bottom,
    };
    let _ = unsafe {
        DrawTextW(
            dc,
            &mut text_buffer,
            &mut text_rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        )
    };

    // GDI text and brush fills leave the alpha byte at zero. Only make the
    // rounded badge itself opaque; forcing the whole bounding rectangle also
    // turned the base icon's transparent rounded corner black.
    for y in top.max(0)..bottom.min(size) {
        for x in left.max(0)..right.min(size) {
            if inside_rounded_rect(x, y, left, top, right, bottom, radius) {
                pixels[(y as usize * size as usize + x as usize) * 4 + 3] = 255;
            }
        }
    }

    let mut out = RgbaImage::new(size as u32, size as u32);
    for (source, target) in pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_mut().as_chunks_mut::<4>().0.iter_mut())
    {
        target[0] = source[2];
        target[1] = source[1];
        target[2] = source[0];
        target[3] = source[3];
    }

    unsafe {
        let _ = SelectObject(dc, old_pen);
        let _ = SelectObject(dc, old_brush);
        let _ = DeleteObject(brush.into());
        let _ = SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
        let _ = SelectObject(dc, old_bitmap);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{RgbaImage, draw_badge, inside_rounded_rect};

    #[test]
    fn rounded_badge_mask_keeps_transparent_corners() {
        assert!(!inside_rounded_rect(0, 0, 0, 0, 10, 10, 3));
        assert!(inside_rounded_rect(5, 5, 0, 0, 10, 10, 3));
        assert!(!inside_rounded_rect(10, 10, 0, 0, 10, 10, 3));
    }

    #[test]
    fn gdi_badge_leaves_its_corner_transparent() {
        let base = RgbaImage::from_pixel(64, 64, image::Rgba([0, 0, 0, 0]));
        let out = draw_badge(&base, ".JPG").expect("badge");
        let margin = (64.0_f32 * 0.09).round() as u32;
        // The bottom-right pixel of the badge bounding box is outside the
        // rounded corner and must stay as transparent as the base icon.
        assert_eq!(out.get_pixel(64 - margin - 1, 64 - margin - 1)[3], 0);
        assert_eq!(out.get_pixel(32, 32)[3], 255);
    }
}
