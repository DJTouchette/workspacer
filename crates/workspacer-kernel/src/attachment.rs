//! Files a user attaches to a message: which kinds the Hub stores, and the
//! names it stores them under. The app checks a file before it uploads it,
//! and the Hub checks it again.

/// How long the Hub keeps an uploaded file.
pub const KEPT_FOR_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Most of a text file's own name kept in [`text_file_name`], in bytes.
const NAME_BYTES: usize = 100;

/// What an attached file is to the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentKind {
    /// PNG, JPG, GIF or WebP.
    Image,
    /// A PDF.
    Pdf,
    /// Anything else; the Hub takes it when it [`is_text`].
    File,
}

impl AttachmentKind {
    /// The kind of the file called `name`, by its extension.
    pub fn of(name: &str) -> Self {
        match extension(name).as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" => Self::Image,
            "pdf" => Self::Pdf,
            _ => Self::File,
        }
    }

    /// The word before the path in a message's marker, `[Image: <path>]`.
    pub fn marker(self) -> &'static str {
        match self {
            Self::Image => "Image",
            Self::Pdf => "PDF",
            Self::File => "File",
        }
    }
}

/// The extension of the last part of `name`, in lowercase, or "".
pub fn extension(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let extension = last.rsplit_once('.').map_or("", |(_, extension)| extension);
    extension.to_ascii_lowercase()
}

/// Whether `bytes` read as text, in whatever encoding keeps ASCII as it is:
/// no NUL, and next to no control characters a text file does not have.
pub fn is_text(bytes: &[u8]) -> bool {
    // Backspace, tab, line feed, form feed, carriage return and the escape
    // that starts a terminal color are fine.
    let odd = |byte: &&u8| matches!(byte, 1..=7 | 11 | 14..=26 | 28..=31 | 127);
    !bytes.is_empty() && !bytes.contains(&0) && bytes.iter().filter(odd).count() * 50 <= bytes.len()
}

/// The name the Hub stores a text file under: `f-<millis>-<8 hex>-<name>`,
/// with only letters, digits, `.`, `-` and `_` left of its own name.
pub fn text_file_name(millis: i64, random: &str, name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let safe: String = last
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    // A long name keeps its extension.
    let dot = safe.rfind('.').filter(|dot| safe.len() - dot <= 12);
    let (stem, extension) = safe.split_at(dot.unwrap_or(safe.len()));
    let mut end = stem.len().min(NAME_BYTES - extension.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let name = format!("{}{extension}", &stem[..end]);
    let name = name.trim_end_matches('.');
    format!(
        "f-{millis}-{random}-{}",
        if name.is_empty() { "file" } else { name }
    )
}

/// A stored file's own name again, from the last part of its path. Images and
/// PDFs keep none, and read as stored.
pub fn shown_name(stored: &str) -> &str {
    let mut parts = stored.splitn(4, '-');
    match (parts.next(), stored_at(stored), parts.nth(2)) {
        (Some("f"), Some(_), Some(name)) if !name.is_empty() => name,
        _ => stored,
    }
}

/// When the Hub stored the file called `stored`, from its name; `None` for a
/// name the Hub did not make.
pub fn stored_at(stored: &str) -> Option<i64> {
    let mut parts = stored.splitn(3, '-');
    if !matches!(parts.next(), Some("m" | "f")) {
        return None;
    }
    let millis = parts.next()?.parse().ok()?;
    let random = parts.next()?.as_bytes().get(..8)?;
    random.iter().all(u8::is_ascii_hexdigit).then_some(millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_known_by_its_extension() {
        assert_eq!(AttachmentKind::of("Shot.PNG"), AttachmentKind::Image);
        assert_eq!(AttachmentKind::of("a.b/plan.pdf"), AttachmentKind::Pdf);
        for name in ["trace.log", "Makefile", "photo.png/", ".png/notes", ""] {
            assert_eq!(AttachmentKind::of(name), AttachmentKind::File, "{name}");
        }
    }

    #[test]
    fn text_is_told_from_its_bytes() {
        let red = "\u{1b}[31mfailed\u{1b}[0m\r\n\tat main";
        assert!(is_text(red.as_bytes()) && is_text("naïve 日本".as_bytes()));
        // Latin-1, and Cyrillic in Windows-1251.
        assert!(is_text(b"caf\xe9 au lait, d\xe9j\xe0 vu, voil\xe0 tout"));
        assert!(is_text(b"\xcf\xf0\xe8\xe2\xe5\xf2"));
        assert!(!is_text(b"") && !is_text(b"text\0with a NUL"));
        assert!(!is_text(&[0x89, b'P', 0x9c, 0xff, 0xfe, 3, 4, 0xd8]));
    }

    #[test]
    fn a_stored_text_file_keeps_a_safe_name() {
        let name = text_file_name(1_700_000_000_000, "0123abcd", "../My trace] [1].log");
        assert_eq!(name, "f-1700000000000-0123abcd-My_trace___1_.log");
        assert_eq!(shown_name(&name), "My_trace___1_.log");
        assert_eq!(stored_at(&name), Some(1_700_000_000_000));
        assert_eq!(shown_name(&text_file_name(1, "0123abcd", "a/")), "file");
        let long = text_file_name(1, "0123abcd", &format!("{}.log", "é".repeat(200)));
        assert!(long.len() <= 100 + 13 && long.ends_with("é.log"), "{long}");
    }

    #[test]
    fn only_a_name_the_hub_made_is_read() {
        assert_eq!(stored_at("m-12-0123abcd.png"), Some(12));
        assert_eq!(shown_name("m-12-0123abcd.png"), "m-12-0123abcd.png");
        for name in ["f-notes-of-today.md", "f-12-xyz.md", "m-1", "plan.pdf"] {
            assert_eq!((stored_at(name), shown_name(name)), (None, name));
        }
    }
}
