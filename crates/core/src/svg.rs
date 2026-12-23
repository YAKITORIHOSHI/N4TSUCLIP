use std::{
    io::Cursor,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::LazyLock,
};

use anyhow::{Context, Result, ensure};
use image::{ImageFormat, ImageReader, Rgba, RgbaImage};
use resvg::{tiny_skia, usvg};

use crate::{MAX_PIXELS, MAX_TEXT_BYTES, preview_text};

const WIDTH: f32 = 720.0;
const HEIGHT: f32 = 520.0;
/// Icons drawn on a small grid would be too small to read at their own size.
const READABLE: f32 = 192.0;

static FONTS: LazyLock<usvg::FontdbResolver> = LazyLock::new(fonts);

#[cfg(not(target_os = "android"))]
fn fonts() -> usvg::FontdbResolver {
    usvg::FontdbResolver::system()
}

#[cfg(target_os = "android")]
fn fonts() -> usvg::FontdbResolver {
    usvg::FontdbResolver::new(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_fonts_dir("/system/fonts");
        fonts.set_sans_serif_family("Roboto");
        fonts.set_serif_family("Noto Serif");
        fonts.set_monospace_family("Droid Sans Mono");
        fonts
    })
}

pub fn is_svg(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

/// Draws a shared SVG as pixels. Scripts never run, and links to other files or sites stay closed.
pub fn render_svg(data: &[u8]) -> Result<RgbaImage> {
    ensure!(data.len() <= MAX_TEXT_BYTES, "SVG exceeds 1 MiB");
    // A drawing from another device must not take the app down with it.
    catch_unwind(AssertUnwindSafe(|| rasterize(data)))
        .unwrap_or_default()
        .context("This SVG could not be drawn")
}

fn rasterize(data: &[u8]) -> Option<RgbaImage> {
    let resolve_data = usvg::ImageHrefResolver::default_data_resolver();
    let resolvers = usvg::Resolvers {
        font: &*FONTS,
        image_href: usvg::ImageHrefResolver {
            // Shared attachments can only use embedded images.
            resolve_string: Box::new(|_, _, _| None),
            resolve_data: Box::new(move |mime, data, options, resolvers| {
                let image = resolve_data(mime, data, options, resolvers)?;
                let (bytes, format) = match &image {
                    usvg::ImageKind::JPEG(bytes) => (bytes, ImageFormat::Jpeg),
                    usvg::ImageKind::PNG(bytes) => (bytes, ImageFormat::Png),
                    usvg::ImageKind::GIF(bytes) => (bytes, ImageFormat::Gif),
                    usvg::ImageKind::WEBP(bytes) => (bytes, ImageFormat::WebP),
                    usvg::ImageKind::SVG(_) => return Some(image),
                };
                let (width, height) =
                    ImageReader::with_format(Cursor::new(bytes.as_slice()), format)
                        .into_dimensions()
                        .ok()?;
                (u64::from(width) * u64::from(height) <= MAX_PIXELS).then_some(image)
            }),
        },
    };
    let source = preview_text(data);
    let options = usvg::Options {
        // Keep recursive parsing within the attachment worker's stack.
        max_depth: 128,
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(&source, &options, &resolvers).ok()?;
    let size = tree.size();
    let enlarge = (READABLE / size.width().max(size.height())).max(1.0);
    let scale = (WIDTH / size.width())
        .min(HEIGHT / size.height())
        .min(enlarge);
    let width = (size.width() * scale).round().max(1.0) as u32;
    let height = (size.height() * scale).round().max(1.0) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let mut image = RgbaImage::new(width, height);
    for (pixel, target) in pixmap.pixels().iter().zip(image.pixels_mut()) {
        let color = pixel.demultiply();
        *target = Rgba([color.red(), color.green(), color.blue(), color.alpha()]);
    }
    show_dark_lines(&mut image);
    Some(image)
}

/// Dark artwork on a transparent page would vanish on the dark chat, so give it a light page.
fn show_dark_lines(image: &mut RgbaImage) {
    const PAGE: f32 = 246.0;
    let (mut light, mut weight, mut clear) = (0.0_f64, 0.0_f64, 0_usize);
    for Rgba([red, green, blue, alpha]) in image.pixels() {
        let alpha = f64::from(*alpha) / 255.0;
        light += alpha
            * (0.2126 * f64::from(*red) + 0.7152 * f64::from(*green) + 0.0722 * f64::from(*blue));
        weight += alpha;
        clear += usize::from(alpha < 0.5);
    }
    if weight == 0.0 || light / weight > 92.0 || clear * 10 < image.pixels().len() {
        return;
    }
    for Rgba([red, green, blue, alpha]) in image.pixels_mut() {
        let cover = f32::from(*alpha) / 255.0;
        for value in [red, green, blue] {
            *value = (f32::from(*value) * cover + PAGE * (1.0 - cover)).round() as u8;
        }
        *alpha = 255;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawings_are_bounded_and_ignore_external_images_and_scripts() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("external.png");
        RgbaImage::from_pixel(1, 1, Rgba([0, 255, 0, 255]))
            .save(&file)
            .unwrap();
        let source = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="1440" height="720" onload="document.documentElement.remove()">
                <script>document.querySelector("rect").setAttribute("fill", "lime")</script>
                <rect width="1440" height="720" fill="red"/>
                <image width="1440" height="720" xlink:href="{}"/>
            </svg>"#,
            file.display(),
        );
        let image = render_svg(source.as_bytes()).unwrap();
        assert_eq!(image.dimensions(), (720, 360));
        assert!(image.pixels().all(|pixel| pixel.0 == [255, 0, 0, 255]));
        assert!(is_svg("drawing.SVG"));
        assert!(render_svg(b"<svg").is_err());
        assert!(render_svg(&vec![b' '; MAX_TEXT_BYTES + 1]).is_err());
    }

    #[test]
    fn small_dark_icons_become_readable() {
        let icon = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 11h20v2H2z"/></svg>"#;
        let image = render_svg(icon).unwrap();
        assert_eq!(image.dimensions(), (192, 192));
        assert_eq!(image.get_pixel(1, 1).0, [246, 246, 246, 255]);
        assert_eq!(image.get_pixel(96, 96).0, [0, 0, 0, 255]);
        let light = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#fff" d="M2 11h20v2H2z"/></svg>"##;
        assert_eq!(render_svg(light).unwrap().get_pixel(1, 1).0[3], 0);
    }
}
