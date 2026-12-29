//! What a pull request changes, as `pr.diff` answers.
use serde_json::Value;
use std::collections::HashSet;

/// The most of its files kept from one answer.
const MAX_FILES: usize = 3000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrDiff {
    /// The full id of the commit the files are of.
    pub head: String,
    pub files: Vec<PrFile>,
    /// It changes more files than are here.
    pub truncated: bool,
    /// The hub can post comments on its lines.
    pub line_comments: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrFile {
    pub path: String,
    pub old_path: Option<String>,
    /// `A`, `M`, `D`, `R` or `C`.
    pub letter: &'static str,
    /// `None` when the provider did not say.
    pub added: Option<u64>,
    pub deleted: Option<u64>,
    /// Its hunks; without them, why.
    pub patch: Result<String, Missing>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Missing {
    Large,
    NoText,
    #[default]
    Unread,
}

impl Missing {
    pub fn note(self) -> &'static str {
        match self {
            Self::Large => "This diff is too large to show here. Open it in the browser.",
            Self::NoText => {
                "No text changed. The file is binary or empty, or only its name or mode changed."
            }
            Self::Unread => "This diff could not be read here. Open it in the browser.",
        }
    }
}

impl PrDiff {
    /// No answer without a list of files.
    pub fn parse(value: &Value) -> Option<Self> {
        let rows = value["files"].as_array()?;
        Some(Self {
            head: value["head"].as_str().unwrap_or_default().to_owned(),
            files: rows.iter().take(MAX_FILES).filter_map(file).collect(),
            truncated: value["truncated"] == true || rows.len() > MAX_FILES,
            line_comments: value["lineComments"] == true,
        })
    }

    /// Paths with more than one entry: a file that became a link.
    pub fn listed_twice(&self) -> HashSet<&str> {
        let mut seen = HashSet::new();
        self.files
            .iter()
            .map(|file| file.path.as_str())
            .filter(|path| !seen.insert(*path))
            .collect()
    }

    /// Lines added and deleted, as far as they are known.
    pub fn lines(&self) -> (u64, u64) {
        let sum = |of: fn(&PrFile) -> Option<u64>| self.files.iter().filter_map(of).sum();
        (sum(|file| file.added), sum(|file| file.deleted))
    }
}

fn file(value: &Value) -> Option<PrFile> {
    let text = |key: &str| value[key].as_str().filter(|t| !t.is_empty());
    Some(PrFile {
        path: text("path")?.to_owned(),
        old_path: text("oldPath").map(str::to_owned),
        letter: match text("status") {
            Some("A") => "A",
            Some("D") => "D",
            Some("R") => "R",
            Some("C") => "C",
            _ => "M",
        },
        added: value["added"].as_u64(),
        deleted: value["deleted"].as_u64(),
        patch: match text("patch") {
            Some(patch) => Ok(patch.to_owned()),
            None => Err(match text("missing") {
                Some("large") => Missing::Large,
                Some("noText") => Missing::NoText,
                _ => Missing::Unread,
            }),
        },
    })
}

impl PrFile {
    /// Which row it is. A file that became a link is listed twice, deleted
    /// and added, under one path.
    pub fn key(&self) -> String {
        format!("{} {}", self.letter, self.path)
    }

    /// Its patch as git writes it, with the names the hunks belong to.
    pub fn as_git(&self) -> Option<String> {
        let patch = self.patch.as_ref().ok()?;
        let name = |name: &str| name.replace(|c: char| c.is_control(), "?");
        let new = name(&self.path);
        let old = self.old_path.as_deref().map_or(new.clone(), name);
        Some(format!("--- a/{old}\n+++ b/{new}\n{patch}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_answer_is_read_with_the_reason_for_each_missing_patch() {
        assert_eq!(PrDiff::parse(&json!({"error": "no"})), None);
        let diff = PrDiff::parse(&json!({"head": "abc", "truncated": true, "files": [
            {"path": "b.rs", "oldPath": "a.rs", "status": "R", "added": 2, "deleted": 1,
             "patch": "@@ -1 +1 @@\n-a\n+b\n"},
            {"path": "big", "status": "M", "added": null, "deleted": null, "missing": "large"},
            {"path": "new", "missing": "somethingNew"},
            {"status": "M"}]}))
        .unwrap();
        assert_eq!((diff.files.len(), diff.lines()), (3, (2, 1)));
        assert_eq!(
            diff.files[0].as_git().unwrap(),
            "--- a/a.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-a\n+b\n"
        );
        assert_eq!(diff.files[1].patch, Err(Missing::Large));
        assert_eq!(diff.files[2].patch, Err(Missing::Unread));
    }
}
