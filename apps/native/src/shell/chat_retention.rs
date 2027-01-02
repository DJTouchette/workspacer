//! How long the hub keeps chats and their tool output, and backups of them
//! (`chats.*`). The hub's own, like the chats: linked machines keep theirs.
use serde_json::{Value, json};

/// Offered for "Keep chats"; 0 is forever.
pub const KEEP_DAYS: [u32; 5] = [0, 30, 90, 180, 365];
/// Offered for "Keep tool output"; 0 is forever.
pub const TOOL_OUTPUT_DAYS: [u32; 4] = [0, 30, 90, 365];
/// What the hub starts with for tool output.
pub const DEFAULT_TOOL_OUTPUT_DAYS: u32 = 90;
pub const MAX_DAYS: u32 = 36_500;

/// What the user wants kept. Always sent whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wish {
    pub keep_days: u32,
    pub tool_output_days: u32,
    /// Where chats are backed up before they are deleted; empty deletes them
    /// without a backup.
    pub backup_folder: String,
}

impl Default for Wish {
    fn default() -> Self {
        Self {
            keep_days: 0,
            tool_output_days: DEFAULT_TOOL_OUTPUT_DAYS,
            backup_folder: String::new(),
        }
    }
}

impl Wish {
    pub fn params(&self) -> Value {
        json!({
            "keepDays": self.keep_days,
            "toolOutputDays": self.tool_output_days,
            "backupFolder": self.backup_folder,
        })
    }

    /// Less is kept than `before` keeps.
    pub fn keeps_less_than(&self, before: &Self) -> bool {
        let shorter = |now: u32, before: u32| now != 0 && (before == 0 || now < before);
        shorter(self.keep_days, before.keep_days)
            || shorter(self.tool_output_days, before.tool_output_days)
            || (self.keep_days != 0
                && self.backup_folder.is_empty()
                && !before.backup_folder.is_empty())
    }

    /// Nothing is ever deleted or removed.
    pub fn keeps_everything(&self) -> bool {
        self.keep_days == 0 && self.tool_output_days == 0
    }
}

/// How many chats would be deleted now, and how many others would lose their
/// tool output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Due {
    pub chats: u64,
    pub tool_outputs: u64,
}

/// `chats.retentionPreview`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Preview {
    pub due: Due,
    pub saved: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineTone {
    #[default]
    Info,
    Loading,
    Success,
    Warning,
    Error,
}

/// `chats.retention`, and what every change answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Retention {
    /// What the hub's config asks for.
    pub wish: Wish,
    /// The config asks for less than the user agreed to: nothing is deleted
    /// until they do.
    pub unconfirmed: bool,
    /// So much became due at once that the hub waits for the user's word.
    pub held: Option<Due>,
    /// Work is under way: worth another look in a moment.
    pub going: bool,
    /// The hub's own words for how it stands.
    pub summary: Vec<(String, LineTone)>,
}

impl Retention {
    /// `wish` needs the user's word before it is asked for.
    pub fn asks_before(&self, wish: &Wish) -> bool {
        wish.keeps_less_than(&self.wish)
            || ((self.unconfirmed || self.held.is_some()) && !wish.keeps_everything())
    }
}

/// What is asked of the hub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Read,
    /// `shown` is what the user was told would go: the hub refuses if more
    /// would.
    Set {
        wish: Wish,
        shown: Due,
    },
    Backup {
        folder: String,
    },
    Import {
        path: String,
    },
}

impl Ask {
    pub fn is_change(&self) -> bool {
        !matches!(self, Self::Read)
    }

    pub fn method(&self) -> &'static str {
        use crate::kernel::methods;
        match self {
            Self::Read => methods::CHATS_RETENTION,
            Self::Set { .. } => methods::CHATS_SET_RETENTION,
            Self::Backup { .. } => methods::CHATS_BACKUP,
            Self::Import { .. } => methods::CHATS_IMPORT_BACKUP,
        }
    }

    pub fn params(&self) -> Value {
        match self {
            Self::Read => json!({}),
            Self::Set { wish, shown } => {
                let mut params = wish.params();
                params["chats"] = json!(shown.chats);
                params["toolOutputs"] = json!(shown.tool_outputs);
                params
            }
            Self::Backup { folder } => json!({"folder": folder}),
            Self::Import { path } => json!({"path": path}),
        }
    }
}

/// The days typed for a period of one's own, or what is wrong with them.
pub fn typed_days(typed: &str) -> Result<u32, String> {
    let days = typed.trim().parse::<u32>().ok();
    days.filter(|days| (1..=MAX_DAYS).contains(days))
        .ok_or_else(|| format!("Enter a whole number of days from 1 to {MAX_DAYS}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wish(keep_days: u32, tool_output_days: u32, folder: &str) -> Wish {
        Wish {
            keep_days,
            tool_output_days,
            backup_folder: folder.into(),
        }
    }

    #[test]
    fn keeping_less_is_told_from_keeping_more() {
        let less = |now: Wish, before: Wish| now.keeps_less_than(&before);
        assert!(less(wish(30, 90, ""), wish(0, 90, "")));
        assert!(less(wish(30, 90, ""), wish(90, 90, "")));
        assert!(less(wish(0, 30, ""), wish(0, 90, "")));
        assert!(less(wish(0, 365, ""), wish(0, 0, "")));
        assert!(less(wish(30, 90, ""), wish(30, 90, "/b")));
        assert!(!less(wish(90, 90, ""), wish(30, 90, "")));
        assert!(!less(wish(0, 0, ""), wish(30, 90, "")));
        assert!(!less(wish(30, 90, "/b"), wish(30, 90, "")));
        assert!(!less(wish(30, 90, "/c"), wish(30, 90, "/b")));
        // No chat is deleted either way.
        assert!(!less(wish(0, 90, ""), wish(0, 90, "/b")));
    }

    #[test]
    fn while_the_hub_waits_for_a_word_everything_is_asked() {
        let mut now = Retention {
            wish: wish(30, 90, ""),
            ..Default::default()
        };
        assert!(!now.asks_before(&wish(90, 90, "")));
        now.unconfirmed = true;
        assert!(now.asks_before(&wish(90, 90, "")));
        assert!(!now.asks_before(&wish(0, 0, "")));
        now.unconfirmed = false;
        now.held = Some(Due::default());
        assert!(now.asks_before(&wish(90, 90, "")));
    }

    #[test]
    fn days_are_whole_and_in_range() {
        assert_eq!(typed_days(" 45 "), Ok(45));
        for wrong in ["", "0", "-1", "1.5", "36501", "x"] {
            assert!(typed_days(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_change_sends_what_was_shown() {
        let ask = Ask::Set {
            wish: wish(30, 90, "/b"),
            shown: Due {
                chats: 12,
                tool_outputs: 3,
            },
        };
        assert_eq!(
            ask.params(),
            json!({"keepDays": 30, "toolOutputDays": 90, "backupFolder": "/b",
                "chats": 12, "toolOutputs": 3})
        );
    }
}
