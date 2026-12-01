//! Attachments a message carries: the limits, reading a file or a pasted
//! image into an uploadable PNG, and the composer's thumbnails.
use anyhow::{Result, bail, ensure};
use base64::Engine;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

use crate::wire::images::decode_preview;

pub const MAX_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
/// Most images one message hands the provider as real image input
/// (claudemon `session::images::MAX_IMAGES`).
pub const MAX_IMAGES: usize = 8;
/// Largest image sent as real image input: 5 MiB of base64, the Claude
/// API's per-image limit (claudemon `session::images::MAX_IMAGE_BYTES`). A
/// larger attachment still goes, as a path the agent reads.
pub const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024 / 4 * 3;
/// Most image data one message sends as real images: 20 MiB of base64
/// (claudemon `session::images::MAX_INLINE_BYTES`); the rest go as paths.
pub const MAX_IMAGES_TOTAL: u64 = 20 * 1024 * 1024 / 4 * 3;

#[derive(Clone, Debug)]
pub enum AttachmentSource {
    File(PathBuf),
    Image {
        name: String,
        bytes: Arc<Vec<u8>>,
    },
    #[cfg(target_os = "windows")]
    WindowsClipboard,
}

/// The composer's thumbnails, by attachment path; `None` where the image
/// could not be read or shown.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Thumbnails(pub std::collections::BTreeMap<String, Option<Thumbnail>>);

/// One decoded thumbnail: its media type and bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct Thumbnail {
    pub mime: String,
    pub bytes: Arc<Vec<u8>>,
}

impl crate::requests::Reply for Thumbnails {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Thumbnails(
            reply
                .as_object()?
                .iter()
                .map(|(path, preview)| (path.clone(), thumbnail_bytes(preview)))
                .collect(),
        ))
    }
}

/// A preview's data URL decoded; SVG and anything over 3 MiB of base64 are
/// refused, as the composer only draws bounded raster images.
fn thumbnail_bytes(preview: &Value) -> Option<Thumbnail> {
    let url = preview["dataUrl"].as_str()?;
    let (mime, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
    if mime == "image/svg+xml" || data.len() > 3 * 1024 * 1024 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    Some(Thumbnail {
        mime: mime.to_owned(),
        bytes: Arc::new(bytes),
    })
}

/// A composer thumbnail: the image at most 640x320, as a PNG data URL.
pub(crate) fn thumbnail(value: Value) -> Result<Value> {
    let image = decode_preview(&value)?.thumbnail(640, 320);
    let width = image.width();
    let height = image.height();
    let (_, bytes) = encode_png(image)?;
    Ok(
        json!({"width":width,"height":height,"dataUrl":format!("data:image/png;base64,{}",base64::engine::general_purpose::STANDARD.encode(bytes))}),
    )
}

pub(crate) fn encode_png(image: image::DynamicImage) -> Result<(String, Vec<u8>)> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png)?;
    let bytes = bytes.into_inner();
    validate_attachment("Screenshot.png", bytes.len())?;
    Ok(("Screenshot.png".into(), bytes))
}

pub(crate) fn normalize_clipboard(name: String, bytes: &[u8]) -> Result<(String, Vec<u8>)> {
    ensure!(
        bytes.len() <= MAX_ATTACHMENT_BYTES,
        "Screenshot exceeds 8 MiB"
    );
    if name.ends_with(".tiff") || name.ends_with(".bmp") {
        let mut reader =
            image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);
        encode_png(reader.decode()?)
    } else {
        Ok((name, bytes.to_vec()))
    }
}

pub fn validate_attachment(name: &str, len: usize) -> Result<()> {
    ensure!(
        len > 0 && len <= MAX_ATTACHMENT_BYTES,
        "Choose a nonempty attachment up to 8 MiB"
    );
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if !["png", "jpg", "jpeg", "gif", "webp", "pdf"].contains(&ext.as_str()) {
        bail!("Choose a PNG, JPG, GIF, WebP, or PDF file");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachments_are_bounded_and_typed() {
        assert!(validate_attachment("screen.PNG", 100).is_ok());
        assert!(validate_attachment("x.exe", 100).is_err());
        assert!(validate_attachment("x.png", MAX_ATTACHMENT_BYTES + 1).is_err());
        assert!(validate_attachment("x.pdf", 0).is_err());
    }
    #[test]
    fn image_previews_are_decoded_and_resized_before_reaching_the_ui() {
        let (_, bytes) = encode_png(image::DynamicImage::new_rgb8(1280, 640)).unwrap();
        let preview=thumbnail(json!({"dataUrl":format!("data:image/png;base64,{}",base64::engine::general_purpose::STANDARD.encode(bytes))})).unwrap();
        assert_eq!(preview["width"], 640);
        assert_eq!(preview["height"], 320);
        assert!(thumbnail(json!({"dataUrl":"data:image/png;base64,bm90IGFuIGltYWdl"})).is_err());
    }
    #[test]
    fn clipboard_bitmaps_are_encoded_as_uploadable_png() {
        let image = image::DynamicImage::new_rgb8(2, 2);
        for (ext, format) in [
            ("bmp", image::ImageFormat::Bmp),
            ("tiff", image::ImageFormat::Tiff),
        ] {
            let mut bytes = std::io::Cursor::new(Vec::new());
            image.write_to(&mut bytes, format).unwrap();
            let (name, encoded) =
                normalize_clipboard(format!("Screenshot.{ext}"), bytes.get_ref()).unwrap();
            assert_eq!(name, "Screenshot.png");
            assert!(encoded.starts_with(b"\x89PNG"));
        }
    }
}
