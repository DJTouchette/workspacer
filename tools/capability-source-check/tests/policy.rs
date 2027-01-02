use serde_json::json;
use std::{collections::BTreeMap, path::PathBuf};
use workspacer_capability_source_check::{
    Bound, Report,
    policy::{Policy, Surface, check_dropped_events},
    reference::Reference,
};
fn setup() -> (Policy, Surface, serde_json::Value, Report) {
    let names: Vec<_> = (0..100).map(|i| format!("actor.m{i}")).collect();
    let decisions: BTreeMap<_, _> = names
        .iter()
        .map(|m| (m.clone(), "reviewed inert fixture".to_string()))
        .collect();
    let p:Policy=serde_json::from_value(json!({"pathParameters":{},"methodDecisions":decisions,"inertMethods":{},"parameterDecisions":{"actor.m0":{"path":{"kind":"path","reason":"canonical host path"}}},"dangerousNames":{"path":"path"},"pathNamespaces":[],"opaqueDecisions":{"actor.m1":{"overrides":"fixed-file pricing map"}}})).unwrap();
    let s: Surface = serde_json::from_value(
        json!({"full":&names[..40],"catalog":[],"architecturalRetirements":{}}),
    )
    .unwrap();
    let mut r = Report {
        source_files: 10,
        methods: names
            .iter()
            .map(|m| (m.clone(), Bound::default()))
            .collect(),
        ..Default::default()
    };
    r.methods
        .get_mut("actor.m0")
        .unwrap()
        .fields
        .insert("path".into());
    let opaque = r.methods.get_mut("actor.m1").unwrap();
    opaque.opaque.insert("writer".into());
    opaque.opaque_paths.insert("overrides".into());
    for (m, f) in [
        ("terminals.create", "shell"),
        ("layoutPresets.load", "filename"),
        ("profiles.update", "configDir"),
        ("sessions.terminalInput", "bytesB64"),
        ("layoutPresets.save", "name"),
    ] {
        r.methods
            .entry(m.into())
            .or_default()
            .fields
            .insert(f.into());
    }
    (
        p,
        s,
        json!({"params":{"path":"path"},"stems":["path","command"]}),
        r,
    )
}
#[test]
fn rejects_missing_binding_decision_new_dangerous_spelling_and_population_collapse() {
    let (mut p, s, v, mut r) = setup();
    assert!(p.check(&r, &s, &v).errors.is_empty());
    p.parameter_decisions.remove("actor.m0");
    assert!(
        p.check(&r, &s, &v)
            .errors
            .iter()
            .any(|s| s.contains("unclassified caller binding actor.m0.path"))
    );
    r.methods
        .get_mut("actor.m2")
        .unwrap()
        .fields
        .insert("launchCommand".into());
    assert!(
        p.check(&r, &s, &v)
            .errors
            .iter()
            .any(|s| s.contains("unreviewed dangerous spelling actor.m2.launchCommand"))
    );
    r.source_files = 0;
    assert!(
        p.check(&r, &s, &v)
            .errors
            .iter()
            .any(|s| s.contains("population collapsed"))
    );
}
#[test]
fn unrelated_parameter_or_opaque_decision_cannot_excuse_whole_payload() {
    let (mut p, s, v, r) = setup();
    p.opaque_decisions
        .get_mut("actor.m1")
        .unwrap()
        .remove("overrides");
    p.opaque_decisions
        .get_mut("actor.m1")
        .unwrap()
        .insert("name".into(), "inert label".into());
    p.parameter_decisions.insert(
        "actor.m1".into(),
        serde_json::from_value(json!({"name":{"kind":"inert","reason":"display label"}})).unwrap(),
    );
    assert!(
        p.check(&r, &s, &v)
            .errors
            .iter()
            .any(|s| s == "opaque caller path lacks decision actor.m1:overrides")
    );
}
#[test]
fn legacy_reference_checks_each_binding_and_source_digest() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut reference: Reference =
        serde_json::from_slice(include_bytes!("../go-reference.json")).unwrap();
    let mut r = Report::default();
    for (method, b) in &reference.methods {
        r.methods.insert(
            method.clone(),
            Bound {
                fields: b.dangerous.iter().cloned().collect(),
                ..Default::default()
            },
        );
    }
    assert!(reference.check(&root, &r).is_empty());
    r.methods
        .get_mut("sessions.terminalInput")
        .unwrap()
        .fields
        .remove("bytesB64");
    assert!(
        reference
            .check(&root, &r)
            .iter()
            .any(|s| s == "missing original Go caller binding sessions.terminalInput.bytesB64")
    );
    r.methods
        .get_mut("sessions.terminalInput")
        .unwrap()
        .fields
        .insert("bytesB64".into());
    assert!(reference.check(&root, &r).is_empty());
    let scanner_digest = reference.scanner_sha256.clone();
    reference.scanner_sha256 = "tampered".into();
    // The original file may have been deliberately removed. A changed digest
    // must still fail exact sealed-capture equality, independently of disk
    // presence. reference_capture tests present-byte mismatches in isolation.
    assert!(
        reference
            .check(&root, &r)
            .iter()
            .any(|s| s == "parsed Go reference differs from sealed capture")
    );
    reference.scanner_sha256 = scanner_digest;
    assert!(reference.check(&root, &r).is_empty());
    reference.dangerous_bindings = 1;
    assert!(
        reference
            .check(&root, &r)
            .iter()
            .any(|s| s.contains("population changed"))
    );
}

#[test]
fn dropped_original_method_is_exempt_only_once_its_handler_is_gone() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let reference: Reference =
        serde_json::from_slice(include_bytes!("../go-reference.json")).unwrap();
    let mut r = Report::default();
    for (method, b) in &reference.methods {
        r.methods.insert(
            method.clone(),
            Bound {
                fields: b.dangerous.iter().cloned().collect(),
                ..Default::default()
            },
        );
    }
    let dropped = ["git.commitNumstat".to_string()].into();
    // Still registered: the drop excuses nothing.
    r.methods
        .get_mut("git.commitNumstat")
        .unwrap()
        .fields
        .clear();
    assert!(
        reference
            .check_except(&root, &r, &dropped)
            .iter()
            .any(|s| s == "missing original Go caller binding git.commitNumstat.cwd")
    );
    r.methods.remove("git.commitNumstat");
    let missing = |errors: Vec<String>| {
        errors
            .into_iter()
            .filter(|s| s.starts_with("missing original Go caller binding"))
            .collect::<Vec<_>>()
    };
    assert!(missing(reference.check_except(&root, &r, &dropped)).is_empty());
    assert!(
        reference
            .check(&root, &r)
            .iter()
            .any(|s| s == "missing original Go caller binding git.commitNumstat.hash")
    );
    // A drop never covers a different original method.
    r.methods.remove("sessions.terminalInput");
    assert!(
        reference
            .check_except(&root, &r, &dropped)
            .iter()
            .any(|s| s.starts_with("missing original Go caller binding sessions.terminalInput."))
    );
}
#[test]
fn dropped_methods_need_a_reason_no_surface_entry_and_no_handler() {
    let (p, mut s, v, mut r) = setup();
    s.dropped_methods
        .insert("gone.method".into(), json!({"reason":"feature dropped"}));
    assert!(p.check(&r, &s, &v).errors.is_empty());
    r.methods.insert("gone.method".into(), Bound::default());
    s.dropped_methods.insert("actor.m0".into(), json!({}));
    s.dropped_methods.insert(
        "merged.method".into(),
        json!({"reason":"merged","mergedInto":"actor.m1"}),
    );
    s.dropped_methods.insert(
        "misdirected.method".into(),
        json!({"reason":"merged","mergedInto":"nowhere.m1"}),
    );
    let errors = p.check(&r, &s, &v).errors;
    assert!(
        !errors.iter().any(|e| e.contains("merged.method")),
        "{errors:?}"
    );
    for expected in [
        "dropped method still has a handler gone.method",
        "dropped method lacks a reason actor.m0",
        "dropped method is still on the surface actor.m0",
        "merged method's target is not on the surface misdirected.method",
    ] {
        assert!(
            errors.iter().any(|e| e == expected),
            "{expected}: {errors:?}"
        );
    }
}
#[test]
fn dropped_events_need_a_reason_and_leave_the_live_topic_registry() {
    let (_, mut s, _, _) = setup();
    let topics = json!({"topics":[{"Pattern":"sessions.snapshot"},{"Pattern":"live.event"}]});
    s.dropped_events.insert(
        "gone.event".into(),
        json!({"reason":"publisher removed","mergedInto":"sessions.snapshot"}),
    );
    assert!(check_dropped_events(&s, &topics).is_empty());
    s.dropped_events.insert("live.event".into(), json!({}));
    s.dropped_events.insert(
        "misdirected.event".into(),
        json!({"reason":"merged","mergedInto":"gone.event"}),
    );
    let errors = check_dropped_events(&s, &topics);
    assert!(
        !errors.iter().any(|e| e.contains("gone.event")),
        "{errors:?}"
    );
    s.renamed_events
        .insert("old.snapshot".into(), "sessions.snapshot".into());
    s.renamed_events
        .insert("old.gone".into(), "gone.event".into());
    s.renamed_events
        .insert("live.event".into(), "sessions.snapshot".into());
    s.renamed_events
        .insert("old.nowhere".into(), "never.was".into());
    let errors = check_dropped_events(&s, &topics);
    assert!(
        !errors
            .iter()
            .any(|e| e.contains("old.snapshot") || e.contains("old.gone")),
        "{errors:?}"
    );
    for expected in [
        "dropped event lacks a reason live.event",
        "dropped event is still a live topic live.event",
        "merged event's target is not a live topic misdirected.event",
        "renamed event is still a live topic live.event",
        "renamed event's target is neither live nor dropped old.nowhere",
    ] {
        assert!(
            errors.iter().any(|e| e == expected),
            "{expected}: {errors:?}"
        );
    }
    assert!(
        check_dropped_events(&s, &json!({}))
            .iter()
            .any(|e| e == "hub vocabulary topic registry is empty")
    );
}
#[test]
fn source_specific_spellings_need_real_fields_and_valid_kinds() {
    let (mut p, s, v, mut r) = setup();
    p.source_parameter_decisions.insert(
        "actor.m2".into(),
        serde_json::from_value(
            json!({"launchCommand":{"kind":"executable","reason":"explicit caller argument"}}),
        )
        .unwrap(),
    );
    assert!(
        p.check(&r, &s, &v)
            .errors
            .iter()
            .any(|s| s.contains("source decision lacks actual binding"))
    );
    r.methods
        .get_mut("actor.m2")
        .unwrap()
        .fields
        .insert("launchCommand".into());
    assert!(p.check(&r, &s, &v).errors.is_empty());
    p.source_parameter_decisions
        .get_mut("actor.m2")
        .unwrap()
        .get_mut("launchCommand")
        .unwrap()
        .kind = "unknown".into();
    assert!(
        p.check(&r, &s, &v)
            .errors
            .iter()
            .any(|s| s.contains("unreviewed dangerous spelling"))
    );
}
#[test]
fn validation_only_key_review_cannot_excuse_payload_storage_or_forwarding() {
    let (mut p, s, v, mut r) = setup();
    p.opaque_decisions.clear();
    p.inspection_decisions.insert(
        "actor.m1".into(),
        BTreeMap::from([("overrides".into(), "key validation only".into())]),
    );
    let b = r.methods.get_mut("actor.m1").unwrap();
    b.opaque.clear();
    b.opaque.insert("fixture Value map/array overrides".into());
    b.key_inspections.insert("overrides".into());
    assert!(p.check(&r, &s, &v).errors.is_empty());
    r.methods
        .get_mut("actor.m1")
        .unwrap()
        .opaque_transforms
        .insert("overrides".into());
    assert!(
        p.check(&r, &s, &v)
            .errors
            .iter()
            .any(|s| s == "opaque caller path lacks decision actor.m1:overrides")
    );
    let b = r.methods.get_mut("actor.m1").unwrap();
    b.opaque_transforms.clear();
    b.key_inspections.clear();
    assert!(
        p.check(&r, &s, &v)
            .errors
            .iter()
            .any(|s| s.contains("opaque caller path lacks decision"))
    );
}
#[test]
fn renamed_methods_carry_their_policy_and_leave_no_old_name_behind() {
    let (p, mut s, v, mut r) = setup();
    // actor.m0 becomes renamed.m0: its path decision follows the new name.
    let bound = r.methods.remove("actor.m0").unwrap();
    r.methods.insert("renamed.m0".into(), bound);
    s.full[0] = "renamed.m0".into();
    assert!(
        p.check(&r, &s, &v)
            .errors
            .iter()
            .any(|e| e == "unclassified capability renamed.m0")
    );
    s.renamed_methods
        .insert("actor.m0".into(), "renamed.m0".into());
    assert!(p.check(&r, &s, &v).errors.is_empty());
    // The new name's binding still needs the old name's decision.
    r.methods
        .get_mut("renamed.m0")
        .unwrap()
        .fields
        .insert("launchCommand".into());
    assert!(
        p.check(&r, &s, &v)
            .errors
            .iter()
            .any(|e| e == "unreviewed dangerous spelling renamed.m0.launchCommand")
    );
    r.methods
        .get_mut("renamed.m0")
        .unwrap()
        .fields
        .remove("launchCommand");
    // The old name keeps no handler and no surface entry, the new name is on
    // the surface, and two methods never take one name.
    r.methods.insert("actor.m0".into(), Bound::default());
    s.full.push("actor.m0".into());
    s.renamed_methods
        .insert("actor.m3".into(), "renamed.m0".into());
    s.renamed_methods
        .insert("actor.m4".into(), "renamed.gone".into());
    let errors = p.check(&r, &s, &v).errors;
    for expected in [
        "renamed method still has a handler actor.m0",
        "renamed method is still on the surface actor.m0",
        "renamed method has no single new name actor.m3",
        "renamed method's new name is not on the surface renamed.gone",
    ] {
        assert!(
            errors.iter().any(|e| e == expected),
            "{expected}: {errors:?}"
        );
    }
    // A hub method (hub-to-hub or host plumbing) may be renamed too.
    s.hub.push("renamed.gone".into());
    assert!(
        !p.check(&r, &s, &v)
            .errors
            .iter()
            .any(|e| e.ends_with("not on the surface renamed.gone"))
    );
}
#[test]
fn a_merged_methods_field_decisions_follow_it_into_its_target() {
    let (mut p, mut s, v, mut r) = setup();
    // actor.m50 merges into actor.m0 and brings its `path` parameter along.
    p.parameter_decisions.insert(
        "actor.m50".into(),
        serde_json::from_value(
            json!({"path":{"kind":"path","reason":"reviewed on the merged method"}}),
        )
        .unwrap(),
    );
    p.parameter_decisions.remove("actor.m0");
    r.methods.remove("actor.m50");
    s.dropped_methods.insert(
        "actor.m50".into(),
        json!({"reason":"merged fixture","mergedInto":"actor.m0"}),
    );
    assert!(
        p.check(&r, &s, &v).errors.is_empty(),
        "{:?}",
        p.check(&r, &s, &v).errors
    );
    s.dropped_methods
        .insert("actor.m50".into(), json!({"reason":"dropped fixture"}));
    let errors = p.check(&r, &s, &v).errors;
    assert!(errors.iter().any(|e| e.contains("actor.m0")), "{errors:?}");
}
#[test]
fn renamed_original_method_is_checked_under_its_new_name() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let reference: Reference =
        serde_json::from_slice(include_bytes!("../go-reference.json")).unwrap();
    let mut r = Report::default();
    for (method, b) in &reference.methods {
        r.methods.insert(
            method.clone(),
            Bound {
                fields: b.dangerous.iter().cloned().collect(),
                ..Default::default()
            },
        );
    }
    let missing = |errors: Vec<String>| {
        errors
            .into_iter()
            .filter(|s| s.starts_with("missing original Go caller binding"))
            .collect::<Vec<_>>()
    };
    let none = Default::default();
    let renamed = BTreeMap::from([(
        "sessions.terminalInput".to_string(),
        "renamed.terminalInput".to_string(),
    )]);
    // Under the old name only: the rename finds no handler.
    assert!(
        missing(reference.check_changed(&root, &r, &none, &renamed, &BTreeMap::new()))
            .iter()
            .any(|s| s == "missing original Go caller binding renamed.terminalInput.bytesB64")
    );
    let bound = r.methods.remove("sessions.terminalInput").unwrap();
    r.methods.insert("renamed.terminalInput".into(), bound);
    assert!(
        missing(reference.check_changed(&root, &r, &none, &renamed, &BTreeMap::new())).is_empty()
    );
    // The new name must still carry each original binding.
    r.methods
        .get_mut("renamed.terminalInput")
        .unwrap()
        .fields
        .remove("bytesB64");
    assert!(
        missing(reference.check_changed(&root, &r, &none, &renamed, &BTreeMap::new()))
            .iter()
            .any(|s| s == "missing original Go caller binding renamed.terminalInput.bytesB64")
    );
}
#[test]
fn a_dropped_parameter_needs_a_reason_and_a_handler_that_does_not_read_it() {
    let (p, mut s, v, mut r) = setup();
    let drop = |reason: &str| BTreeMap::from([("cwd".to_string(), reason.to_string())]);
    s.dropped_parameters
        .insert("actor.m2".into(), drop("no folder is looked in"));
    assert!(p.check(&r, &s, &v).errors.is_empty());
    s.dropped_parameters.insert("actor.m3".into(), drop(" "));
    s.dropped_parameters
        .insert("gone.method".into(), drop("gone"));
    let read = r.methods.get_mut("actor.m2").unwrap();
    read.fields.insert("options.cwd".into());
    let errors = p.check(&r, &s, &v).errors;
    for expected in [
        "dropped parameter is still read actor.m2.cwd",
        "dropped parameter lacks a reason actor.m3.cwd",
        "dropped parameter's method has no handler gone.method",
    ] {
        assert!(errors.iter().any(|e| e == expected), "{errors:?}");
    }
}
#[test]
fn a_dropped_parameter_excuses_only_its_own_original_binding() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let reference: Reference =
        serde_json::from_slice(include_bytes!("../go-reference.json")).unwrap();
    let none = std::collections::BTreeSet::new();
    let dropped = BTreeMap::from([(
        "terminals.create".to_string(),
        BTreeMap::from([("cwd".to_string(), "no longer taken".to_string())]),
    )]);
    let errors =
        reference.check_changed(&root, &Report::default(), &none, &BTreeMap::new(), &dropped);
    let missing = |field: &str| {
        let text = format!("missing original Go caller binding {field}");
        errors.contains(&text)
    };
    assert!(!missing("terminals.create.cwd"));
    assert!(missing("terminals.create.shell"));
    assert!(missing("sessions.transcript.cwd"));
}
