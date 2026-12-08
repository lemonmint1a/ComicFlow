//! Small resamplers used when a decoder cannot scale internally.

use image::{ImageBuffer, Luma, LumaA, Rgb, Rgba};

use super::Interpolation;

/// Resize interleaved 8-bit pixels with the selected filter.
pub fn resize_filtered(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    channels: usize,
    dst_w: u32,
    dst_h: u32,
    filter: Interpolation,
) -> Option<Vec<u8>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 || channels == 0 {
        return None;
    }
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)?
        .checked_mul(channels)?;
    if src.len() < expected {
        return None;
    }
    if src_w == dst_w && src_h == dst_h {
        return Some(src[..expected].to_vec());
    }
    let filter_type = filter.image_filter();
    let out = match channels {
        1 => {
            let image =
                ImageBuffer::<Luma<u8>, _>::from_raw(src_w, src_h, src[..expected].to_vec())?;
            image::imageops::resize(&image, dst_w, dst_h, filter_type).into_raw()
        }
        2 => {
            let image =
                ImageBuffer::<LumaA<u8>, _>::from_raw(src_w, src_h, src[..expected].to_vec())?;
            image::imageops::resize(&image, dst_w, dst_h, filter_type).into_raw()
        }
        3 => {
            let image =
                ImageBuffer::<Rgb<u8>, _>::from_raw(src_w, src_h, src[..expected].to_vec())?;
            image::imageops::resize(&image, dst_w, dst_h, filter_type).into_raw()
        }
        4 => {
            let image =
                ImageBuffer::<Rgba<u8>, _>::from_raw(src_w, src_h, src[..expected].to_vec())?;
            image::imageops::resize(&image, dst_w, dst_h, filter_type).into_raw()
        }
        _ => return None,
    };
    Some(out)
}

/// Bilinear resize of interleaved 8-bit pixels.
///
/// Returns `None` for zero-sized images/channels, arithmetic overflow, or a
/// source buffer that is shorter than the declared dimensions. Decoded image
/// dimensions come from untrusted file headers, so callers must propagate the
/// failure instead of assuming the buffer is valid.
pub fn resize_bilinear(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    channels: usize,
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 || channels == 0 {
        return None;
    }

    let expected_src = (src_w as usize)
        .checked_mul(src_h as usize)?
        .checked_mul(channels)?;
    if src.len() < expected_src {
        return None;
    }

    let out_len = (dst_w as usize)
        .checked_mul(dst_h as usize)?
        .checked_mul(channels)?;
    let mut out = vec![0u8; out_len];

    for y in 0..dst_h {
        let sy =
            ((y as f32 + 0.5) * src_h as f32 / dst_h as f32 - 0.5).clamp(0.0, src_h as f32 - 1.0);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(src_h as usize - 1);
        let fy = sy - y0 as f32;

        for x in 0..dst_w {
            let sx = ((x as f32 + 0.5) * src_w as f32 / dst_w as f32 - 0.5)
                .clamp(0.0, src_w as f32 - 1.0);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(src_w as usize - 1);
            let fx = sx - x0 as f32;

            let dst_base = (y as usize * dst_w as usize + x as usize) * channels;
            let p00 = (y0 * src_w as usize + x0) * channels;
            let p10 = (y0 * src_w as usize + x1) * channels;
            let p01 = (y1 * src_w as usize + x0) * channels;
            let p11 = (y1 * src_w as usize + x1) * channels;

            for channel in 0..channels {
                let top = src[p00 + channel] as f32
                    + (src[p10 + channel] as f32 - src[p00 + channel] as f32) * fx;
                let bottom = src[p01 + channel] as f32
                    + (src[p11 + channel] as f32 - src[p01 + channel] as f32) * fx;
                out[dst_base + channel] = (top + (bottom - top) * fy).round() as u8;
            }
        }
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{resize_bilinear, resize_filtered};
    use crate::decode::Interpolation;

    #[test]
    fn rejects_zero_dimensions_and_short_buffers() {
        let src = [0u8; 4];
        assert!(resize_bilinear(&src, 0, 2, 2, 1, 1).is_none());
        assert!(resize_bilinear(&src, 2, 0, 2, 1, 1).is_none());
        assert!(resize_bilinear(&src, 2, 2, 0, 1, 1).is_none());
        assert!(resize_bilinear(&src, 2, 2, 2, 0, 1).is_none());
        assert!(resize_bilinear(&src, 2, 2, 2, 1, 0).is_none());
        assert!(resize_bilinear(&src[..3], 2, 2, 2, 1, 1).is_none());
    }

    #[test]
    fn all_filter_variants_preserve_a_constant_buffer() {
        let src = [80u8; 8 * 8 * 3];
        for filter in [
            Interpolation::Nearest,
            Interpolation::Bilinear,
            Interpolation::Bicubic,
            Interpolation::Lanczos,
        ] {
            let out = resize_filtered(&src, 8, 8, 3, 3, 3, filter).expect("resize");
            assert_eq!(out.len(), 3 * 3 * 3);
            assert!(out.iter().all(|value| *value == 80), "{filter:?}");
        }
    }

    #[test]
    fn nearest_does_not_blend_neighbors() {
        let src = [0u8, 255u8];
        let out = resize_filtered(&src, 2, 1, 1, 4, 1, Interpolation::Nearest).unwrap();
        assert_eq!(out, [0, 0, 255, 255]);
    }

    #[test]
    fn resizes_a_valid_buffer() {
        let src = [0u8, 255, 255, 0, 0, 255, 255, 0];
        let out = resize_bilinear(&src, 2, 2, 2, 1, 1).expect("valid resize");
        assert_eq!(out.len(), 2);
        assert_eq!(out, [128, 128]);
    }
}
