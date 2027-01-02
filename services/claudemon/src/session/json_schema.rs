//! Checks JSON against the schemas in `contracts/schemas`.
//!
//! claudemon has no JSON Schema dependency, so this is a deliberately small
//! validator for the subset of draft 2020-12 they use: `type`, `required`,
//! `properties`, `items`, `enum`, `const`, `oneOf`, `minimum`, local `$ref`,
//! and `additionalProperties: true`. Any other keyword fails the test, so a
//! schema cannot grow a rule nothing checks.

use serde_json::Value;

/// Annotation keywords: carried for readers, no assertion. So is any `x-` one.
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

pub(crate) struct Validator<'s> {
    pub(crate) root: &'s Value,
    /// Reject keys an object schema with `properties` does not declare.
    pub(crate) strict: bool,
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

    pub(crate) fn errors(&self, schema: &Value, value: &Value) -> Vec<String> {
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
                k if ANNOTATIONS.contains(&k) || k.starts_with("x-") => {}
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
