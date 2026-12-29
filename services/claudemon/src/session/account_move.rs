//! A Claude session resumed on another of the user's accounts.
//!
//! Each account keeps its conversations under its own config folder, and the
//! CLI only finds the ones in the folder it signs in from. So a session that
//! changes account has its transcript copied over first, with what belongs to
//! it: its subagents' transcripts and stored tool results beside it, its file
//! checkpoints and its task list. A copy, never a move: the account it leaves
//! keeps what it had, and coming back brings that copy up to date.
//!
//! Accounts that share one `projects` folder (`shareAssets`) have the
//! transcript already; only what is per account is copied for them.
use anyhow::{bail, Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Folders of a config root that hold one entry per session, by its id.
const PER_SESSION: [&str; 2] = ["file-history", "tasks"];
/// Deeper than anything the CLI nests under a session.
const MAX_DEPTH: usize = 8;

/// Copy session `id`, whose transcript is `transcript`, into the config
/// folder `to`. Answers where its transcript is there. Blocking.
///
/// Refuses, changing nothing, when that folder holds a conversation of this
/// id that did not come from this one.
pub fn copy_session(transcript: &Path, id: &str, to: &Path) -> Result<PathBuf> {
    let parts = || {
        let folder = transcript.parent()?;
        let projects = folder.parent()?;
        let own = transcript.file_stem()? == id && !id.is_empty();
        own.then_some((folder.file_name()?, folder, projects.parent()?))
    };
    let (name, folder, from) =
        parts().ok_or_else(|| anyhow::anyhow!("its transcript is not where Claude keeps one"))?;
    if !to.is_absolute() {
        bail!("the account's config folder is not an absolute path");
    }
    let target = to.join("projects").join(name);
    let copy = target.join(transcript.file_name().expect("checked above"));
    fs::create_dir_all(&target).with_context(|| format!("could not make {}", target.display()))?;
    if fs::canonicalize(folder)? != fs::canonicalize(&target)? {
        copy_transcript(transcript, &copy)
            .with_context(|| format!("could not copy the conversation to {}", target.display()))?;
        copy_tree(&folder.join(id), &target.join(id), MAX_DEPTH)
            .context("could not copy its subagents' conversations")?;
    }
    for each in PER_SESSION {
        let (old, new) = (from.join(each).join(id), to.join(each).join(id));
        // Without them the conversation still goes on; only undoing files to
        // an earlier message, or the task list, starts over.
        if let Err(error) = copy_tree(&old, &new, MAX_DEPTH) {
            tracing::warn!(session = %id, %error, each, "could not copy a session's folder");
        }
    }
    Ok(copy)
}

/// Copy `from` to `to` up to its last whole line (a killed CLI can leave half
/// of one), in one step.
fn copy_transcript(from: &Path, to: &Path) -> Result<()> {
    let mut source = File::open(from)?;
    let whole = whole_lines(&mut source)?;
    match fs::symlink_metadata(to) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
        // The copy an earlier change of account left: this one goes on from it.
        Ok(meta) if meta.is_file() => {
            let mut earlier = File::open(to)?;
            let had = whole_lines(&mut earlier)?;
            if had > whole || !same_start(&mut source, &mut earlier, had)? {
                bail!("that account has a different conversation with this session's id");
            }
        }
        Ok(_) => bail!("{} is not a file", to.display()),
    }
    write_whole(source.take(whole), to, true)
}

/// Write `source` to `to` through a file beside it, readable by its owner
/// only, so a failure leaves whatever was at `to`.
fn write_whole(mut source: impl Read, to: &Path, sync: bool) -> Result<()> {
    let name = to.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let part = to.with_file_name(format!(".{name}.{}.part", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&part).and_then(|mut file| {
        io::copy(&mut source, &mut file)?;
        // The many small files beside a transcript would take long.
        if sync {
            file.sync_all()?;
        }
        Ok(())
    });
    if let Err(error) = written.and_then(|()| fs::rename(&part, to)) {
        let _ = fs::remove_file(&part);
        return Err(error.into());
    }
    Ok(())
}

/// Bytes up to and with the last newline. Leaves `file` at its start.
fn whole_lines(file: &mut File) -> io::Result<u64> {
    let mut end = file.metadata()?.len();
    let mut buffer = vec![0; 64 * 1024];
    while end > 0 {
        let n = end.min(buffer.len() as u64) as usize;
        file.seek(SeekFrom::Start(end - n as u64))?;
        file.read_exact(&mut buffer[..n])?;
        if let Some(at) = buffer[..n].iter().rposition(|byte| *byte == b'\n') {
            end = end - n as u64 + at as u64 + 1;
            break;
        }
        end -= n as u64;
    }
    file.rewind()?;
    Ok(end)
}

/// Whether the first `length` bytes of both are the same. Leaves both at
/// their start.
fn same_start(a: &mut File, b: &mut File, length: u64) -> io::Result<bool> {
    let same = {
        let mut a = BufReader::new(&mut *a).take(length);
        let mut b = BufReader::new(&mut *b).take(length);
        let (mut ours, mut theirs) = (vec![0; 64 * 1024], vec![0; 64 * 1024]);
        let mut left = length;
        loop {
            if left == 0 {
                break true;
            }
            let n = left.min(ours.len() as u64) as usize;
            a.read_exact(&mut ours[..n])?;
            b.read_exact(&mut theirs[..n])?;
            if ours[..n] != theirs[..n] {
                break false;
            }
            left -= n as u64;
        }
    };
    a.rewind()?;
    b.rewind()?;
    Ok(same)
}

/// Copy the files under `from` that `to` lacks or has another size of. Links
/// are neither followed nor copied. A `from` that is not there is nothing to
/// copy.
fn copy_tree(from: &Path, to: &Path, depth: usize) -> Result<()> {
    if !fs::symlink_metadata(from).is_ok_and(|meta| meta.is_dir()) || depth == 0 {
        return Ok(());
    }
    // One folder under two names (a shared or linked one).
    if fs::canonicalize(to).is_ok_and(|to| fs::canonicalize(from).is_ok_and(|from| from == to)) {
        return Ok(());
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (kind, target) = (entry.file_type()?, to.join(entry.file_name()));
        if kind.is_dir() {
            copy_tree(&entry.path(), &target, depth - 1)?;
        } else if kind.is_file() {
            let size = entry.metadata()?.len();
            match fs::symlink_metadata(&target) {
                Ok(have) if have.is_file() && have.len() == size => {}
                Ok(have) if !have.is_file() => {}
                _ => write_whole(File::open(entry.path())?, &target, false)?,
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Accounts {
        dir: tempfile::TempDir,
    }
    impl Accounts {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }
        fn root(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }
        fn write(&self, path: &str, text: &str) -> PathBuf {
            let path = self.dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }
        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.dir.path().join(path)).unwrap()
        }
    }

    #[test]
    fn a_conversation_goes_along_with_what_belongs_to_it_and_comes_back() {
        let at = Accounts::new();
        let old = at.write("home/projects/-work/s1.jsonl", "one\ntwo\nhalf");
        at.write("home/projects/-work/s1/subagents/agent-a.jsonl", "sub\n");
        at.write("home/projects/-work/other.jsonl", "not this one\n");
        at.write("home/file-history/s1/abc@v1", "before");
        at.write("home/tasks/s1/1.json", "{}");
        let new = copy_session(&old, "s1", &at.root("work")).unwrap();
        assert_eq!(new, at.root("work").join("projects/-work/s1.jsonl"));
        assert_eq!(at.read("work/projects/-work/s1.jsonl"), "one\ntwo\n");
        assert_eq!(
            at.read("work/projects/-work/s1/subagents/agent-a.jsonl"),
            "sub\n"
        );
        assert_eq!(at.read("work/file-history/s1/abc@v1"), "before");
        assert_eq!(at.read("work/tasks/s1/1.json"), "{}");
        assert!(!at.root("work").join("projects/-work/other.jsonl").exists());
        assert_eq!(
            at.read("home/projects/-work/s1.jsonl"),
            "one\ntwo\nhalf",
            "the account it left keeps its own"
        );

        // It went on there, and comes back with that.
        at.write("work/projects/-work/s1.jsonl", "one\ntwo\nthree\n");
        copy_session(&new, "s1", &at.root("home")).unwrap();
        assert_eq!(at.read("home/projects/-work/s1.jsonl"), "one\ntwo\nthree\n");
    }

    #[test]
    fn another_conversation_is_never_replaced() {
        let at = Accounts::new();
        let old = at.write("home/projects/-work/s1.jsonl", "one\ntwo\n");
        for theirs in ["one\nelse\n", "one\ntwo\nthree\n"] {
            at.write("work/projects/-work/s1.jsonl", theirs);
            let refused = copy_session(&old, "s1", &at.root("work")).unwrap_err();
            assert!(format!("{refused:#}").contains("different conversation"));
            assert_eq!(at.read("work/projects/-work/s1.jsonl"), theirs);
        }
        assert!(copy_session(&old, "s2", &at.root("work")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn accounts_that_share_their_projects_already_have_it() {
        let at = Accounts::new();
        let old = at.write("home/projects/-work/s1.jsonl", "one\nhalf");
        at.write("home/file-history/s1/abc@v1", "before");
        fs::create_dir_all(at.root("work")).unwrap();
        std::os::unix::fs::symlink(at.root("home/projects"), at.root("work/projects")).unwrap();
        let new = copy_session(&old, "s1", &at.root("work")).unwrap();
        // Spelled as the account it now bills against writes it.
        assert_eq!(new, at.root("work").join("projects/-work/s1.jsonl"));
        assert_eq!(at.read("home/projects/-work/s1.jsonl"), "one\nhalf");
        assert_eq!(at.read("work/file-history/s1/abc@v1"), "before");
    }
}
