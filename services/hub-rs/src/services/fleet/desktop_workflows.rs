//! The Claude transcript lookup workflow artifacts use.
use crate::services::{accounts::profiles::Profiles, platform::paths};
use serde_json::Value;
use std::path::PathBuf;
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn identity(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
pub struct Artifacts {
    home: PathBuf,
    profiles: Profiles,
}
impl Artifacts {
    pub fn new(home: PathBuf, config: PathBuf) -> Self {
        Self {
            home,
            profiles: Profiles::new(config),
        }
    }
    fn roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| self.home.join(".claude")),
        ];
        roots.extend(
            self.profiles
                .list()
                .into_iter()
                .filter(|p| p.provider.is_empty() || p.provider == "claude")
                .filter(|p| !p.config_dir.is_empty())
                .map(|p| {
                    if let Some(s) = p.config_dir.strip_prefix('~') {
                        PathBuf::from(format!("{}{}", self.home.display(), s))
                    } else {
                        p.config_dir.into()
                    }
                }),
        );
        roots
            .into_iter()
            .filter_map(|root| std::fs::canonicalize(root.join("projects")).ok())
            .collect()
    }
    pub(crate) fn locate(&self, id: &str, row: &Value) -> Option<PathBuf> {
        if !identity(id) || !text(row, "hub").is_empty() {
            return None;
        }
        let roots = self.roots();
        let mut candidates: Vec<PathBuf> = ["transcriptPath", "transcript_path"]
            .into_iter()
            .filter_map(|key| row[key].as_str())
            .filter(|s| s.ends_with(".jsonl"))
            .map(PathBuf::from)
            .collect();
        for root in &roots {
            if let Ok(entries) = std::fs::read_dir(root) {
                for entry in entries.flatten() {
                    if entry.file_type().is_ok_and(|t| t.is_dir()) {
                        candidates.push(entry.path().join(format!("{id}.jsonl")));
                    }
                }
            }
        }
        for candidate in candidates {
            let Ok(candidate) = std::fs::canonicalize(candidate) else {
                continue;
            };
            if !roots.iter().any(|root| paths::contained(&candidate, root)) || !candidate.is_file()
            {
                continue;
            }
            return Some(candidate);
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn artifact_lookup_discovers_profile_transcripts_and_confines_paths() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("account");
        let project = profile.join("projects/project");
        std::fs::create_dir_all(&project).unwrap();
        let transcript = project.join("session.jsonl");
        std::fs::write(&transcript, "").unwrap();
        std::fs::write(
            dir.path().join("claude-profiles.json"),
            serde_json::to_vec(&json!({"profiles":[{"id":"custom","configDir":profile}]})).unwrap(),
        )
        .unwrap();
        let reader = Artifacts::new(dir.path().into(), dir.path().into());
        let row = json!({"sessionId":"session"});
        assert_eq!(
            reader.locate("session", &row),
            Some(std::fs::canonicalize(&transcript).unwrap())
        );
        assert_eq!(reader.locate("../session", &row), None);
        assert_eq!(reader.locate("missing", &row), None);
        assert_eq!(
            reader.locate("session", &json!({"sessionId":"session","hub":"peer"})),
            None
        );
        #[cfg(unix)]
        {
            std::fs::remove_file(&transcript).unwrap();
            let secret = dir.path().join("outside.jsonl");
            std::fs::write(&secret, "").unwrap();
            std::os::unix::fs::symlink(secret, &transcript).unwrap();
            assert_eq!(reader.locate("session", &row), None);
        }
    }
}
