//! Boards: the pages agents make for you, and how they look
//! (`docs/architecture/boards.md`). The hub keeps and serves them; this
//! asks it for one's address and tells it the theme to wear.
use serde_json::{Value, json};

use crate::shell::appearance::{Palette, TOKENS, luminance};

/// A page to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    /// One board, by id.
    One(String),
    /// The list of every board.
    All,
    /// A sample of every block, in the current design.
    Design,
}

impl Page {
    pub fn params(&self) -> Value {
        match self {
            Self::One(id) => json!({"id": id}),
            Self::All => json!({"page": "all"}),
            Self::Design => json!({"page": "design"}),
        }
    }
}

/// Where the hub serves the page that was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub url: String,
    /// The hub has a Chromium to show it in the pane.
    pub chromium: bool,
    /// The hub's machine is this one, so its address works here too. Only
    /// asked without a Chromium.
    pub here: bool,
}

/// A file of the user's own that boards follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Own {
    /// A stylesheet laid over the design.
    Css,
    /// What agents should do beyond the bundled guides.
    Rules,
}

/// The design's choices, as the hub keeps them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Design {
    pub font: String,
    pub width: String,
    pub spacing: String,
    /// How long a board nobody uses stays.
    pub keep_for: String,
}

/// The file a [`Change::Edit`] asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnFile {
    pub path: String,
    /// The hub's machine is this one.
    pub here: bool,
}

pub const FONTS: [(&str, &str); 3] = [("sans", "Sans"), ("serif", "Serif"), ("mono", "Mono")];
pub const WIDTHS: [(&str, &str); 3] =
    [("narrow", "Narrow"), ("normal", "Normal"), ("wide", "Wide")];
pub const SPACINGS: [(&str, &str); 2] = [("comfortable", "Comfortable"), ("compact", "Compact")];

pub const KEEPS: [(&str, &str); 4] = [
    ("week", "7 days"),
    ("month", "30 days"),
    ("quarter", "90 days"),
    ("forever", "Forever"),
];

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Nothing: read the design.
    None,
    Font(String),
    Width(String),
    Spacing(String),
    KeepFor(String),
    /// The theme to wear ([`theme`]).
    Theme(Theme),
    /// Make the file if there is none, and say where it is.
    Edit(Own),
}

impl Change {
    pub fn params(&self) -> Value {
        match self {
            Self::None => json!({}),
            Self::Font(font) => json!({"font": font}),
            Self::Width(width) => json!({"width": width}),
            Self::Spacing(spacing) => json!({"spacing": spacing}),
            Self::KeepFor(keep) => json!({"keepFor": keep}),
            Self::Theme(theme) => json!({"theme": theme.0}),
            Self::Edit(Own::Css) => json!({"edit": "css"}),
            Self::Edit(Own::Rules) => json!({"edit": "rules"}),
        }
    }
}

/// A theme as the hub takes it: its colors by name and its corners.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme(pub Value);

pub fn theme(p: &Palette) -> Theme {
    let colors: serde_json::Map<String, Value> = TOKENS
        .iter()
        .filter_map(|token| Some((token.key.to_owned(), p.hex(token.key)?.into())))
        .collect();
    Theme(json!({
        "dark": luminance(p.chat) < 0.4,
        "colors": colors,
        "controlRadius": p.control_radius,
        "panelRadius": p.panel_radius,
    }))
}
