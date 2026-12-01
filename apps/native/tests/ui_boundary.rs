//! Guardrail (`docs/architecture/domain-model.md` §8): the views do not
//! parse the hub's JSON. `wire/` and the contexts read replies into typed
//! values; a non-test file under `src/ui` that names `serde_json` (and so
//! its `Value`) is a reply being read in the wrong place.
//!
//! Test code is exempt: `src/ui/tests.rs`, `src/ui/tests/**` and
//! `#[cfg(test)]` / `#[cfg(all(test, …))]` modules build fixtures from JSON.
use std::path::{Path, PathBuf};

/// Files that still name `serde_json` outside tests, each with the reason it
/// cannot reasonably move. Keep this list short; shrink it, never grow it
/// without a reason a reviewer accepts.
const ALLOWED: &[(&str, &str)] = &[
    (
        "src/ui.rs",
        "caches each session's subagent inventory (`Session::subagents`), which the \
         Session read model still holds as raw JSON until it is typed (§6)",
    ),
    (
        "src/ui/sessions/questions.rs",
        "renders `Session::questions` (AskUserQuestion forms), which the Session read \
         model still holds as raw JSON until it is typed (§6)",
    ),
    (
        "src/ui/kit/syntax.rs",
        "builds gpui-component's highlight theme through that crate's own serde schema; \
         no hub data is read",
    ),
    (
        "src/ui/kit/markdown.rs",
        "renders an arbitrary JSON object an agent wrote into a fenced block as a \
         field list (a JSON viewer for message text), not a hub reply",
    ),
];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "tests") {
                continue;
            }
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("src/ui/tests.rs")
        {
            out.push(path);
        }
    }
}

/// The lines of `source` outside `#[cfg(test)]` / `#[cfg(all(test, …))]`
/// items and outside `//` comments.
fn non_test_lines(source: &str) -> Vec<(usize, &str)> {
    let mut lines = Vec::new();
    let mut skip_depth: Option<i64> = None;
    let mut depth: i64 = 0;
    let mut test_attribute = false;
    for (number, line) in source.lines().enumerate() {
        let trimmed = line.trim_start();
        let opens = line.matches('{').count() as i64;
        let closes = line.matches('}').count() as i64;
        if let Some(start) = skip_depth {
            depth += opens - closes;
            if depth <= start {
                skip_depth = None;
            }
            continue;
        }
        if trimmed.starts_with("#[cfg(test)]") || trimmed.starts_with("#[cfg(all(test") {
            test_attribute = true;
            continue;
        }
        if test_attribute && !trimmed.starts_with("#[") {
            test_attribute = false;
            // The item the attribute gates: skip to its closing brace (or
            // just this line for a one-line item such as `mod tests;`).
            if opens > closes {
                skip_depth = Some(depth);
                depth += opens - closes;
            }
            continue;
        }
        depth += opens - closes;
        if !trimmed.starts_with("//") {
            lines.push((number + 1, line));
        }
    }
    lines
}

#[test]
fn views_do_not_name_serde_json_outside_tests() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = vec![root.join("src/ui.rs")];
    sources(&root.join("src/ui"), &mut files);
    let mut offenders = Vec::new();
    let mut allowed_seen = Vec::new();
    for file in &files {
        let relative = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let source = std::fs::read_to_string(file).unwrap();
        let hits: Vec<String> = non_test_lines(&source)
            .into_iter()
            .filter(|(_, line)| line.contains("serde_json"))
            .map(|(number, line)| format!("{relative}:{number}: {}", line.trim()))
            .collect();
        if hits.is_empty() {
            continue;
        }
        if ALLOWED.iter().any(|(path, _)| *path == relative) {
            allowed_seen.push(relative);
        } else {
            offenders.extend(hits);
        }
    }
    assert!(
        offenders.is_empty(),
        "views read JSON; parse it in wire::dto or the owning context instead:\n{}",
        offenders.join("\n")
    );
    // An allowance that is no longer needed is removed, not kept "just in case".
    for (path, _) in ALLOWED {
        assert!(
            allowed_seen.iter().any(|seen| seen == path),
            "{path} no longer names serde_json; drop it from ALLOWED"
        );
    }
}

#[test]
fn test_modules_are_skipped_and_comments_ignored() {
    let source = "use a::b;\n// serde_json in a comment\n#[cfg(test)]\nmod tests {\n    use serde_json::json;\n    fn f() {\n    }\n}\nfn g() {}\n";
    let lines: Vec<&str> = non_test_lines(source).into_iter().map(|(_, l)| l).collect();
    assert_eq!(lines, ["use a::b;", "fn g() {}"]);
}
