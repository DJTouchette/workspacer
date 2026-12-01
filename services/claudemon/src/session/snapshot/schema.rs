//! `contracts/schemas/session-snapshot.schema.json` against the golden snapshots.
//!
//! claudemon has no JSON Schema dependency, so this is a deliberately small
//! validator for the subset of draft 2020-12 the schema uses: `type`,
//! `required`, `properties`, `items`, `enum`, `const`, `oneOf`, `minimum`,
//! local `$ref`, and `additionalProperties: true`. Any other keyword fails
//! the test, so the schema cannot grow a rule nothing checks.
//!
//! Goldens are validated strictly: a key the schema does not declare is an
//! error here, so the schema documents everything the engine publishes, while
//! clients still read it with `additionalProperties: true`.

use serde_json::Value;

const SCHEMA: &str = include_str!("../../../../../contracts/schemas/session-snapshot.schema.json");
const CASES: &str = include_str!("../../../../../contracts/schemas/session-snapshot-cases.json");

/// Annotation keywords: carried for readers, no assertion.
const ANNOTATIONS: &[&str] = &[
    "$schema",
    "$id",
    "$defs",
    "$comment",
    "title",
    "description",
    "format",
    "examples",
];

struct Validator<'s> {
    root: &'s Value,
    /// Reject keys an object schema with `properties` does not declare.
    strict: bool,
}

impl<'s> Validator<'s> {
    fn resolve(&self, reference: &str) -> &'s Value {
        if reference == "#" {
            return self.root;
        }
        let name = reference
            .strip_prefix("#/$defs/")
            .unwrap_or_else(|| panic!("unsupported $ref {reference}"));
        self.root["$defs"]
            .get(name)
            .unwrap_or_else(|| panic!("dangling $ref {reference}"))
    }

    fn errors(&self, schema: &Value, value: &Value) -> Vec<String> {
        let mut errors = Vec::new();
        self.check(schema, value, "", &mut errors);
        errors
    }

    fn check(&self, schema: &Value, value: &Value, at: &str, errors: &mut Vec<String>) {
        let schema = schema
            .as_object()
            .unwrap_or_else(|| panic!("schema at {at:?} is not an object"));
        for (keyword, rule) in schema {
            match keyword.as_str() {
                k if ANNOTATIONS.contains(&k) => {}
                "additionalProperties" => {
                    assert_eq!(rule, &Value::Bool(true), "clients are lenient: only `true`")
                }
                "$ref" => self.check(self.resolve(rule.as_str().unwrap()), value, at, errors),
                "type" => {
                    let types: Vec<&str> = match rule {
                        Value::String(t) => vec![t.as_str()],
                        Value::Array(ts) => ts.iter().map(|t| t.as_str().unwrap()).collect(),
                        _ => panic!("bad type at {at:?}"),
                    };
                    if !types.iter().any(|t| has_type(value, t)) {
                        errors.push(format!("{at}: {value} is not {types:?}"));
                    }
                }
                "enum" => {
                    if !rule.as_array().unwrap().contains(value) {
                        errors.push(format!("{at}: {value} not in {rule}"));
                    }
                }
                "const" => {
                    if rule != value {
                        errors.push(format!("{at}: {value} != {rule}"));
                    }
                }
                "minimum" => {
                    if value.as_f64().is_some_and(|n| n < rule.as_f64().unwrap()) {
                        errors.push(format!("{at}: {value} < {rule}"));
                    }
                }
                "required" => {
                    if let Some(object) = value.as_object() {
                        for key in rule.as_array().unwrap() {
                            let key = key.as_str().unwrap();
                            if !object.contains_key(key) {
                                errors.push(format!("{at}: missing {key}"));
                            }
                        }
                    }
                }
                "properties" => {
                    let declared = rule.as_object().unwrap();
                    if let Some(object) = value.as_object() {
                        for (key, field) in object {
                            match declared.get(key) {
                                Some(sub) => self.check(sub, field, &format!("{at}/{key}"), errors),
                                None if self.strict => {
                                    errors.push(format!("{at}: undeclared key {key}"))
                                }
                                None => {}
                            }
                        }
                    }
                }
                "items" => {
                    if let Some(items) = value.as_array() {
                        for (i, item) in items.iter().enumerate() {
                            self.check(rule, item, &format!("{at}/{i}"), errors);
                        }
                    }
                }
                "oneOf" => {
                    let passing = rule
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|sub| self.errors(sub, value).is_empty())
                        .count();
                    if passing != 1 {
                        errors.push(format!("{at}: {passing} oneOf branches match {value}"));
                    }
                }
                other => panic!("unsupported schema keyword {other:?} at {at:?}"),
            }
        }
    }
}

fn has_type(value: &Value, ty: &str) -> bool {
    match ty {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|n| n.fract() == 0.0)
        }
        other => panic!("unknown JSON type {other:?}"),
    }
}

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
