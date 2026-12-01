//! Bounded, non-blocking reads of small provider account JSON files.
use serde_json::Value;
use std::{io::Read, path::Path};

pub(crate) fn read(path: &Path) -> Value {
    // A malformed or unreadable credential store is not a positive login.
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NONBLOCK);
    }
    let Ok(file) = open.open(path) else {
        return Value::Null;
    };
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 4 * 1024 * 1024)
    {
        return Value::Null;
    }
    let mut bytes = Vec::new();
    if file
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Value::Null;
    }
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}
