//! The files that changed in one member's conversation, as a summary lists
//! them: what `sessions.changedFiles` answered, rendered for the model and for
//! the mechanical digest.
use super::{
    defang,
    reading::{cap_path, relative},
};
use serde_json::{Value, json};

/// The paths are plain; what is known of them beside that has its own field.
/// Both lists together hold at most [`super::reading::SUMMARY_FILES`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Touched {
    /// Changed by the member's own edit tools.
    pub edited: Vec<String>,
    /// Different after one of its turns, with no tool call that names them: a
    /// command of its changed them, or somebody else did meanwhile.
    pub in_turns: Vec<String>,
    /// Others worked in the folder when one of `in_turns` changed.
    pub shared: bool,
    /// Those of both lists that were deleted.
    pub deleted: Vec<String>,
    /// Further files, not listed.
    pub more: usize,
    /// The files could not be read: there may be some.
    pub not_read: bool,
    /// The engine could not check what its commands changed.
    pub commands_unknown: bool,
}

impl Touched {
    /// From a `sessions.changedFiles` reply; `None`: the call failed.
    pub fn of(reply: Option<&Value>) -> Self {
        let Some(reply) = reply else {
            return Self {
                not_read: true,
                ..Self::default()
            };
        };
        let mut out = Self {
            more: reply["more"].as_u64().unwrap_or(0) as usize,
            // `null`: the engine cannot tell, as of an old chat.
            commands_unknown: reply["commands"]["checked"] == false,
            ..Self::default()
        };
        for file in reply["files"].as_array().into_iter().flatten() {
            let Some(path) = file["path"].as_str().filter(|path| !path.is_empty()) else {
                continue;
            };
            let path = cap_path(path);
            if file["change"] == "deleted" {
                out.deleted.push(path.clone());
            }
            if file["via"] == "folder" {
                out.shared |= file["shared"] == true;
                out.in_turns.push(path);
            } else {
                out.edited.push(path);
            }
        }
        out
    }

    /// No file changed, as far as is known.
    pub fn is_empty(&self) -> bool {
        self.edited.is_empty() && self.in_turns.is_empty() && !self.not_read
    }

    /// The same with every path changed by `change`.
    pub fn map(mut self, change: impl Fn(&str) -> String) -> Self {
        for list in [&mut self.edited, &mut self.in_turns, &mut self.deleted] {
            for path in list {
                *path = change(path);
            }
        }
        self
    }

    /// The same with the paths inside `project` relative to it.
    pub fn relative(self, project: Option<&str>) -> Self {
        self.map(|path| relative(path, project))
    }

    /// The lines of a summary's input.
    pub fn render(&self) -> String {
        let list = |paths: &[String]| {
            let marked = paths.iter().map(|path| {
                let gone = self.deleted.contains(path);
                format!("{path}{}", if gone { " (deleted)" } else { "" })
            });
            defang(&marked.collect::<Vec<_>>().join(", "))
        };
        let mut out = String::new();
        if !self.edited.is_empty() {
            out.push_str(&format!("Files edited: <<<{}>>>\n", list(&self.edited)));
        }
        if !self.in_turns.is_empty() {
            let others = if self.shared {
                ", perhaps by another agent"
            } else {
                ""
            };
            out.push_str(&format!(
                "Changed during its turns, not by its own edit tools{others}: <<<{}>>>\n",
                list(&self.in_turns)
            ));
        }
        if self.more > 0 {
            out.push_str(&format!("(And {} more files.)\n", self.more));
        }
        if self.not_read {
            out.push_str("(The files it changed could not be read.)\n");
        }
        if self.commands_unknown {
            out.push_str("(What its commands changed is not known.)\n");
        }
        out
    }

    /// Put into `member`, one of the mechanical digest. What does not apply is
    /// left out; `files` only when they could not be read.
    pub fn put_into(&self, member: &mut Value) {
        if self.not_read {
            member["filesNotRead"] = json!(true);
        } else {
            member["files"] = json!(self.edited);
        }
        if !self.in_turns.is_empty() {
            member["filesChangedDuringTurns"] = json!(self.in_turns);
        }
        if self.shared {
            member["perhapsByAnotherAgent"] = json!(true);
        }
        if !self.deleted.is_empty() {
            member["filesDeleted"] = json!(self.deleted);
        }
        if self.more > 0 {
            member["filesMore"] = json!(self.more);
        }
        if self.commands_unknown {
            member["commandChangesUnknown"] = json!(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::reading::SUMMARY_PATH, *};

    #[test]
    fn paths_stay_plain_and_what_is_known_of_them_is_beside_them() {
        let long = format!("/w/{}/main.rs", "deep/".repeat(60));
        let reply = json!({"files": [
            {"path": "/w/app/src/a.rs", "change": "modified", "via": "tool"},
            {"path": "/w/app/b.rs", "change": "added", "via": "folder"},
            {"path": "/w/app/c.rs", "change": "deleted", "via": "folder", "shared": true},
            {"path": long, "change": "modified", "via": "tool"},
        ], "more": 7, "commands": {"checked": true}});
        let touched = Touched::of(Some(&reply)).relative(Some("/w/app/"));
        assert_eq!(touched.edited[0], "src/a.rs");
        // A long path keeps its end.
        assert_eq!(touched.edited[1].chars().count(), SUMMARY_PATH);
        assert!(touched.edited[1].starts_with('…') && touched.edited[1].ends_with("/main.rs"));
        let text = touched.render();
        assert!(text.starts_with("Files edited: <<<src/a.rs, …"), "{text}");
        assert!(
            text.ends_with("\nChanged during its turns, not by its own edit tools, perhaps by another agent: <<<b.rs, c.rs (deleted)>>>\n(And 7 more files.)\n"),
            "{text}"
        );
        let mut member = json!({});
        touched.put_into(&mut member);
        assert_eq!(
            member,
            json!({
                "files": touched.edited,
                "filesChangedDuringTurns": ["b.rs", "c.rs"],
                "perhapsByAnotherAgent": true,
                "filesDeleted": ["c.rs"],
                "filesMore": 7,
            })
        );
    }

    #[test]
    fn what_is_not_known_is_said() {
        let said = |reply: Option<Value>| {
            let touched = Touched::of(reply.as_ref());
            let mut member = json!({});
            touched.put_into(&mut member);
            (touched.render(), member)
        };
        assert_eq!(
            said(None),
            (
                "(The files it changed could not be read.)\n".into(),
                json!({"filesNotRead": true})
            )
        );
        let checked = |checked: Value| json!({"files": [], "commands": {"checked": checked}});
        assert_eq!(
            said(Some(checked(json!(false)))),
            (
                "(What its commands changed is not known.)\n".into(),
                json!({"files": [], "commandChangesUnknown": true})
            )
        );
        for quiet in [json!(true), Value::Null] {
            let nothing = (String::new(), json!({"files": []}));
            assert_eq!(said(Some(checked(quiet))), nothing);
        }
    }
}
