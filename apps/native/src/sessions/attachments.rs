//! Attachments a message carries: the limits, reading a file or a pasted
//! image into an uploadable PNG, and the composer's thumbnails.
use anyhow::{Result, anyhow, ensure};
use base64::Engine;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use workspacer_kernel::{
    Provider,
    attachment::{AttachmentKind, is_text},
};

use crate::{conversation::links::size, wire::images::decode_preview};

/// Largest file a message can carry.
pub const MAX_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
/// Most files one message can carry.
pub const MAX_ATTACHMENTS: usize = 20;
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
    ensure_size("Screenshot.png", bytes.len() as u64)?;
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

/// The bytes to upload for the file `name`, or why it cannot be attached: too
/// large, empty, or neither an image, a PDF nor text. UTF-16 text becomes
/// UTF-8, which every agent reads.
pub(crate) fn prepare(name: &str, bytes: Vec<u8>) -> Result<Vec<u8>> {
    ensure_size(name, bytes.len() as u64)?;
    if AttachmentKind::of(name) != AttachmentKind::File {
        return Ok(bytes);
    }
    let bytes = match utf16(&bytes) {
        Some(text) => {
            ensure_size(name, text.len() as u64)?;
            text.into_bytes()
        }
        None => bytes,
    };
    ensure!(
        is_text(&bytes),
        "{name} can't be attached: it is not an image (PNG, JPG, GIF or WebP), a PDF or text."
    );
    Ok(bytes)
}

fn ensure_size(name: &str, len: u64) -> Result<()> {
    ensure!(len > 0, "{name} is empty.");
    ensure!(
        len <= MAX_ATTACHMENT_BYTES as u64,
        "{name} is too large ({}). A file can have {}.",
        size(len),
        size(MAX_ATTACHMENT_BYTES as u64)
    );
    Ok(())
}

/// UTF-16 `bytes`, by their byte order mark, as UTF-8.
fn utf16(bytes: &[u8]) -> Option<String> {
    let unit = match bytes.get(..2)? {
        [0xff, 0xfe] => u16::from_le_bytes,
        [0xfe, 0xff] => u16::from_be_bytes,
        _ => return None,
    };
    let units = bytes[2..].as_chunks::<2>().0.iter().map(|pair| unit(*pair));
    char::decode_utf16(units).collect::<Result<_, _>>().ok()
}

/// Read the file at `path` to upload: its name and bytes.
pub(crate) fn read_file(path: &Path) -> Result<(String, Vec<u8>)> {
    use std::io::Read;
    let name = path.file_name().unwrap_or(path.as_os_str());
    let name = name.to_string_lossy().into_owned();
    let failed = |error: std::io::Error| anyhow!("{name} could not be read: {error}.");
    // Before it is opened: opening a pipe waits for its other end.
    let meta = std::fs::metadata(path).map_err(failed)?;
    ensure!(!meta.is_dir(), "{name} is a folder. Attach files.");
    ensure!(meta.is_file(), "{name} is not a regular file.");
    ensure_size(&name, meta.len())?;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            // It may have grown since.
            file.take(MAX_ATTACHMENT_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(failed)?;
    let bytes = prepare(&name, bytes)?;
    Ok((name, bytes))
}

/// What the agent of `provider` makes of files called `names`, when it cannot
/// take one of their kinds as what it is.
pub fn provider_note<'a>(
    provider: &Provider,
    agent: &str,
    names: impl Iterator<Item = &'a str>,
) -> Option<String> {
    let (mut images, mut pdfs) = (false, false);
    for name in names {
        match AttachmentKind::of(name) {
            AttachmentKind::Image => images = true,
            AttachmentKind::Pdf => pdfs = true,
            AttachmentKind::File => {}
        }
    }
    let views = matches!(
        provider,
        Provider::Claude | Provider::Codex | Provider::Antigravity
    );
    let reads = matches!(
        provider,
        Provider::Claude | Provider::OpenCode | Provider::Antigravity
    );
    let kinds = match (images && !views, pdfs && !reads) {
        (true, true) => "images or PDFs",
        (true, false) => "images",
        (false, true) => "PDFs",
        (false, false) => return None,
    };
    Some(format!(
        "{agent} takes no {kinds} in a message. It gets the file's path, and may not be able to read it."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_attached_or_says_why_not() {
        let refused = |name: &str, bytes: Vec<u8>| prepare(name, bytes).unwrap_err().to_string();
        assert!(prepare("screen.PNG", vec![0; 100]).is_ok());
        assert_eq!(prepare("Makefile", b"all:\n".to_vec()).unwrap(), b"all:\n");
        assert_eq!(refused("x.pdf", vec![]), "x.pdf is empty.");
        assert!(refused("x.exe", b"MZ\0".to_vec()).starts_with("x.exe can't be attached: "));
        assert_eq!(
            refused("trace.log", vec![b'a'; MAX_ATTACHMENT_BYTES * 3 / 2]),
            "trace.log is too large (12.0 MiB). A file can have 8.0 MiB."
        );
        // As Windows tools write a log.
        let wide: Vec<u8> = "\u{feff}né"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(prepare("out.log", wide).unwrap(), "né".as_bytes());
    }

    #[test]
    fn only_a_regular_file_is_read() {
        let dir = std::env::temp_dir().join(format!("wks-attach-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.md");
        std::fs::write(&file, "# Notes").unwrap();
        assert_eq!(
            read_file(&file).unwrap(),
            ("notes.md".into(), b"# Notes".to_vec())
        );
        let folder = dir.join("src");
        std::fs::create_dir_all(&folder).unwrap();
        let refused = |path: &Path| read_file(path).unwrap_err().to_string();
        assert_eq!(refused(&folder), "src is a folder. Attach files.");
        assert!(refused(&dir.join("gone")).starts_with("gone could not be read: "));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_provider_says_which_kind_it_does_not_take() {
        let note = |provider: Provider, names: &[&str]| {
            provider_note(&provider, provider.label(), names.iter().copied())
        };
        let all = ["a.png", "b.pdf", "c.log"];
        assert_eq!(note(Provider::Claude, &all), None);
        assert_eq!(note(Provider::Pi, &["c.log"]), None);
        assert!(
            note(Provider::Codex, &all)
                .unwrap()
                .starts_with("Codex takes no PDFs")
        );
        assert!(
            note(Provider::OpenCode, &all)
                .unwrap()
                .contains("no images in")
        );
        assert!(
            note(Provider::Pi, &all)
                .unwrap()
                .contains("no images or PDFs")
        );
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
