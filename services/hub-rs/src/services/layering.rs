//! Source scans that hold the context map's dependency directions (domain
//! model, sections 3 and 6). Sessions and Launch reach Fleet only through
//! the ports they own (`sessions::fleet_hooks`, `launch::fleet_hooks`), never
//! through Fleet's modules; Fleet depends on Launch, not the other way round.
use regex::Regex;
use std::path::{Path, PathBuf};

/// Every `.rs` file under `dir`, test files excluded.
fn production_sources(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                if name != "tests" {
                    pending.push(path);
                }
            } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// `source` without comments and without `#[cfg(test)]` items (a `mod x;`
/// line or a braced block).
fn production_code(source: &str) -> String {
    let comments = Regex::new(r"(?s)/\*.*?\*/|//[^\n]*").unwrap();
    let source = comments.replace_all(source, "");
    let mut out = String::new();
    let mut rest: &str = &source;
    while let Some(at) = rest.find("#[cfg(test)]") {
        out.push_str(&rest[..at]);
        let item = &rest[at + "#[cfg(test)]".len()..];
        let (semi, brace) = (item.find(';'), item.find('{'));
        let end = match (semi, brace) {
            (Some(semi), Some(brace)) if semi < brace => semi + 1,
            (_, Some(brace)) => {
                let mut depth = 0usize;
                let mut end = item.len();
                for (index, ch) in item[brace..].char_indices() {
                    match ch {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = brace + index + 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                end
            }
            (Some(semi), None) => semi + 1,
            (None, None) => item.len(),
        };
        rest = &item[end..];
    }
    out.push_str(rest);
    out
}

/// A path naming a module of the `to` context.
fn context_path(to: &str) -> Regex {
    Regex::new(&format!(
        r"services::{to}\b|super::super::{to}\b|\bsuper::{to}\b|services::\{{[^}}]*\b{to}\b"
    ))
    .unwrap()
}

/// Each `file:line` under `from` whose production code names a module of
/// the `to` context, by any path form (`crate::services::to`, a grouped
/// `services::{to::…}` import, `super::to` from the context's `mod.rs`, or
/// `super::super::to`).
fn references(from: &str, to: &str) -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/services");
    let paths = context_path(to);
    let mut found = Vec::new();
    for file in production_sources(&root.join(from)) {
        let code = production_code(&std::fs::read_to_string(&file).unwrap());
        for hit in paths.find_iter(&code) {
            let line = code[..hit.start()].matches('\n').count() + 1;
            found.push(format!(
                "{}:~{line}: {}",
                file.strip_prefix(&root).unwrap().display(),
                hit.as_str()
            ));
        }
    }
    found
}

#[test]
fn sessions_does_not_depend_on_fleet() {
    let found = references("sessions", "fleet");
    assert!(
        found.is_empty(),
        "Sessions must reach Fleet through `sessions::fleet_hooks::FleetHooks` \
         (implemented in `fleet::hooks`), not by naming Fleet's modules:\n{}",
        found.join("\n")
    );
}

#[test]
fn launch_does_not_depend_on_fleet() {
    let found = references("launch", "fleet");
    assert!(
        found.is_empty(),
        "Launch must reach Fleet through the ports it owns in \
         `launch::fleet_hooks` (implemented in `fleet::hooks`), not by naming \
         Fleet's modules; Fleet depends on Launch:\n{}",
        found.join("\n")
    );
}

#[test]
fn the_scan_sees_grouped_imports_and_skips_test_code() {
    let code = production_code(
        "use crate::services::{fleet::wakes, launch};\n\
         // crate::services::fleet in a comment\n\
         #[cfg(test)]\nmod tests { use crate::services::fleet::x; }\n\
         #[cfg(test)]\n#[path = \"t.rs\"]\nmod t;\nfn after() {}\n",
    );
    assert!(code.contains("services::{fleet::wakes"));
    assert!(!code.contains("comment"));
    assert!(!code.contains("fleet::x"));
    assert!(code.contains("fn after"));
}

#[test]
fn the_scan_sees_super_paths_and_not_a_port_named_after_the_context() {
    let fleet = context_path("fleet");
    for hit in [
        "use super::fleet::wakes;",
        "super::super::fleet::task_store::manager(x)",
        "crate::services::fleet::hooks",
        "use crate::services::{\n    accounts::x,\n    fleet::task_store,\n};",
    ] {
        assert!(fleet.is_match(hit), "{hit}");
    }
    for miss in [
        "use super::fleet_hooks::DispatchAdmission;",
        "crate::services::launch::fleet_hooks::{DispatchAdmission, WorkflowClaim}",
        "use crate::services::{\n    launch::fleet_hooks::{LaunchLineage},\n};",
        "let fleet = spawn_plan::Lineage::default();",
    ] {
        assert!(!fleet.is_match(miss), "{miss}");
    }
}
