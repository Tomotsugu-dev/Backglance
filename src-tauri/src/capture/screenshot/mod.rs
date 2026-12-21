//! Focused window screenshot capture and JPEG archival.
//!
//! Platform submodules only grab the focused window's pixels (`grab_focused`), selected at
//! compile time; resizing, small-image filtering, JPEG encoding, and writing to disk live here.
//!
//! Privacy keywords are matched in [`policy`]. Callers check once before [`grab_focused`], and
//! once more after the grab, before [`save`].

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use chrono::Local;
use image::{codecs::jpeg::JpegEncoder, ExtendedColorType, ImageEncoder, RgbImage};

use crate::error::{Error, Result};

// Test builds use `fake` in place of the platform screenshots. Nothing calls the platform modules
// then, so dead_code is allowed for them.
#[cfg(test)]
mod fake;
#[cfg(target_os = "linux")]
#[cfg_attr(test, allow(dead_code))]
mod linux;
#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
mod macos;
mod pixels;
pub mod policy;
#[cfg(target_os = "windows")]
#[cfg_attr(test, allow(dead_code))]
mod windows;

#[cfg(test)]
use fake as imp;
#[cfg(all(target_os = "linux", not(test)))]
use linux as imp;
#[cfg(all(target_os = "macos", not(test)))]
use macos as imp;
#[cfg(all(target_os = "windows", not(test)))]
use windows as imp;

/// Images whose width or height is below this threshold are skipped (the macOS OCR engine rejects
/// images that are too small).
const MIN_SIDE_PX: u32 = 16;

/// Grabs the focused window. The image stays in memory; [`save`] writes it to disk.
///
/// Returns `Ok(None)` if it cannot grab the window (for example, without screen recording
/// permission, or when the foreground app has no window), or if the foreground process is no
/// longer `expected_pid`. Pass the foreground PID read during the privacy check as
/// `expected_pid`, to catch a switch to another app between the check and the grab. Pass `0`
/// (PID unknown) to skip the comparison.
///
/// # Errors
///
/// Returns [`Error`] if the screenshot thread panics.
pub async fn grab_focused(expected_pid: u32) -> Result<Option<RgbImage>> {
    tokio::task::spawn_blocking(move || imp::grab_focused(expected_pid))
        .await
        .map_err(|e| Error::Capture(format!("screenshot task join: {e}")))
}

/// Saves `img` as a JPEG at `dir/<YYYY-MM-DD>/<HHMMSS_mmm>.jpg` and returns the path.
///
/// The image is first scaled to fit within `max_width × max_height`; `0` for either one turns
/// scaling off. If either side is smaller than [`MIN_SIDE_PX`] after scaling, nothing is saved
/// and it returns `Ok(None)`.
///
/// # Errors
///
/// Returns [`Error`] if the background thread panics, scaling or JPEG encoding fails, or writing
/// to disk fails.
pub async fn save(
    dir: PathBuf,
    img: RgbImage,
    max_width: u32,
    max_height: u32,
    jpeg_quality: u8,
) -> Result<Option<String>> {
    tokio::task::spawn_blocking(move || save_image(&dir, img, max_width, max_height, jpeg_quality))
        .await
        .map_err(|e| Error::Capture(format!("screenshot task join: {e}")))?
}

/// Resizes the image within the size limits and writes it as a JPEG, returning the saved path.
/// Returns `Ok(None)` if either resized dimension is smaller than [`MIN_SIDE_PX`].
fn save_image(
    dir: &Path,
    img: RgbImage,
    max_width: u32,
    max_height: u32,
    jpeg_quality: u8,
) -> Result<Option<String>> {
    let (width, height) = fit_size(img.width(), img.height(), max_width, max_height);
    if width < MIN_SIDE_PX || height < MIN_SIDE_PX {
        log::debug!("Screenshot skipped: {width}×{height} is too small");
        return Ok(None);
    }
    let img = if (width, height) == img.dimensions() {
        img
    } else {
        pixels::resize_rgb(img, width, height)?
    };

    let now = Local::now();
    let date_dir = now.format("%Y-%m-%d").to_string();
    let file_name = format!("{}.jpg", now.format("%H%M%S_%3f"));
    let target_dir = dir.join(&date_dir);
    std::fs::create_dir_all(&target_dir)?;
    let target = target_dir.join(&file_name);

    let file = std::fs::File::create(&target)?;
    write_jpeg(&img, jpeg_quality, file)?;

    Ok(Some(target.to_string_lossy().to_string()))
}

/// Encodes an RGB image as JPEG at the given quality and writes it to `out`.
///
/// Wraps `out` in a [`BufWriter`] because `JpegEncoder` performs many tiny writes that would
/// otherwise issue excessive syscalls on a raw `File`.
fn write_jpeg(img: &RgbImage, quality: u8, out: impl Write) -> Result<()> {
    let mut out = BufWriter::new(out);
    JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|e| Error::Capture(format!("jpeg encode: {e}")))?;
    out.flush()?;
    Ok(())
}

/// Computes the aspect-preserving target dimensions within `max_w × max_h`, returning the
/// original dimensions if already within bounds or if either limit is `0`.
///
/// Uses the smaller scale factor rounded to the nearest integer (minimum `1`), matching
/// `image::DynamicImage::resize` so archived dimensions stay unchanged across resizer backends.
fn fit_size(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if max_w == 0 || max_h == 0 || (width <= max_w && height <= max_h) {
        return (width, height);
    }
    let ratio = f64::min(
        f64::from(max_w) / f64::from(width),
        f64::from(max_h) / f64::from(height),
    );
    let scale = |side: u32| ((f64::from(side) * ratio).round() as u32).max(1);
    (scale(width), scale(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_dir() -> PathBuf {
        std::env::temp_dir().join(format!("hindsight-shot-{}", uuid::Uuid::new_v4().simple()))
    }

    // Tiny images are skipped without creating the date directory.
    #[test]
    fn tiny_image_is_not_saved() {
        let dir = fresh_dir();
        let saved = save_image(&dir, RgbImage::new(1, 1), 1280, 800, 80).unwrap();
        assert_eq!(saved, None);
        assert!(!dir.exists());
    }

    // 2000×20 fitted into 1280×800 scales down to height 13px (< MIN_SIDE_PX).
    #[test]
    fn image_too_small_after_scaling_is_not_saved() {
        let dir = fresh_dir();
        let saved = save_image(&dir, RgbImage::new(2000, 20), 1280, 800, 80).unwrap();
        assert_eq!(saved, None);
        assert!(!dir.exists());
    }

    #[test]
    fn image_at_the_limit_is_saved() {
        let dir = fresh_dir();
        let saved = save_image(&dir, RgbImage::new(16, 16), 1280, 800, 80)
            .unwrap()
            .expect("16×16 应该保存");
        assert!(Path::new(&saved).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // 301×100 fitted into 150×150 -> 150×50 (49.8 rounded).
    #[test]
    fn oversized_image_fits_within_the_limit() {
        let dir = fresh_dir();
        let saved = save_image(&dir, RgbImage::new(301, 100), 150, 150, 85)
            .unwrap()
            .expect("301×100 应该保存");
        assert_eq!(image::image_dimensions(&saved).unwrap(), (150, 50));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn image_within_limit_keeps_its_size() {
        let dir = fresh_dir();
        let saved = save_image(&dir, RgbImage::new(120, 80), 150, 150, 85)
            .unwrap()
            .expect("120×80 应该保存");
        assert_eq!(image::image_dimensions(&saved).unwrap(), (120, 80));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Tracks write call count and total bytes to verify BufWriter batching.
    #[derive(Default)]
    struct CountingWriter {
        writes: usize,
        bytes: usize,
    }

    impl Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            self.bytes += buf.len();
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn jpeg_goes_out_in_few_writes() {
        // Pseudo-random noise resists JPEG compression so the output spans multiple buffer flushes.
        let img = RgbImage::from_fn(256, 256, |x, y| {
            let v = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503))
                .wrapping_mul(2_246_822_519);
            image::Rgb([(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8])
        });
        let mut out = CountingWriter::default();
        write_jpeg(&img, 85, &mut out).unwrap();
        let (bytes, writes) = (out.bytes, out.writes);
        assert!(bytes > 10_000, "图太小，测不出有没有缓冲：{bytes} 字节");
        assert!(writes < 20, "{bytes} 字节分了 {writes} 次写");
    }
}
