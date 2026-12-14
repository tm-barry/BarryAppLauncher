//! App icons, decoded off the UI thread (Qt used `MemoryImageProvider`).
//!
//! Raster icons are scaled down to the exact pixel size they're shown at: the renderer scales
//! images without smoothing, so a larger image drawn smaller looks jagged. The scaling is done
//! on premultiplied alpha, which keeps dark fringes off transparent edges. SVGs stay as SVG data; Slint renders them at the size needed. Images are
//! built from the bytes, not with `Image::load_from_path`, whose cache is keyed by path and would
//! keep showing the old icon after an update rewrites the file.

use std::path::Path;

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// Decoded icon data; `Send`, unlike `slint::Image`.
#[derive(Clone)]
pub enum IconData {
    /// Premultiplied RGBA.
    Pixels(SharedPixelBuffer<Rgba8Pixel>),
    Svg(Vec<u8>),
}

/// Reads and decodes the icon at `path`, scaling raster images to fit `size` pixels.
/// `None` if there's no icon or it can't be decoded (the UI shows a placeholder).
pub fn load(path: &str, size: u32) -> Option<IconData> {
    load_sizes(path, &[size])?.pop()
}

/// Like [`load`], decoding once for several sizes (in the same order).
pub fn load_sizes(path: &str, sizes: &[u32]) -> Option<Vec<IconData>> {
    if path.is_empty() {
        return None;
    }
    let bytes = std::fs::read(Path::new(path)).ok()?;
    if is_svg(path, &bytes) {
        // Rendered at the size shown.
        return Some(vec![IconData::Svg(bytes); sizes.len()]);
    }
    let mut img = image::load_from_memory(&bytes).ok()?.into_rgba8();
    premultiply(&mut img);
    Some(
        sizes
            .iter()
            .map(|&size| IconData::Pixels(scaled(&img, size)))
            .collect(),
    )
}

fn premultiply(img: &mut image::RgbaImage) {
    for p in img.pixels_mut() {
        let a = p[3] as u32;
        for c in &mut p.0[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
}

/// `img` (premultiplied) scaled down to fit `size`, keeping its aspect ratio. Smaller images
/// are kept as they are.
fn scaled(img: &image::RgbaImage, size: u32) -> SharedPixelBuffer<Rgba8Pixel> {
    let (w, h) = img.dimensions();
    let size = size.max(1);
    let buffer = if w > size || h > size {
        let (nw, nh) = if w >= h {
            (
                size,
                ((h as f64 * size as f64 / w as f64).round() as u32).max(1),
            )
        } else {
            (
                ((w as f64 * size as f64 / h as f64).round() as u32).max(1),
                size,
            )
        };
        let mut out = image::imageops::resize(img, nw, nh, image::imageops::FilterType::Lanczos3);
        // Lanczos can overshoot; a premultiplied colour can't exceed its alpha.
        for p in out.pixels_mut() {
            let a = p[3];
            for c in &mut p.0[..3] {
                *c = (*c).min(a);
            }
        }
        out
    } else {
        img.clone()
    };
    SharedPixelBuffer::clone_from_slice(buffer.as_raw(), buffer.width(), buffer.height())
}

/// `.svg` / `.svgz` files, and SVG content in files without that extension (e.g. `.DirIcon`).
fn is_svg(path: &str, bytes: &[u8]) -> bool {
    let lower = path.to_lowercase();
    if lower.ends_with(".svg") || lower.ends_with(".svgz") {
        return true;
    }
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return lower.ends_with(".svgz"); // gzip: only svgz is expected
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
    let head = head.trim_start_matches('\u{feff}').trim_start();
    head.starts_with("<svg") || (head.starts_with("<?xml") && head.contains("<svg"))
}

/// Builds the Slint image (UI thread only).
pub fn to_image(data: IconData) -> Option<Image> {
    match data {
        IconData::Pixels(buffer) => Some(Image::from_rgba8_premultiplied(buffer)),
        IconData::Svg(bytes) => Image::load_from_svg_data(&bytes).ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplied() {
        let mut img = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 100, 0, 128]));
        premultiply(&mut img);
        assert_eq!(img.get_pixel(0, 0).0, [128, 50, 0, 128]);
    }

    #[test]
    fn svg_detection() {
        assert!(is_svg("/a/icon.svg", b"whatever"));
        assert!(is_svg(
            "/a/.DirIcon",
            b"<?xml version=\"1.0\"?>\n<svg xmlns=..."
        ));
        assert!(is_svg("/a/.DirIcon", b"\xef\xbb\xbf  <svg>"));
        assert!(!is_svg("/a/.DirIcon", b"\x89PNG\r\n\x1a\n"));
        assert!(!is_svg("/a/icon.png", b"\x1f\x8b\x08"));
    }

    #[test]
    fn png_is_scaled_down() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.png");
        image::RgbaImage::new(512, 256).save(&path).unwrap();
        let Some(IconData::Pixels(buf)) = load(path.to_str().unwrap(), 128) else {
            panic!("expected pixels");
        };
        assert_eq!((buf.width(), buf.height()), (128, 64));
        // Several sizes from one decode; small images aren't scaled up.
        let sizes = load_sizes(path.to_str().unwrap(), &[96, 1024]).unwrap();
        let dims: Vec<_> = sizes
            .iter()
            .map(|d| match d {
                IconData::Pixels(b) => (b.width(), b.height()),
                IconData::Svg(_) => panic!("expected pixels"),
            })
            .collect();
        assert_eq!(dims, [(96, 48), (512, 256)]);
        assert!(load("/nonexistent.png", 128).is_none());
        assert!(load("", 128).is_none());
    }
}
