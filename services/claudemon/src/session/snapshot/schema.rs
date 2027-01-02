//! `contracts/schemas/session-snapshot.schema.json` against the golden snapshots.
//!
//! Goldens are validated strictly: a key the schema does not declare is an
//! error here, so the schema documents everything the engine publishes, while
//! clients still read it with `additionalProperties: true`.

use serde_json::Value;

use crate::session::json_schema::Validator;

const SCHEMA: &str = include_str!("../../../../../contracts/schemas/session-snapshot.schema.json");
const CASES: &str = include_str!("../../../../../contracts/schemas/session-snapshot-cases.json");

fn schema() -> Value {
    serde_json::from_str(SCHEMA).unwrap()
}

fn golden_cases() -> Vec<(String, String, Value)> {
    let file: Value = serde_json::from_str(CASES).unwrap();
    assert_eq!(file["schema"], "session-snapshot.schema.json");
    file["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["name"].as_str().unwrap().to_owned(),
                c["surface"].as_str().unwrap().to_owned(),
                c["published"].clone(),
            )
        })
        .collect()
}

/// The schema the snapshot of a golden case should satisfy.
fn target<'s>(schema: &'s Value, surface: &str) -> &'s Value {
    match surface {
        "update" => &schema["$defs"]["sessionUpdateFrame"],
        _ => schema,
    }
}

#[test]
fn every_golden_snapshot_satisfies_the_schema() {
    let schema = schema();
    let strict = Validator {
        root: &schema,
        strict: true,
    };
    let cases = golden_cases();
    assert!(cases.len() >= 20, "golden corpus shrank: {}", cases.len());
    for (name, surface, published) in &cases {
        let errors = strict.errors(target(&schema, surface), published);
        assert!(errors.is_empty(), "{name}: {errors:#?}");
    }
}

/// Every top-level key the schema declares appears in some golden, so the
/// corpus exercises the whole schema and no declared key is stale.
#[test]
fn the_goldens_cover_every_declared_snapshot_key() {
    let schema = schema();
    let mut seen = std::collections::BTreeSet::new();
    for (_, surface, published) in golden_cases() {
        let row = if surface == "update" {
            published["state"].clone()
        } else {
            published
        };
        seen.extend(row.as_object().unwrap().keys().cloned());
    }
    for key in schema["properties"].as_object().unwrap().keys() {
        assert!(seen.contains(key), "no golden publishes {key}");
    }
}

/// The validator really rejects what the schema forbids, and accepts the
/// unknown keys a newer engine may add.
#[test]
fn the_schema_check_rejects_broken_snapshots() {
    let schema = schema();
    let lenient = Validator {
        root: &schema,
        strict: false,
    };
    let (_, _, good) = golden_cases()
        .into_iter()
        .find(|(name, ..)| name == "pending_approval")
        .unwrap();
    assert!(lenient.errors(&schema, &good).is_empty());

    let mut extra = good.clone();
    extra["from_a_newer_engine"] = Value::Bool(true);
    assert!(lenient.errors(&schema, &extra).is_empty(), "lenient");
    let strict = Validator {
        root: &schema,
        strict: true,
    };
    assert!(!strict.errors(&schema, &extra).is_empty(), "strict");

    type Break = (&'static str, fn(&mut Value));
    let broken: [Break; 7] = [
        ("missing session_id", |v| {
            v.as_object_mut().unwrap().remove("session_id");
        }),
        ("missing nullable pending", |v| {
            v.as_object_mut().unwrap().remove("pending");
        }),
        ("unknown mode", |v| v["mode"] = "compacting".into()),
        ("string tool_calls", |v| v["tool_calls"] = "3".into()),
        ("negative tool_calls", |v| v["tool_calls"] = (-1).into()),
        ("unknown pending kind", |v| {
            v["pending"]["kind"] = "form".into()
        }),
        ("null optional key", |v| v["config_root"] = Value::Null),
    ];
    for (what, breaks) in broken {
        let mut value = good.clone();
        breaks(&mut value);
        assert!(!lenient.errors(&schema, &value).is_empty(), "{what}");
    }
}
