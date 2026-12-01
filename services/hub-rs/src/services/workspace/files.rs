use crate::Registrar;
use crate::runtime::params::{parse, present};
use crate::services::platform::paths;
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

type GitCommand = Arc<dyn Fn() -> tokio::process::Command + Send + Sync>;

pub(crate) fn install(registrar: &mut Registrar, home: PathBuf) {
    install_with_git(
        registrar,
        home,
        Arc::new(|| tokio::process::Command::new("git")),
    )
}
fn install_with_git(registrar: &mut Registrar, home: PathBuf, git: GitCommand) {
    blocking(registrar, "fs.read", read_file);
    blocking(registrar, "fs.readImage", read_image);
    blocking(registrar, "fs.write", |p| write_file(p, false));
    blocking(registrar, "fs.compareWrite", |p| write_file(p, true));
    blocking(registrar, "fs.listDir", move |p| list_dir(p, &home));
    route(registrar, "fs.listEntries", move |p| {
        list_entries(p, git.clone())
    });
    registrar.typed("app.getCwd", |_, _: NoParams| async { current_dir() });
}
/// Register one `fs.*` method: the parameters must be an object (or null),
/// then they parse into `P`.
fn route<P, F, Fut>(registrar: &mut Registrar, method: &'static str, handler: F)
where
    P: DeserializeOwned + Send + 'static,
    F: Fn(P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    registrar.handler(method, move |_, params: Value| {
        let call = object(&params)
            .and_then(|()| parse::<P>(params))
            .map(&handler);
        async move { call?.await }
    });
}
/// [`route`] for a method that does its file work off the async runtime.
fn blocking<P, F>(registrar: &mut Registrar, method: &'static str, handler: F)
where
    P: DeserializeOwned + Send + 'static,
    F: Fn(P) -> Result<Value> + Send + Sync + 'static,
{
    let handler = Arc::new(handler);
    route(registrar, method, move |params: P| {
        let handler = handler.clone();
        async move { tokio::task::spawn_blocking(move || handler(params)).await? }
    });
}
/// In-process dispatch by bus method name (tests). The bus registers each
/// typed handler directly (see [`install`]); `fs.listEntries` here asks git
/// synchronously.
pub fn call(method: &str, params: Value, home: &Path) -> Result<Value> {
    if method == "app.getCwd" {
        return current_dir();
    }
    object(&params)?;
    match method {
        "fs.read" => read_file(parse(params)?),
        "fs.readImage" => read_image(parse(params)?),
        "fs.write" => write_file(parse(params)?, false),
        "fs.compareWrite" => write_file(parse(params)?, true),
        "fs.listDir" => list_dir(parse(params)?, home),
        "fs.listEntries" => {
            let params: Listing = parse(params)?;
            let include_ignored = flag(&params.include_ignored, "includeIgnored")?;
            let mark_tracked = flag(&params.mark_tracked, "markTracked")?;
            let listing = DirectoryListing::read(canonical(&params.path)?)?;
            let ignored = if include_ignored {
                BTreeSet::new()
            } else {
                git_ignored(&listing.path, &listing.names)
            };
            let tracked = if mark_tracked {
                git_tracked(&listing.path)
            } else {
                None
            };
            listing.finish(&ignored, include_ignored, tracked.as_deref())
        }
        _ => bail!("unknown filesystem method"),
    }
}
/// No parameters (anything sent is ignored).
#[derive(Deserialize)]
struct NoParams {}
/// `{ path }`: `fs.read`, `fs.readImage`, `fs.listDir`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Target {
    /// Text, checked by [`requested`].
    path: Value,
}
/// `fs.listEntries { path, includeIgnored?, markTracked? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Listing {
    path: Value,
    /// A boolean, checked by [`flag`].
    include_ignored: Value,
    /// A boolean, checked by [`flag`].
    mark_tracked: Value,
}
/// `fs.write { path, contents }` and
/// `fs.compareWrite { path, contents, expected, force? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct WriteFile {
    path: Value,
    contents: Value,
    expected: Value,
    #[serde(deserialize_with = "present")]
    force: Option<Value>,
}
/// `app.getCwd`: the hub's working directory.
fn current_dir() -> Result<Value> {
    Ok(json!(std::env::current_dir()?))
}
/// The requested path, canonical.
fn canonical(path: &Value) -> Result<PathBuf> {
    paths::canonicalize(Path::new(requested(path)?))
}
/// `fs.read`.
fn read_file(params: Target) -> Result<Value> {
    read(&canonical(&params.path)?)
}
/// `fs.readImage`.
fn read_image(params: Target) -> Result<Value> {
    crate::services::sessions::image_preview::read(&canonical(&params.path)?)
}
/// `fs.write` (or, `guarded`, `fs.compareWrite`).
fn write_file(params: WriteFile, guarded: bool) -> Result<Value> {
    write(&canonical(&params.path)?, &params, guarded)
}
/// `fs.listDir`: the folders in a directory (the home directory when the
/// path is blank).
fn list_dir(params: Target, home: &Path) -> Result<Value> {
    let requested = requested(&params.path)?;
    let path = paths::canonicalize(
        if requested
            .trim_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
            .is_empty()
        {
            home
        } else {
            Path::new(requested)
        },
    )?;
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(&path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && !entry.file_name().to_string_lossy().starts_with('.') {
            dirs.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    dirs.sort();
    Ok(json!({"path":path,"parent":path.parent().unwrap_or(&path),"home":home,"dirs":dirs}))
}
/// `fs.listEntries`: a directory's entries, marked by what git ignores and
/// (when asked) tracks.
async fn list_entries(params: Listing, git: GitCommand) -> Result<Value> {
    let include_ignored = flag(&params.include_ignored, "includeIgnored")?;
    let mark_tracked = flag(&params.mark_tracked, "markTracked")?;
    let listing =
        tokio::task::spawn_blocking(move || DirectoryListing::read(canonical(&params.path)?))
            .await??;
    // The command future stays in the owned handler: cancelling
    // it drops the process-group/job guard before hub teardown.
    let (ignored, tracked) = tokio::join!(
        async {
            if include_ignored {
                BTreeSet::new()
            } else {
                git_ignored_async(&listing.path, &listing.names, git.clone()).await
            }
        },
        async {
            if mark_tracked {
                git_tracked_cached(&listing.path, git.clone()).await
            } else {
                None
            }
        }
    );
    tokio::task::spawn_blocking(move || {
        listing.finish(&ignored, include_ignored, tracked.as_deref())
    })
    .await?
}
/// Serialize cooperating writers across clients AND hub processes, on the
/// opened inode (also covers symlink/hardlink aliases). Never truncate before
/// acquiring the lock and checking the expected contents. External programs
/// that ignore advisory locks can still race this operation.
fn write(path: &Path, params: &WriteFile, guarded: bool) -> Result<Value> {
    let text = match &params.contents {
        Value::Null if !guarded => "",
        Value::String(text) => text,
        _ => bail!("contents must be text"),
    };
    let (expected, force) = if guarded {
        let expected = params
            .expected
            .as_str()
            .ok_or_else(|| anyhow!("expected must be text"))?;
        let force = match &params.force {
            None => false,
            Some(Value::Bool(force)) => *force,
            _ => bail!("force must be a boolean"),
        };
        if text.len() > 5 * 1024 * 1024 || expected.len() > 5 * 1024 * 1024 {
            bail!("editor save exceeds 5 MiB");
        }
        (expected, force)
    } else {
        ("", true)
    };
    create_directory_tree(path.parent().ok_or_else(|| anyhow!("path has no parent"))?)?;
    let mut options = std::fs::OpenOptions::new();
    options
        .read(guarded)
        .write(true)
        .create(force)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o644)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if guarded && !force => {
            return Ok(json!({"saved":false,"conflict":"unreadable","error":error.to_string()}));
        }
        Err(error) => return Err(error.into()),
    };
    if !file.metadata()?.is_file() {
        bail!("not a regular file");
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => break,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.raw_os_error() == fs2::lock_contended_error().raw_os_error() =>
            {
                if std::time::Instant::now() >= deadline {
                    bail!("file is locked by another writer");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => return Err(error.into()),
        }
    }
    if guarded && !force {
        let mut bytes = Vec::new();
        (&mut file)
            .take(5 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        if bytes != expected.as_bytes() {
            let current = match String::from_utf8(bytes) {
                Ok(current) if !current.contains('\0') && current.len() <= 5 * 1024 * 1024 => {
                    current
                }
                _ => {
                    return Ok(
                        json!({"saved":false,"conflict":"unreadable","error":"The file is no longer editable UTF-8 text within 5 MiB."}),
                    );
                }
            };
            return Ok(json!({"saved":false,"conflict":"changed","current":current}));
        }
    }
    file.seek(SeekFrom::Start(0))?;
    file.write_all(text.as_bytes())?;
    file.set_len(text.len() as u64)?;
    file.sync_data()?;
    Ok(if guarded {
        json!({"saved":true,"contents":text,"size":text.len()})
    } else {
        json!({"ok":true})
    })
}

/// A boolean flag: absent or `null` is `false`. `fs.listEntries` hides
/// git-ignored entries unless asked (`includeIgnored`; `.git` is always
/// omitted), and says which entries git tracks (a tracked file, or a folder
/// holding one) only when asked (`markTracked`): it costs a `git ls-files`.
fn flag(value: &Value, name: &str) -> Result<bool> {
    match value {
        Value::Null => Ok(false),
        Value::Bool(value) => Ok(*value),
        _ => bail!("{name} must be a boolean"),
    }
}
/// Filesystem parameters are an object (or null).
fn object(params: &Value) -> Result<()> {
    if !params.is_object() && !params.is_null() {
        bail!("filesystem parameters must be a JSON object");
    }
    Ok(())
}
/// The `path` parameter: absent or `null` reads as `""`.
fn requested(path: &Value) -> Result<&str> {
    match path {
        Value::Null => Ok(""),
        Value::String(path) => Ok(path),
        _ => bail!("path must be text"),
    }
}
fn create_directory_tree(path: &Path) -> Result<()> {
    let mut directory = std::fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o755);
    }
    directory.create(path)?;
    Ok(())
}
struct DirectoryListing {
    path: PathBuf,
    entries: Vec<std::fs::DirEntry>,
    names: Vec<String>,
}
impl DirectoryListing {
    fn read(path: PathBuf) -> Result<Self> {
        let entries = std::fs::read_dir(&path)?.collect::<std::io::Result<Vec<_>>>()?;
        let names = entries
            .iter()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != ".git")
            .collect();
        Ok(Self {
            path,
            entries,
            names,
        })
    }
    /// With `tracked` (names git tracks), each entry says whether it is one.
    fn finish(
        self,
        ignored: &BTreeSet<String>,
        include_ignored: bool,
        tracked: Option<&BTreeSet<String>>,
    ) -> Result<Value> {
        let mut result = Vec::new();
        for entry in self.entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" || ignored.contains(&name) {
                continue;
            }
            let is_dir = entry.file_type()?.is_dir()
                || std::fs::metadata(entry.path()).is_ok_and(|m| m.is_dir());
            let mut row = json!({"name":name,"path":entry.path(),"isDir":is_dir});
            if let Some(tracked) = tracked {
                row["tracked"] = json!(tracked.contains(&name));
            }
            result.push(row);
        }
        result.sort_by(|a, b| {
            b["isDir"]
                .as_bool()
                .cmp(&a["isDir"].as_bool())
                .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
        });
        Ok(json!({"path":self.path,"entries":result,"includeIgnored":include_ignored}))
    }
}
pub fn read(path: &Path) -> Result<Value> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        bail!("not a regular file: {}", path.display());
    }
    const MAX: usize = 5 * 1024 * 1024;
    if meta.len() > MAX as u64 {
        bail!("file is {} bytes (max {MAX})", meta.len());
    }
    let bytes = bounded_bytes(path, MAX)?;
    if bytes.contains(&0) {
        bail!("file appears to be binary");
    }
    let contents = String::from_utf8(bytes).map_err(|_| anyhow!("file is not valid UTF-8"))?;
    Ok(json!({"path":path,"contents":contents,"size":meta.len()}))
}
pub const GIT_NO_EXEC: &[&str] = &[
    "core.fsmonitor=",
    "core.pager=cat",
    "core.sshCommand=",
    "core.askPass=",
    "core.editor=",
    "core.alternateRefsCommand=",
    "core.gitProxy=",
    "credential.helper=",
    "sequence.editor=",
    "uploadpack.packObjectsHook=",
];
async fn git_ignored_async(path: &Path, names: &[String], git: GitCommand) -> BTreeSet<String> {
    if names.is_empty() {
        return BTreeSet::new();
    }
    let bytes = names.join("\0").into_bytes();
    let mut command = git();
    command.current_dir(path);
    for pair in GIT_NO_EXEC {
        command.args(["-c", pair]);
    }
    command.args([
        "-c",
        "core.quotePath=false",
        "check-ignore",
        "-z",
        "--stdin",
    ]);
    let Ok(output) = crate::services::platform::owned_process::capture_input(
        &mut command,
        &bytes,
        16 * 1024 * 1024,
        1024 * 1024,
        std::time::Duration::from_secs(5),
    )
    .await
    else {
        return BTreeSet::new();
    };
    if !output.status.success() && output.status.code() != Some(1) {
        return BTreeSet::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
fn git_ignored(path: &Path, names: &[String]) -> BTreeSet<String> {
    if names.is_empty() {
        return BTreeSet::new();
    }
    let path = path.to_owned();
    let names = names.to_vec();
    block_on_git(async move {
        git_ignored_async(
            &path,
            &names,
            Arc::new(|| tokio::process::Command::new("git")),
        )
        .await
    })
    .unwrap_or_default()
}
/// The names in `path` that git tracks: tracked files, and folders holding
/// one. None outside a repository or when git cannot answer.
async fn git_tracked_async(path: &Path, git: GitCommand) -> Option<BTreeSet<String>> {
    let mut command = git();
    command.current_dir(path);
    for pair in GIT_NO_EXEC {
        command.args(["-c", pair]);
    }
    command.args(["-c", "core.quotePath=false", "ls-files", "-z"]);
    let output = crate::services::platform::owned_process::capture_limits(
        &mut command,
        64 * 1024 * 1024,
        1024 * 1024,
        std::time::Duration::from_secs(5),
    )
    .await
    .ok()?;
    if !output.status.success() {
        return None;
    }
    // Paths are relative to `path` and always `/`-separated.
    Some(
        String::from_utf8_lossy(&output.stdout)
            .split('\0')
            .filter_map(|p| p.split('/').next())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}
fn git_tracked(path: &Path) -> Option<Arc<BTreeSet<String>>> {
    let path = path.to_owned();
    block_on_git(async move {
        git_tracked_cached(&path, Arc::new(|| tokio::process::Command::new("git"))).await
    })
    .flatten()
}

/// `ls-files` lists the whole subtree, so a file tree expanding folder by
/// folder in a large repository re-lists it on every click. The answer only
/// changes with the index, so reuse it briefly while the index is unchanged.
const TRACKED_TTL: std::time::Duration = std::time::Duration::from_secs(10);
type IndexStamp = (PathBuf, u64, std::time::SystemTime);
type TrackedEntry = (IndexStamp, std::time::Instant, Arc<BTreeSet<String>>);
static TRACKED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, TrackedEntry>>,
> = std::sync::LazyLock::new(Default::default);

async fn git_tracked_cached(path: &Path, git: GitCommand) -> Option<Arc<BTreeSet<String>>> {
    let stamp = {
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || index_stamp(&path))
            .await
            .ok()
            .flatten()
    };
    if let Some(stamp) = &stamp
        && let Some((cached, at, names)) = TRACKED.lock().unwrap().get(path)
        && cached == stamp
        && at.elapsed() < TRACKED_TTL
    {
        return Some(names.clone());
    }
    let names = Arc::new(git_tracked_async(path, git).await?);
    if let Some(stamp) = stamp {
        let mut cache = TRACKED.lock().unwrap();
        cache.retain(|_, (_, at, _)| at.elapsed() < TRACKED_TTL);
        if cache.len() < 256 {
            cache.insert(
                path.to_owned(),
                (stamp, std::time::Instant::now(), names.clone()),
            );
        }
    }
    Some(names)
}

/// The index file governing `path`, with its size and mtime. None when it
/// cannot be found, which simply disables the cache.
fn index_stamp(path: &Path) -> Option<IndexStamp> {
    let dot = path
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|dot| dot.symlink_metadata().is_ok())?;
    let git_dir = if dot.is_dir() {
        dot
    } else {
        let text = std::fs::read_to_string(&dot).ok()?;
        let target = PathBuf::from(text.strip_prefix("gitdir:")?.trim());
        dot.parent()?.join(target)
    };
    let index = git_dir.join("index");
    let metadata = std::fs::metadata(&index).ok()?;
    Some((index, metadata.len(), metadata.modified().ok()?))
}
/// Preserve the public synchronous API, including calls from inside Tokio.
fn block_on_git<T: Send + 'static>(
    future: impl std::future::Future<Output = T> + Send + 'static,
) -> Option<T> {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        Some(runtime.block_on(future))
    })
    .join()
    .ok()
    .flatten()
}

/// Bound the bytes actually read, and prove the opened regular file is still
/// the selected object. Nonblocking opens also refuse FIFO replacement races.
pub(crate) fn bounded_bytes(path: &Path, limit: usize) -> Result<Vec<u8>> {
    if !std::fs::metadata(path)?.is_file() {
        bail!("choose a regular file");
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > limit as u64 {
        bail!("choose an unchanged regular file up to {limit} bytes");
    }
    let current = options.open(path)?;
    if file_identity(&file)? != file_identity(&current)? || paths::canonicalize(path)? != path {
        bail!("selected file changed before reading");
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        bail!("file exceeds {limit} bytes");
    }
    Ok(bytes)
}
#[cfg(unix)]
pub(crate) fn file_identity(file: &std::fs::File) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok((m.dev(), m.ino()))
}
#[cfg(windows)]
pub(crate) fn file_identity(file: &std::fs::File) -> Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok((
        info.dwVolumeSerialNumber as u64,
        ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
    ))
}
#[cfg(not(any(unix, windows)))]
pub(crate) fn file_identity(_: &std::fs::File) -> Result<(u64, u64)> {
    bail!("file identity unavailable on this platform")
}
#[cfg(all(test, unix))]
mod read_tests {
    use super::*;
    #[test]
    fn file_creation_permissions_are_checked_in_an_isolated_process() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD: &str = "WKS_FS_MODE_TEST_ROOT";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            std::env::set_current_dir(&root).unwrap();
            unsafe {
                libc::umask(0);
            }
            let file = root.join("new/child/file");
            call("fs.write", json!({"path":file,"contents":"first"}), &root).unwrap();
            for directory in [root.join("new"), root.join("new/child")] {
                assert_eq!(
                    std::fs::metadata(directory).unwrap().permissions().mode() & 0o777,
                    0o755
                );
            }
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o644
            );
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o751)).unwrap();
            call("fs.write", json!({"path":file,"contents":"second"}), &root).unwrap();
            assert_eq!(
                std::fs::metadata(file).unwrap().permissions().mode() & 0o777,
                0o751
            );
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "services::workspace::files::read_tests::file_creation_permissions_are_checked_in_an_isolated_process", "--nocapture"])
            .env(CHILD, root.path()).output().unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    #[test]
    fn named_pipe_is_refused_before_a_blocking_open() {
        use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
        let root = tempfile::tempdir().unwrap();
        let pipe = root.path().join("fifo");
        let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let selected = pipe.clone();
        let reader = std::thread::spawn(move || {
            let _ = tx.send(read(&selected));
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(1));
        // Release a regressed blocking reader before failing so the test itself
        // cannot leave a stuck thread in the shared library suite.
        let writer = if result.is_err() {
            std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&pipe)
                .ok()
        } else {
            None
        };
        reader.join().unwrap();
        drop(writer);
        assert!(result.expect("fs.read blocked on a FIFO").is_err());
    }
}

#[cfg(all(test, unix))]
mod listing_process_tests {
    use super::*;
    use crate::Options;
    use crate::{Hub, client::Client};
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    #[tokio::test]
    async fn actual_ignore_process_receives_all_guard_args_and_nul_delimited_names() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_owned();
        let git: GitCommand = Arc::new(|| {
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args([
                "-c",
                "printf '%s\\0' \"$@\" > argv; cat > stdin; printf 'ignored\\0'",
                "git-spy",
            ]);
            command
        });
        let names = ["ignored".to_owned(), "é\nfile".into()];
        let ignored = git_ignored_async(&dir, &names, git).await;
        assert_eq!(ignored, ["ignored".to_owned()].into());
        let argv = std::fs::read(dir.join("argv")).unwrap();
        let args: Vec<_> = argv
            .split(|b| *b == 0)
            .filter(|b| !b.is_empty())
            .map(|b| std::str::from_utf8(b).unwrap())
            .collect();
        let expected: Vec<_> = GIT_NO_EXEC
            .iter()
            .flat_map(|key| ["-c", *key])
            .chain([
                "-c",
                "core.quotePath=false",
                "check-ignore",
                "-z",
                "--stdin",
            ])
            .collect();
        assert_eq!(args, expected);
        assert_eq!(
            std::fs::read(dir.join("stdin")).unwrap(),
            names.join("\0").as_bytes()
        );
    }
    #[tokio::test]
    async fn tracked_names_are_reused_until_the_index_changes() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("repo");
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join(".git/index"), "one").unwrap();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = runs.clone();
        let git: GitCommand = Arc::new(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args(["-c", r"printf 'a.txt\0deep/b.rs\0'"]);
            command
        });
        let runs = || runs.load(std::sync::atomic::Ordering::SeqCst);
        let first = git_tracked_cached(&dir, git.clone()).await.unwrap();
        assert_eq!(*first, BTreeSet::from(["a.txt".into(), "deep".into()]));
        let again = git_tracked_cached(&dir, git.clone()).await.unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(runs(), 1);
        std::fs::write(dir.join(".git/index"), "two!").unwrap();
        git_tracked_cached(&dir, git.clone()).await.unwrap();
        assert_eq!(runs(), 2, "index change must re-list");
        // Each directory is its own listing.
        git_tracked_cached(&dir.join("src"), git.clone())
            .await
            .unwrap();
        assert_eq!(runs(), 3);
        // A worktree's .git file points at the governing index.
        let linked = root.path().join("linked");
        std::fs::create_dir_all(&linked).unwrap();
        std::fs::write(linked.join(".git"), "gitdir: ../repo/.git\n").unwrap();
        assert_eq!(
            index_stamp(&linked).unwrap().0,
            linked.join("../repo/.git/index")
        );
    }
    #[tokio::test]
    async fn async_listing_preserves_ignore_status_directory_order_and_fallback() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("folder")).unwrap();
        std::fs::create_dir(root.path().join(".git")).unwrap();
        std::fs::write(root.path().join("ignored"), "").unwrap();
        std::fs::write(root.path().join("visible"), "").unwrap();
        for status in [0, 1, 2] {
            let git: GitCommand = Arc::new(move || {
                let mut command = tokio::process::Command::new("/bin/sh");
                command.args([
                    "-c",
                    &format!("cat >/dev/null; printf 'ignored\\0'; exit {status}"),
                ]);
                command
            });
            let mut options = Options::default();
            install_with_git(options.registrar(), root.path().into(), git);
            let hub = Hub::start(options).unwrap();
            hub.ready().await.unwrap();
            let client = Client::connect(&hub.handle()).await.unwrap();
            let result = client
                .call("fs.listEntries", json!({"path":root.path()}))
                .await
                .unwrap();
            let names: Vec<_> = result["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["name"].as_str().unwrap())
                .collect();
            assert_eq!(
                names,
                if status == 2 {
                    vec!["folder", "ignored", "visible"]
                } else {
                    vec!["folder", "visible"]
                }
            );
            assert_eq!(result["entries"][0]["isDir"], true);
            assert_eq!(result["includeIgnored"], false);
            // Explicitly including ignored entries never consults git.
            let all = client
                .call(
                    "fs.listEntries",
                    json!({"path":root.path(),"includeIgnored":true}),
                )
                .await
                .unwrap();
            let names: Vec<_> = all["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, vec!["folder", "ignored", "visible"]);
            assert_eq!(all["includeIgnored"], true);
            assert!(
                client
                    .call(
                        "fs.listEntries",
                        json!({"path":root.path(),"includeIgnored":"yes"}),
                    )
                    .await
                    .is_err()
            );
            tokio::task::spawn_blocking(move || hub.shutdown())
                .await
                .unwrap()
                .unwrap();
        }
    }
    #[tokio::test]
    async fn hub_shutdown_cancels_git_ignore_tree_without_inheriting_host_tokens() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("repository");
        std::fs::create_dir(&cwd).unwrap();
        std::fs::write(cwd.join("entry"), "visible").unwrap();
        let executable = root.path().join("fake-git");
        std::fs::write(
            &executable,
            r##"#!/bin/sh
[ -z "${HUB_TOKEN+x}" ] && [ -z "${WKS_MCP_TOKEN+x}" ] && [ -z "${WKS_MCP_HUB_TOKEN+x}" ] || exit 72
[ "$PROVIDER_FIXTURE_KEY" = "retained" ] || exit 73
printf ok > scrubbed
printf '%s' "$$" > leader.pid
trap '' HUP TERM
/bin/sh -c 'trap "" HUP TERM; printf "%s" "$$" > descendant.pid; : > ready; sleep 3; : > escaped' &
wait
"##,
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let before: Vec<_> = claudemon::child_env::HOST_AUTHORITY_KEYS
            .iter()
            .map(|key| std::env::var_os(key))
            .collect();
        let git: GitCommand = Arc::new(move || {
            let mut command = tokio::process::Command::new(&executable);
            for key in claudemon::child_env::HOST_AUTHORITY_KEYS {
                command.env(key, "fixture-host-secret");
            }
            command.env("PROVIDER_FIXTURE_KEY", "retained");
            command
        });
        let mut options = Options::default();
        install_with_git(options.registrar(), root.path().into(), git);
        let hub = Hub::start(options).unwrap();
        hub.ready().await.unwrap();
        let client = Client::connect(&hub.handle()).await.unwrap();
        let selected = cwd.clone();
        let request = tokio::spawn(async move {
            client
                .call("fs.listEntries", json!({"path":selected}))
                .await
        });
        let ready = tokio::time::timeout(Duration::from_secs(2), async {
            while !cwd.join("ready").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        // Always stop the hub before asserting readiness, including regression failures.
        tokio::time::timeout(
            Duration::from_secs(3),
            tokio::task::spawn_blocking(move || hub.shutdown()),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        ready.expect("fake Git never reached the owned command phase");
        assert_eq!(std::fs::read_to_string(cwd.join("scrubbed")).unwrap(), "ok");
        assert!(request.await.unwrap().is_err());
        let descendant: i32 = std::fs::read_to_string(cwd.join("descendant.pid"))
            .unwrap()
            .parse()
            .unwrap();
        let stopped = || {
            #[cfg(target_os = "linux")]
            {
                let Ok(stat) = std::fs::read_to_string(format!("/proc/{descendant}/stat")) else {
                    return true;
                };
                return stat
                    .rsplit_once(") ")
                    .is_some_and(|(_, tail)| tail.starts_with('Z'));
            }
            #[cfg(not(target_os = "linux"))]
            {
                (unsafe { libc::kill(descendant, 0) }) != 0
            }
        };
        tokio::time::timeout(Duration::from_secs(1), async {
            while !stopped() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Git descendant outlived hub cancellation");
        tokio::time::sleep(Duration::from_millis(3200)).await;
        assert!(
            !cwd.join("escaped").exists(),
            "cancelled Git child performed its delayed side effect"
        );
        assert!(
            before
                == claudemon::child_env::HOST_AUTHORITY_KEYS
                    .iter()
                    .map(|key| std::env::var_os(key))
                    .collect::<Vec<_>>(),
            "parent authority environment changed"
        );
    }
}
