//! A structured result a worker wrote into its message (a fenced
//! `workspacer-result` block, or a fleet report titled "Structured
//! result"): an arbitrary JSON object read into what the result card shows.
//! The JSON is the agent's own text, not a hub reply, so it is read here
//! rather than in `wire/`.
use serde_json::Value;

/// The fields of a result object, as the card lays them out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StructuredResult {
    /// Yes/no and numeric fields, as `(name, value)`: the summary chips.
    pub chips: Vec<(String, String)>,
    /// The other fields as `(name, text)`, caveats first, in the object's
    /// key order otherwise.
    pub sections: Vec<(String, String)>,
    /// The object had no fields at all.
    pub empty: bool,
}

impl StructuredResult {
    /// `raw` read as a JSON object; `None` when it is not one (the card then
    /// shows the original text).
    pub fn parse(raw: &str) -> Option<Self> {
        let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(raw) else {
            return None;
        };
        let caveat = |name: &str| matches!(name, "caveat" | "caveats");
        let scalar = |value: &Value| value.is_boolean() || value.is_number();
        Some(Self {
            chips: fields
                .iter()
                .filter(|(_, value)| scalar(value))
                .map(|(name, value)| {
                    let text = match value.as_bool() {
                        Some(true) => "Yes".into(),
                        Some(false) => "No".into(),
                        None => value.to_string(),
                    };
                    (name.clone(), text)
                })
                .collect(),
            // Caveats are always visible; arbitrary schema fields remain readable.
            sections: fields
                .iter()
                .filter(|(name, _)| caveat(name))
                .chain(
                    fields
                        .iter()
                        .filter(|(name, value)| !caveat(name) && !scalar(value)),
                )
                .map(|(name, value)| (name.clone(), field_text(value)))
                .collect(),
            empty: fields.is_empty(),
        })
    }

    /// Whether a section is a caveat.
    pub fn is_caveat(name: &str) -> bool {
        matches!(name, "caveat" | "caveats")
    }
}

fn field_text(value: &Value) -> String {
    match value {
        Value::Null => "None reported".into(),
        Value::String(text) if text.is_empty() => "None reported".into(),
        Value::String(text) => text.clone(),
        Value::Array(items) if items.is_empty() => "None reported".into(),
        Value::Array(items) => items
            .iter()
            .map(|v| format!("• {}", field_text(v)))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(fields) if fields.is_empty() => "None reported".into(),
        Value::Object(_) => serde_json::to_string_pretty(value).unwrap_or_default(),
        _ => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_object_reads_as_chips_and_sections_caveats_first() {
        let result = StructuredResult::parse(
            r#"{"summary":"Done","passed":true,"count":3,"files":["a","b"],"caveats":[],"extra":{}}"#,
        )
        .unwrap();
        assert_eq!(
            result.chips,
            [
                ("passed".into(), "Yes".into()),
                ("count".into(), "3".into())
            ]
        );
        let names: Vec<_> = result.sections.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["caveats", "summary", "files", "extra"]);
        assert_eq!(result.sections[0].1, "None reported");
        assert_eq!(result.sections[2].1, "• a\n• b");
        assert!(!result.empty);
        assert!(StructuredResult::parse("[1]").is_none());
        assert!(StructuredResult::parse("{}").unwrap().empty);
    }
}
