use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, Limits, RgbImage, RgbaImage};

/// Refuse absurdly large inputs before decoding to keep memory bounded.
const MAX_INPUT_EDGE: u32 = 8000;
const MAX_DECODE_ALLOC_BYTES: u64 = 192 * 1024 * 1024;
const JPEG_QUALITY: u8 = 90;

#[derive(Debug)]
pub struct ProcessedImage {
    pub jpeg: Vec<u8>,
    pub original_width: u32,
    pub original_height: u32,
    pub width: u32,
    pub height: u32,
}

/// Decode an uploaded image, flatten transparency onto white, resize it to fit
/// within `max_dimension`, and re-encode as JPEG for the Ollama request.
pub fn preprocess_image(bytes: &[u8], max_dimension: u32) -> Result<ProcessedImage, String> {
    if bytes.is_empty() {
        return Err("The image file is empty.".to_string());
    }

    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("Could not inspect image format: {error}"))?;
    let format = reader
        .format()
        .ok_or_else(|| "Unsupported image format. Use JPEG, PNG, WebP, GIF, BMP, or TIFF.".to_string())?;
    if !matches!(
        format,
        ImageFormat::Jpeg
            | ImageFormat::Png
            | ImageFormat::WebP
            | ImageFormat::Gif
            | ImageFormat::Bmp
            | ImageFormat::Tiff
    ) {
        return Err(format!(
            "Unsupported image format ({format:?}). Use JPEG, PNG, WebP, GIF, BMP, or TIFF."
        ));
    }

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_INPUT_EDGE);
    limits.max_image_height = Some(MAX_INPUT_EDGE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);

    let decoded = reader
        .decode()
        .map_err(|error| format!("Could not decode image: {error}"))?;
    let original_width = decoded.width();
    let original_height = decoded.height();
    if original_width == 0 || original_height == 0 {
        return Err("The image has no pixels.".to_string());
    }

    let rgb = flatten_to_rgb(decoded);
    let (width, height) = (rgb.width(), rgb.height());

    let resized: RgbImage = if width > max_dimension || height > max_dimension {
        let image = DynamicImage::ImageRgb8(rgb).resize(max_dimension, max_dimension, FilterType::Lanczos3);
        image.to_rgb8()
    } else {
        rgb
    };
    let (final_width, final_height) = (resized.width(), resized.height());

    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY);
    encoder
        .encode_image(&resized)
        .map_err(|error| format!("Could not encode preprocessed image: {error}"))?;

    Ok(ProcessedImage {
        jpeg,
        original_width,
        original_height,
        width: final_width,
        height: final_height,
    })
}

fn flatten_to_rgb(image: DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let rgba: RgbaImage = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    let mut rgb = RgbImage::new(width, height);
    for (destination, source) in rgb.pixels_mut().zip(rgba.pixels()) {
        let alpha = source[3] as u32;
        let inverse = 255 - alpha;
        let blend = |channel: u8| -> u8 {
            ((channel as u32 * alpha + 255 * inverse + 127) / 255) as u8
        };
        *destination = image::Rgb([blend(source[0]), blend(source[1]), blend(source[2])]);
    }
    rgb
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, Rgba, RgbaImage};

    fn encode_png(image: &RgbaImage) -> Vec<u8> {
        let mut bytes = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .expect("encode png");
        bytes
    }

    #[test]
    fn downscales_large_images_preserving_aspect_ratio() {
        let mut source = RgbaImage::new(3000, 1500);
        for pixel in source.pixels_mut() {
            *pixel = Rgba([255, 255, 255, 255]);
        }
        let bytes = encode_png(&source);

        let processed = preprocess_image(&bytes, 1200).expect("preprocess");
        assert_eq!(processed.original_width, 3000);
        assert_eq!(processed.original_height, 1500);
        assert_eq!(processed.width, 1200);
        assert_eq!(processed.height, 600);
        assert!(processed.jpeg.len() > 100);

        let decoded = image::load_from_memory(&processed.jpeg).expect("decode jpeg");
        assert_eq!(decoded.width(), 1200);
    }

    #[test]
    fn leaves_small_images_at_original_size() {
        let mut source = RgbaImage::new(320, 200);
        source.put_pixel(0, 0, Rgba([0, 0, 0, 255]));
        let bytes = encode_png(&source);

        let processed = preprocess_image(&bytes, 1600).expect("preprocess");
        assert_eq!(processed.width, 320);
        assert_eq!(processed.height, 200);
    }

    #[test]
    fn flattens_transparency_onto_white() {
        let mut source = RgbaImage::new(2, 1);
        source.put_pixel(0, 0, Rgba([0, 0, 0, 0]));
        source.put_pixel(1, 0, Rgba([255, 0, 0, 255]));
        let bytes = encode_png(&source);

        let processed = preprocess_image(&bytes, 1600).expect("preprocess");
        let decoded = image::load_from_memory(&processed.jpeg)
            .expect("decode jpeg")
            .to_rgb8();
        let transparent = decoded.get_pixel(0, 0);
        assert!(transparent[0] > 240 && transparent[1] > 240 && transparent[2] > 240);
        let opaque = decoded.get_pixel(1, 0);
        assert!(opaque[0] > 200 && opaque[1] < 60);
    }

    #[test]
    fn rejects_non_image_bytes() {
        let error = preprocess_image(b"definitely not an image", 1600).unwrap_err();
        assert!(error.contains("Unsupported image format") || error.contains("Could not inspect"));
    }

    #[test]
    fn rgb_round_trip_uses_jpeg_encoder() {
        let source = image::RgbImage::from_pixel(16, 16, Rgb([240, 240, 240]));
        let mut bytes = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 90);
        encoder.encode_image(&source).expect("encode jpeg");
        let processed = preprocess_image(&bytes, 1600).expect("preprocess");
        assert_eq!(processed.width, 16);
        assert_eq!(processed.height, 16);
    }
}
