//! Images the hub sends (`fs.readImage` data URLs, `ui.asset` base64),
//! decoded under bounded limits and re-encoded as PNGs sized for where they
//! show, so the UI thread only ever uploads a bounded image.
use anyhow::{Result, ensure};
use base64::Engine;
use serde_json::{Value, json};

/// A viewer-sized image, decoded under the same limits as thumbnails and
/// re-encoded so the UI thread only ever uploads a bounded PNG.
pub(crate) fn full_image(value: Value) -> Result<Value> {
    let size = value["size"].as_u64();
    let image = decode_preview(&value)?;
    let (width, height) = (image.width(), image.height());
    let side = crate::conversation::links::MAX_IMAGE_SIDE;
    let image = if width > side || height > side {
        image.resize(side, side, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png)?;
    Ok(json!({
        "width": width,
        "height": height,
        "size": size,
        "png": base64::engine::general_purpose::STANDARD.encode(bytes.into_inner()),
    }))
}

pub(crate) fn decode_preview(value: &Value) -> Result<image::DynamicImage> {
    let url = value["dataUrl"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("No image preview available"))?;
    ensure!(url.len() <= 12 * 1024 * 1024, "Image preview exceeds 8 MiB");
    let encoded = url
        .split_once(";base64,")
        .ok_or_else(|| anyhow::anyhow!("Invalid preview encoding"))?
        .1;
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

/// A project icon from `ui.asset` (`dataBase64` + `mime`) as a 64 px PNG.
/// SVG is refused: native draws only bounded raster decodes.
pub(crate) fn project_icon(value: &Value) -> Result<Value> {
    let mime = value["mime"].as_str().unwrap_or("");
    ensure!(
        mime != "image/svg+xml",
        "SVG project icons show on the desktop app only"
    );
    let data = value["dataBase64"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("The hub returned no icon data"))?;
    ensure!(data.len() <= 3 * 1024 * 1024, "Icon exceeds 2 MiB");
    let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode()?.thumbnail(64, 64);
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(json!({"png":base64::engine::general_purpose::STANDARD.encode(png.into_inner())}))
}

/// A document's picture as a PNG at most [`crate::conversation::document::MAX_IMAGE_WIDTH`]
/// wide (and four times that tall), never enlarged.
pub(crate) fn document_picture(value: Value) -> Result<Value> {
    let image = decode_preview(&value)?;
    let (wide, tall) = (
        crate::conversation::document::MAX_IMAGE_WIDTH,
        crate::conversation::document::MAX_IMAGE_WIDTH * 4,
    );
    let image = if image.width() > wide || image.height() > tall {
        image.thumbnail(wide, tall)
    } else {
        image
    };
    let (width, height) = (image.width(), image.height());
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(
        json!({"width":width,"height":height,"png":base64::engine::general_purpose::STANDARD.encode(png.into_inner())}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::attachments::encode_png;

    #[test]
    fn viewer_images_keep_source_size_but_upload_a_bounded_png() {
        let encode = |w, h| {
            let (_, bytes) = encode_png(image::DynamicImage::new_rgb8(w, h)).unwrap();
            json!({"size":bytes.len(),"dataUrl":format!("data:image/png;base64,{}",base64::engine::general_purpose::STANDARD.encode(bytes))})
        };
        let decoded = |value: &Value| {
            let png = base64::engine::general_purpose::STANDARD
                .decode(value["png"].as_str().unwrap())
                .unwrap();
            image::load_from_memory(&png).unwrap()
        };
        let small = full_image(encode(300, 200)).unwrap();
        assert_eq!(
            (small["width"].as_u64(), small["height"].as_u64()),
            (Some(300), Some(200))
        );
        assert_eq!(decoded(&small).width(), 300);
        let large = full_image(encode(5120, 1280)).unwrap();
        assert_eq!(large["width"], 5120);
        let shown = decoded(&large);
        assert_eq!((shown.width(), shown.height()), (2560, 640));
        assert!(full_image(json!({"dataUrl":"data:image/png;base64,bm90IGFuIGltYWdl"})).is_err());
        assert!(full_image(json!({})).is_err());
    }
}
