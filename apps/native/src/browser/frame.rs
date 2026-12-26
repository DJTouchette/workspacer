//! One picture of a page: the JPEG the hub sends, turned into the pixels the
//! window draws. Decoding takes milliseconds, so it never runs on the UI
//! thread (see `super::feed`).
use anyhow::{Result, bail};
use base64::Engine as _;
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

/// The largest side of a frame: a 4K page at twice its size.
const MAX_SIDE: usize = 8192;

/// A frame as it arrived. The base64 is moved in, not copied or read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawFrame {
    pub seq: u64,
    pub tab: String,
    /// The page's size in CSS pixels, not the picture's.
    pub width: f32,
    pub height: f32,
    pub data: String,
}

/// A decoded frame, in the byte order GPUI uploads (BGRA).
#[derive(Clone, Default, PartialEq)]
pub struct Picture {
    pub seq: u64,
    pub tab: String,
    /// The page's size in CSS pixels: what pointer positions map to.
    pub css: (f32, f32),
    /// The picture's own size.
    pub size: (u32, u32),
    pub bgra: Vec<u8>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({} {:?} of {:?})", self.seq, self.size, self.css)
    }
}

impl RawFrame {
    pub fn decode(&self) -> Result<Picture> {
        let jpeg = base64::engine::general_purpose::STANDARD.decode(&self.data)?;
        let (width, height, bgra) = decode_jpeg(&jpeg)?;
        let css = if self.width > 0. && self.height > 0. {
            (self.width, self.height)
        } else {
            (width as f32, height as f32)
        };
        Ok(Picture {
            seq: self.seq,
            tab: self.tab.clone(),
            css,
            size: (width, height),
            bgra,
        })
    }
}

/// A JPEG's size and pixels. The decoder writes BGRA itself, which saves
/// going over every pixel again to swap red and blue.
pub fn decode_jpeg(jpeg: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let options = DecoderOptions::default()
        .set_max_width(MAX_SIDE)
        .set_max_height(MAX_SIDE)
        .jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    let pixels = decoder
        .decode()
        .map_err(|error| anyhow::anyhow!("The page's picture could not be read: {error}"))?;
    let Some(info) = decoder.info() else {
        bail!("The page's picture has no size");
    };
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    // Only what the page is made of comes out as four channels.
    if pixels.len() != width as usize * height as usize * 4 {
        bail!("The page's picture is not in color");
    }
    Ok((width, height, pixels))
}
