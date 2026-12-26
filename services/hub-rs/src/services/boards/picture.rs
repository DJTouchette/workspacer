//! What kind of picture some bytes are, and its size: read from the bytes, so
//! that a file is never served as something its name only claims.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Picture {
    /// The file extension, which is also how [`mime`] knows it.
    pub kind: &'static str,
    /// Pixels; 0 when it does not say (an SVG).
    pub width: u32,
    pub height: u32,
}

pub(super) fn mime(name: &str) -> Option<&'static str> {
    Some(match name.rsplit_once('.')?.1 {
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => return None,
    })
}

fn be16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?).into())
}
fn le16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?).into())
}
fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    Some(le16(bytes, at)? | u32::from(*bytes.get(at + 2)?) << 16)
}

pub(super) fn read(bytes: &[u8]) -> Option<Picture> {
    let (kind, (width, height)) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let side = |at: usize| Some(be16(bytes, at)? << 16 | be16(bytes, at + 2)?);
        ("png", (side(16)?, side(20)?))
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        ("jpg", jpeg(bytes)?)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        ("gif", (le16(bytes, 6)?, le16(bytes, 8)?))
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12)? == b"WEBP" {
        ("webp", webp(bytes)?)
    } else if svg(bytes) {
        ("svg", (0, 0))
    } else {
        return None;
    };
    Some(Picture {
        kind,
        width,
        height,
    })
}

/// The first frame header (`SOF`) of a JPEG has the size.
fn jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        while *bytes.get(at)? == 0xff {
            at += 1;
        }
        let marker = bytes[at];
        if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            return Some((be16(bytes, at + 6)?, be16(bytes, at + 4)?));
        }
        at += 1 + be16(bytes, at + 1)? as usize;
        if *bytes.get(at)? != 0xff {
            return None;
        }
    }
}

fn webp(bytes: &[u8]) -> Option<(u32, u32)> {
    Some(match bytes.get(12..16)? {
        b"VP8X" => (le24(bytes, 24)? + 1, le24(bytes, 27)? + 1),
        b"VP8 " => (le16(bytes, 26)? & 0x3fff, le16(bytes, 28)? & 0x3fff),
        b"VP8L" => {
            let bits = le16(bytes, 21)? | le16(bytes, 23)? << 16;
            ((bits & 0x3fff) + 1, (bits >> 14 & 0x3fff) + 1)
        }
        _ => return None,
    })
}

fn svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let text = text.trim_start_matches('\u{feff}').trim_start();
    (text.starts_with("<svg") || text.starts_with("<?xml") || text.starts_with("<!--"))
        && text.contains("<svg")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_known_by_its_bytes() {
        let size = |bytes: &[u8]| read(bytes).map(|p| (p.kind, p.width, p.height));
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x05\0\0\0\x03\x20\x08";
        assert_eq!(size(png), Some(("png", 1280, 800)));
        let jpg = b"\xff\xd8\xff\xe0\0\x04ab\xff\xc0\0\x11\x08\x03\x20\x05\0\x03";
        assert_eq!(size(jpg), Some(("jpg", 1280, 800)));
        assert_eq!(size(b"GIF89a\x0a\0\x14\0"), Some(("gif", 10, 20)));
        let webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\xff\x04\0\x1f\x03\0";
        assert_eq!(size(webp), Some(("webp", 1280, 800)));
        assert_eq!(size(b"<svg xmlns='x'/>"), Some(("svg", 0, 0)));
        for other in [
            &b"#!/bin/sh"[..],
            b"",
            b"\x89PNG\r\n\x1a\n",
            b"\xff\xd8\xff",
            b"\xff\xd8\xff\xff",
        ] {
            assert_eq!(size(other), None);
        }
    }
}
