//! Git as a move runs it: no hook, filter, monitor, prompt or lazy fetch, and
//! no lock taken only to be helpful.
use super::{FileKind, MoveError, Result};
use crate::services::{
    platform::{
        owned_process::{Captured, capture_input, capture_limits},
        paths,
    },
    workspace::{git::foreign_code_guard, worktrees::git_command},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

/// Packing or checking a large repository takes its time.
const TIMEOUT: Duration = Duration::from_secs(15 * 60);
const OUTPUT_MAX: usize = 512 * 1024 * 1024;
/// How much file content is read into memory at a time.
pub(super) const IN_MEMORY: u64 = 32 * 1024 * 1024;
/// Set by a git command this hub might run under; each would point a command
/// here at something else.
const INHERITED: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CONFIG_PARAMETERS",
    "GIT_ATTR_SOURCE",
    "GIT_SHALLOW_FILE",
];

/// What git names a file: its kind and the id of its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Item {
    pub kind: FileKind,
    pub id: String,
}
pub(super) type Tree = BTreeMap<String, Item>;

#[derive(Clone)]
pub(super) struct Git {
    dir: PathBuf,
    config: Vec<String>,
    env: Vec<(&'static str, String)>,
}

impl Git {
    /// Git in `dir`, with the filters its configuration names switched off.
    pub async fn guarded(dir: &Path) -> Result<Self> {
        let mut git = Self::plain(dir);
        git.config = foreign_code_guard(dir).await?;
        Ok(git)
    }

    pub fn plain(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            config: Vec::new(),
            env: vec![
                ("GIT_OPTIONAL_LOCKS", "0".into()),
                ("GIT_TERMINAL_PROMPT", "0".into()),
                ("GIT_NO_LAZY_FETCH", "1".into()),
                // Some answers are told apart by their text.
                ("LC_ALL", "C".into()),
                // For the reflogs of what is made here.
                ("GIT_COMMITTER_NAME", "Workspacer".into()),
                ("GIT_COMMITTER_EMAIL", "workspacer@localhost".into()),
            ],
        }
    }

    pub fn config(&self, pairs: &[&str]) -> Self {
        let mut git = self.clone();
        git.config.extend(pairs.iter().map(|pair| (*pair).into()));
        git
    }

    pub fn index(&self, file: &Path) -> Result<Self> {
        let mut git = self.config(&["core.splitIndex=false"]);
        git.env.push(("GIT_INDEX_FILE", paths::git_argument(file)?));
        Ok(git)
    }

    /// Work with `dir` in the place of the worktree's own Git directory.
    pub fn stand_in(&self, dir: &Path, common: &Path, root: &Path) -> Result<Self> {
        let mut git = self.clone();
        for (name, path) in [
            ("GIT_DIR", dir),
            ("GIT_COMMON_DIR", common),
            ("GIT_WORK_TREE", root),
        ] {
            git.env.push((name, paths::git_argument(path)?));
        }
        Ok(git)
    }

    /// Write objects to `store`, and read them from there and from `others`.
    pub fn objects(&self, store: &Path, others: Option<&Path>) -> Result<Self> {
        let mut git = self.clone();
        git.env
            .push(("GIT_OBJECT_DIRECTORY", paths::git_argument(store)?));
        if let Some(others) = others {
            // Quoted, for the separator may be part of the path.
            let quoted = String::from_utf8_lossy(&quoted(&paths::git_argument(others)?))
                .trim_end()
                .to_owned();
            git.env.push(("GIT_ALTERNATE_OBJECT_DIRECTORIES", quoted));
        }
        Ok(git)
    }

    /// Run it, whatever it answers.
    pub async fn run(&self, args: &[&str], input: Option<&[u8]>) -> Result<Captured> {
        let mut command = git_command(&self.dir, &self.config, args);
        for name in INHERITED {
            command.env_remove(name);
        }
        command.envs(self.env.iter().map(|(name, value)| (name, value)));
        let ran = match input {
            Some(input) => {
                capture_input(&mut command, input, OUTPUT_MAX, 1024 * 1024, TIMEOUT).await
            }
            None => capture_limits(&mut command, OUTPUT_MAX, 1024 * 1024, TIMEOUT).await,
        };
        ran.map_err(|error| MoveError::Failed(format!("git {}: {error:#}", args[0])))
    }

    pub async fn bytes(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
        let ran = self.run(args, input).await?;
        if !ran.status.success() {
            let why = String::from_utf8_lossy(&ran.stderr);
            return Err(MoveError::Failed(format!(
                "git {}: {}",
                args[0],
                why.trim()
            )));
        }
        Ok(ran.stdout)
    }

    /// Its answer without the line's end.
    pub async fn text(&self, args: &[&str], input: Option<&[u8]>) -> Result<String> {
        let mut text = utf8(self.bytes(args, input).await?)?;
        text.truncate(text.trim_end_matches(['\n', '\r']).len());
        Ok(text)
    }

    /// Its answer, or `None` when it says no without a complaint.
    pub async fn ask(&self, args: &[&str]) -> Result<Option<String>> {
        let ran = self.run(args, None).await?;
        if ran.status.success() {
            return Ok(Some(utf8(ran.stdout)?.trim_end().to_owned()));
        }
        if ran.status.code() == Some(1) && ran.stderr.is_empty() {
            return Ok(None);
        }
        let why = String::from_utf8_lossy(&ran.stderr);
        Err(MoveError::Failed(format!(
            "git {}: {}",
            args[0],
            why.trim()
        )))
    }

    pub async fn flag(&self, key: &str, unset: bool) -> Result<bool> {
        let answer = self.ask(&["config", "--type=bool", "--get", key]).await?;
        Ok(answer.map_or(unset, |value| value == "true"))
    }

    /// The names a command lists with `-z`.
    pub async fn names(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<String>> {
        split(&self.bytes(args, input).await?)
    }

    /// Every file of a tree or commit, by path.
    pub async fn tree(&self, id: &str) -> Result<Tree> {
        let listed = self.names(&["ls-tree", "-r", "-z", id], None).await?;
        let mut tree = Tree::new();
        for line in listed {
            let entry = line.split_once('\t').and_then(|(about, path)| {
                let mut about = about.split(' ');
                let kind = kind(about.next()?)?;
                Some((path, kind, about.nth(1)?))
            });
            let Some((path, kind, id)) = entry else {
                return Err(MoveError::Failed(format!("git ls-tree: {line:?}")));
            };
            let id = id.to_owned();
            tree.insert(path.to_owned(), Item { kind, id });
        }
        Ok(tree)
    }

    /// The content of these blobs, held in memory: ask for a batch at a time.
    pub async fn contents(&self, ids: &[&str]) -> Result<Vec<Vec<u8>>> {
        let input = ids.iter().map(|id| format!("{id}\n")).collect::<String>();
        let answer = self
            .bytes(&["cat-file", "--batch"], Some(input.as_bytes()))
            .await?;
        let mut rest = &answer[..];
        let mut contents = Vec::new();
        for id in ids {
            // `<id> blob <size>\n<content>\n`
            let content = (|| {
                let end = rest.iter().position(|byte| *byte == b'\n')?;
                let about = std::str::from_utf8(&rest[..end]).ok()?;
                let size = about.strip_prefix(id)?.strip_prefix(" blob ")?;
                let content = rest[end + 1..].get(..size.parse().ok()?)?;
                rest = rest.get(end + content.len() + 2..)?;
                Some(content.to_vec())
            })();
            contents
                .push(content.ok_or_else(|| MoveError::Failed(format!("git has no file {id}")))?);
        }
        Ok(contents)
    }
}

/// `items` in groups whose sizes add up to little enough for memory. One that
/// is larger by itself is a group of its own.
pub(super) fn batches<T>(items: Vec<T>, size: impl Fn(&T) -> u64) -> Vec<Vec<T>> {
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut total = 0;
    for item in items {
        let more = size(&item);
        if !batch.is_empty() && total + more > IN_MEMORY {
            batches.push(std::mem::take(&mut batch));
            total = 0;
        }
        total += more;
        batch.push(item);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

/// A file mode as git writes it.
pub(super) fn kind(mode: &str) -> Option<FileKind> {
    Some(match mode {
        "120000" => FileKind::Link,
        "160000" => FileKind::Submodule,
        _ if !mode.starts_with("100") => return None,
        _ => match u32::from_str_radix(mode, 8).ok()? & 0o100 {
            0 => FileKind::File,
            _ => FileKind::Executable,
        },
    })
}

pub(super) fn mode(kind: FileKind) -> &'static str {
    match kind {
        FileKind::File => "100644",
        FileKind::Executable => "100755",
        FileKind::Link => "120000",
        FileKind::Submodule => "160000",
    }
}

fn utf8(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|error| MoveError::BadPath {
        path: String::from_utf8_lossy(error.as_bytes())
            .trim_end()
            .to_owned(),
        why: "it is not UTF-8".into(),
    })
}

fn split(bytes: &[u8]) -> Result<Vec<String>> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| utf8(name.to_vec()))
        .collect()
}

/// `path` as a line for a command that reads paths by line.
pub(super) fn quoted(path: &str) -> Vec<u8> {
    let mut line = vec![b'"'];
    for byte in path.bytes() {
        match byte {
            b'"' | b'\\' => line.extend([b'\\', byte]),
            0..=31 | 127 => line.extend(format!("\\{byte:03o}").bytes()),
            _ => line.push(byte),
        }
    }
    line.extend(b"\"\n");
    line
}
