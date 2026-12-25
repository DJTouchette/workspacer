use super::*;
use serde_json::Map;
use shared::View;

/// A fleet and everything the hub holds about it.
fn case() -> (Fleet, Context, Value) {
    let case: Value = serde_json::from_str(include_str!(
        "../../../../../../contracts/sidebar-cases.json"
    ))
    .unwrap();
    let mut fleet = Fleet::default();
    fleet.replace(None, case["rows"].as_array().unwrap());
    let sets = &case["sets"];
    let open = &sets["open"];
    let context = Context {
        settings: serde_json::from_value(json!({"cleared": sets["cleared"]})).unwrap(),
        archived: ids(&sets["archived"], "archived"),
        unseen: serde_json::from_value(sets["seen"]["unseen"].clone()).unwrap(),
        paused: ids(open, "open")
            .difference(&ids(open, "ended"))
            .cloned()
            .collect(),
        triage: triage_set(&sets["triage"]),
        projects: case["projects"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(path, entry)| (project_key(path), entry["label"].as_str().unwrap().into()))
            .collect(),
        aliases: fleet.aliases.clone(),
        now: chrono::Utc::now().timestamp_millis(),
        ..Context::default()
    };
    (fleet, context, case)
}

/// The list as the shared cases write it.
fn outline(built: &Built) -> Value {
    built.head["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|section| {
            let rows: Vec<String> = section["lineages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|lineage| lineage["rows"].as_array().unwrap())
                .map(|row| format!("{} {}", row["id"].as_str().unwrap(), row["depth"]))
                .collect();
            json!({"id": section["id"], "label": section["label"], "rows": rows})
        })
        .collect()
}

fn drawn(built: &Built) -> Value {
    built
        .rows
        .iter()
        .map(|(id, row)| {
            let mut out = Map::new();
            for key in [
                "title", "project", "model", "status", "tone", "working", "menu",
            ] {
                out.insert(key.into(), row[key].clone());
            }
            if let Some(children) = row["subagents"].as_array() {
                let children = children.iter().map(|child| {
                    json!([
                        child["title"],
                        child["status"],
                        child["tone"],
                        child["provider"],
                        child["model"]
                    ])
                });
                out.insert("subagents".into(), children.collect());
            }
            (id.clone(), Value::Object(out))
        })
        .collect::<Map<_, _>>()
        .into()
}

#[test]
fn the_shared_cases_hold() {
    let (fleet, mut context, mut case) = case();
    let status = build(&fleet.sessions, &context);
    context.settings.view = Some(View::Triage);
    let triage = build(&fleet.sessions, &context);
    let got = json!({
        "status": {"sections": outline(&status), "rows": drawn(&status)},
        "triage": {"sections": outline(&triage), "menus": drawn(&triage).as_object().unwrap()
            .iter().map(|(id, row)| (id.clone(), row["menu"].clone())).collect::<Map<_, _>>()},
    });
    if std::env::var_os("UPDATE_SIDEBAR_CASES").is_some() {
        case["expected"] = got;
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contracts/sidebar-cases.json"
        );
        let text = serde_json::to_string_pretty(&case).unwrap() + "\n";
        return std::fs::write(path, text).unwrap();
    }
    assert_same(&got, &case["expected"]);
}

/// Every difference by its path, rather than two whole documents.
fn assert_same(got: &Value, expected: &Value) {
    fn walk(at: &str, got: &Value, expected: &Value, out: &mut Vec<String>) {
        match (got, expected) {
            (Value::Object(a), Value::Object(b)) => {
                for key in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
                    walk(&format!("{at}.{key}"), &got[key], &expected[key], out);
                }
            }
            _ if got != expected => out.push(format!("{at}: got {got}, expected {expected}")),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk("", got, expected, &mut out);
    assert!(out.is_empty(), "{}", out.join("\n"));
}

/// The phone page draws each menu row's icon from its own sprite.
#[test]
fn the_phone_has_every_menu_icon() {
    let sprite = include_str!("../../../../assets/web/m-next/icons.svg");
    let items = menu_items();
    for (id, item) in items.as_object().unwrap() {
        let icon = item["icon"].as_str().unwrap();
        let symbol = format!("id=\"i-{icon}\"");
        assert!(sprite.contains(&symbol), "{id}: no {icon} in icons.svg");
    }
}
