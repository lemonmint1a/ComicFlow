//! Animated GIF/WebP/APNG decoding for the page animation player.
//!
//! The `image` animation decoders already composite disposal methods, so each
//! returned frame is a full RGBA canvas ready for upload.

use std::io::Cursor;
use std::time::Instant;

use image::{AnimationDecoder, ImageDecoder};

use super::Size;
use super::jpeg::DecodeError;
use crate::formats;

/// Upper bounds that keep a malicious or enormous animation from exhausting
/// memory. Larger animations fall back to the static first frame.
const MAX_ANIMATION_FRAMES: usize = 240;
const MAX_ANIMATION_BYTES: usize = 128 * 1024 * 1024;

/// Limits shared by the animation decoders. GIF and APNG honour `max_alloc`;
/// WebP only enforces the strict dimension limits, so `collect` also checks the
/// full-canvas peak before decoding frames.
fn animation_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(100_000);
    limits.max_image_height = Some(100_000);
    limits.max_alloc = Some(super::MAX_DECODE_BYTES);
    limits
}

/// Worst-case peak while one frame is decoded and resized: the compositing
/// canvas plus the decoded frame/decoder scratch (12 B/px), the resized frames
/// retained for playback (`MAX_ANIMATION_BYTES`), and the frame being resized.
fn animation_peak_bytes(source: Size, target: Size) -> u64 {
    source
        .area()
        .saturating_mul(12)
        .saturating_add(MAX_ANIMATION_BYTES as u64)
        .saturating_add(target.area().saturating_mul(4))
}

/// True when the bytes look like they can carry an animation: GIF, an animated
/// WebP (`ANIM` chunk) or an APNG (`acTL` chunk before the first `IDAT`).
///
/// The check uses the content, so a renamed animated file still plays. It is
/// also cheap enough to run while decoding a page (a few hundred kilobytes at
/// most, and PNG stops at the first `IDAT`).
pub fn animation_hint(bytes: &[u8]) -> bool {
    match super::sniff_image_ext(bytes) {
        Some(("gif", _)) => true,
        Some(("webp", offset)) => {
            let limit = bytes.len().min(offset + 64 * 1024);
            bytes[offset..limit]
                .windows(4)
                .any(|window| window == b"ANIM")
        }
        Some(("png", offset)) => png_has_actl(&bytes[offset..]),
        _ => false,
    }
}

/// Walk the PNG chunk headers up to the first `IDAT` looking for `acTL`.
fn png_has_actl(bytes: &[u8]) -> bool {
    const SIGNATURE: usize = 8;
    let mut at = SIGNATURE;
    while at + 8 <= bytes.len() {
        let length =
            u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
        let kind = &bytes[at + 4..at + 8];
        if kind == b"acTL" {
            return true;
        }
        // `acTL` must precede the first `IDAT`; anything else is too late.
        if kind == b"IDAT" || kind == b"IEND" {
            return false;
        }
        let Some(next) = at.checked_add(12).and_then(|next| next.checked_add(length)) else {
            return false;
        };
        if next > bytes.len() {
            return false;
        }
        at = next;
    }
    false
}

/// One composited animation frame.
#[derive(Debug, Clone)]
pub struct AnimationFrame {
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

/// Decoded animation owned by the UI thread.
#[derive(Debug, Clone)]
pub struct Animation {
    pub source: Size,
    pub size: Size,
    pub format: String,
    pub frames: Vec<AnimationFrame>,
    /// `None` means loop forever.
    pub loop_count: Option<u32>,
    pub resampled: bool,
    pub truncated: bool,
    pub decode_ms: f64,
}

impl Animation {
    pub fn nbytes(&self) -> usize {
        self.frames.iter().map(|frame| frame.rgba.len()).sum()
    }

    pub fn total_duration_ms(&self) -> u64 {
        self.frames
            .iter()
            .map(|frame| u64::from(frame.delay_ms))
            .sum()
    }
}

/// Decode an animated image. Returns `Ok(None)` when the format has no
/// animation or the animation exceeds the safety budget.
pub fn decode_animation(
    name: &str,
    bytes: &[u8],
    max_pixels: u64,
    max_side: u32,
) -> Result<Option<Animation>, DecodeError> {
    // Use the content, not the name: a renamed animated WebP/GIF still plays.
    let (ext, bytes) = super::resolve_extension(formats::ext_of(name), bytes);
    let started = Instant::now();
    let decoded = match ext.as_str() {
        ".gif" => {
            let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?;
            decoder.set_limits(animation_limits())?;
            let source = size_of(&decoder);
            collect(decoder, source, "GIF", max_pixels, max_side, started)?
        }
        ".webp" => {
            let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))?;
            decoder.set_limits(animation_limits())?;
            if !decoder.has_animation() {
                None
            } else {
                let source = size_of(&decoder);
                collect(decoder, source, "WEBP", max_pixels, max_side, started)?
            }
        }
        ".png" | ".apng" => {
            let mut decoder = image::codecs::png::PngDecoder::new(Cursor::new(bytes))?;
            decoder.set_limits(animation_limits())?;
            if !decoder.is_apng()? {
                None
            } else {
                let source = size_of(&decoder);
                collect(
                    decoder.apng()?,
                    source,
                    "APNG",
                    max_pixels,
                    max_side,
                    started,
                )?
            }
        }
        _ => None,
    };

    Ok(decoded)
}

fn size_of(decoder: &impl ImageDecoder) -> Size {
    let (width, height) = decoder.dimensions();
    Size::new(width, height)
}

fn collect<'a, D>(
    decoder: D,
    source: Size,
    format: &str,
    max_pixels: u64,
    max_side: u32,
    started: Instant,
) -> Result<Option<Animation>, DecodeError>
where
    D: AnimationDecoder<'a>,
{
    if source.w == 0 || source.h == 0 {
        return Ok(None);
    }
    if source.area() > super::MAX_SOURCE_PIXELS {
        return Ok(None);
    }
    let (target, resampled) = source.fit_budget(max_pixels, max_side);
    if animation_peak_bytes(source, target) > super::MAX_DECODE_BYTES {
        return Ok(None);
    }

    let loop_count = match decoder.loop_count() {
        image::metadata::LoopCount::Infinite => None,
        image::metadata::LoopCount::Finite(count) => Some(count.get()),
    };

    let mut frames = Vec::new();
    let mut total_bytes = 0usize;
    let mut truncated = false;

    for frame in decoder.into_frames() {
        let frame = frame.map_err(|error| DecodeError::new(error.to_string()))?;
        let (numer, denom) = frame.delay().numer_denom_ms();
        // GIF/WebP encoders use 0 to mean "as fast as possible"; browsers
        // conventionally treat that as ~100 ms. A nonzero delay is kept as
        // authored (with a small floor to avoid a busy loop).
        let delay_ms = numer.checked_div(denom).map_or(100, |value| {
            if value == 0 {
                100
            } else {
                value.clamp(10, 10_000)
            }
        });
        let buffer = frame.into_buffer();
        let buffer = if target.w != source.w || target.h != source.h {
            image::imageops::resize(
                &buffer,
                target.w,
                target.h,
                super::interpolation().image_filter(),
            )
        } else {
            buffer
        };

        total_bytes += buffer.len();
        if frames.len() >= MAX_ANIMATION_FRAMES || total_bytes > MAX_ANIMATION_BYTES {
            truncated = true;
            break;
        }
        frames.push(AnimationFrame {
            rgba: buffer.into_raw(),
            delay_ms,
        });
    }

    // A single frame is just a still image; the normal page path handles it.
    if frames.len() <= 1 {
        return Ok(None);
    }

    Ok(Some(Animation {
        source,
        size: target,
        format: format.to_owned(),
        frames,
        loop_count,
        resampled,
        truncated,
        decode_ms: started.elapsed().as_secs_f64() * 1000.0,
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use image::{Delay, Frame, Rgba, RgbaImage};

    /// Two-frame 8×8 GIF used by the animation and page-decode tests.
    pub(crate) fn animated_gif() -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut out);
            encoder
                .set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            for (index, color) in [Rgba([255, 0, 0, 255]), Rgba([0, 255, 0, 255])]
                .into_iter()
                .enumerate()
            {
                let image = RgbaImage::from_pixel(8, 8, color);
                let frame = Frame::from_parts(
                    image,
                    0,
                    0,
                    Delay::from_numer_denom_ms(100 + index as u32 * 50, 1),
                );
                encoder.encode_frame(frame).unwrap();
            }
        }
        out
    }

    #[test]
    fn decodes_gif_frames_and_delays() {
        let bytes = animated_gif();
        let animation = decode_animation("test.gif", &bytes, 1_000_000, 8192)
            .expect("decode")
            .expect("animation");
        assert_eq!(animation.size, Size::new(8, 8));
        assert_eq!(animation.frames.len(), 2);
        assert_eq!(animation.frames[0].delay_ms, 100);
        assert_eq!(animation.frames[1].delay_ms, 150);
        assert!(animation.loop_count.is_none());
        assert_eq!(animation.nbytes(), 8 * 8 * 4 * 2);
        assert_eq!(animation.frames[1].rgba[0..4], [0, 255, 0, 255]);
    }

    #[test]
    fn animation_respects_budget() {
        let bytes = animated_gif();
        let animation = decode_animation("test.gif", &bytes, 16, 8192)
            .expect("decode")
            .expect("animation");
        assert!(animation.resampled);
        assert_eq!(animation.size, Size::new(4, 4));
    }

    #[test]
    fn animation_peak_counts_the_compositing_canvas() {
        // 100 MP needs the canvas plus the decoded frame and decoder scratch;
        // the old 4 B/px check would let this reach roughly 800 MB.
        let source = Size::new(10_000, 10_000);
        let (target, _) = source.fit_budget(4_000_000, 8192);
        assert!(animation_peak_bytes(source, target) > crate::decode::MAX_DECODE_BYTES);

        let source = Size::new(6_000, 4_000);
        let (target, _) = source.fit_budget(4_000_000, 8192);
        assert!(animation_peak_bytes(source, target) <= crate::decode::MAX_DECODE_BYTES);
    }

    #[test]
    fn still_formats_return_none() {
        assert!(
            decode_animation("test.jpg", b"", 1_000, 100)
                .unwrap()
                .is_none()
        );
        assert!(
            decode_animation("test.bmp", b"", 1_000, 100)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn plays_animation_behind_a_wrong_name() {
        let bytes = animated_gif();
        assert!(animation_hint(&bytes));
        let animation = decode_animation("page001.jpg", &bytes, 1_000_000, 8192)
            .expect("decode")
            .expect("a renamed GIF still animates");
        assert_eq!(animation.frames.len(), 2);
    }

    #[test]
    fn animation_hint_ignores_still_pages() {
        assert!(!animation_hint(include_bytes!(
            "../../tests/assets/tiny.png"
        )));
        assert!(!animation_hint(include_bytes!(
            "../../tests/assets/tiny.jpg"
        )));
        assert!(!animation_hint(b""));
        assert!(!animation_hint(b"GIF8"));
    }

    #[test]
    fn animation_hint_reads_webp_and_apng_chunks() {
        let mut webp = b"RIFF\x00\x00\x00\x00WEBPVP8X".to_vec();
        webp.extend_from_slice(b"\x0A\x00\x00\x00ANIM\x00\x00\x00\x00");
        assert!(animation_hint(&webp));

        let mut apng = b"\x89PNG\r\n\x1a\n".to_vec();
        apng.extend_from_slice(
            b"\x00\x00\x00\x08acTL\x00\x00\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00",
        );
        assert!(animation_hint(&apng));

        // `acTL` after the first `IDAT` is not a valid APNG.
        let mut late = b"\x89PNG\r\n\x1a\n".to_vec();
        late.extend_from_slice(b"\x00\x00\x00\x00IDAT");
        late.extend_from_slice(
            b"\x00\x00\x00\x08acTL\x00\x00\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00",
        );
        assert!(!animation_hint(&late));
    }
}
