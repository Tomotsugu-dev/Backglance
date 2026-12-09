//! In-memory pixel operations for screenshots: cropping, alpha stripping, and resizing.
//!
//! Kept free of filesystem and platform APIs so every operation—including Windows-only
//! cropping—compiles and runs in unit tests on all targets.

use image::{RgbImage, RgbaImage};

use crate::error::{Error, Result};

/// Pixel rectangle within an image buffer.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Crops `rect` from a BGRA buffer with `stride` pixels per row and converts it in place to a
/// packed RGB image.
///
/// Avoids allocating a second buffer: each pixel reads 4 bytes and writes 3, so the write offset
/// never overtakes the read offset. Out-of-bounds portions of `rect` are clamped to the buffer,
/// matching `image`'s crop behavior.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn crop_bgra_to_rgb(mut buf: Vec<u8>, stride: u32, rect: Rect) -> Option<RgbImage> {
    let stride = stride as usize;
    let rows = buf.len().checked_div(stride * 4).unwrap_or(0);
    let x = (rect.x as usize).min(stride);
    let y = (rect.y as usize).min(rows);
    let width = (rect.width as usize).min(stride - x);
    let height = (rect.height as usize).min(rows - y);

    let mut out = 0;
    for row in y..y + height {
        let start = (row * stride + x) * 4;
        for i in (start..start + width * 4).step_by(4) {
            // Read before writing: when the rect starts at (0, 0), the first pixel's read and write overlap.
            let (b, g, r) = (buf[i], buf[i + 1], buf[i + 2]);
            buf[out] = r;
            buf[out + 1] = g;
            buf[out + 2] = b;
            out += 3;
        }
    }
    buf.truncate(out);
    RgbImage::from_raw(width as u32, height as u32, buf)
}

/// Drops the alpha channel from an RGBA image in place.
#[cfg_attr(windows, allow(dead_code))]
pub(super) fn rgba_to_rgb(img: RgbaImage) -> Option<RgbImage> {
    let (width, height) = img.dimensions();
    let pixels = width as usize * height as usize;
    let mut buf = img.into_raw();
    for p in 0..pixels {
        buf.copy_within(p * 4..p * 4 + 3, p * 3);
    }
    buf.truncate(pixels * 3);
    RgbImage::from_raw(width, height, buf)
}

/// Resizes an RGB image to `width × height` using Lanczos3 filtering.
///
/// Archived screenshots feed OCR, where cheaper filters blur fine strokes and hurt small-text
/// recognition.
///
/// # Errors
///
/// Returns [`Error::Capture`] if the source buffer cannot be wrapped, resizing fails, or the
/// output buffer size mismatches `width × height`.
pub(super) fn resize_rgb(img: RgbImage, width: u32, height: u32) -> Result<RgbImage> {
    use fast_image_resize as fr;

    let src = fr::images::Image::from_vec_u8(
        img.width(),
        img.height(),
        img.into_raw(),
        fr::PixelType::U8x3,
    )
    .map_err(|e| Error::Capture(format!("resize src: {e}")))?;
    let mut dst = fr::images::Image::new(width, height, fr::PixelType::U8x3);
    fr::Resizer::new()
        .resize(
            &src,
            &mut dst,
            &fr::ResizeOptions::new()
                .resize_alg(fr::ResizeAlg::Convolution(fr::FilterType::Lanczos3)),
        )
        .map_err(|e| Error::Capture(format!("resize: {e}")))?;
    drop(src);
    RgbImage::from_raw(width, height, dst.into_vec())
        .ok_or_else(|| Error::Capture("resize: output size mismatch".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Builds a BGRA buffer where pixel (x, y) is [x, y, 9, 255] -> RGB [9, y, x] to verify coordinates.
    fn window(width: u32, height: u32) -> Vec<u8> {
        let mut buf = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                buf.extend_from_slice(&[x as u8, y as u8, 9, 255]);
            }
        }
        buf
    }

    fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn crop_keeps_only_the_client_area() {
        let img = crop_bgra_to_rgb(window(4, 3), 4, rect(1, 1, 2, 2)).unwrap();
        assert_eq!(img.dimensions(), (2, 2));
        assert_eq!(img.into_raw(), [9, 1, 1, 9, 1, 2, 9, 2, 1, 9, 2, 2]);
    }

    #[test]
    fn crop_turns_bgra_into_rgb() {
        let img = crop_bgra_to_rgb(vec![1, 2, 3, 4], 1, rect(0, 0, 1, 1)).unwrap();
        assert_eq!(img.into_raw(), [3, 2, 1]);
    }

    #[test]
    fn crop_works_when_client_starts_at_origin() {
        let img = crop_bgra_to_rgb(window(3, 2), 3, rect(0, 0, 3, 2)).unwrap();
        assert_eq!(img.dimensions(), (3, 2));
        assert_eq!(
            img.into_raw(),
            [9, 0, 0, 9, 0, 1, 9, 0, 2, 9, 1, 0, 9, 1, 1, 9, 1, 2]
        );
    }

    // 5×5 starting at (2, 1) in a 4×3 buffer clamps to 2×2.
    #[test]
    fn crop_clamps_rect_to_the_buffer() {
        let img = crop_bgra_to_rgb(window(4, 3), 4, rect(2, 1, 5, 5)).unwrap();
        assert_eq!(img.dimensions(), (2, 2));
        assert_eq!(img.into_raw(), [9, 1, 2, 9, 1, 3, 9, 2, 2, 9, 2, 3]);
    }

    #[test]
    fn rgba_to_rgb_drops_alpha() {
        let img = RgbaImage::from_raw(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let rgb = rgba_to_rgb(img).unwrap();
        assert_eq!(rgb.dimensions(), (2, 1));
        assert_eq!(rgb.into_raw(), [1, 2, 3, 5, 6, 7]);
    }

    // Solid-color output may differ by at most 1 per channel due to fixed-point rounding.
    #[test]
    fn resized_image_has_target_size() {
        let color = [10u8, 120, 230];
        let img = RgbImage::from_pixel(300, 200, image::Rgb(color));
        let small = resize_rgb(img, 150, 100).unwrap();
        assert_eq!(small.dimensions(), (150, 100));
        assert!(small
            .pixels()
            .all(|p| p.0.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 1)));
    }
}
