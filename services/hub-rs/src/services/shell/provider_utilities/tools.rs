use serde_json::Value;
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};
pub fn on_path(binary: &str) -> Option<PathBuf> {
    let path = Path::new(binary);
    if path.components().count() > 1 {
        return path.is_file().then(|| path.to_path_buf());
    }
    let names = if cfg!(windows) {
        let mut names = std::env::var("PATHEXT")
            .unwrap_or(".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|s| !s.is_empty())
            .map(|ext| format!("{binary}{}", ext.to_lowercase()))
            .collect::<Vec<_>>();
        names.push(binary.into());
        names
    } else {
        vec![binary.into()]
    };
    std::env::split_paths(&claudemon::search_path::current())
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| path.is_file())
}
/// npm's Windows command shim is never a shell boundary for prompt/model text.
/// Resolve only the provider's declared package entrypoint in that installation.
pub fn launcher(provider: &str, binary: &Path) -> anyhow::Result<Vec<String>> {
    let extension = binary.extension().and_then(OsStr::to_str).unwrap_or("");
    if !extension.eq_ignore_ascii_case("cmd") && !extension.eq_ignore_ascii_case("bat") {
        return Ok(vec![binary.to_string_lossy().into_owned()]);
    }
    let package = match provider {
        "claude" => "@anthropic-ai/claude-code",
        "codex" => "@openai/codex",
        "copilot" => "@github/copilot",
        "opencode" => "opencode-ai",
        "pi" => "@earendil-works/pi-coding-agent",
        _ => anyhow::bail!("unknown provider launcher"),
    };
    let directory = binary
        .parent()
        .ok_or_else(|| anyhow::anyhow!("launcher directory missing"))?;
    let root = directory
        .join("node_modules")
        .join(package)
        .canonicalize()?;
    let metadata = root.join("package.json");
    anyhow::ensure!(
        metadata.metadata()?.len() <= 128 * 1024,
        "launcher metadata too large"
    );
    let value: Value = serde_json::from_slice(&std::fs::read(metadata)?)?;
    anyhow::ensure!(value["name"] == package, "launcher package mismatch");
    let entry = value["bin"]
        .as_str()
        .or_else(|| value["bin"][provider].as_str())
        .ok_or_else(|| anyhow::anyhow!("provider entrypoint missing"))?;
    let script = root.join(entry).canonicalize()?;
    let extension = script.extension().and_then(OsStr::to_str);
    anyhow::ensure!(
        script.starts_with(&root)
            && script.is_file()
            && matches!(extension, Some("js" | "mjs" | "cjs" | "exe")),
        "unsupported provider entrypoint"
    );
    // Claude Code's package carries the program itself.
    if extension == Some("exe") {
        return Ok(vec![script.to_string_lossy().into_owned()]);
    }
    let sibling = directory.join("node.exe");
    let node = if sibling.is_file() {
        sibling
    } else {
        on_path("node").ok_or_else(|| anyhow::anyhow!("Node runtime missing"))?
    };
    anyhow::ensure!(
        !matches!(
            node.extension().and_then(OsStr::to_str),
            Some("cmd" | "bat")
        ),
        "native Node runtime required"
    );
    Ok(vec![
        node.to_string_lossy().into_owned(),
        script.to_string_lossy().into_owned(),
    ])
}
