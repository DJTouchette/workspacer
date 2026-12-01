//! Generator and drift check for `src/vocabulary.rs`.
//!
//! The method and event consts are generated from the Hub's published
//! vocabulary, `services/hub-rs/assets/hub-vocabulary.json`. This test renders
//! the file from that JSON and fails if the checked-in copy differs. To
//! regenerate after the vocabulary changes, run from `crates/workspacer-kernel`:
//!
//! ```text
//! UPDATE_KERNEL_VOCABULARY=1 cargo test --test vocabulary
//! ```

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::PathBuf;

use serde_json::Value;

const REGENERATE: &str =
    "`UPDATE_KERNEL_VOCABULARY=1 cargo test --test vocabulary` in `crates/workspacer-kernel`";

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn vocabulary_json() -> Value {
    let path = manifest_dir().join("../../services/hub-rs/assets/hub-vocabulary.json");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

/// `claude.profiles.add` → `CLAUDE_PROFILES_ADD`, `agents.clearGoal` →
/// `AGENTS_CLEAR_GOAL`, `agent.state_changed` → `AGENT_STATE_CHANGED`.
fn screaming_snake(dotted: &str) -> String {
    let mut out = String::with_capacity(dotted.len() + 8);
    let mut prev: Option<char> = None;
    for c in dotted.chars() {
        match c {
            '.' | '_' | '-' => out.push('_'),
            c if c.is_ascii_uppercase() => {
                if prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit()) {
                    out.push('_');
                }
                out.push(c);
            }
            c if c.is_ascii_alphanumeric() => out.push(c.to_ascii_uppercase()),
            other => panic!("unexpected character {other:?} in vocabulary name {dotted:?}"),
        }
        prev = Some(c);
    }
    out
}

fn strings(doc: &Value, key: &str) -> Vec<String> {
    doc[key]
        .as_array()
        .unwrap_or_else(|| panic!("hub-vocabulary.json: `{key}` is not an array"))
        .iter()
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Object(o) => o
                .get("Pattern")
                .and_then(Value::as_str)
                .unwrap_or_else(|| panic!("`{key}` entry has no string Pattern: {v}"))
                .to_owned(),
            other => panic!("unexpected `{key}` entry: {other}"),
        })
        .collect()
}

struct Const {
    name: String,
    value: String,
    source: String,
}

fn method_consts(methods: &[String]) -> Vec<Const> {
    methods
        .iter()
        .map(|m| Const {
            name: screaming_snake(m),
            value: m.clone(),
            source: m.clone(),
        })
        .collect()
}

fn event_consts(topics: &[String]) -> Vec<Const> {
    topics
        .iter()
        .map(|t| match t.strip_suffix(".*") {
            Some(prefix) => Const {
                name: format!("{}_PREFIX", screaming_snake(prefix)),
                value: format!("{prefix}."),
                source: t.clone(),
            },
            None => {
                assert!(!t.contains('*'), "unsupported topic wildcard in {t:?}");
                Const {
                    name: screaming_snake(t),
                    value: t.clone(),
                    source: t.clone(),
                }
            }
        })
        .collect()
}

fn assert_unique(kind: &str, consts: &[Const]) {
    let mut seen = BTreeSet::new();
    for c in consts {
        assert!(
            seen.insert(c.name.as_str()),
            "two {kind} map to the const name {}; extend screaming_snake to disambiguate",
            c.name
        );
    }
}

fn render(doc: &Value) -> String {
    let methods = strings(doc, "methods");
    let topics = strings(doc, "topics");
    let version = doc["version"]
        .as_u64()
        .expect("hub-vocabulary.json: numeric `version`");
    let method_consts = method_consts(&methods);
    let event_consts = event_consts(&topics);
    assert_unique("methods", &method_consts);
    assert_unique("event topics", &event_consts);

    let mut out = String::new();
    let w = &mut out;
    writeln!(w, "//! Bus method and event-topic names, generated from").unwrap();
    writeln!(w, "//! `services/hub-rs/assets/hub-vocabulary.json`.").unwrap();
    writeln!(w, "//!").unwrap();
    writeln!(w, "//! GENERATED FILE, DO NOT EDIT. Regenerate with").unwrap();
    writeln!(w, "//! {REGENERATE}.").unwrap();
    writeln!(w).unwrap();
    writeln!(
        w,
        "/// The `version` of the vocabulary file these consts come from."
    )
    .unwrap();
    writeln!(w, "pub const VOCABULARY_VERSION: u64 = {version};").unwrap();
    writeln!(w).unwrap();
    writeln!(w, "/// Every bus method, in vocabulary order.").unwrap();
    writeln!(w, "pub const ALL_METHODS: &[&str] = &[").unwrap();
    for c in &method_consts {
        writeln!(w, "    methods::{},", c.name).unwrap();
    }
    writeln!(w, "];").unwrap();
    writeln!(w).unwrap();
    writeln!(
        w,
        "/// Every event topic pattern, verbatim and in vocabulary order. A"
    )
    .unwrap();
    writeln!(w, "/// trailing `*` matches any suffix.").unwrap();
    writeln!(w, "pub const ALL_TOPICS: &[&str] = &[").unwrap();
    for t in &topics {
        writeln!(w, "    {t:?},").unwrap();
    }
    writeln!(w, "];").unwrap();
    writeln!(w).unwrap();
    writeln!(w, "/// Bus method names (`namespace.verb`).").unwrap();
    writeln!(w, "pub mod methods {{").unwrap();
    for c in &method_consts {
        writeln!(w, "    /// `{}`", c.source).unwrap();
        writeln!(w, "    pub const {}: &str = {:?};", c.name, c.value).unwrap();
    }
    writeln!(w, "}}").unwrap();
    writeln!(w).unwrap();
    writeln!(
        w,
        "/// Event topic names. A wildcard topic `a.b.*` becomes `A_B_PREFIX`"
    )
    .unwrap();
    writeln!(w, "/// holding `a.b.`, to build or match a concrete topic.").unwrap();
    writeln!(w, "pub mod events {{").unwrap();
    for c in &event_consts {
        writeln!(w, "    /// `{}`", c.source).unwrap();
        writeln!(w, "    pub const {}: &str = {:?};", c.name, c.value).unwrap();
    }
    writeln!(w, "}}").unwrap();
    out
}

#[test]
fn vocabulary_consts_match_hub_vocabulary_json() {
    let expected = render(&vocabulary_json());
    let path = manifest_dir().join("src/vocabulary.rs");
    if std::env::var_os("UPDATE_KERNEL_VOCABULARY").is_some() {
        std::fs::write(&path, &expected)
            .unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
        return;
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "src/vocabulary.rs is out of date with services/hub-rs/assets/hub-vocabulary.json.\n\
         Regenerate it with: {REGENERATE}"
    );
}

#[test]
fn compiled_consts_match_the_json() {
    if std::env::var_os("UPDATE_KERNEL_VOCABULARY").is_some() {
        // This binary was compiled from the file being rewritten; the next
        // plain run checks the regenerated consts.
        return;
    }
    let doc = vocabulary_json();
    let methods = strings(&doc, "methods");
    let topics = strings(&doc, "topics");
    assert_eq!(
        workspacer_kernel::vocabulary::ALL_METHODS,
        methods.iter().map(String::as_str).collect::<Vec<_>>(),
        "kernel method consts drifted from hub-vocabulary.json; regenerate with: {REGENERATE}"
    );
    assert_eq!(
        workspacer_kernel::vocabulary::ALL_TOPICS,
        topics.iter().map(String::as_str).collect::<Vec<_>>(),
        "kernel event consts drifted from hub-vocabulary.json; regenerate with: {REGENERATE}"
    );
}

/// The Electron app's `desktop.*` namespace is gone (domain model, sections
/// 5 and 8): every method it named was renamed into its owner's namespace,
/// merged or dropped. No method, topic or scope may bring it back.
#[test]
fn no_desktop_namespace_remains() {
    let doc = vocabulary_json();
    let mut names = strings(&doc, "methods");
    names.extend(strings(&doc, "topics"));
    for scope in doc["scopes"].as_object().expect("scopes") {
        names.extend(
            scope
                .1
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
    }
    for topic in doc["topics"].as_array().expect("topics") {
        for key in ["Method", "Publisher"] {
            if let Some(name) = topic[key].as_str() {
                names.push(name.to_owned());
            }
        }
    }
    let desktop: Vec<_> = names.iter().filter(|n| n.starts_with("desktop.")).collect();
    assert!(desktop.is_empty(), "desktop.* names remain: {desktop:?}");
    assert!(workspacer_kernel::vocabulary::ALL_METHODS
        .iter()
        .chain(workspacer_kernel::vocabulary::ALL_TOPICS)
        .all(|name| !name.starts_with("desktop.")));
}

#[test]
fn naming() {
    assert_eq!(screaming_snake("sessions.snapshots"), "SESSIONS_SNAPSHOTS");
    assert_eq!(
        screaming_snake("claude.profiles.add"),
        "CLAUDE_PROFILES_ADD"
    );
    assert_eq!(screaming_snake("agents.clearGoal"), "AGENTS_CLEAR_GOAL");
    assert_eq!(
        screaming_snake("agent.state_changed"),
        "AGENT_STATE_CHANGED"
    );
    assert_eq!(screaming_snake("app.getCwd"), "APP_GET_CWD");
    assert_eq!(
        workspacer_kernel::methods::SESSIONS_SNAPSHOTS,
        "sessions.snapshots"
    );
    assert_eq!(workspacer_kernel::events::PTY_BYTES_PREFIX, "pty.bytes.");
}
