//! [`ProjectPath`]: the directory a Project is known by.

use std::path::{Path, PathBuf};

string_newtype! {
    /// The directory that identifies a Project on its Host, spelled exactly as
    /// the wire carries it.
    ///
    /// It holds a *project* directory, not an arbitrary path: the key of the
    /// project registry (`config.projects`) and of the clients' per-project
    /// state, the `cwd` a Launch asks for, and a Session's `cwd` (the
    /// directory its Provider CLI was started in, which is what the clients
    /// file the Session under). A Session in a Worktree has the worktree's
    /// directory here, not its repository's root: the type makes no claim
    /// that the directory is a git root.
    ///
    /// The kernel does no I/O, so this is not canonicalized, normalized or
    /// checked to exist: two spellings of one directory (`C:\repo` and
    /// `c:/repo/`) are two values. A call site that needs one key per
    /// directory normalizes there (the TUI's `projects::project_key`, the
    /// Hub's registry lookups) and says so.
    ///
    /// The path is a host path, and may belong to another Host (a remote
    /// session's `cwd`): convert it with [`ProjectPath::as_path`] only to
    /// touch the local filesystem.
    ProjectPath
}

impl ProjectPath {
    /// The directory as a [`Path`]. Borrowed: the text is the path.
    pub fn as_path(&self) -> &Path {
        Path::new(self.as_str())
    }
}

impl AsRef<Path> for ProjectPath {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl From<&Path> for ProjectPath {
    /// The path's text. A non-UTF-8 path is converted lossily (it could not
    /// travel on the JSON wire as it is either).
    fn from(path: &Path) -> Self {
        Self::new(path.to_string_lossy())
    }
}

impl From<PathBuf> for ProjectPath {
    /// The path's text, without a copy when it is UTF-8; lossy otherwise.
    fn from(path: PathBuf) -> Self {
        match path.into_os_string().into_string() {
            Ok(text) => Self::new(text),
            Err(raw) => Self::new(raw.to_string_lossy()),
        }
    }
}

impl From<ProjectPath> for PathBuf {
    fn from(path: ProjectPath) -> Self {
        PathBuf::from(path.into_string())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn serializes_as_the_bare_string() {
        let path = ProjectPath::new("/code/app");
        assert_eq!(serde_json::to_string(&path).unwrap(), r#""/code/app""#);
        let back: ProjectPath = serde_json::from_str(r#""/code/app""#).unwrap();
        assert_eq!(back, path);
        let none: Option<ProjectPath> = serde_json::from_str("null").unwrap();
        assert_eq!(none, None);
    }

    #[test]
    fn keeps_the_spelling_it_was_given() {
        for raw in [r"C:\repo\", "c:/repo/", "/a/../b", ""] {
            let path: ProjectPath = serde_json::from_value(serde_json::json!(raw)).unwrap();
            assert_eq!(path, raw);
            assert_eq!(serde_json::to_value(&path).unwrap(), serde_json::json!(raw));
        }
    }

    #[test]
    fn converts_to_and_from_paths() {
        let path = ProjectPath::from(PathBuf::from("/code/app"));
        assert_eq!(path.as_path(), Path::new("/code/app"));
        assert_eq!(ProjectPath::from(Path::new("/code/app")), path);
        let as_ref: &Path = path.as_ref();
        assert_eq!(as_ref.join("src"), PathBuf::from("/code/app/src"));
        assert_eq!(PathBuf::from(path), PathBuf::from("/code/app"));
    }

    #[test]
    fn maps_keyed_by_path_look_up_by_str() {
        let mut names = HashMap::new();
        names.insert(ProjectPath::new("/code/app"), "App");
        assert_eq!(names.get("/code/app"), Some(&"App"));
        // Persisted as an object keyed by the bare path.
        assert_eq!(
            serde_json::to_value(&names).unwrap(),
            serde_json::json!({"/code/app": "App"})
        );
    }
}
