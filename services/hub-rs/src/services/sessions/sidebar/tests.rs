use super::*;
use serde_json::Map;

/// A fleet and everything the hub holds about it.
fn case() -> (Fleet, Context, Value) {
    let case: Value = serde_json::from_str(include_str!(
        "../../../../../../contracts/sidebar-cases.json"
    ))
    .unwrap();
    let mut fleet = Fleet::default();
    fleet.replace(None, &Listed::parse(case["rows"].clone()).unwrap(), &[]);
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
                "title",
                "project",
                "model",
                "status",
                "tone",
                "mark",
                "working",
                "menu",
                "line",
                "quietSince",
            ] {
                if let Some(value) = row.get(key).filter(|value| !value.is_null()) {
                    out.insert(key.into(), value.clone());
                }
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
    let (fleet, context, mut case) = case();
    let list = build(&fleet.sessions, &context);
    let got = json!({"sections": outline(&list), "rows": drawn(&list)});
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

/// A read whose answer is older than an event that overtook it.
#[test]
fn what_events_said_during_a_read_outlives_its_answer() {
    let mut fleet = Fleet::default();
    fleet.linked([("box".to_owned(), true)].into());
    fleet.start(true, &BTreeSet::new());
    let read = fleet.reads.get_mut("box").unwrap();
    read.since = vec![
        json!({"sessionId":"a","mode":"input"}),
        json!({"sessionId":"new","mode":"responding"}),
    ];
    let answer = json!({"same":[],"hashes":{"a":"1","b":"2"},"rows":[
        {"sessionId":"a","mode":"responding"},{"sessionId":"b","mode":"input"}]});
    fleet.answered("box", Listed::parse(answer));
    let mut now = Session::new("hub:box/a".into(), "a", Some("box"));
    now.merge(&json!({"sessionId":"a","mode":"input"}));
    assert_eq!(fleet.sessions[fleet.index["hub:box/a"]], now);
    assert!(fleet.index.contains_key("hub:box/new"));
    // Only `b` is surely as its hub hashed it.
    let known: Vec<_> = fleet.reads["box"].known.keys().collect();
    assert_eq!(known, ["b"]);
}

/// Only its own hub knows whether a linked machine's stopped session is
/// Paused; the same id here says nothing of it.
#[test]
fn a_linked_machines_row_says_whether_it_is_paused() {
    let mut row = Session::new("hub:box/a".into(), "a", Some("box"));
    let context = Context {
        paused: ["a".to_owned()].into(),
        ..Context::default()
    };
    row.merge(&json!({"sessionId":"a","provider":"claude","mode":"stopped"}));
    assert!(!document::paused(&row, &context));
    row.merge(&json!({"sessionId":"a","mode":"stopped","paused":true}));
    assert!(document::paused(&row, &context));
    row.merge(&json!({"sessionId":"a","label":"renamed"}));
    assert!(document::paused(&row, &context), "a partial row keeps it");
    row.merge(&json!({"sessionId":"a","mode":"stopped"}));
    assert!(!document::paused(&row, &context));
}

/// Reads wait for a client that looks, or a clear that names the machine; one
/// at a time per machine; and none that is unreachable.
#[test]
fn a_fleet_is_read_only_when_something_needs_it() {
    let none = BTreeSet::new();
    let mut fleet = Fleet {
        reads: BTreeMap::from([(OWN.to_owned(), Read::default())]),
        ..Fleet::default()
    };
    fleet.all_due();
    let hosts = [("box", true), ("asleep", false)];
    fleet.linked(hosts.map(|(name, up)| (name.to_owned(), up)).into());
    assert!(fleet.start(false, &none).is_empty());
    // A session there is Later or Done: it could not come back unread.
    let aside = ["box".to_owned(), "asleep".to_owned()].into();
    let names = |reads: Vec<(String, _)>| -> Vec<String> {
        reads.into_iter().map(|(name, _)| name).collect()
    };
    assert_eq!(names(fleet.start(false, &aside)), ["box"]);
    assert!(!fleet.answered("box", None));
    // Asked again on the next round, until it answers.
    assert!(fleet.start(false, &aside).is_empty());
    fleet.unanswered_due(&aside);
    assert_eq!(names(fleet.start(false, &aside)), ["box"]);
    fleet.answered("box", Listed::parse(json!([])));
    fleet.unanswered_due(&aside);
    assert!(fleet.start(false, &aside).is_empty());
    fleet.all_due();
    fleet.reads.get_mut("box").unwrap().asked = true;
    assert_eq!(names(fleet.start(false, &none)), ["box"]);
    // Events lost meanwhile: read again, but after this one.
    fleet.all_due();
    assert_eq!(names(fleet.start(true, &none)), [OWN]);
    let rows = Listed::parse;
    assert!(fleet.answered("box", rows(json!([{"sessionId":"a","mode":"input"}]))));
    assert!(fleet.start(false, &none).is_empty());
    assert_eq!(names(fleet.start(true, &none)), ["box"]);
    // No answer: the rows stay, and it is not asked again at once.
    assert!(!fleet.answered("box", None));
    assert!(fleet.index.contains_key("hub:box/a"));
    assert!(fleet.start(true, &none).is_empty());
    // Unlinked: gone, with its rows, and a late answer changes nothing.
    fleet.linked(BTreeMap::new());
    assert!(!fleet.answered("box", rows(json!([{"sessionId":"a"}]))));
    assert!(fleet.sessions.is_empty());
}

/// The assistant's session is in no section here, and its row is told beside
/// them: a phone paired with this machine and others lists it.
#[test]
fn the_assistants_own_session_is_told_beside_the_list() {
    let session = |id: &str| {
        let mut session = Session::new(id.into(), id, None);
        session.merge(&json!({"sessionId":id,"mode":"input","label":id}));
        session
    };
    let context = Context {
        assistant: Some("look".into()),
        ..Context::default()
    };
    let built = document::build(&[session("look"), session("a")], &context);
    assert_eq!(built.rows.keys().collect::<Vec<_>>(), ["a"]);
    let own = &built.head["assistant"];
    assert_eq!(
        (&own["id"], &own["row"]["title"]),
        (&json!("look"), &json!("look"))
    );
    let menu = own["row"]["menu"].as_array().unwrap();
    assert!(menu.contains(&json!("rename")) && !menu.contains(&json!("pin")));
}
