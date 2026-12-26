//! How boards look: the app's theme, the reader's choices, and the user's
//! own stylesheet, in that order over `assets/boards/base.css`.
//!
//! Pages are put together when they are read, so a change shows in every
//! board there is.
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

pub(super) const BASE: &str = include_str!("../../../assets/boards/base.css");
/// The most of the user's stylesheet, or rules, that is read.
const OWN: u64 = 256 * 1024;

/// The colours of a theme, by the app's names for them, and what they are
/// until the app has said (its Dark theme).
const COLOURS: &[(&str, &str)] = &[
    ("base", "#101113"),
    ("surface", "#17191c"),
    ("chat", "#0d0e10"),
    ("selected", "#23262b"),
    ("border", "#26292e"),
    ("text", "#e6e8ec"),
    ("prose", "#c9ccd2"),
    ("muted", "#92979f"),
    ("disabled", "#595e66"),
    ("accent", "#60a5fa"),
    ("primary", "#3b82f6"),
    ("primary_hover", "#2563eb"),
    ("on_primary", "#ffffff"),
    ("warning", "#e8b86d"),
    ("error", "#f87171"),
    ("success", "#43c59e"),
    ("busy", "#c084fc"),
    ("code_inline", "#1e2024"),
    ("code_block", "#08090b"),
    ("code_header", "#16181b"),
    ("selection", "#3b82f659"),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Theme {
    pub dark: bool,
    /// Colour name to `#rrggbb` or `#rrggbbaa`.
    pub colors: BTreeMap<String, String>,
    /// Corners of controls and of panels, in pixels.
    pub control_radius: f32,
    pub panel_radius: f32,
}
impl Default for Theme {
    fn default() -> Self {
        Self {
            dark: true,
            colors: BTreeMap::new(),
            control_radius: 12.,
            panel_radius: 16.,
        }
    }
}

fn colour(text: &str) -> bool {
    text.strip_prefix('#').is_some_and(|digits| {
        matches!(digits.len(), 6 | 8) && digits.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

impl Theme {
    /// Colours this hub does not know (a newer app's) are left out; what is no
    /// colour is refused, since it would become part of every page.
    fn checked(mut self) -> Result<Self> {
        self.colors
            .retain(|name, _| COLOURS.iter().any(|(known, _)| known == name));
        if let Some((name, value)) = self.colors.iter().find(|(_, value)| !colour(value)) {
            bail!("{value:?} is not a colour for {name}");
        }
        for radius in [self.control_radius, self.panel_radius] {
            if !(0. ..=40.).contains(&radius) {
                bail!("corners are 0 to 40 pixels");
            }
        }
        Ok(self)
    }
}

macro_rules! choice {
    ($name:ident { $($variant:ident),* }) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub(super) enum $name { #[default] $($variant),* }
    };
}
choice!(Font { Sans, Serif, Mono });
choice!(Width {
    Normal,
    Wide,
    Narrow
});
choice!(Spacing {
    Comfortable,
    Compact
});

// How long a board nobody uses stays.
choice!(KeepFor {
    Month,
    Week,
    Quarter,
    Forever
});
impl KeepFor {
    pub(super) fn days(self) -> Option<i64> {
        match self {
            Self::Week => Some(7),
            Self::Month => Some(30),
            Self::Quarter => Some(90),
            Self::Forever => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Design {
    pub theme: Theme,
    pub font: Font,
    pub width: Width,
    pub spacing: Spacing,
    pub keep_for: KeepFor,
}

/// What a call changes; the rest stays.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Change {
    pub theme: Option<Theme>,
    pub font: Option<Font>,
    pub width: Option<Width>,
    pub spacing: Option<Spacing>,
    pub keep_for: Option<KeepFor>,
}

impl Design {
    fn css(&self) -> String {
        let mut out = String::from(":root{");
        let _ = write!(
            out,
            "--scheme:{};",
            if self.theme.dark { "dark" } else { "light" }
        );
        for (name, default) in COLOURS {
            let value = self
                .theme
                .colors
                .get(*name)
                .map_or(*default, String::as_str);
            let _ = write!(out, "--{}:{value};", name.replace('_', "-"));
        }
        let font = match self.font {
            Font::Sans => "sans",
            Font::Serif => "serif",
            Font::Mono => "mono",
        };
        let page = match self.width {
            Width::Narrow => 760,
            Width::Normal => 960,
            Width::Wide => 1360,
        };
        let (gap, pad, cell) = match self.spacing {
            Spacing::Comfortable => (20, 20, 10),
            Spacing::Compact => (14, 14, 6),
        };
        let _ = write!(
            out,
            "--font:var(--font-{font});--page:{page}px;--gap:{gap}px;--pad:{pad}px;--cell:{cell}px;--control:{}px;--radius:{}px}}",
            self.theme.control_radius, self.theme.panel_radius
        );
        out
    }
}

/// The files the user may write in, which start with how to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Own {
    Css,
    Rules,
}
impl Own {
    fn starter(self) -> &'static str {
        match self {
            Self::Css => {
                "/* Your own design for boards. It comes after Workspacer's, so what you write\n   here wins, in every board there is. Reload a page to see a change.\n\n   The colors follow your Workspacer theme: use var(--accent), var(--surface),\n   var(--border), var(--muted) and so on, or set them here:\n\n:root { --accent: #ff7a59; --page: 1100px; }\n.page-head h1 { font-size: 40px; }\n\n   Write yours below this line. */\n"
            }
            Self::Rules => {
                "<!-- Your own rules for the boards agents make. Every agent reads this file\n     before it makes one, and it wins over Workspacer's guidelines. For example:\n\n- Write in Canadian English.\n- In a report, put the risks first.\n- Screenshots: always a phone and a desktop picture of each screen.\n\nWrite yours below this line. -->\n"
            }
        }
    }
}

pub(super) struct Designs {
    folder: PathBuf,
    now: Mutex<Design>,
}

impl Designs {
    pub(super) fn open(folder: PathBuf) -> Self {
        let now = Self::kept(&folder.join("board-design.json"));
        Self {
            folder,
            now: Mutex::new(now),
        }
    }

    /// Each choice by itself, so that one this hub does not know costs no
    /// other. Boards are never deleted on a guess: a file that cannot be read
    /// keeps them.
    fn kept(path: &std::path::Path) -> Design {
        fn choice<T: serde::de::DeserializeOwned>(
            value: &serde_json::Value,
            key: &str,
        ) -> Option<T> {
            serde_json::from_value(value.get(key)?.clone()).ok()
        }
        let read = std::fs::read(path);
        if matches!(&read, Err(error) if error.kind() == std::io::ErrorKind::NotFound) {
            return Design::default();
        }
        let value = read
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .filter(serde_json::Value::is_object)
            .unwrap_or_else(|| {
                eprintln!("{} cannot be read; boards do not expire", path.display());
                serde_json::json!({"keepFor": "forever"})
            });
        let theme = choice::<Theme>(&value, "theme").and_then(|theme| theme.checked().ok());
        Design {
            theme: theme.unwrap_or_default(),
            font: choice(&value, "font").unwrap_or_default(),
            width: choice(&value, "width").unwrap_or_default(),
            spacing: choice(&value, "spacing").unwrap_or_default(),
            keep_for: match value.get("keepFor") {
                None => KeepFor::default(),
                Some(_) => choice(&value, "keepFor").unwrap_or(KeepFor::Forever),
            },
        }
    }

    pub(super) fn now(&self) -> Design {
        self.now
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn change(&self, change: Change) -> Result<Design> {
        let theme = change.theme.map(Theme::checked).transpose()?;
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let next = Design {
            theme: theme.unwrap_or_else(|| now.theme.clone()),
            font: change.font.unwrap_or(now.font),
            width: change.width.unwrap_or(now.width),
            spacing: change.spacing.unwrap_or(now.spacing),
            keep_for: change.keep_for.unwrap_or(now.keep_for),
        };
        if next != *now {
            crate::services::platform::atomic_json(
                &self.folder.join("board-design.json"),
                &serde_json::to_value(&next)?,
                false,
            )?;
            *now = next.clone();
        }
        Ok(next)
    }

    pub(super) fn path(&self, own: Own) -> PathBuf {
        self.folder.join(match own {
            Own::Css => "board-design.css",
            Own::Rules => "board-rules.md",
        })
    }

    /// The file to open for the user, made if there is none yet.
    pub(super) fn edit(&self, own: Own) -> Result<PathBuf> {
        let path = self.path(own);
        if !path.exists() {
            crate::services::platform::atomic_bytes(&path, own.starter().as_bytes(), false)?;
        }
        Ok(path)
    }

    /// What the user wrote in the file: empty while it is the starter.
    fn read(&self, own: Own) -> String {
        use std::io::Read;
        let mut text = Vec::new();
        if let Ok(file) = std::fs::File::open(self.path(own)) {
            let _ = file.take(OWN).read_to_end(&mut text);
        }
        let text = String::from_utf8_lossy(&text).into_owned();
        if text == own.starter() {
            String::new()
        } else {
            text
        }
    }

    pub(super) fn rules(&self) -> String {
        // Without the starter's examples, which are no rules of the user's. Once
        // they write among them, all of it counts.
        let rules = self.read(Own::Rules);
        rules
            .replace(Own::Rules.starter().trim(), "")
            .trim()
            .to_owned()
    }

    /// The three stylesheets of a page, in the order they apply.
    pub(super) fn styles(&self) -> [String; 3] {
        // The user's file must not end the element it is put in.
        let own = self.read(Own::Css).replace("</", "<\\/");
        [BASE.to_owned(), self.now().css(), own]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_change_keeps_the_rest_and_is_kept() {
        let folder = tempfile::tempdir().unwrap();
        let designs = Designs::open(folder.path().into());
        let change = |value| designs.change(serde_json::from_value(value).unwrap());
        change(json!({"font": "serif"})).unwrap();
        change(json!({"theme": {"dark": false, "colors": {"accent": "#1d4ed8", "later": "x"}, "panelRadius": 8}}))
            .unwrap();
        let css = Designs::open(folder.path().into()).now().css();
        for part in [
            "--scheme:light;",
            "--accent:#1d4ed8;",
            "--on-primary:#ffffff;",
            "--font:var(--font-serif);",
            "--radius:8px",
        ] {
            assert!(css.contains(part), "{part} in {css}");
        }
        assert!(!css.contains("later"));
        for bad in [
            json!({"theme": {"colors": {"accent": "red;}</style>"}}}),
            json!({"theme": {"panelRadius": 400}}),
        ] {
            assert!(change(bad).is_err());
        }
        assert!(serde_json::from_value::<Change>(json!({"font": "comic"})).is_err());
    }

    #[test]
    fn a_file_that_cannot_be_read_lets_nothing_expire() {
        let folder = tempfile::tempdir().unwrap();
        let read = |text: &str| {
            std::fs::write(folder.path().join("board-design.json"), text).unwrap();
            Designs::open(folder.path().into()).now()
        };
        for (text, keep) in [
            ("{", KeepFor::Forever),
            ("null", KeepFor::Forever),
            (r#"{"keepFor":"decade"}"#, KeepFor::Forever),
            (r#"{"keepFor":"week","font":"comic"}"#, KeepFor::Week),
            (r#"{"font":"serif"}"#, KeepFor::Month),
        ] {
            assert_eq!(read(text).keep_for, keep, "{text}");
        }
        assert_eq!(read(r#"{"font":"serif","width":"vast"}"#).font, Font::Serif);
    }

    #[test]
    fn the_users_files_count_once_they_write_in_them() {
        let folder = tempfile::tempdir().unwrap();
        let designs = Designs::open(folder.path().into());
        assert_eq!(designs.rules(), "");
        let rules = designs.edit(Own::Rules).unwrap();
        assert_eq!(designs.rules(), "", "the starter is no rule");
        let mut text = std::fs::read_to_string(&rules).unwrap();
        text.push_str("- Be brief.\n");
        std::fs::write(&rules, text).unwrap();
        assert_eq!(designs.edit(Own::Rules).unwrap(), rules);
        assert_eq!(designs.rules(), "- Be brief.");
        // Written among the examples, it is not lost.
        let text = std::fs::read_to_string(&rules).unwrap();
        std::fs::write(&rules, text.replace("Canadian English", "French")).unwrap();
        assert!(designs.rules().contains("Write in French."));
        std::fs::write(designs.edit(Own::Css).unwrap(), "a{}</style><script>").unwrap();
        assert_eq!(designs.styles()[2], "a{}<\\/style><script>");
    }

    /// Every colour the stylesheet uses is one that is set.
    #[test]
    fn the_stylesheet_uses_only_values_that_are_set() {
        let set = format!("{BASE}{}", Design::default().css());
        let used = regex::Regex::new(r"var\((--[\w-]+)").unwrap();
        for found in used.captures_iter(&set) {
            let name = &found[1];
            // `--v` is what a bar's own style gives.
            assert!(name == "--v" || set.contains(&format!("{name}:")), "{name}");
        }
    }
}
