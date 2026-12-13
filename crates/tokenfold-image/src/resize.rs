use image::codecs::{jpeg::JpegDecoder, png::PngDecoder};
use image::metadata::Orientation;
use image::{ColorType, DynamicImage, ImageDecoder, ImageFormat, Limits};
use std::io::Cursor;

const MAX_EDGE: u32 = 4096;
const INVALID: &str = "invalid or unsupported image";

/// Lossy bounded downscale of a static PNG or JPEG. The caller retains the original.
/// Returns None when the image already fits or re-encoding would not save bytes.
pub fn downscale(bytes: &[u8], mime: &str, max_edge: u32) -> Result<Option<Vec<u8>>, &'static str> {
    if !(1..=MAX_EDGE).contains(&max_edge) || bytes.len() > 16 * 1024 * 1024 {
        return Err("image or target exceeds resize limits");
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    let reader = Cursor::new(bytes);
    let (mut decoder, format): (Box<dyn ImageDecoder + '_>, _) = match mime {
        "image/png" if bytes.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82") => {
            let png = PngDecoder::with_limits(reader, limits).map_err(|_| INVALID)?;
            if png.is_apng().map_err(|_| INVALID)? {
                return Err("animated images cannot be resized");
            }
            (Box::new(png), ImageFormat::Png)
        }
        "image/jpeg" if bytes.ends_with(b"\xff\xd9") => {
            let mut jpeg = JpegDecoder::new(reader).map_err(|_| INVALID)?;
            jpeg.set_limits(limits).map_err(|_| INVALID)?;
            (Box::new(jpeg), ImageFormat::Jpeg)
        }
        _ => return Err(INVALID),
    };
    // A thumbnail pixel can average the entire source in a u32 accumulator.
    if !matches!(
        decoder.color_type(),
        ColorType::L8 | ColorType::La8 | ColorType::Rgb8 | ColorType::Rgba8
    ) || decoder.orientation().map_err(|_| INVALID)? != Orientation::NoTransforms
    {
        return Err(INVALID);
    }
    let image = DynamicImage::from_decoder(decoder).map_err(|_| INVALID)?;
    if image.width().max(image.height()) <= max_edge {
        return Ok(None);
    }
    let mut output = Cursor::new(Vec::new());
    image
        .thumbnail(max_edge, max_edge)
        .write_to(&mut output, format)
        .map_err(|_| "image encoding failed")?;
    let output = output.into_inner();
    Ok((output.len() < bytes.len()).then_some(output))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(format: ImageFormat) -> Vec<u8> {
        let image = image::RgbImage::from_fn(128, 64, |x, y| {
            image::Rgb([x as u8, y as u8, (x * y) as u8])
        });
        let mut output = Cursor::new(Vec::new());
        image.write_to(&mut output, format).unwrap();
        output.into_inner()
    }

    #[test]
    fn preserves_format_and_aspect_ratio_without_upscaling() {
        for (format, mime) in [
            (ImageFormat::Png, "image/png"),
            (ImageFormat::Jpeg, "image/jpeg"),
        ] {
            let bytes = fixture(format);
            assert_eq!(downscale(&bytes, mime, 128), Ok(None));
            let small = downscale(&bytes, mime, 32).unwrap().unwrap();
            assert!(small.len() < bytes.len());
            let decoded = image::load_from_memory_with_format(&small, format).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (32, 16));
            assert_eq!(downscale(&bytes, mime, 32), Ok(Some(small)));
            assert!(downscale(&bytes[..bytes.len() - 1], mime, 32).is_err());
        }
    }

    #[test]
    fn refuses_oversized_and_high_depth_pixels() {
        for image in [
            DynamicImage::new_luma8(MAX_EDGE + 1, 1),
            DynamicImage::new_rgba16(64, 32),
        ] {
            let mut bytes = Cursor::new(Vec::new());
            image.write_to(&mut bytes, ImageFormat::Png).unwrap();
            assert!(downscale(bytes.get_ref(), "image/png", 16).is_err());
        }
    }

    #[test]
    fn refuses_bad_inputs_animation_and_rotated_exif() {
        let mut png = fixture(ImageFormat::Png);
        assert!(downscale(&png, "image/jpeg", 32).is_err());
        assert!(downscale(&png, "image/png", 0).is_err());
        assert!(downscale(&png, "image/png", MAX_EDGE + 1).is_err());
        // One-frame acTL chunk, including CRC, after IHDR.
        png.splice(33..33, *b"\0\0\0\x08acTL\0\0\0\x01\0\0\0\0\xb4\x2d\xe9\xa0");
        assert!(downscale(&png, "image/png", 32).is_err());
        let mut jpeg = fixture(ImageFormat::Jpeg);
        // APP1 Exif little-endian TIFF, orientation 6.
        jpeg.splice(2..2, *b"\xff\xe1\0\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
        assert!(downscale(&jpeg, "image/jpeg", 32).is_err());
    }
}
