//! Files on a session's machine as the file viewer reads and writes them:
//! a previewed file, a guarded save's outcome and a document's pictures.
//! Parsed in `wire::dto::workspace`.
use std::{collections::BTreeMap, sync::Arc};

/// A chat-linked file read for the viewer (`fs.read` text, or an image the
/// controller already re-encoded as a bounded PNG).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FilePreview {
    /// A text file's contents.
    pub contents: Option<String>,
    /// The file's size on disk, when the hub said.
    pub size: Option<u64>,
    /// An image file, decoded.
    pub image: Option<Picture>,
}

/// A PNG and the size of the image it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub png: Arc<Vec<u8>>,
    pub width: u64,
    pub height: u64,
}

/// What a guarded save (`fs.compareWrite`) did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    /// Written; the contents now on disk.
    Saved(String),
    /// The file changed since the editor loaded it; what it holds now.
    Changed(String),
    /// Nothing was written and the file could not be read back.
    Unreadable(String),
}

/// A previewed document's pictures, by path; `None` where one could not be
/// read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pictures(pub BTreeMap<String, Option<Picture>>);
