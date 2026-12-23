//! Turns any copied picture into a PNG that every paired device accepts.

use std::io::Cursor;

use anyhow::{Result, bail, ensure};
use image::{
    DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage, imageops::FilterType,
};

use crate::{
    Item, MAX_PIXELS,
    model::{MAX_SIDE, image_preview},
};

/// Copied pictures may be larger than what is sent. A phone keeps less in memory.
const SOURCE_PIXELS: u64 = if cfg!(target_os = "android") {
    64_000_000
} else {
    128_000_000
};

/// The largest PNG that goes out. Version 0.2.0 on Linux stops answering pastes when its clipboard
/// holds 16 MiB, because that does not fit in one X11 request.
pub const SENT_IMAGE_BYTES: usize = 15 * 1024 * 1024;

/// Opens a picture copied on this device, turned the way its camera held it.
pub fn decode_picture(bytes: &[u8]) -> Result<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(SOURCE_PIXELS * 4);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    ensure!(
        u64::from(width) * u64::from(height) <= SOURCE_PIXELS,
        "Image exceeds {} megapixels",
        SOURCE_PIXELS / 1_000_000
    );
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

/// Identifies what a picture shows. Clipboards re-encode pictures, so the same picture can come
/// back as different bytes.
pub fn picture_digest(image: &DynamicImage) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&image.width().to_le_bytes());
    hash.update(&image.height().to_le_bytes());
    let mut pixels = std::borrow::Cow::Borrowed(image);
    if !matches!(image, DynamicImage::ImageRgba8(_)) {
        pixels = std::borrow::Cow::Owned(DynamicImage::ImageRgba8(image.to_rgba8()));
    }
    let bytes = pixels.as_bytes();
    if bytes.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255) {
        hash.update(bytes);
    } else {
        // Nobody sees the color of a clear pixel, and programs disagree about it.
        let mut row = Vec::with_capacity(4096);
        for part in bytes.chunks(4096) {
            row.clear();
            row.extend_from_slice(part);
            for pixel in row.as_chunks_mut::<4>().0 {
                if pixel[3] == 0 {
                    *pixel = [0; 4];
                }
            }
            hash.update(&row);
        }
    }
    *hash.finalize().as_bytes()
}

impl Item {
    /// Makes a clipboard picture, scaled down when it is over the limits every version accepts.
    pub fn picture(image: DynamicImage) -> Result<Self> {
        Self::picture_within(image, SENT_IMAGE_BYTES)
    }

    fn picture_within(image: DynamicImage, max_bytes: usize) -> Result<Self> {
        ensure!(
            image.width() > 0 && image.height() > 0,
            "This clipboard image is empty"
        );
        let source = simplify(image);
        let mut pixels = MAX_PIXELS as f64;
        for _ in 0..6 {
            let fitted = fit(&source, pixels);
            let image = fitted.as_ref().unwrap_or(&source);
            let mut png = Cursor::new(Vec::new());
            image.write_to(&mut png, ImageFormat::Png)?;
            let data = png.into_inner();
            if data.len() <= max_bytes {
                return Ok(Self {
                    kind: crate::Kind::Image,
                    digest: *blake3::hash(&data).as_bytes(),
                    data,
                    preview: image_preview(image),
                });
            }
            let current = f64::from(image.width()) * f64::from(image.height());
            pixels = current * (max_bytes as f64 / data.len() as f64) * 0.94;
        }
        bail!("This clipboard image is too large to send")
    }
}

/// Reduces a picture to 8 bits per channel and drops transparency that hides nothing.
fn simplify(image: DynamicImage) -> DynamicImage {
    if !image.color().has_alpha() {
        return match image {
            DynamicImage::ImageRgb8(_) | DynamicImage::ImageLuma8(_) => image,
            image => DynamicImage::ImageRgb8(image.into_rgb8()),
        };
    }
    let image = image.into_rgba8();
    let (mut opaque, mut clear) = (true, true);
    for pixel in image.pixels() {
        opaque &= pixel[3] == 255;
        clear &= pixel[3] == 0;
    }
    // Some Windows programs leave the unused fourth byte of a screenshot at zero.
    let forgotten = clear && image.pixels().any(|pixel| pixel.0 != [0; 4]);
    if opaque || forgotten {
        DynamicImage::ImageRgb8(without_alpha(&image))
    } else {
        DynamicImage::ImageRgba8(image)
    }
}

fn without_alpha(image: &RgbaImage) -> image::RgbImage {
    image::RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let [red, green, blue, _] = image.get_pixel(x, y).0;
        image::Rgb([red, green, blue])
    })
}

/// Returns a smaller copy when the picture has more pixels or a longer side than allowed.
fn fit(image: &DynamicImage, max_pixels: f64) -> Option<DynamicImage> {
    let (width, height) = (f64::from(image.width()), f64::from(image.height()));
    let scale = (max_pixels / (width * height))
        .sqrt()
        .min(f64::from(MAX_SIDE) / width.max(height));
    (scale < 1.0).then(|| {
        image.resize_exact(
            ((width * scale) as u32).max(1),
            ((height * scale) as u32).max(1),
            FilterType::Triangle,
        )
    })
}

#[cfg(test)]
mod tests {
    use image::{Rgba, codecs::jpeg::JpegEncoder};

    use super::*;
    use crate::decode_png;

    fn noise(width: u32, height: u32) -> DynamicImage {
        let mut seed = 24u32;
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(width, height, |_, _| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let [red, green, blue, _] = seed.to_le_bytes();
            image::Rgb([red, green, blue])
        }))
    }

    #[test]
    fn shrinks_pictures_over_the_pixel_and_size_limits() -> Result<()> {
        // A 12-megapixel phone photo has slightly more than 12 million pixels.
        let photo = Item::picture(DynamicImage::new_rgb8(4032, 3024))?;
        let image = decode_png(photo.data())?;
        assert!(u64::from(image.width()) * u64::from(image.height()) <= MAX_PIXELS);
        assert!(image.width() > 3990 && image.height() > 2990);

        let banner = decode_png(Item::picture(DynamicImage::new_luma8(12_000, 90))?.data())?;
        assert_eq!((banner.width(), banner.height()), (MAX_SIDE, 61));

        let small = Item::picture_within(noise(600, 500), 200_000)?;
        assert!(small.data().len() <= 200_000 && small.data().len() > 100_000);
        decode_png(small.data())?;
        Ok(())
    }

    #[test]
    fn keeps_every_pixel_of_a_picture_within_the_limits() -> Result<()> {
        let image = noise(640, 360);
        let sent = decode_png(Item::picture(image.clone())?.data())?;
        assert_eq!(picture_digest(&sent), picture_digest(&image));

        let mut clear = RgbaImage::from_pixel(8, 8, Rgba([9, 9, 9, 0]));
        clear.put_pixel(1, 1, Rgba([200, 10, 10, 128]));
        let image = DynamicImage::ImageRgba8(clear.clone());
        clear.put_pixel(3, 3, Rgba([1, 2, 3, 0]));
        let recolored = DynamicImage::ImageRgba8(clear);
        assert_eq!(picture_digest(&image), picture_digest(&recolored));
        let sent = decode_png(Item::picture(image)?.data())?;
        assert_eq!(sent.to_rgba8().get_pixel(1, 1).0, [200, 10, 10, 128]);
        Ok(())
    }

    #[test]
    fn repairs_a_screenshot_with_an_unused_alpha_byte() -> Result<()> {
        let image = RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 0]));
        let sent = decode_png(Item::picture(DynamicImage::ImageRgba8(image))?.data())?;
        assert_eq!(sent.to_rgba8().get_pixel(0, 0).0, [10, 20, 30, 255]);
        Ok(())
    }

    #[test]
    fn turns_a_photo_the_way_the_camera_held_it() -> Result<()> {
        let mut jpeg = Vec::new();
        let mut encoder = JpegEncoder::new(&mut jpeg);
        // One EXIF entry: orientation 6, a quarter turn to the right.
        image::ImageEncoder::set_exif_metadata(
            &mut encoder,
            b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec(),
        )?;
        encoder.encode_image(&noise(64, 32))?;
        let image = decode_picture(&jpeg)?;
        assert_eq!((image.width(), image.height()), (32, 64));
        Ok(())
    }
}
