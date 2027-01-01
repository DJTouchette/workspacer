//! Shared test policy, not runtime authority. Source gaps fail independently of
//! vocabulary membership; a registered name is not a proof about its payload.
use crate::Report;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub path_parameters: BTreeMap<String, String>,
    pub method_decisions: BTreeMap<String, String>,
    pub inert_methods: BTreeMap<String, String>,
    pub parameter_decisions: BTreeMap<String, BTreeMap<String, Decision>>,
    pub dangerous_names: BTreeMap<String, String>,
    pub path_namespaces: Vec<String>,
    #[serde(default)]
    pub opaque_decisions: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    pub inspection_decisions: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    pub source_parameter_decisions: BTreeMap<String, BTreeMap<String, Decision>>,
}
#[derive(Clone, Deserialize)]
pub struct Decision {
    pub kind: String,
    pub reason: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Surface {
    pub full: Vec<String>,
    pub catalog: Vec<String>,
    /// The hub's own methods (hub-to-hub and host plumbing), which a rename
    /// may also target.
    #[serde(default)]
    pub hub: Vec<String>,
    pub architectural_retirements: BTreeMap<String, serde_json::Value>,
    /// Methods deleted with a dropped feature: no handler, no surface entry.
    #[serde(default)]
    pub dropped_methods: BTreeMap<String, serde_json::Value>,
    /// Parameters a method no longer takes, by method, each with the reason.
    /// Its handler reads none of them.
    #[serde(default)]
    pub dropped_parameters: BTreeMap<String, BTreeMap<String, String>>,
    /// Methods renamed on the bus, old name to new. The new name carries the
    /// old one's surface entry, policy decisions and original bindings; the
    /// old name has no handler and no surface entry.
    #[serde(default)]
    pub renamed_methods: BTreeMap<String, String>,
    /// Bus events retired with the only thing that published them. Checked
    /// against the live topic registry by [`check_dropped_events`].
    #[serde(default)]
    pub dropped_events: BTreeMap<String, serde_json::Value>,
    /// Bus events renamed, old topic pattern to new. The hub reserves the
    /// old ones (and the dropped ones) from plugin publishers; checked by
    /// [`check_dropped_events`].
    #[serde(default)]
    pub renamed_events: BTreeMap<String, String>,
}
#[derive(Debug, Serialize)]
pub struct Check {
    pub methods: usize,
    pub dangerous_bindings: usize,
    pub opaque_methods: usize,
    pub errors: Vec<String>,
}
fn folded(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c == 'ſ' {
                's'
            } else {
                let mut lower = c.to_lowercase();
                let first = lower.next().unwrap_or(c);
                if lower.next().is_none() { first } else { c }
            }
        })
        .collect()
}
fn words(value: &str) -> Vec<String> {
    let chars: Vec<_> = value.chars().collect();
    let mut result = Vec::new();
    let mut current = String::new();
    for (i, c) in chars.iter().copied().enumerate() {
        if matches!(c, '_' | '-' | '.' | ' ') || c.is_numeric() {
            if !current.is_empty() {
                result.push(std::mem::take(&mut current));
            }
            continue;
        }
        if c.is_uppercase()
            && (i == 0
                || !chars[i - 1].is_uppercase()
                || chars.get(i + 1).is_some_and(|c| c.is_lowercase()))
            && !current.is_empty()
        {
            result.push(std::mem::take(&mut current));
        }
        current.extend(c.to_lowercase());
    }
    if !current.is_empty() {
        result.push(current)
    }
    result
}
/// `map` with each renamed method's entry also under its new name, unless the
/// new name already has its own.
fn carry<V: Clone>(map: &mut BTreeMap<String, V>, renamed: &BTreeMap<String, String>) {
    for (old, new) in renamed {
        if !map.contains_key(new)
            && let Some(value) = map.get(old).cloned()
        {
            map.insert(new.clone(), value);
        }
    }
}
/// `map` with each merged method's per-field entries also under the method
/// that answers it now, where that method has none of its own for the field.
fn carry_fields<V: Clone>(
    map: &mut BTreeMap<String, BTreeMap<String, V>>,
    merged: &BTreeMap<String, String>,
) {
    for (old, into) in merged {
        if let Some(fields) = map.get(old).cloned() {
            let target = map.entry(into.clone()).or_default();
            for (field, value) in fields {
                target.entry(field).or_insert(value);
            }
        }
    }
}
impl Policy {
    /// This policy as it reads after `merged` (a dropped method to the
    /// method it merged into, `droppedMethods[..].mergedInto`): the merged
    /// method's field decisions apply to the parameters the target now
    /// takes on its behalf, where the target has none of its own.
    pub fn merged(&self, merged: &BTreeMap<String, String>) -> Self {
        let mut policy = self.clone();
        carry_fields(&mut policy.parameter_decisions, merged);
        carry_fields(&mut policy.opaque_decisions, merged);
        carry_fields(&mut policy.inspection_decisions, merged);
        carry_fields(&mut policy.source_parameter_decisions, merged);
        policy
    }
    /// This policy as it reads after `renamed` (old name to new): decisions
    /// recorded under an old name apply to its new one. The policy file keeps
    /// the old names, as the sealed Go reference does.
    pub fn renamed(&self, renamed: &BTreeMap<String, String>) -> Self {
        let mut policy = self.clone();
        carry(&mut policy.path_parameters, renamed);
        carry(&mut policy.method_decisions, renamed);
        carry(&mut policy.inert_methods, renamed);
        carry(&mut policy.parameter_decisions, renamed);
        carry(&mut policy.opaque_decisions, renamed);
        carry(&mut policy.inspection_decisions, renamed);
        carry(&mut policy.source_parameter_decisions, renamed);
        policy
    }
    fn classified(&self, method: &str) -> bool {
        self.path_parameters.contains_key(method)
            || self.method_decisions.contains_key(method)
            || self.inert_methods.contains_key(method)
    }
    fn decision(&self, method: &str, path: &str) -> bool {
        let leaf = path.rsplit('.').next().unwrap_or(path);
        if self
            .path_parameters
            .get(method)
            .is_some_and(|p| folded(p) == folded(leaf))
        {
            return true;
        }
        self.parameter_decisions
            .get(method)
            .into_iter()
            .chain(self.source_parameter_decisions.get(method))
            .any(|rows| {
                rows.iter().any(|(name, d)| {
                    matches!(
                        d.kind.as_str(),
                        "path"
                            | "filename"
                            | "executable"
                            | "argv"
                            | "shell"
                            | "env"
                            | "url"
                            | "port"
                            | "id"
                            | "regex"
                            | "permission"
                            | "inert"
                    ) && !d.reason.trim().is_empty()
                        && (folded(name) == folded(path) || folded(name) == folded(leaf))
                })
            })
    }
    pub fn check(
        &self,
        report: &Report,
        surface: &Surface,
        vocabulary: &serde_json::Value,
    ) -> Check {
        let merged: BTreeMap<String, String> = surface
            .dropped_methods
            .iter()
            .filter_map(|(old, evidence)| {
                let into = evidence.get("mergedInto")?.as_str()?;
                Some((old.clone(), into.to_owned()))
            })
            .collect();
        if surface.renamed_methods.is_empty() && merged.is_empty() {
            self.check_current(report, surface, vocabulary)
        } else {
            self.renamed(&surface.renamed_methods)
                .merged(&merged)
                .check_current(report, surface, vocabulary)
        }
    }
    fn check_current(
        &self,
        report: &Report,
        surface: &Surface,
        vocabulary: &serde_json::Value,
    ) -> Check {
        let mut out = Check {
            methods: 0,
            dangerous_bindings: 0,
            opaque_methods: 0,
            errors: Vec::new(),
        };
        if report.source_files == 0 || report.methods.len() < 100 {
            out.errors
                .push("source/registration population collapsed".into())
        }
        for issue in &report.unresolved_registrations {
            out.errors.push(format!("unresolved registration: {issue}"))
        }
        let stems: BTreeSet<_> = vocabulary["stems"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .collect();
        if stems.is_empty() {
            out.errors
                .push("empty dangerous-name stem vocabulary".into())
        }
        let golden: BTreeMap<String, String> =
            serde_json::from_value(vocabulary["params"].clone()).unwrap_or_default();
        if golden != self.dangerous_names || golden.is_empty() {
            out.errors
                .push("dangerous-name policy differs from independent golden".into())
        }
        let methods: BTreeSet<_> = surface.full.iter().chain(&surface.catalog).collect();
        if methods.len() < 40 {
            out.errors.push("brain surface population collapsed".into())
        }
        for (method, evidence) in &surface.dropped_methods {
            if !evidence["reason"]
                .as_str()
                .is_some_and(|reason| !reason.trim().is_empty())
            {
                out.errors
                    .push(format!("dropped method lacks a reason {method}"))
            }
            if methods.contains(method) {
                out.errors
                    .push(format!("dropped method is still on the surface {method}"))
            }
            if report.methods.contains_key(method) {
                out.errors
                    .push(format!("dropped method still has a handler {method}"))
            }
            // A method merged into another names the one that answers it now.
            if let Some(into) = evidence.get("mergedInto")
                && !into
                    .as_str()
                    .is_some_and(|into| methods.contains(&into.to_string()))
            {
                out.errors.push(format!(
                    "merged method's target is not on the surface {method}"
                ))
            }
        }
        for (method, parameters) in &surface.dropped_parameters {
            let Some(bound) = report.methods.get(method) else {
                out.errors.push(format!(
                    "dropped parameter's method has no handler {method}"
                ));
                continue;
            };
            for (parameter, reason) in parameters {
                if reason.trim().is_empty() {
                    out.errors.push(format!(
                        "dropped parameter lacks a reason {method}.{parameter}"
                    ))
                }
                if bound.reads(parameter) {
                    out.errors.push(format!(
                        "dropped parameter is still read {method}.{parameter}"
                    ))
                }
            }
        }
        let mut targets = BTreeSet::new();
        for (old, new) in &surface.renamed_methods {
            if old == new || !targets.insert(new) {
                out.errors
                    .push(format!("renamed method has no single new name {old}"))
            }
            if surface.dropped_methods.contains_key(old) {
                out.errors
                    .push(format!("renamed method is also dropped {old}"))
            }
            if methods.contains(old) {
                out.errors
                    .push(format!("renamed method is still on the surface {old}"))
            }
            if report.methods.contains_key(old) {
                out.errors
                    .push(format!("renamed method still has a handler {old}"))
            }
            if !methods.contains(new) && !surface.hub.contains(new) {
                out.errors.push(format!(
                    "renamed method's new name is not on the surface {new}"
                ))
            }
        }
        for method in methods {
            if surface.architectural_retirements.contains_key(method) {
                continue;
            }
            let Some(bound) = report.methods.get(method) else {
                out.errors.push(format!("missing actual handler {method}"));
                continue;
            };
            out.methods += 1;
            if !self.classified(method) {
                out.errors.push(format!("unclassified capability {method}"))
            }
            for field in &bound.fields {
                let leaf = field.rsplit('.').next().unwrap_or(field);
                let known = self
                    .dangerous_names
                    .keys()
                    .any(|name| folded(name) == folded(leaf));
                if known {
                    out.dangerous_bindings += 1;
                    if !self.decision(method, field) {
                        out.errors
                            .push(format!("unclassified caller binding {method}.{field}"))
                    }
                } else if words(leaf).iter().any(|word| stems.contains(word.as_str()))
                    && !self.decision(method, field)
                {
                    out.errors
                        .push(format!("unreviewed dangerous spelling {method}.{field}"))
                }
            }
            if let Some(rows) = self.source_parameter_decisions.get(method) {
                for field in rows.keys() {
                    if !bound
                        .fields
                        .iter()
                        .any(|actual| folded(actual) == folded(field))
                    {
                        out.errors.push(format!(
                            "source decision lacks actual binding {method}.{field}"
                        ));
                    }
                }
            }
            let path_inert = self.inert_methods.contains_key(method)
                && self.path_namespaces.iter().any(|p| method.starts_with(p));
            if path_inert && (!bound.fields.is_empty() || !bound.opaque.is_empty()) {
                out.errors
                    .push(format!("inert path method binds caller payload {method}"))
            }
            if !bound.opaque.is_empty() {
                out.opaque_methods += 1;
            }
            for path in &bound.opaque_paths {
                let key_only = self.inspection_decisions.get(method).is_some_and(|rows| {
                    rows.iter().any(|(reviewed, reason)| {
                        !reason.trim().is_empty()
                            && (reviewed == "$"
                                || reviewed == path
                                || path.starts_with(&format!("{reviewed}.")))
                            && bound.key_inspections.contains(reviewed)
                            && !bound.opaque_transforms.iter().any(|transformed| {
                                reviewed == "$"
                                    || reviewed == transformed
                                    || transformed.starts_with(&format!("{reviewed}."))
                            })
                    })
                });
                if !key_only
                    && !self.opaque_decisions.get(method).is_some_and(|rows| {
                        rows.iter().any(|(reviewed, reason)| {
                            !reason.trim().is_empty()
                                && (reviewed == "$"
                                    || reviewed == path
                                    || path.starts_with(&format!("{reviewed}.")))
                        })
                    })
                {
                    out.errors
                        .push(format!("opaque caller path lacks decision {method}:{path}"));
                }
            }
            for issue in &bound.unresolved {
                out.errors.push(format!("unresolved {method}: {issue}"))
            }
        }
        for (method, key) in [
            ("terminals.create", "shell"),
            ("layoutPresets.load", "filename"),
            ("profiles.update", "configDir"),
            ("sessions.terminalInput", "bytesB64"),
            ("layoutPresets.save", "name"),
        ] {
            if !report
                .methods
                .get(method)
                .is_some_and(|b| b.fields.iter().any(|p| p.rsplit('.').next() == Some(key)))
            {
                out.errors
                    .push(format!("missing binding canary {method}.{key}"))
            }
        }
        if out.opaque_methods == 0 {
            out.errors.push("opaque payload coverage collapsed".into())
        }
        out
    }
}

/// Each `droppedEvents` entry needs a reason and is no longer a live topic in
/// the hub vocabulary (`topics[].Pattern`); an event whose facts moved to
/// another says so with `mergedInto`, which must be a live topic. Each
/// `renamedEvents` old name is no longer live either, and its new name is a
/// live topic or itself a dropped event.
pub fn check_dropped_events(surface: &Surface, hub_vocabulary: &serde_json::Value) -> Vec<String> {
    let topics: BTreeSet<_> = hub_vocabulary["topics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["Pattern"].as_str())
        .collect();
    let mut errors = Vec::new();
    if topics.is_empty() {
        errors.push("hub vocabulary topic registry is empty".into());
    }
    for (event, evidence) in &surface.dropped_events {
        if !evidence["reason"]
            .as_str()
            .is_some_and(|reason| !reason.trim().is_empty())
        {
            errors.push(format!("dropped event lacks a reason {event}"))
        }
        if topics.contains(event.as_str()) {
            errors.push(format!("dropped event is still a live topic {event}"))
        }
        if let Some(into) = evidence.get("mergedInto")
            && !into.as_str().is_some_and(|into| topics.contains(into))
        {
            errors.push(format!("merged event's target is not a live topic {event}"))
        }
    }
    for (old, new) in &surface.renamed_events {
        if topics.contains(old.as_str()) {
            errors.push(format!("renamed event is still a live topic {old}"))
        }
        if !topics.contains(new.as_str()) && !surface.dropped_events.contains_key(new) {
            errors.push(format!(
                "renamed event's target is neither live nor dropped {old}"
            ))
        }
    }
    errors
}
/// Runtime spelling ownership is independent of the historical Go snapshot.
/// All traced roots are reserved, including stripped or conservatively read keys;
/// membership never means that a provider accepts that field or its value.
pub fn check_spawn_keys(
    report: &Report,
    contract: &serde_json::Value,
    historical: &serde_json::Value,
) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(rows) = contract["keys"].as_array() else {
        return vec!["spawn key contract lacks keys".into()];
    };
    let keys: BTreeSet<_> = rows.iter().filter_map(serde_json::Value::as_str).collect();
    if rows.len() != 68 || keys.len() != 68 {
        errors.push("spawn key registry must contain exactly 68 unique reviewed keys".into());
    }
    if keys.iter().any(|key| {
        !key.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            || !key.bytes().all(|b| b.is_ascii_alphanumeric())
    }) {
        errors.push("spawn key registry contains malformed canonical spelling".into());
    }
    if keys
        .iter()
        .map(|key| key.to_ascii_lowercase())
        .collect::<BTreeSet<_>>()
        .len()
        != keys.len()
    {
        errors.push("spawn key registry has ambiguous case-folded names".into());
    }
    let old: BTreeSet<_> = historical["spawnKeys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect();
    if old.len() != 46 {
        errors.push("historical spawn key population changed".into());
    }
    for key in &old {
        if !keys.contains(key) {
            errors.push(format!("historical spawn key omitted: {key}"));
        }
    }
    let additions: BTreeSet<_> = keys.difference(&old).copied().collect();
    let reservations = contract["reservations"].as_object();
    let reviewed: BTreeSet<_> = reservations
        .into_iter()
        .flat_map(|m| m.keys().map(String::as_str))
        .collect();
    if additions != reviewed {
        errors
            .push("spawn key reservations do not exactly explain the historical additions".into());
    }
    for (key, reason) in reservations.into_iter().flatten() {
        if !reason.as_str().is_some_and(|s| !s.trim().is_empty()) {
            errors.push(format!("spawn key reservation lacks review: {key}"));
        }
    }
    let Some(bound) = report.methods.get("launch.spawn") else {
        errors.push("launch.spawn source binding missing".into());
        return errors;
    };
    let roots: BTreeSet<_> = bound
        .fields
        .iter()
        .filter_map(|p| p.split('.').next())
        .collect();
    if roots.len() < 40 {
        errors.push(format!(
            "launch.spawn source root population collapsed: {}",
            roots.len()
        ));
    }
    for field in roots {
        if !keys.contains(field) {
            errors.push(format!(
                "launch.spawn caller root missing canonical spelling: {field}"
            ));
        }
    }
    errors
}
