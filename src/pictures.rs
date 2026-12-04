//! Pictures sent to the model along with a message: a screenshot pasted
//! into the prompt, or a picture file dropped on it.
//!
//! The API takes PNG, JPEG, GIF and WebP, looks at no more than
//! `MAX_EDGE` pixels along the longer side, and refuses a picture over its
//! size limit. A picture that fits goes as it is; any other is read, made
//! smaller if need be, and written out again as PNG, or as JPEG where PNG
//! comes out too large.

use std::io::Cursor;
use std::path::Path;

use base64::Engine;
use gpui::ImageFormat;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageReader};
use serde_json::{Value, json};

/// The longer side of a picture as the model sees it at most. A larger one
/// would be made smaller on arrival, so the pixels beyond this are only
/// bytes to send.
pub const MAX_EDGE: u32 = 2576;
/// The largest picture sent. The API's limit is 5 MB, and this keeps under
/// it whichever way it is counted, the encoding for transport included.
pub const MAX_BYTES: usize = 3_600_000;
/// A file bigger than this is not read as a picture at all.
pub const MAX_FILE_BYTES: u64 = 60_000_000;

/// A picture ready to be sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub format: ImageFormat,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl Picture {
    /// The picture as a content block of a message.
    pub fn block(&self) -> Value {
        json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": self.format.mime_type(),
                "data": base64::engine::general_purpose::STANDARD.encode(&self.bytes),
            },
        })
    }

    /// The picture for showing in the window.
    pub fn shown(&self) -> gpui::Image {
        gpui::Image::from_bytes(self.format, self.bytes.clone())
    }
}

/// The format of a picture file, told from its name.
pub fn format_of(path: &Path) -> Option<ImageFormat> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "gif" => ImageFormat::Gif,
        "webp" => ImageFormat::Webp,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        _ => return None,
    })
}

/// Reads a picture file and makes it ready to be sent.
pub fn read(path: &Path) -> Result<Picture, String> {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
    let format = format_of(path).ok_or_else(|| format!("{name} is not a picture that can be sent."))?;
    let size = std::fs::metadata(path).map_err(|cause| format!("{name} could not be read: {cause}"))?.len();
    if size > MAX_FILE_BYTES {
        return Err(format!("{name} is {} MB, too large to send as a picture.", size / 1_000_000));
    }
    let bytes = std::fs::read(path).map_err(|cause| format!("{name} could not be read: {cause}"))?;
    prepare(format, bytes).map_err(|reason| format!("{name}: {reason}"))
}

/// Makes a picture ready to be sent: as it is where the API takes it so,
/// smaller or in another format where it does not.
pub fn prepare(format: ImageFormat, bytes: Vec<u8>) -> Result<Picture, String> {
    let read_as = match format {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Webp => image::ImageFormat::WebP,
        ImageFormat::Bmp => image::ImageFormat::Bmp,
        ImageFormat::Tiff => image::ImageFormat::Tiff,
        ImageFormat::Svg => return Err("a drawing in SVG cannot be sent as a picture".to_string()),
    };
    let unreadable = |cause: image::ImageError| format!("the picture could not be read: {cause}");
    let (width, height) = ImageReader::with_format(Cursor::new(&bytes), read_as)
        .into_dimensions()
        .map_err(unreadable)?;
    let taken_as_is = matches!(format, ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::Webp);
    if taken_as_is && bytes.len() <= MAX_BYTES && width.max(height) <= MAX_EDGE {
        return Ok(Picture { format, bytes, width, height });
    }

    let mut picture = image::load_from_memory_with_format(&bytes, read_as).map_err(unreadable)?;
    drop(bytes);
    let mut edge = MAX_EDGE;
    // Each time round the picture is smaller, so this ends; a picture that
    // does not fit at a few hundred pixels is not one.
    loop {
        if picture.width().max(picture.height()) > edge {
            picture = picture.resize(edge, edge, FilterType::Triangle);
        }
        for format in [ImageFormat::Png, ImageFormat::Jpeg] {
            let bytes = encode(&picture, format)?;
            if bytes.len() <= MAX_BYTES {
                return Ok(Picture { format, bytes, width: picture.width(), height: picture.height() });
            }
        }
        edge = picture.width().max(picture.height()) * 3 / 4;
        if edge < 200 {
            return Err("the picture is too large to send".to_string());
        }
    }
}

fn encode(picture: &DynamicImage, format: ImageFormat) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let written = match format {
        ImageFormat::Jpeg => {
            // JPEG has no transparency to keep.
            let opaque = DynamicImage::ImageRgb8(picture.to_rgb8());
            opaque.write_with_encoder(JpegEncoder::new_with_quality(&mut bytes, 85))
        }
        _ => picture.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png),
    };
    written.map_err(|cause| format!("the picture could not be made ready: {cause}"))?;
    Ok(bytes)
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// A picture of the given size in which no two neighbouring pixels are
    /// alike, as hard to make small as a picture gets, written as `format`.
    pub fn noise(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
        let mut seed = 1u32;
        let picture = image::RgbImage::from_fn(width, height, |_, _| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            image::Rgb([(seed >> 24) as u8, (seed >> 16) as u8, (seed >> 8) as u8])
        });
        let mut bytes = Vec::new();
        DynamicImage::ImageRgb8(picture).write_to(&mut Cursor::new(&mut bytes), format).unwrap();
        bytes
    }

    /// A small picture of one colour.
    pub fn plain(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
        let picture = image::RgbImage::from_pixel(width, height, image::Rgb([40, 120, 200]));
        let mut bytes = Vec::new();
        DynamicImage::ImageRgb8(picture).write_to(&mut Cursor::new(&mut bytes), format).unwrap();
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{noise, plain};
    use super::*;

    #[test]
    fn a_picture_the_api_takes_goes_as_it_is() {
        let bytes = plain(64, 48, image::ImageFormat::Png);
        let picture = prepare(ImageFormat::Png, bytes.clone()).unwrap();
        assert_eq!((picture.format, picture.width, picture.height), (ImageFormat::Png, 64, 48));
        assert_eq!(picture.bytes, bytes);

        let block = picture.block();
        assert_eq!(block["type"], "image");
        assert_eq!(block["source"]["type"], "base64");
        assert_eq!(block["source"]["media_type"], "image/png");
        let data = block["source"]["data"].as_str().unwrap();
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(data).unwrap(), bytes);
    }

    #[test]
    fn other_pictures_are_made_into_ones_it_takes() {
        // A format the API does not take is written out again as PNG.
        let picture = prepare(ImageFormat::Tiff, plain(30, 20, image::ImageFormat::Tiff)).unwrap();
        assert_eq!((picture.format, picture.width, picture.height), (ImageFormat::Png, 30, 20));
        assert_eq!(image::guess_format(&picture.bytes).unwrap(), image::ImageFormat::Png);

        // One with more pixels than the model looks at is made smaller,
        // keeping its shape.
        let picture = prepare(ImageFormat::Png, plain(5152, 1000, image::ImageFormat::Png)).unwrap();
        assert_eq!((picture.width, picture.height), (MAX_EDGE, 500));

        // One too large in bytes becomes a JPEG, or smaller yet.
        let large = noise(1800, 1500, image::ImageFormat::Png);
        assert!(large.len() > MAX_BYTES, "{} bytes", large.len());
        let picture = prepare(ImageFormat::Png, large).unwrap();
        assert!(picture.bytes.len() <= MAX_BYTES);
        assert_eq!(picture.format, ImageFormat::Jpeg);
        assert_eq!(image::guess_format(&picture.bytes).unwrap(), image::ImageFormat::Jpeg);

        // What is not a picture says so.
        assert!(prepare(ImageFormat::Png, b"not a picture".to_vec()).unwrap_err().contains("could not be read"));
        assert!(prepare(ImageFormat::Svg, b"<svg/>".to_vec()).is_err());
    }

    #[test]
    fn picture_files_are_told_by_their_names() {
        assert_eq!(format_of(Path::new("shot.PNG")), Some(ImageFormat::Png));
        assert_eq!(format_of(Path::new("a/photo.jpeg")), Some(ImageFormat::Jpeg));
        assert_eq!(format_of(Path::new("scan.tif")), Some(ImageFormat::Tiff));
        assert_eq!(format_of(Path::new("main.rs")), None);
        assert_eq!(format_of(Path::new("Makefile")), None);

        let folder = std::env::temp_dir().join(format!("geckon-pictures-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("shot.png");
        std::fs::write(&file, plain(10, 10, image::ImageFormat::Png)).unwrap();
        assert_eq!(read(&file).unwrap().width, 10);
        std::fs::write(folder.join("broken.png"), b"nothing").unwrap();
        assert!(read(&folder.join("broken.png")).unwrap_err().starts_with("broken.png: "));
        assert!(read(&folder.join("missing.png")).unwrap_err().contains("could not be read"));
        std::fs::remove_dir_all(&folder).ok();
    }
}
