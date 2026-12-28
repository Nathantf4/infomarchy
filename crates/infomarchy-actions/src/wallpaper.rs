//! Static wallpaper: decode once, cover-crop + resize per (file, output
//! size), cache RGBA. The UI wraps [`Wallpaper`] in an `iced::widget::image::Handle::from_rgba`.

use std::path::Path;

use infomarchy_core::ActionResult;

/// Pre-scaled RGBA8 pixels.
#[derive(Clone, PartialEq, Eq)]
pub struct Wallpaper {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Wallpaper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Wallpaper({}x{})", self.width, self.height)
    }
}

/// Decode `path` and cover-crop it to exactly `width`×`height`.
/// Blocking — call from `spawn_blocking`.
pub fn load_cover(path: &Path, width: u32, height: u32) -> anyhow::Result<Wallpaper> {
    use image::imageops::FilterType;
    let (w, h) = (width.max(1), height.max(1));
    let img = image::ImageReader::open(path)?.with_guessed_format()?.decode()?;
    let scaled = img.resize_to_fill(w, h, FilterType::Triangle).to_rgba8();
    Ok(Wallpaper { width: scaled.width(), height: scaled.height(), rgba: scaled.into_raw() })
}

/// `omarchy-theme-bg-switcher` → `omarchy-theme-bg-set <path>`.
pub async fn run_selector() -> ActionResult {
    crate::todo_result("wallpaper selector")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crop_exact_size() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("w.png");
        image::RgbaImage::from_pixel(40, 10, image::Rgba([1, 2, 3, 255])).save(&p).unwrap();
        let w = load_cover(&p, 16, 16).unwrap();
        assert_eq!((w.width, w.height, w.rgba.len()), (16, 16, 16 * 16 * 4));
        assert_eq!(&w.rgba[..4], &[1, 2, 3, 255]);
    }
}
