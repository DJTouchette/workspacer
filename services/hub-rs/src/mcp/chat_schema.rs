//! `chat_schema`: what a chat can hold, told from
//! `contracts/schemas/chat-item.schema.json` in few words.

use serde_json::Value;
use std::sync::OnceLock;

fn schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../../contracts/schemas/chat-item.schema.json"
        ))
        .expect("chat item schema")
    })
}

fn kinds() -> impl Iterator<Item = &'static str> {
    let kinds = schema()["x-kinds"].as_array().into_iter().flatten();
    kinds.filter_map(Value::as_str)
}

fn text(value: &'static Value) -> &'static str {
    value.as_str().unwrap_or("")
}

/// An error that names the kinds there are, unless `kind` is one of them.
pub(super) fn known(kind: &str) -> Result<(), String> {
    if kinds().any(|known| known == kind) {
        return Ok(());
    }
    let all = kinds().collect::<Vec<_>>().join(", ");
    Err(format!("unknown kind {kind:?}. The kinds are: {all}"))
}

/// One line for each kind, or the fields of `kind` and an example.
pub(super) fn render(kind: Option<&str>) -> Result<String, String> {
    let Some(kind) = kind else {
        let mut lines = vec!["What a chat can hold. Call again with a kind for its fields.".into()];
        lines.extend(kinds().map(|kind| {
            let item = &schema()["$defs"][kind];
            // An empty answer about one of these means nothing.
            let unwritten = match text(&item["x-writers"]).starts_with("Nothing yet") {
                true => " (not saved by this version yet)",
                false => "",
            };
            format!("{kind}: {}{unwritten}", text(&item["description"]))
        }));
        return Ok(lines.join("\n"));
    };
    known(kind)?;
    let item = &schema()["$defs"][kind];
    let mut lines = vec![
        format!("{kind}: {}", text(&item["description"])),
        format!("Why: {}", text(&item["x-why"])),
        format!("Written by: {}", text(&item["x-writers"])),
    ];
    if item["x-wire"] != kind {
        // `get_conversation` takes the name here and answers with that one.
        lines.push(format!("Its `kind` reads {}", item["x-wire"]));
    }
    lines.push("Fields (? can be absent):".into());
    for (name, field) in fields(item) {
        if name == "kind" {
            continue;
        }
        let field = resolved(field);
        let mut line = format!("- {name}{}: {}", absent(item, name), shape(field));
        let about = text(&field["description"]);
        if !about.is_empty() {
            line.push_str(&format!(". {about}"));
        }
        lines.push(line);
    }
    lines.push(format!("Example: {}", item["examples"][0]));
    Ok(lines.join("\n"))
}

fn resolved(field: &'static Value) -> &'static Value {
    let named = field["$ref"].as_str();
    let named = named.and_then(|path| schema().pointer(path.trim_start_matches('#')));
    named.unwrap_or(field)
}

/// The fields of `of`, the ones it always has first.
fn fields(of: &'static Value) -> Vec<(&'static String, &'static Value)> {
    let fields = of["properties"].as_object().into_iter().flatten();
    let mut fields: Vec<_> = fields.collect();
    fields.sort_by_key(|(name, _)| !absent(of, name).is_empty());
    fields
}

fn absent(of: &Value, name: &str) -> &'static str {
    let required = of["required"].as_array().into_iter().flatten();
    if required.into_iter().any(|required| required == name) {
        ""
    } else {
        "?"
    }
}

/// The values of a field: `string`, `a|b`, `[string]`, `{name, other?: a|b}`.
fn shape(field: &'static Value) -> String {
    let field = resolved(field);
    if let Some(values) = field["enum"].as_array() {
        let values: Vec<_> = values.iter().map(text).collect();
        return values.join("|");
    }
    if let Some(value) = field.get("const") {
        return value.to_string();
    }
    match text(&field["type"]) {
        "" => "any".into(),
        "array" => format!("[{}]", shape(&field["items"])),
        "object" => {
            let fields = fields(field).into_iter().map(|(name, inner)| {
                let name = format!("{name}{}", absent(field, name));
                match shape(inner) {
                    plain if plain == "string" => name,
                    shape => format!("{name}: {shape}"),
                }
            });
            format!("{{{}}}", fields.collect::<Vec<_>>().join(", "))
        }
        plain => plain.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An agent pays for each answer: the schema file can only grow within
    /// these. Shorten a description there rather than raise them.
    #[test]
    fn the_answers_are_short() {
        let all = render(None).unwrap();
        assert!(all.len() <= 3 * 1024, "{} bytes:\n{all}", all.len());
        assert_eq!(all.lines().count(), 1 + kinds().count());
        for kind in kinds() {
            let line = all.lines().find(|l| l.starts_with(&format!("{kind}: ")));
            let line = line.unwrap_or_else(|| panic!("no {kind}"));
            let writers = text(&schema()["$defs"][kind]["x-writers"]);
            assert_eq!(
                line.contains("not saved by"),
                writers.starts_with("Nothing yet"),
                "{line}"
            );
            let one = render(Some(kind)).unwrap();
            assert!(one.len() <= 1536, "{kind} is {} bytes:\n{one}", one.len());
        }
    }

    #[test]
    fn a_kind_is_told_with_its_fields_and_an_example() {
        let file = render(Some("file")).unwrap();
        for said in [
            "\n- path: string. Absolute\n",
            "\n- old_path?: string. ",
            "\n- change: added|modified|deleted|renamed|unknown\n",
            "\n- link: {open: url|board|file|session|item, target}. ",
            "\n- by: {who: agent|user|workspacer, session?, tool_use_id?}. ",
            "\nExample: {",
        ] {
            assert!(file.contains(said), "{said:?} in:\n{file}");
        }
        assert!(!file.contains("Its `kind` reads"));
        let notice = render(Some("assistant_notice")).unwrap();
        assert!(notice.contains("Its `kind` reads \"assistant_text\""));
        assert!(notice.contains("- notice: true"), "{notice}");
        let error = render(Some("link")).unwrap_err();
        assert!(error.contains("pull_request, ticket"), "{error}");
    }
}
