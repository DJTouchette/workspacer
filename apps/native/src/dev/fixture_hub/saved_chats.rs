//! How long the fixture hub keeps chats, and their backups (`chats.*`): 340
//! chats of the last year, the periods in memory only.
use crate::kernel::methods;
use serde_json::{Value, json};

const SAVED: u64 = 340;

pub struct SavedChats {
    keep: u64,
    tool_output: u64,
    folder: String,
    /// The last backup or import, told after it was seen at work once.
    done: Option<String>,
    working: Option<&'static str>,
}

impl Default for SavedChats {
    fn default() -> Self {
        Self {
            keep: 0,
            tool_output: 90,
            folder: String::new(),
            done: None,
            working: None,
        }
    }
}

/// Of the chats, how many were not used for `days`.
fn older_than(days: u64) -> u64 {
    match days {
        0 | 365.. => 0,
        180.. => 12,
        90.. => 47,
        30.. => 132,
        _ => 240,
    }
}

impl SavedChats {
    pub fn call(&mut self, method: &str, params: &Value) -> Option<Result<Value, String>> {
        Some(match method {
            methods::CHATS_RETENTION => {
                let now = self.reply();
                self.working = None;
                Ok(now)
            }
            methods::CHATS_RETENTION_PREVIEW => {
                let (chats, tool_outputs) = self.due(params);
                Ok(json!({"chats": chats, "toolOutputs": tool_outputs, "saved": SAVED}))
            }
            methods::CHATS_SET_RETENTION => self.set(params),
            methods::CHATS_BACKUP => {
                let folder = params["folder"].as_str().unwrap_or("");
                self.start("Backing up the chats: 120 of 340.", folder, || {
                    format!("Backed up 340 chats (212 MB) to {folder}.")
                })
            }
            methods::CHATS_IMPORT_BACKUP => {
                let path = params["path"].as_str().unwrap_or("");
                self.start("Importing chats: 9 of 52.", path, || {
                    format!("Imported 52 chats from {path}; 288 were already here.")
                })
            }
            _ => return None,
        })
    }

    fn due(&self, wish: &Value) -> (u64, u64) {
        let days = |key: &str| wish[key].as_u64().unwrap_or(0);
        let chats = older_than(days("keepDays"));
        // What is older than the period in force lost its output already.
        let trimmed = older_than(self.tool_output);
        let gone = chats.max(trimmed);
        let tool_outputs = older_than(days("toolOutputDays")).saturating_sub(gone);
        (chats, tool_outputs)
    }

    fn set(&mut self, wish: &Value) -> Result<Value, String> {
        let (chats, tool_outputs) = self.due(wish);
        let shown = |key: &str| wish[key].as_u64().unwrap_or(0);
        if chats > shown("chats") || tool_outputs > shown("toolOutputs") {
            return Err("More chats would go now than you were shown. Look again.".into());
        }
        let folder = wish["backupFolder"].as_str().unwrap_or("");
        if !folder.is_empty() && !folder.starts_with('/') {
            return Err("The backup folder must be a full path.".into());
        }
        self.keep = wish["keepDays"].as_u64().unwrap_or(0);
        self.tool_output = wish["toolOutputDays"].as_u64().unwrap_or(0);
        self.folder = folder.to_owned();
        Ok(self.reply())
    }

    fn start(
        &mut self,
        working: &'static str,
        path: &str,
        done: impl Fn() -> String,
    ) -> Result<Value, String> {
        if !path.starts_with('/') {
            return Err("Give the full path.".into());
        }
        self.working = Some(working);
        self.done = Some(done());
        Ok(self.reply())
    }

    fn reply(&self) -> Value {
        let mut summary =
            vec![json!({"tone": "info", "text": format!("{SAVED} chats are saved.")})];
        if let Some(text) = self.working {
            summary.push(json!({"tone": "loading", "text": text}));
        } else if let Some(text) = &self.done {
            summary.push(json!({"tone": "success", "text": text}));
        }
        json!({"keepDays": self.keep, "toolOutputDays": self.tool_output,
            "backupFolder": self.folder, "unconfirmed": false, "held": null,
            "going": self.working.is_some(), "summary": summary})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requests::Reply;
    use crate::shell::chat_retention::{Ask, Due, Preview, Retention, Wish};

    #[test]
    fn a_shorter_period_goes_through_with_its_counts() {
        let mut chats = SavedChats::default();
        let wish = Wish {
            keep_days: 180,
            ..Default::default()
        };
        let set = |shown| Ask::Set {
            wish: wish.clone(),
            shown,
        };
        let refused = set(Due::default());
        assert!(
            chats
                .call(refused.method(), &refused.params())
                .unwrap()
                .is_err()
        );
        let preview = chats
            .call(methods::CHATS_RETENTION_PREVIEW, &wish.params())
            .unwrap()
            .unwrap();
        let found = Preview::parse(&preview).unwrap();
        assert_eq!((found.due.chats, found.saved), (12, SAVED));
        let agreed = set(found.due);
        let now = chats
            .call(agreed.method(), &agreed.params())
            .unwrap()
            .unwrap();
        assert_eq!(Retention::parse(&now).unwrap().wish, wish);
    }
}
