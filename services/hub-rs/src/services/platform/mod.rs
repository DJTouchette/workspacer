//! Platform: the shared technical kernel every hub context builds on. It is
//! not a bounded context: it owns no glossary term and no bus namespace, and
//! registers no handlers.
//!
//! - `paths`: path normalization, containment and comparison for the host OS.
//! - `state_paths`: where hub state lives on disk.
//! - `atomic_persist` and [`atomic_json`]: crash-safe writes of state files.
//! - `secrets`: recognising credentials in text the hub is about to keep.
//! - `owned_process`: child processes the hub owns, with bounded output.
pub(crate) mod atomic_persist;
pub(crate) mod owned_process;
pub mod paths;
pub(crate) mod secrets;
pub(crate) mod state_paths;

/// Write `value` as one JSON document to `path` atomically (temp file in the
/// same directory, fsync, rename). `private` makes the file owner-only.
pub(crate) fn atomic_json(
    path: &std::path::Path,
    value: &serde_json::Value,
    private: bool,
) -> anyhow::Result<()> {
    // Serialized in memory and written once: serde writes token by token, and
    // straight to an unbuffered file that is a syscall each, which took about
    // a second per save of a 2 MB launch journal on Windows.
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    atomic_bytes(path, &bytes, private)
}

/// [`atomic_json`] for a document the caller already serialized.
pub(crate) fn atomic_bytes(
    path: &std::path::Path,
    bytes: &[u8],
    private: bool,
) -> anyhow::Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(if private {
                0o600
            } else {
                0o644
            }))?;
    }
    #[cfg(not(unix))]
    let _ = private;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    atomic_persist::persist(file, path)?;
    Ok(())
}

/// Run blocking file work without stalling the async worker it is called
/// from: on a multi-thread runtime the worker's other tasks move to another
/// thread for the duration. Unlike `spawn_blocking` the work is not a
/// separate task, so a dropped caller can never leave it half applied, and it
/// may borrow. Anywhere else (a current-thread runtime, no runtime, a blocking
/// thread) it simply runs.
pub(crate) fn blocking<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}
