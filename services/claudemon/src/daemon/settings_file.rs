//! Changing a JSON file that belongs to the user (Claude Code's
//! `settings.json`) without being asked: which bytes to take out
//! ([`Node`], [`remove_items`]) and how to put the result in place
//! ([`replace_if_unchanged`]). The rule throughout: when in doubt, the file
//! stays as it is and the caller gets an error to log.

use std::fs;
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;

// --- where things are in the text -------------------------------------------

/// One JSON value and the bytes it takes up. `serde_json` here sorts object
/// keys (no `preserve_order`), so a file is never written back from a
/// `Value`: entries are cut out of its text instead, and the rest keeps its
/// order, spacing and spelling.
#[derive(Debug)]
pub(super) struct Node {
    pub span: Range<usize>,
    pub kind: Kind,
}

#[derive(Debug)]
pub(super) enum Kind {
    Object(Vec<Member>),
    Array(Vec<Node>),
    Scalar,
}

#[derive(Debug)]
pub(super) struct Member {
    pub key: String,
    /// From the key's opening quote to the end of the value.
    pub span: Range<usize>,
    pub value: Node,
}

impl Node {
    /// Parse `text`. An object that names a key twice is refused: which of
    /// the two counts is up to the reader, so neither is ours to remove.
    pub fn parse(text: &str) -> Result<Self> {
        // The real parser first (it also bounds the nesting), so the scan
        // below only ever sees valid JSON.
        serde_json::from_str::<Value>(text)?;
        let mut scan = Scan { text, at: 0 };
        scan.value()
    }

    pub fn members(&self) -> &[Member] {
        match &self.kind {
            Kind::Object(members) => members,
            _ => &[],
        }
    }

    pub fn items(&self) -> &[Node] {
        match &self.kind {
            Kind::Array(items) => items,
            _ => &[],
        }
    }

    pub fn get(&self, key: &str) -> Option<&Node> {
        self.members()
            .iter()
            .find(|member| member.key == key)
            .map(|member| &member.value)
    }

    /// The value itself.
    pub fn read(&self, text: &str) -> Result<Value> {
        Ok(serde_json::from_str(&text[self.span.clone()])?)
    }
}

struct Scan<'a> {
    text: &'a str,
    at: usize,
}

impl Scan<'_> {
    fn peek(&mut self) -> Result<u8> {
        let bytes = self.text.as_bytes();
        while bytes.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
        bytes.get(self.at).copied().context("unexpected end")
    }

    /// Step over `byte` if it is next.
    fn take(&mut self, byte: u8) -> Result<bool> {
        let next = self.peek()? == byte;
        self.at += usize::from(next);
        Ok(next)
    }

    fn string(&mut self) -> Result<String> {
        ensure!(self.peek()? == b'"', "expected a string at {}", self.at);
        let start = self.at;
        self.at += 1;
        loop {
            match self.text.as_bytes().get(self.at) {
                Some(b'\\') => self.at += 2,
                Some(b'"') => break,
                Some(_) => self.at += 1,
                None => bail!("unterminated string"),
            }
        }
        self.at += 1;
        Ok(serde_json::from_str(&self.text[start..self.at])?)
    }

    fn value(&mut self) -> Result<Node> {
        let first = self.peek()?;
        let start = self.at;
        let kind = match first {
            b'{' => {
                self.at += 1;
                let mut members: Vec<Member> = Vec::new();
                while !self.take(b'}')? {
                    self.take(b',')?;
                    self.peek()?;
                    let start = self.at;
                    let key = self.string()?;
                    ensure!(
                        members.iter().all(|member| member.key != key),
                        "`{key}` is given twice"
                    );
                    ensure!(self.take(b':')?, "expected a colon at {}", self.at);
                    let value = self.value()?;
                    let span = start..value.span.end;
                    members.push(Member { key, span, value });
                }
                Kind::Object(members)
            }
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                while !self.take(b']')? {
                    self.take(b',')?;
                    items.push(self.value()?);
                }
                Kind::Array(items)
            }
            b'"' => {
                self.string()?;
                Kind::Scalar
            }
            _ => {
                let rest = &self.text.as_bytes()[self.at..];
                self.at += rest
                    .iter()
                    .position(|b| b.is_ascii_whitespace() || b",]}".contains(b))
                    .unwrap_or(rest.len());
                Kind::Scalar
            }
        };
        Ok(Node {
            span: start..self.at,
            kind,
        })
    }
}

/// The cuts that take the `gone` ones out of a container's `items`, each with
/// the comma and spacing that belonged to it. Emptying one leaves `{}`/`[]`.
pub(super) fn remove_items(
    container: &Range<usize>,
    items: &[Range<usize>],
    gone: &[bool],
) -> Vec<Range<usize>> {
    let mut cuts = Vec::new();
    let mut i = 0;
    while i < items.len() {
        if !gone[i] {
            i += 1;
            continue;
        }
        let from = i;
        while i < items.len() && gone[i] {
            i += 1;
        }
        cuts.push(match (from, items.get(i)) {
            (_, Some(next)) => items[from].start..next.start,
            (0, None) => container.start + 1..container.end - 1,
            (_, None) => items[from - 1].end..items[i - 1].end,
        });
    }
    cuts
}

/// `text` with each range replaced. The ranges must not overlap.
pub(super) fn apply(text: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    edits.sort_by_key(|(range, _)| range.start);
    let mut out = text.to_owned();
    for (range, with) in edits.into_iter().rev() {
        out.replace_range(range, &with);
    }
    out
}

// --- putting it in place ----------------------------------------------------

/// The copy kept beside a user's file the first time we change it.
const BACKUP_SUFFIX: &str = ".claudemon-backup";
const TEMP_MARK: &str = ".claudemon.";
/// How old a temporary file must be to be a leftover: a write takes far less.
const TEMP_KEEP: Duration = Duration::from_secs(60 * 60);

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(suffix);
    path.with_file_name(name)
}

/// A file we created, deleted again unless [`Self::keep`] is called.
struct Created(Option<PathBuf>);

impl Created {
    /// Create `path`, which must not exist, holding `contents`: readable by
    /// its owner alone, or as `like` is.
    fn new(path: PathBuf, contents: &[u8], like: Option<&fs::Metadata>) -> Result<Self> {
        let mut options = fs::File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options
            .open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        let created = Self(Some(path));
        if let Some(like) = like {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if file.metadata()?.gid() != like.gid() {
                    std::os::unix::fs::fchown(&file, None, Some(like.gid()))
                        .context("keeping the file's group")?;
                }
            }
            file.set_permissions(like.permissions())?;
        }
        file.write_all(contents)?;
        file.sync_all()?;
        Ok(created)
    }

    fn temporary(target: &Path, contents: &[u8], like: Option<&fs::Metadata>) -> Result<Self> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let suffix = format!(
            "{TEMP_MARK}{}.{}.tmp",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        Self::new(beside(target, &suffix), contents, like)
    }

    fn path(&self) -> &Path {
        self.0.as_deref().expect("not kept yet")
    }

    fn keep(mut self) {
        self.0 = None;
    }

    /// Move it to `target`, over what is there.
    fn rename(self, target: &Path) -> Result<()> {
        fs::rename(self.path(), target).with_context(|| {
            format!("renaming {} to {}", self.path().display(), target.display())
        })?;
        self.keep();
        Ok(())
    }
}

impl Drop for Created {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// Write a file of our own whole: a temporary beside it, synced, renamed over
/// it. The temporary's name is unique so two launches writing the same file
/// cannot race. A file that is replaced keeps its permissions.
pub(super) fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let replaced = fs::metadata(path).ok();
    Created::temporary(path, contents.as_bytes(), replaced.as_ref())?.rename(path)
}

/// Why a user's file is not ours to replace: replacing makes a new file, so
/// it would change hands (running as root), lose a write protection, or part
/// from its other names.
fn refusal(meta: &fs::Metadata, #[cfg(unix)] us: u32) -> Option<String> {
    if !meta.is_file() {
        return Some("it is not a regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != us {
            return Some(format!("it belongs to another user (uid {})", meta.uid()));
        }
        if meta.mode() & 0o200 == 0 {
            return Some("it is read-only".into());
        }
        if meta.nlink() > 1 {
            return Some("it has other hard links".into());
        }
    }
    #[cfg(not(unix))]
    if meta.permissions().readonly() {
        return Some("it is read-only".into());
    }
    None
}

/// Replace the user's file at `path` (links resolved), last read as `was`,
/// with `now`. `Ok(false)`, and nothing changed, when it no longer reads as
/// `was`: someone saved it meanwhile, and their change must not be lost. The
/// first replacement ever keeps a copy of the original beside it.
///
/// This narrows the window for losing a concurrent save to the moment between
/// the second read and the rename; it does not close it. No file system lets
/// a rename depend on what it replaces, and Claude Code takes no lock we
/// could share. `before_check` runs right before that second read (for tests).
pub(super) fn replace_if_unchanged(
    path: &Path,
    was: &str,
    now: &str,
    before_check: &mut dyn FnMut(),
) -> Result<bool> {
    let meta = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    #[cfg(unix)]
    let refused = refusal(&meta, nix::unistd::geteuid().as_raw());
    #[cfg(not(unix))]
    let refused = refusal(&meta);
    if let Some(why) = refused {
        bail!("{} left as it is: {why}", path.display());
    }
    let new = Created::temporary(path, now.as_bytes(), Some(&meta))?;
    let backup = back_up(path, was, &meta)
        .with_context(|| format!("backing up {}; it is left as it is", path.display()))?;
    before_check();
    let current = fs::read(path).with_context(|| format!("reading {} again", path.display()))?;
    if current != was.as_bytes() {
        return Ok(false);
    }
    new.rename(path)?;
    if let Some(backup) = backup {
        backup.keep();
    }
    Ok(true)
}

/// Copy `contents` to the backup beside `path`, whole or not at all and never
/// over one that is there (`None`).
fn back_up(path: &Path, contents: &str, like: &fs::Metadata) -> Result<Option<Created>> {
    let backup = beside(path, BACKUP_SUFFIX);
    if fs::symlink_metadata(&backup).is_ok() {
        return Ok(None);
    }
    let copy = Created::temporary(path, contents.as_bytes(), Some(like))?;
    // A link, unlike a rename, refuses to replace.
    match fs::hard_link(copy.path(), &backup) {
        Ok(()) => Ok(Some(Created(Some(backup)))),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
        // A file system without hard links.
        Err(_) => Created::new(backup, contents.as_bytes(), Some(like)).map(Some),
    }
}

/// The file a temporary of ours, of this version (`.claudemon.<pid>.<n>.tmp`)
/// or an older one (`.claudemon.tmp`), was to become; `None` for any other
/// name.
fn temporary_of(name: &str) -> Option<&str> {
    let (base, rest) = name.rsplit_once(TEMP_MARK)?;
    let numbers = rest.strip_suffix("tmp")?;
    let ours = numbers.is_empty()
        || numbers.strip_suffix('.').is_some_and(|numbers| {
            let mut parts = numbers.split('.');
            let number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            parts.next().is_some_and(number)
                && parts.next().is_some_and(number)
                && parts.next().is_none()
        });
    (ours && !base.is_empty()).then_some(base)
}

/// Delete temporaries in `dir` that a crash left behind: each is a copy of
/// someone's settings. Only our own names, for files `of` accepts, and only
/// old ones, since another process may be writing. Best effort.
pub(super) fn sweep_temporaries(dir: &Path, of: impl Fn(&str) -> bool) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_str().and_then(temporary_of).is_some_and(&of) {
            continue;
        }
        let stale = entry.metadata().is_ok_and(|meta| {
            meta.is_file()
                && meta
                    .modified()
                    .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > TEMP_KEEP))
        });
        if stale {
            match fs::remove_file(entry.path()) {
                Ok(()) => {
                    tracing::info!(path = %entry.path().display(), "deleted a leftover temporary file")
                }
                Err(err) => {
                    tracing::warn!(path = %entry.path().display(), ?err, "could not delete a leftover temporary file")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        let dir = crate::testtmp::dir().join(format!("settings-file-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn spans_cover_exactly_the_values() {
        let text =
            " {\"a\" : [1, \"x\\\"]\\\\\" ,{}] ,\r\n\t\"b\\u0063\": -1.5e3,\"\u{e9}\":null } ";
        let doc = Node::parse(text).unwrap();
        let keys: Vec<&str> = doc.members().iter().map(|m| m.key.as_str()).collect();
        assert_eq!(keys, ["a", "bc", "\u{e9}"]);
        let a: Vec<&str> = doc
            .get("a")
            .unwrap()
            .items()
            .iter()
            .map(|n| &text[n.span.clone()])
            .collect();
        assert_eq!(a, ["1", r#""x\"]\\""#, "{}"]);
        assert_eq!(&text[doc.get("bc").unwrap().span.clone()], "-1.5e3");
        assert_eq!(
            doc.read(text).unwrap(),
            serde_json::from_str::<Value>(text).unwrap()
        );
        for bad in [
            "",
            "{",
            "{\"a\":1,}",
            "[1 2]",
            r#"{"a":1,"a":2}"#,
            r#"[{"a":{"b":1,"b":1}}]"#,
        ] {
            assert!(Node::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn removing_items_leaves_the_rest_as_it_was_spelled() {
        let text = "[ 1,\n  2 ,\n  3 ]";
        let doc = Node::parse(text).unwrap();
        let items: Vec<_> = doc.items().iter().map(|n| n.span.clone()).collect();
        let cut = |gone: [bool; 3]| {
            let cuts = remove_items(&doc.span, &items, &gone);
            apply(
                text,
                cuts.into_iter().map(|cut| (cut, String::new())).collect(),
            )
        };
        assert_eq!(cut([true, false, false]), "[ 2 ,\n  3 ]");
        assert_eq!(cut([false, true, false]), "[ 1,\n  3 ]");
        assert_eq!(cut([false, false, true]), "[ 1,\n  2 ]");
        assert_eq!(cut([true, false, true]), "[ 2 ]");
        assert_eq!(cut([false, true, true]), "[ 1 ]");
        assert_eq!(cut([true, true, true]), "[]");
        assert_eq!(cut([false; 3]), text);
    }

    /// The first change keeps the original, as readable as it was; a later
    /// one, or one that did not happen, does not touch the copy.
    #[test]
    fn one_backup_is_kept_and_never_overwritten() {
        let dir = scratch();
        let path = dir.join("settings.json");
        fs::write(&path, "one").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o640)).unwrap();
        // Saved by someone else meanwhile: theirs stays, and so nothing of ours.
        let mut save = || fs::write(&path, "theirs").unwrap();
        assert!(!replace_if_unchanged(&path, "one", "two", &mut save).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "theirs");
        assert_eq!(names(&dir), ["settings.json"]);

        assert!(replace_if_unchanged(&path, "theirs", "two", &mut || {}).unwrap());
        assert!(replace_if_unchanged(&path, "two", "three", &mut || {}).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "three");
        assert_eq!(
            names(&dir),
            ["settings.json", "settings.json.claudemon-backup"]
        );
        let backup = dir.join("settings.json.claudemon-backup");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "theirs");
        #[cfg(unix)]
        for file in [&path, &backup] {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o640, "{}", file.display());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_is_not_ours_to_replace_is_left() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = scratch();
        let path = dir.join("settings.json");
        fs::write(&path, "one").unwrap();
        let us = nix::unistd::geteuid().as_raw();
        let meta = fs::metadata(&path).unwrap();
        assert_eq!(meta.uid(), us);
        assert_eq!(refusal(&meta, us), None);
        assert!(refusal(&meta, us + 1).unwrap().contains("another user"));
        assert!(refusal(&fs::metadata(&dir).unwrap(), us).is_some());

        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        let error = replace_if_unchanged(&path, "one", "two", &mut || {}).unwrap_err();
        assert!(error.to_string().contains("read-only"), "{error:#}");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::hard_link(&path, dir.join("other-name")).unwrap();
        assert!(replace_if_unchanged(&path, "one", "two", &mut || {}).is_err());
        fs::remove_file(dir.join("other-name")).unwrap();
        // Root can hand the file to someone else, and must then leave it.
        if us == 0 {
            std::os::unix::fs::chown(&path, Some(12345), Some(12345)).unwrap();
            let error = replace_if_unchanged(&path, "one", "two", &mut || {}).unwrap_err();
            assert!(error.to_string().contains("another user"), "{error:#}");
            // Its group is kept when only that differs.
            std::os::unix::fs::chown(&path, Some(0), Some(12345)).unwrap();
            assert!(replace_if_unchanged(&path, "one", "one", &mut || {}).unwrap());
            assert_eq!(fs::metadata(&path).unwrap().gid(), 12345);
            fs::remove_file(dir.join("settings.json.claudemon-backup")).unwrap();
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "one");
        assert_eq!(names(&dir), ["settings.json"]);
    }

    #[test]
    fn a_write_that_fails_leaves_no_temporary() {
        let dir = scratch();
        // A folder that holds something cannot be renamed over.
        let taken = dir.join("settings.json");
        fs::create_dir_all(taken.join("inside")).unwrap();
        assert!(write_atomic(&taken, "secret").is_err());
        assert_eq!(names(&dir), ["settings.json"]);
    }

    #[test]
    fn only_our_own_old_temporaries_are_swept() {
        let dir = scratch();
        let long_ago = std::time::SystemTime::now() - TEMP_KEEP * 2;
        let make = |name: &str, old: bool| {
            fs::write(dir.join(name), "x").unwrap();
            if old {
                let file = fs::File::options().append(true).open(dir.join(name));
                file.unwrap().set_modified(long_ago).unwrap();
            }
        };
        let kept = [
            "settings.json",
            "settings.json.claudemon-backup",
            "settings.json.claudemon.1.2.tmp.bak",
            "settings.json.claudemon.1.tmp",
            "settings.json.claudemon.1.2.3.tmp",
            "settings.json.claudemon.mine.tmp",
            "settings.json.tmp",
            "settings.local.json.claudemon.1.2.tmp",
        ];
        kept.iter().for_each(|name| make(name, true));
        make("settings.json.claudemon.7.8.tmp", false);
        make("settings.json.claudemon.12.0.tmp", true);
        make("settings.json.claudemon.tmp", true);
        sweep_temporaries(&dir, |name| name == "settings.json");
        let mut want: Vec<&str> = kept.to_vec();
        want.push("settings.json.claudemon.7.8.tmp");
        want.sort();
        assert_eq!(names(&dir), want);
    }
}
