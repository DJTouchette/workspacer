//! The user's own skills as native Settings lists them (`lookout.skills`).
//!
//! The hub keeps them (`~/.workspacer/skills`) and hands them to every new
//! session; the assistant writes them, and this client only lists and
//! deletes them (`lookout.skillRemove`).
use serde_json::Value;

/// One of the user's skills.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// `assistant` or `user`; empty when the hub recorded no provenance.
    pub by: String,
    /// The user's request it was written from, if recorded.
    pub request: String,
}

impl Skill {
    /// Who wrote it, for a caption: `assistant` → the assistant's name.
    pub fn author(&self, assistant: &str) -> Option<String> {
        match self.by.as_str() {
            "assistant" => Some(format!("Written by {assistant}")),
            "user" => Some("Written by you".into()),
            _ => None,
        }
    }
}

/// A `lookout.skills` reply's skills, by name; rows without a name are
/// dropped.
pub fn parse_list(reply: &Value) -> Vec<Skill> {
    let text = |row: &Value, key: &str| row[key].as_str().unwrap_or("").trim().to_owned();
    let mut skills: Vec<Skill> = reply["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| Skill {
            name: text(row, "name"),
            description: text(row, "description"),
            by: text(row, "by"),
            request: text(row, "request"),
        })
        .filter(|skill| !skill.name.is_empty())
        .collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_reply_lists_named_skills_by_name_with_their_author() {
        let skills = parse_list(&json!({"skills":[
            {"name":"weekly","description":"Weekly summary","by":"user"},
            {"name":"","description":"nameless"},
            {"name":"release-notes","description":"Draft release notes","by":"assistant",
             "request":"make that a skill"}
        ],"skipped":[{"name":"bad","reason":"no frontmatter"}]}));
        assert_eq!(
            skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["release-notes", "weekly"]
        );
        assert_eq!(skills[0].author("Iris").as_deref(), Some("Written by Iris"));
        assert_eq!(skills[1].author("Iris").as_deref(), Some("Written by you"));
        assert!(parse_list(&json!({})).is_empty());
    }
}
