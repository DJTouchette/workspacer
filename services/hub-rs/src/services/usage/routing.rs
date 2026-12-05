//! Shared standalone/embedded routing policy. Requests never supply quota evidence.
use crate::services::usage::limits;
mod audit;
pub(crate) use audit::SpawnAudit;
mod auto;
mod events;
pub(crate) mod path;
mod preferences;
mod preview;
use path::path_within;
mod raw;
mod sampler;
#[cfg(windows)]
mod windows_audit;
use anyhow::{Context, Result, bail};
pub use raw::validate_preferences_raw;
pub use sampler::UsageSampler;
pub(crate) use sampler::{Daemon, install};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

fn word(v: &Value) -> &str {
    v.as_str().unwrap_or("").trim()
}
fn provider(s: &str) -> String {
    match s.trim().to_lowercase().as_str() {
        "anthropic" => "claude".into(),
        "openai" => "codex".into(),
        s => s.into(),
    }
}
fn model(s: &str) -> String {
    let s = s.trim().to_lowercase();
    for suffix in ["[1m]", "-1m"] {
        if s.len() > suffix.len() && s.ends_with(suffix) {
            return s[..s.len() - suffix.len()].into();
        }
    }
    s
}
/// A model's exact spelling for the ceiling: like [`model`] but keeping the
/// window marker, with `-1m` and `[1m]` spelled alike.
fn spelling(s: &str) -> String {
    let bare = model(s);
    if bare.len() < s.trim().len() {
        format!("{bare}[1m]")
    } else {
        bare
    }
}
fn merge(base: &mut Value, patch: &Value) {
    if let (Some(dst), Some(src)) = (base.as_object_mut(), patch.as_object()) {
        for (k, v) in src {
            if v.is_null() {
                continue;
            }
            if let Some(old) = dst.get_mut(k) {
                merge(old, v);
            } else {
                dst.insert(k.clone(), v.clone());
            }
        }
    } else if !patch.is_null() {
        *base = patch.clone();
    }
}
fn defaults() -> Value {
    serde_yaml::from_str(include_str!("routing.default.yaml")).expect("compiled routing policy")
}
fn validate_matrix_shape(matrix: &Value) -> Result<()> {
    for key in [
        "roles",
        "profiles",
        "providers",
        "thresholds",
        "mode_shifts",
        "modes",
        "ceilings",
        "capability_ranks",
    ] {
        if !matrix[key].is_object() {
            bail!("routing {key} must be a mapping");
        }
    }
    // Optional, but when present every signal must map levels to capabilities.
    if let Some(floors) = matrix.get("signal_floors") {
        let floors = floors
            .as_object()
            .context("routing signal_floors must be a mapping")?;
        for (signal, levels) in floors {
            if !levels
                .as_object()
                .is_some_and(|levels| levels.values().all(Value::is_string))
            {
                bail!("routing signal_floors.{signal} must map levels to capabilities");
            }
        }
    }
    for rows in matrix["profiles"].as_object().unwrap().values() {
        let rows = rows
            .as_object()
            .context("routing profile must be mapping")?;
        for row in rows.values() {
            if !row.is_object() {
                bail!("routing assignment must be mapping");
            }
            if let Some(alternatives) = row.get("alternatives")
                && !alternatives
                    .as_array()
                    .is_some_and(|a| a.iter().all(Value::is_object))
            {
                bail!("routing alternatives must be assignment array");
            }
        }
    }
    Ok(())
}
fn normalize(matrix: &mut Value) {
    for profile in matrix["profiles"]
        .as_object_mut()
        .into_iter()
        .flat_map(|m| m.values_mut())
    {
        for row in profile
            .as_object_mut()
            .into_iter()
            .flat_map(|m| m.values_mut())
        {
            row["provider"] = provider(word(&row["provider"])).into();
            for alt in row["alternatives"].as_array_mut().into_iter().flatten() {
                alt["provider"] = provider(word(&alt["provider"])).into();
            }
        }
    }
}
fn candidates(row: &Value) -> Vec<&Value> {
    std::iter::once(row)
        .chain(row["alternatives"].as_array().into_iter().flatten())
        .collect()
}
fn catalog_refusal(matrix: &Value, candidate: &Value) -> Option<String> {
    let provider = word(&candidate["provider"]);
    let catalog = &matrix["_catalog"][provider];
    if catalog["state"] == "unavailable" {
        return Some(format!("{provider} reported no launchable model"));
    }
    // An unanswered catalog cannot refute an assignment. Positive answers
    // replace the Go deferred catalog Issues when judging fallover candidates.
    if catalog["state"] != "available" {
        return None;
    }
    let models = catalog["models"]
        .as_array()
        .filter(|models| !models.is_empty())?;
    let requested = word(&candidate["model"]);
    let Some(model) = models
        .iter()
        .find(|model| word(&model["id"]).eq_ignore_ascii_case(requested))
    else {
        return Some(format!(
            "{provider} catalog does not serve model {requested}"
        ));
    };
    let effort = word(&candidate["effort"]);
    if !effort.is_empty()
        && model["effortLevels"].as_array().is_some_and(|levels| {
            !levels.is_empty()
                && !levels
                    .iter()
                    .any(|level| word(level).eq_ignore_ascii_case(effort))
        })
    {
        return Some(format!(
            "{provider} catalog does not support effort {effort} for {requested}"
        ));
    }
    None
}
fn rank(matrix: &Value, c: &str) -> i64 {
    matrix["capability_ranks"][c].as_i64().unwrap_or(i64::MAX)
}
fn active_profile(matrix: &Value) -> &str {
    let named = word(&matrix["active_profile"]);
    if matrix["profiles"].get(named).is_some() {
        named
    } else {
        "mixed"
    }
}
fn assignment(matrix: &Value, profile: &str, cap: &str, pin: &str) -> Result<Value> {
    let row = &matrix["profiles"][profile][cap];
    if row.is_null() {
        bail!("profile {profile} does not resolve capability {cap}");
    }
    if pin.is_empty() {
        return Ok(row.clone());
    }
    for a in candidates(row) {
        if provider(word(&a["provider"])) == pin {
            return Ok(a.clone());
        }
    }
    for rows in matrix["profiles"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        for a in candidates(&rows[cap]) {
            if provider(word(&a["provider"])) == pin {
                return Ok(a.clone());
            }
        }
    }
    bail!("capability {cap} cannot be routed on explicitly requested provider {pin}")
}
fn canonical(path: &str) -> Option<PathBuf> {
    if !Path::new(path).is_absolute() {
        None
    } else {
        std::fs::canonicalize(path).ok()
    }
}
fn ceiling<'a>(matrix: &'a Value, cwd: &str) -> Option<(&'a str, &'a Value)> {
    let rows = matrix["ceilings"].as_object()?;
    let mut best = rows.get_key_value("default").map(|(k, v)| (k.as_str(), v));
    let mut longest = 0;
    if let Some(cwd) = canonical(cwd) {
        for (key, value) in rows {
            if key == "default" {
                continue;
            }
            if let Some(root) = canonical(key)
                && path_within(&cwd, &root)
                && root.as_os_str().len() > longest
            {
                longest = root.as_os_str().len();
                best = Some((key.as_str(), value));
            }
        }
    }
    best
}
fn freshness(matrix: &Value, params: &Value) -> Option<String> {
    let profile = active_profile(matrix);
    let role = word(&params["role"]);
    let mut caps = vec![
        word(&params["capability"]).to_lowercase(),
        word(&matrix["roles"][role]).to_lowercase(),
    ];
    for shift in matrix["mode_shifts"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        caps.push(word(&shift[role]).to_lowercase());
    }
    caps.into_iter()
        .find(|c| !c.is_empty() && matrix["profiles"][profile][c]["fresh"] == true)
}
/// Whether any row (host authority included) names this provider and this
/// exact model spelling, window marker included.
fn lists_spelling(matrix: &Value, p: &str, m: &str) -> bool {
    let exact = spelling(m);
    (matrix["_host_authority"].is_object() && lists_spelling(&matrix["_host_authority"], p, m))
        || matrix["profiles"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .flat_map(|profile| profile.as_object().into_iter().flat_map(|m| m.values()))
            .flat_map(candidates)
            .any(|a| provider(word(&a["provider"])) == p && spelling(word(&a["model"])) == exact)
}
/// The capability rank a named provider/model/effort selection carries, for
/// the directory ceiling ([`sanitize`], [`within_ceiling`]). The rows that
/// name the provider and model are ranked by [`effort_rank`].
///
/// When the matrix lists the request's exact spelling (window marker
/// included), an effort those rows name, or no effort, ranks by them alone,
/// so plain `opus` is not merged up with an `opus[1m]` listed above it. Any
/// other effort also ranks by the ladder over every spelling of the model,
/// so an effort above every `opus[1m]` row still meets `opus` at `max`. A
/// window spelling never ranks below every spelling of its model at the same
/// effort. A spelling the matrix does not list ranks by every spelling.
fn named_rank(matrix: &Value, p: &str, m: &str, e: &str) -> i64 {
    ranked(matrix, p, m, e, false)
}
/// [`named_rank`], or with `bare` the rank of a no-effort *row*: no effort
/// then matches only the rows that name none, since such a row launches at
/// the provider's default effort rather than at every effort.
fn ranked(matrix: &Value, p: &str, m: &str, e: &str, bare: bool) -> i64 {
    if p.is_empty() || m.is_empty() {
        return 0;
    }
    let host = if matrix["_host_authority"].is_object() {
        ranked(&matrix["_host_authority"], p, m, e, bare)
    } else {
        0
    };
    // Every row naming this provider and model: rank, effort, spelling.
    let mut spelled: Vec<(i64, String, String)> = vec![];
    for profile in matrix["profiles"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        for (cap, row) in profile.as_object().into_iter().flat_map(|m| m.iter()) {
            for a in candidates(row) {
                if provider(word(&a["provider"])) == p && model(word(&a["model"])) == model(m) {
                    spelled.push((
                        rank(matrix, cap),
                        word(&a["effort"]).to_ascii_lowercase(),
                        spelling(word(&a["model"])),
                    ));
                }
            }
        }
    }
    let exact = spelling(m);
    let effort = e.trim().to_ascii_lowercase();
    if bare && effort.is_empty() {
        spelled.retain(|r| r.1.is_empty());
    }
    let every: Vec<(i64, String)> = spelled.iter().map(|r| (r.0, r.1.clone())).collect();
    let own: Vec<(i64, String)> = spelled
        .iter()
        .filter(|r| r.2 == exact)
        .map(|r| (r.0, r.1.clone()))
        .collect();
    let matched = if own.is_empty() {
        effort_rank(p, &every, &effort)
    } else {
        let named = effort.is_empty() || own.iter().any(|r| r.1 == effort);
        let windowed = exact != model(m);
        if named && !windowed {
            effort_rank(p, &own, &effort)
        } else {
            effort_rank(p, &own, &effort).max(effort_rank(p, &every, &effort))
        }
    };
    host.max(matched.unwrap_or(0))
}
/// The rank of `rows` (capability rank, effort) for one model at `effort`.
/// No effort matches every row. A named effort matches rows at that effort.
/// When no row names it and the effort is on the provider's ladder, the
/// ladder decides. Below every effort named, it ranks as the no-effort row
/// if there is one. Otherwise it ranks like the weakest named effort at or
/// above it, else the strongest row; a no-effort row counts as matching it
/// too. An effort off the provider's ladder (or a provider with none)
/// matches exactly or not at all.
fn effort_rank(p: &str, rows: &[(i64, String)], effort: &str) -> Option<i64> {
    fn strongest_of<'a>(rows: impl Iterator<Item = &'a (i64, String)>) -> Option<i64> {
        rows.map(|r| r.0).max()
    }
    if effort.is_empty() {
        strongest_of(rows.iter())
    } else if let Some(exact) = strongest_of(rows.iter().filter(|r| r.1 == effort)) {
        Some(exact)
    } else if let Some(at) = effort_rung(p, effort) {
        let wildcard = strongest_of(rows.iter().filter(|r| r.1.is_empty()));
        let rungs: Vec<usize> = rows.iter().filter_map(|r| effort_rung(p, &r.1)).collect();
        if wildcard.is_some() && rungs.iter().all(|rung| at < *rung) {
            // Below every effort named for the model: it is the model's
            // no-effort row (sonnet `low` is the cheap sonnet, not the
            // balanced sonnet at `high`).
            wildcard
        } else {
            // The nearest named effort at or above this one, on the ladder.
            let nearest = rungs.iter().filter(|rung| **rung >= at).min().copied();
            let ladder = match nearest {
                Some(nearest) => strongest_of(
                    rows.iter()
                        .filter(|r| effort_rung(p, &r.1) == Some(nearest)),
                ),
                None => strongest_of(rows.iter()),
            };
            ladder.max(wildcard)
        }
    } else {
        None
    }
}
/// Whether a spawn of `model` at `effort` stays inside the directory ceiling
/// for `cwd`, by the same named-selection test the spawn's ceiling scrub
/// ([`sanitize`]) applies. Routing uses it so it never proposes an effort the
/// scrub would then replace.
pub(crate) fn within_ceiling(
    matrix: &Value,
    cwd: &str,
    provider_id: &str,
    model_name: &str,
    effort: &str,
) -> bool {
    let Some((_, c)) = ceiling(matrix, cwd) else {
        return true;
    };
    let max = word(&c["max_capability"]);
    let limit = rank(matrix, max);
    max.is_empty()
        || limit == i64::MAX
        || named_rank(matrix, &provider(provider_id), model_name, effort) <= limit
}
/// Whether the ceiling's replacement row `safe` is itself within `limit`.
/// A selection the policy lists at the ceiling and again higher (Codex sol
/// at `xhigh` is both `frontier_max` and `frontier_plus`) is the policy's
/// own row, and a no-effort row ranks among no-effort rows. What fails is a
/// row ranked above the ceiling by another row, such as an `opus[1m]` high
/// listed at `balanced` while `opus` high is `frontier_max`.
fn replacement_within(matrix: &Value, limit: i64, safe: &Value) -> bool {
    let p = provider(word(&safe["provider"]));
    let m = word(&safe["model"]);
    let e = word(&safe["effort"]).to_ascii_lowercase();
    let r = ranked(matrix, &p, m, &e, true);
    r <= limit || r <= listed_rank(matrix, &p, m, &e)
}
/// The strongest capability that lists exactly this provider, model spelling
/// and effort (host authority included); 0 when none does.
fn listed_rank(matrix: &Value, p: &str, m: &str, e: &str) -> i64 {
    let host = if matrix["_host_authority"].is_object() {
        listed_rank(&matrix["_host_authority"], p, m, e)
    } else {
        0
    };
    let exact = spelling(m);
    let mut strongest = host;
    for profile in matrix["profiles"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        for (cap, row) in profile.as_object().into_iter().flat_map(|m| m.iter()) {
            for a in candidates(row) {
                if provider(word(&a["provider"])) == p
                    && spelling(word(&a["model"])) == exact
                    && word(&a["effort"]).eq_ignore_ascii_case(e)
                {
                    strongest = strongest.max(rank(matrix, cap));
                }
            }
        }
    }
    strongest
}
/// The refusal when a ceiling has no replacement row within it: the spawn is
/// denied rather than launched above the ceiling ([`sanitize`], [`select`]).
fn no_row_within(key: &str, max: &str, p: &str, m: &str, e: &str) -> anyhow::Error {
    let effort = if e.is_empty() {
        "the default effort"
    } else {
        e
    };
    anyhow::Error::new(NoRowWithin(format!(
        "ceiling {key} ({max}): the routing policy has no row within it for {p} {m} at {effort}"
    )))
}
/// A ceiling with no replacement row within it. Its text names the ceiling,
/// model and effort; a refused spawn adds that nothing launched, while an
/// auto decision says the spawn goes on unrouted (the launch is still
/// checked against the ceiling).
#[derive(Debug)]
pub(crate) struct NoRowWithin(pub(crate) String);
impl std::fmt::Display for NoRowWithin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}; no substitute was launched", self.0)
    }
}
impl std::error::Error for NoRowWithin {}
// Read the same model carriers as actual spawn admission. A canonical-only
// selection must not disappear at the ceiling lookup, and two conflicting
// companions must not let policy authorize one model while a provider uses another.
/// The requested model as `(canonical, spelling)`. The spelling keeps a
/// Claude window marker (`opus[1m]` for `opus` at 1M); the ceiling ranks it
/// exactly when the matrix lists that spelling.
fn requested_selection(params: &Value) -> Result<(String, String)> {
    fn optional_text<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>> {
        match params.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok((!value.trim().is_empty()).then_some(value.as_str())),
            _ => bail!("{key} must be text"),
        }
    }
    let window = match params.get("contextWindow") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|value| *value > 0)
                .ok_or_else(|| anyhow::anyhow!("invalid-context-window"))?,
        ),
    };
    let legacy = optional_text(params, "model")?;
    let identity = optional_text(params, "modelIdentity")?;
    let Some(pin) = optional_text(params, "provider")? else {
        // A remote profile/default may choose the provider. Preserve the
        // reference's unknown-provider classification rather than guessing it.
        // The two syntax families are Claude markers and opaque identities;
        // conflicting companions that neither family accepts are always invalid.
        if legacy.is_some()
            && identity.is_some()
            && !["claude", "codex"].iter().any(|provider| {
                crate::model_selection::normalize_model_input(provider, legacy, identity, window)
                    .is_ok()
            })
        {
            bail!("invalid model selection: conflicting-model-identity");
        }
        let named = identity.or(legacy).unwrap_or_default().to_owned();
        let spelled = legacy.map_or_else(|| named.clone(), str::to_owned);
        return Ok((named, spelled));
    };
    Ok(
        crate::model_selection::normalize_model_input(pin, legacy, identity, window)
            .map_err(|error| anyhow::anyhow!("invalid model selection: {}", error.code()))?
            .map(|value| (value.selection.model, value.legacy_model))
            .unwrap_or_default(),
    )
}
/// Called after profile/config defaults resolve, and before any provider launches.
/// Only changed field names are returned; caller-authored receipts are never consulted.
pub fn sanitize(matrix: &Value, params: &mut Value) -> Result<Vec<String>> {
    if !word(&params["resumeSessionId"]).is_empty()
        && let Some(cap) = freshness(matrix, params)
    {
        bail!(
            "resume refused for session {}: routing.yaml capability {cap} requires fresh context; omit resumeSessionId",
            word(&params["resumeSessionId"])
        );
    }
    let (requested_model, requested_spelling) = requested_selection(params)?;
    let Some((key, c)) = ceiling(matrix, word(&params["cwd"])) else {
        return Ok(vec![]);
    };
    let max = word(&c["max_capability"]);
    if max.is_empty() {
        return Ok(vec![]);
    }
    let limit = rank(matrix, max);
    if limit == i64::MAX {
        bail!("ceiling {key} names unranked capability {max}; spawn refused");
    }
    let capability = word(&params["capability"]).to_lowercase();
    let p = provider(word(&params["provider"]));
    let over = (!capability.is_empty() && rank(matrix, &capability) > limit)
        || named_rank(matrix, &p, &requested_spelling, word(&params["effort"])) > limit;
    if !over {
        return Ok(vec![]);
    }
    if params["exactModel"] == true {
        bail!(
            "exactModel conflicts with routing.yaml {key} capability ceiling {max}; no substitute was launched"
        );
    }
    let safe = assignment(matrix, active_profile(matrix), max, &p)?;
    if safe["enabled"] == false
        || matrix["providers"][word(&safe["provider"])]["enabled"] == false
        || word(&safe["model"]).is_empty()
    {
        bail!("ceiling {key} has no enabled concrete replacement");
    }
    if !replacement_within(matrix, limit, &safe) {
        let named = if requested_spelling.is_empty() {
            word(&safe["model"])
        } else {
            requested_spelling.as_str()
        };
        let effort = if word(&params["effort"]).is_empty() {
            word(&safe["effort"])
        } else {
            word(&params["effort"])
        };
        let named_provider = if p.is_empty() {
            provider(word(&safe["provider"]))
        } else {
            p.clone()
        };
        return Err(no_row_within(key, max, &named_provider, named, effort));
    }
    let mut changed: Vec<String> = vec![];
    for (field, value) in [
        ("capability", json!(max)),
        ("provider", safe["provider"].clone()),
        ("model", safe["model"].clone()),
        ("effort", safe["effort"].clone()),
    ] {
        // The same model in another spelling (`opus[1m]` for `opus`) is not
        // a model change: the spawn keeps its spelling and window, and only
        // what really changed (often just the effort) is scrubbed. That holds
        // only while the requested spelling is itself within the ceiling at
        // the clamped effort: a policy that lists `opus[1m]` above `opus`
        // gets the safe row verbatim, and the window is dropped.
        let same_model = field == "model"
            && !requested_model.is_empty()
            && model(&requested_model) == model(word(&value))
            && (spelling(&requested_spelling) == spelling(word(&value))
                || !lists_spelling(matrix, &p, &requested_spelling)
                || named_rank(matrix, &p, &requested_spelling, word(&safe["effort"])) <= limit);
        // The model is compared by spelling, so `{model: opus,
        // contextWindow: 1M}` replaced by plain `opus` is a model change.
        let differs = if field == "model" && !requested_spelling.is_empty() {
            spelling(&requested_spelling) != spelling(word(&value))
        } else {
            params[field] != value
        };
        if differs && !same_model {
            changed.push(field.into());
            if value.is_null() {
                params
                    .as_object_mut()
                    .context("spawn requires object")?
                    .remove(field);
            } else {
                params[field] = value;
            }
        }
    }
    // A replaced model or provider takes its own window: the requested
    // identity and window never ride along to a launch or a peer, whichever
    // caller (local spawn or remote dispatch) audits these params.
    if changed
        .iter()
        .any(|field| matches!(field.as_str(), "model" | "provider"))
    {
        let map = params.as_object_mut().context("spawn requires object")?;
        for key in ["modelIdentity", "contextWindow"] {
            if map.remove(key).is_some() {
                changed.push(key.into());
            }
        }
    }
    Ok(changed)
}
fn mode(matrix: &Value, cap: &Value, demand: Option<f64>) -> (&'static str, bool) {
    let p = word(&cap["provider"]);
    let local = word(&matrix["modes"]["providers"][p]);
    let global = word(&matrix["modes"]["global"]);
    let manual = if local.is_empty() || local == "auto" {
        global
    } else {
        local
    };
    match manual {
        "normal" => return ("normal", true),
        "conserve" => return ("conserve", true),
        "spend_down" => return ("spend_down", true),
        _ => {}
    }
    let health = word(&cap["effectiveHealth"]);
    let pace = word(&cap["pace"]["state"]);
    let buckets: Vec<&Value> = cap["buckets"].as_array().into_iter().flatten().collect();
    if matches!(health, "red" | "exhausted")
        || pace == "overspending"
        || demand.is_some_and(|d| {
            buckets
                .iter()
                .any(|b| b["remainingPercent"].as_f64().is_some_and(|r| d > r))
        })
    {
        return ("conserve", false);
    }
    if health == "green" && !matches!(pace, "ahead" | "overspending") {
        let th = &matrix["thresholds"]["spend_down"];
        if let Some(demand) = demand {
            for b in buckets {
                if let (Some(t), Some(r)) = (
                    b["resetsInSeconds"].as_f64(),
                    b["remainingPercent"].as_f64(),
                ) && t > 0.
                    && t < th["time_to_reset_minutes"].as_f64().unwrap_or(0.) * 60.
                    && r >= th["min_remaining_pct"].as_f64().unwrap_or(100.)
                    && demand
                        <= r * th["max_forecast_pct_of_remaining"].as_f64().unwrap_or(0.) / 100.
                {
                    return ("spend_down", false);
                }
            }
        }
    }
    ("normal", false)
}
fn forecast(matrix: &Value, params: &Value) -> Value {
    if let Some(pct) = params["forecastDemandBeforeResetPct"].as_f64() {
        return json!({"known":pct>=0.,"pctOfAllowance":pct.max(0.),"because":if pct>=0. {format!("caller forecasts {pct}% of allowance before reset")}else{"negative forecast cannot establish demand".into()}});
    }
    let mut units = 0.;
    let mut counts = std::collections::BTreeMap::<String, i64>::new();
    let mut unknown = Vec::new();
    for work in params["expectedWork"].as_array().into_iter().flatten() {
        let n = work["count"].as_i64().unwrap_or(0);
        if n <= 0 {
            continue;
        }
        let phase = word(&work["phase"]);
        if let Some(w) = matrix["forecast_weights"][phase].as_f64() {
            units += n as f64 * w;
            *counts.entry(phase.into()).or_default() += n;
        } else {
            unknown.push(phase.to_string());
        }
    }
    unknown.sort();
    let phases: Vec<_> = counts
        .iter()
        .map(|(p, n)| format!("{p} x{n} @ {}", matrix["forecast_weights"][p]))
        .collect();
    json!({"known":false,"pctOfAllowance":0,"units":units,"phases":phases,"unweightedPhases":unknown,"because":"weighted work units are not a measured quota percentage"})
}
fn usable(matrix: &Value, row: &Value, capacity: &Value, mode: &str) -> bool {
    row["enabled"] != false
        && matrix["providers"][word(&row["provider"])]["enabled"] != false
        && !word(&row["model"]).is_empty()
        && !matches!(word(&capacity["effectiveHealth"]), "red" | "exhausted")
        && mode != "conserve"
}
/// The one reasoning-effort ladder per provider, lowest rung first. Mode effort
/// steps, preference classification and spawn-time effort clamping all read
/// it; a provider without a ladder has no ordered effort.
pub(crate) fn effort_ladder(provider: &str) -> &'static [&'static str] {
    match provider {
        "claude" => &["low", "medium", "high", "xhigh", "max"],
        "codex" => &["minimal", "low", "medium", "high", "xhigh"],
        _ => &[],
    }
}
pub(crate) fn effort_rung(provider: &str, effort: &str) -> Option<usize> {
    effort_ladder(provider).iter().position(|x| *x == effort)
}
/// Raise `effort` to `floor` on the provider's ladder. An effort or floor the
/// ladder does not know is returned unchanged.
pub(crate) fn clamp_effort(provider: &str, effort: &str, floor: &str) -> String {
    match (effort_rung(provider, effort), effort_rung(provider, floor)) {
        (Some(at), Some(min)) if at < min => floor.to_owned(),
        _ => effort.to_owned(),
    }
}
/// Whether a provider can launch on this host. `_ready` is injected per
/// decision (the `launch.providers` rule); without it every provider counts.
fn ready(matrix: &Value, provider: &str) -> bool {
    !matrix["_ready"].is_object() || matrix["_ready"][provider] == true
}
/// The strongest capability floor `difficulty`, `risk` and `decisionDensity`
/// name in `signal_floors`, and which signal set it. Floors only ever raise.
fn signal_floor(
    matrix: &Value,
    params: &Value,
    reasons: &mut Vec<String>,
) -> Option<(String, String)> {
    let mut best: Option<(String, String)> = None;
    for signal in ["difficulty", "risk", "decisionDensity"] {
        let raw = word(&params[signal]).to_lowercase();
        if raw.is_empty() {
            continue;
        }
        // `critical` is the top risk level; `extreme` is accepted as its alias.
        let level = if signal == "risk" && raw == "extreme" {
            "critical".to_owned()
        } else {
            raw
        };
        let Some(floor) = matrix["signal_floors"][signal].get(&level) else {
            reasons.push(format!(
                "unknown {signal} level {level:?}; it sets no capability floor"
            ));
            continue;
        };
        let floor = word(floor);
        if floor.is_empty() {
            continue;
        }
        if rank(matrix, floor) == i64::MAX {
            reasons.push(format!(
                "signal_floors.{signal}.{level} names unranked capability {floor}; ignored"
            ));
            continue;
        }
        if best
            .as_ref()
            .is_none_or(|(current, _)| rank(matrix, floor) > rank(matrix, current))
        {
            best = Some((floor.to_owned(), format!("{signal} {level}")));
        }
    }
    best
}
/// Where a floor raise lands. A fresh-context capability (the review family)
/// stays fresh: the lowest fresh capability at or above the floor's rank.
fn floor_target(matrix: &Value, profile: &str, current: &str, floor: &str) -> String {
    let rows = &matrix["profiles"][profile];
    if rows[current]["fresh"] != true {
        return floor.to_owned();
    }
    let need = rank(matrix, floor);
    rows.as_object()
        .into_iter()
        .flat_map(|m| m.iter())
        .filter(|(c, row)| {
            row["fresh"] == true && rank(matrix, c) >= need && rank(matrix, c) != i64::MAX
        })
        .min_by_key(|(c, _)| (rank(matrix, c), (*c).clone()))
        .map(|(c, _)| c.clone())
        .unwrap_or_else(|| floor.to_owned())
}
fn effort_step(matrix: &Value, row: &mut Value, cap: &str, mode: &str) -> Option<Value> {
    let shifts = &matrix["mode_shifts"][mode];
    let step = shifts["effort_step"].as_i64().unwrap_or(0);
    if step == 0
        || !shifts["effort_step_capabilities"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == cap))
    {
        return None;
    }
    let from = word(&row["effort"]).to_string();
    let ladder = effort_ladder(word(&row["provider"]));
    let mut to = from.clone();
    let mut reason = "effort ladder unavailable or unspecified";
    if let Some(at) = ladder.iter().position(|x| *x == from) {
        let floor = word(&row["min_effort"]);
        let min = ladder.iter().position(|x| *x == floor).unwrap_or(0);
        if min <= at {
            to = ladder[(at as i64 + step).clamp(min as i64, ladder.len() as i64 - 1) as usize]
                .into();
            reason = "mode effort step bounded by provider ladder and min_effort";
        } else {
            reason = "min_effort exceeds declared effort; step refused";
        }
    }
    if !to.is_empty() {
        row["effort"] = to.clone().into();
    }
    Some(json!({"from":from,"to":to,"step":step,"because":reason}))
}
pub fn select(matrix: &Value, params: &Value, report: &Value, now: i64) -> Result<Value> {
    let role = word(&params["role"]);
    let shipped = defaults();
    // An explicit capability is the starting point: the role's mode shifts
    // do not apply, and no role is needed.
    let explicit = word(&params["capability"]).to_lowercase();
    let declared = word(&matrix["roles"][role]);
    let base = if !explicit.is_empty() {
        explicit.as_str()
    } else if declared.is_empty()
        || matrix["profiles"][active_profile(matrix)]
            .get(declared)
            .is_none()
    {
        word(&shipped["roles"][role])
    } else {
        declared
    };
    if base.is_empty() {
        return Ok(
            json!({"role":role,"capability":"","baseCapability":"","profile":matrix["active_profile"],"provider":"","mode":"normal","eligible":false,"decidedAt":now,"reason":[format!("unknown routing role {role:?}")]}),
        );
    }
    if !explicit.is_empty() && rank(matrix, base) == i64::MAX {
        return Ok(
            json!({"role":role,"capability":base,"baseCapability":base,"profile":matrix["active_profile"],"provider":"","mode":"normal","eligible":false,"decidedAt":now,"reason":[format!("unknown routing capability {base:?}")]}),
        );
    }
    let profile = if word(&params["profile"]).is_empty()
        || matrix["profiles"].get(word(&params["profile"])).is_none()
    {
        active_profile(matrix)
    } else {
        word(&params["profile"])
    };
    let pin = provider(if word(&params["provider"]).is_empty() {
        word(&params["preferredProvider"])
    } else {
        word(&params["provider"])
    });
    let account = if word(&params["account"]).is_empty() {
        word(&params["profileId"])
    } else {
        word(&params["account"])
    };
    let demand = params["forecastDemandBeforeResetPct"]
        .as_f64()
        .filter(|d| d.is_finite() && *d >= 0.);
    let mut row = match assignment(matrix, profile, base, &pin) {
        Ok(row) => row,
        Err(error) => {
            return Ok(
                json!({"role":role,"capability":base,"baseCapability":base,"profile":profile,"provider":pin,"mode":"normal","eligible":false,"decidedAt":now,"reason":[error.to_string()]}),
            );
        }
    };
    if matrix["providers"][word(&row["provider"])]["enabled"] == false {
        return Ok(
            json!({"role":role,"capability":base,"baseCapability":base,"profile":profile,"provider":row["provider"],"mode":"normal","eligible":false,"decidedAt":now,"reason":["subject provider explicitly disabled"]}),
        );
    }
    let capacity = limits::capacity(matrix, report, word(&row["provider"]), account, now);
    let (mode, manual) = mode(matrix, &capacity, demand);
    let mode_provider = word(&row["provider"]).to_string();
    let mut reasons = vec![format!(
        "{mode_provider}: observed {}, effective {}, mode {mode}",
        word(&capacity["health"]),
        word(&capacity["effectiveHealth"])
    )];
    if role == "supervisor" {
        reasons.push(
            "roles.supervisor does not choose the Fleet Manager's launch: the manager uses agents.managerProvider and agents.managerModels".into(),
        );
    }
    if !explicit.is_empty() {
        reasons.push(format!(
            "explicit capability {base} is the starting point; role mode shifts do not apply"
        ));
    }
    let mut cap = base.to_string();
    let shift = if explicit.is_empty() {
        word(&matrix["mode_shifts"][mode][role])
    } else {
        ""
    };
    let mut shift_capacity = None;
    if !shift.is_empty()
        && let Ok(candidate) = assignment(matrix, profile, shift, &pin)
    {
        let landing = limits::capacity(matrix, report, word(&candidate["provider"]), account, now);
        let (landing_mode, _) = self::mode(matrix, &landing, demand);
        if word(&candidate["provider"]) == mode_provider
            || usable(matrix, &candidate, &landing, landing_mode)
        {
            cap = shift.into();
            row = candidate;
            reasons.push(format!("{mode} shifts {role} from {base} to {cap}"));
        }
        shift_capacity = Some(landing);
    }
    // Signals only raise, after any mode shift, so conserve cannot drop work
    // below its floor; a directory ceiling below still caps the result.
    if let Some((floor, why)) = signal_floor(matrix, params, &mut reasons)
        && rank(matrix, &floor) > rank(matrix, &cap)
    {
        let target = floor_target(matrix, profile, &cap, &floor);
        match assignment(matrix, profile, &target, &pin) {
            Ok(candidate) => {
                reasons.push(format!("{why} raises capability {cap} to {target}"));
                cap = target;
                row = candidate;
            }
            Err(error) => reasons.push(format!("{why} floor {target} not applied: {error}")),
        }
    }
    let mut ceiling_out = None;
    if let Some((key, limit)) = ceiling(matrix, word(&params["cwd"])) {
        let max = word(&limit["max_capability"]);
        if !max.is_empty() {
            if rank(matrix, max) == i64::MAX {
                bail!("ceiling {key} cannot rank {max}");
            }
            let refused = rank(matrix, &cap) > rank(matrix, max);
            ceiling_out = Some(json!({"key":key,"maxCapability":max,"capabilityRefused":refused}));
            if refused {
                cap = max.into();
                row = assignment(matrix, profile, &cap, &pin)?;
                reasons.push(format!(
                    "directory ceiling {key} clamps capability to {cap}"
                ));
            }
        }
    }
    let primary = row.clone();
    let mut fell_over = None;
    if pin.is_empty()
        && row["alternatives"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    {
        let previous = provider(word(&params["previousProvider"]));
        let independent =
            params["independentFamily"] == true || params["requireIndependentFamily"] == true;
        let mut options = candidates(&primary);
        if independent && !previous.is_empty() {
            options.sort_by_key(|a| provider(word(&a["provider"])) == previous);
        }
        // An unready candidate is skipped. If the first choice itself cannot
        // launch here, the first ready candidate serves even when no
        // candidate has comfortable capacity.
        let mut first_ready = None;
        let mut chosen = None;
        for candidate in options {
            if let Some(reason) = catalog_refusal(matrix, candidate) {
                reasons.push(reason);
                continue;
            }
            let candidate_provider = word(&candidate["provider"]);
            if !ready(matrix, candidate_provider) {
                reasons.push(format!(
                    "{candidate_provider} is not ready on this host (no launcher found)"
                ));
                continue;
            }
            let candidate_capacity =
                limits::capacity(matrix, report, candidate_provider, account, now);
            let (candidate_mode, _) = self::mode(matrix, &candidate_capacity, demand);
            if usable(matrix, candidate, &candidate_capacity, candidate_mode) {
                chosen = Some((candidate, candidate_capacity));
                break;
            }
            if first_ready.is_none() {
                first_ready = Some((candidate, candidate_capacity));
            }
        }
        let pick = chosen.or_else(|| {
            (!ready(matrix, word(&primary["provider"])))
                .then_some(first_ready)
                .flatten()
        });
        if let Some((candidate, candidate_capacity)) = pick
            && candidate != &primary
        {
            row = candidate.clone();
            fell_over = Some(primary.clone());
            shift_capacity = Some(candidate_capacity);
            reasons.push(format!(
                "selected alternative {} {}",
                word(&row["provider"]),
                word(&row["model"])
            ));
        }
    }
    let row_ready = ready(matrix, word(&row["provider"]));
    if !row_ready {
        reasons.push(if pin.is_empty() {
            format!(
                "no candidate for {cap} is ready on this host ({} has no launcher)",
                word(&row["provider"])
            )
        } else {
            format!("requested provider {pin} is not ready on this host (no launcher found)")
        });
    }
    let step_mode = if mode == "normal" && capacity["pace"]["state"] == "ahead" {
        let landing = shift_capacity
            .as_ref()
            .filter(|c| c["provider"] == row["provider"])
            .unwrap_or(&capacity);
        if landing["pace"]["state"] == "ahead" {
            "conserve"
        } else {
            "normal"
        }
    } else {
        mode
    };
    let stepped = if matrix["mode_shifts"][step_mode]["effort_step"]
        .as_i64()
        .unwrap_or(0)
        > 0
        && rank(matrix, &cap) > rank(matrix, base)
    {
        Some(
            json!({"from":row["effort"],"to":row["effort"],"because":"capability was already promoted; one promotion per decision"}),
        )
    } else {
        effort_step(matrix, &mut row, &cap, step_mode)
    };
    // A step the directory ceiling would scrub at spawn is not taken: the
    // decision must name what can actually launch.
    let stepped = stepped.map(|mut step| {
        let from = word(&step["from"]).to_owned();
        if step["to"] != step["from"]
            && !within_ceiling(
                matrix,
                word(&params["cwd"]),
                word(&row["provider"]),
                word(&row["model"]),
                word(&row["effort"]),
            )
        {
            row["effort"] = json!(from);
            step["to"] = json!(from);
            step["because"] = json!("the directory ceiling caps this effort; step refused");
            reasons.push(format!(
                "directory ceiling keeps {} {} at effort {from}",
                word(&row["provider"]),
                word(&row["model"])
            ));
        }
        step
    });
    // A row above the ceiling whose replacement is above it too is refused
    // at spawn ([`sanitize`]); the decision refuses it here the same way.
    if let Some((key, c)) = ceiling(matrix, word(&params["cwd"])) {
        let max = word(&c["max_capability"]);
        let limit = rank(matrix, max);
        let p = provider(word(&row["provider"]));
        if !max.is_empty()
            && limit != i64::MAX
            && named_rank(matrix, &p, word(&row["model"]), word(&row["effort"])) > limit
            && let Ok(safe) = assignment(matrix, active_profile(matrix), max, &p)
            && !replacement_within(matrix, limit, &safe)
        {
            return Err(no_row_within(
                key,
                max,
                &p,
                word(&row["model"]),
                word(&row["effort"]),
            ));
        }
    }
    let eligible = row["enabled"] != false
        && matrix["providers"][word(&row["provider"])]["enabled"] != false
        && !word(&row["model"]).is_empty()
        && row_ready;
    let mut out = json!({"role":role,"capability":cap,"baseCapability":base,"profile":profile,"provider":row["provider"],"model":if eligible {row["model"].clone()} else {json!("")},"effort":row["effort"],"fresh":row["fresh"]==true || primary["fresh"]==true,"eligible":eligible,"independentFamily":word(&params["previousProvider"]).is_empty() || provider(word(&params["previousProvider"]))!=provider(word(&row["provider"])),"mode":mode,"modeManual":manual,"modeProvider":mode_provider,"capacity":capacity,"demand":forecast(matrix,params),"reason":reasons,"decidedAt":now});
    if let Some(c) = ceiling_out {
        out["ceiling"] = c;
    }
    if let Some(c) = shift_capacity {
        out["shiftCapacity"] = c;
    }
    if let Some(c) = fell_over {
        out["fellOverFrom"] = c;
    }
    if let Some(c) = stepped {
        out["effortStep"] = c;
    }
    if !word(&row["min_effort"]).is_empty() {
        out["minEffort"] = row["min_effort"].clone();
    }
    if params["ticketId"].is_string() {
        out["ticketId"] = params["ticketId"].clone();
    }
    Ok(out)
}
struct State {
    matrix: Value,
    checked: Instant,
    stamp: String,
    error: Option<String>,
    catalog: Value,
    preferences: Option<preferences::Sources>,
}
/// Which providers can launch on this host, as `{provider: bool}`.
pub type Readiness = std::sync::Arc<dyn Fn() -> Value + Send + Sync>;
pub struct RoutingService {
    directory: PathBuf,
    log: audit::DecisionLog,
    state: Mutex<State>,
    /// The usage sampler `install` registers; spawn-time selection reads it.
    sampler: std::sync::OnceLock<std::sync::Arc<UsageSampler>>,
    /// The `launch.providers` readiness rule, installed with the host config.
    readiness: std::sync::OnceLock<Readiness>,
}
impl RoutingService {
    pub fn open(directory: PathBuf) -> Result<Self> {
        let (mut matrix, error, preferences) = match preferences::load(&directory) {
            Ok(source) => (source.effective.clone(), None, Some(source)),
            Err(error) => {
                // A broken managed overlay cannot erase valid host-owned ceilings.
                let mut base = defaults();
                if let Ok(bytes) = std::fs::read(directory.join("routing.yaml"))
                    && let Ok(patch) = serde_yaml::from_slice::<Value>(&bytes)
                    && patch.is_object()
                {
                    merge(&mut base, &patch);
                }
                if validate_matrix_shape(&base).is_err() {
                    base = defaults();
                }
                (base, Some(error.to_string()), None)
            }
        };
        normalize(&mut matrix);
        let stamp = stamp(&matrix);
        Ok(Self {
            log: audit::DecisionLog::new(&directory),
            directory,
            state: Mutex::new(State {
                matrix,
                checked: Instant::now(),
                stamp,
                error,
                catalog: json!({}),
                preferences,
            }),
            sampler: Default::default(),
            readiness: Default::default(),
        })
    }
    /// Install the host's provider readiness rule (once; later calls are ignored).
    pub fn set_readiness(&self, readiness: Readiness) {
        let _ = self.readiness.set(readiness);
    }
    /// The matrix a decision reads: the policy plus current readiness.
    fn decision_matrix(&self) -> Value {
        let mut matrix = self.matrix();
        if let Some(readiness) = self.readiness.get() {
            matrix["_ready"] = readiness();
        }
        matrix
    }
    pub fn matrix(&self) -> Value {
        let mut state = self.state.lock().unwrap();
        if state.checked.elapsed() >= Duration::from_secs(30) {
            state.checked = Instant::now();
            match preferences::load(&self.directory) {
                Ok(source) => {
                    state.preferences = Some(source.clone());
                    state.matrix = source.effective;
                    state.stamp = stamp(&state.matrix);
                    state.error = None;
                }
                Err(error) => state.error = Some(format!("{error}; previous policy retained")),
            }
        }
        let mut matrix = state.matrix.clone();
        matrix["_catalog"] = state.catalog.clone();
        matrix
    }

    pub fn preferences(
        &self,
        caller: &crate::Caller,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        preferences::handle(self, caller, method, params)
    }
    pub fn update_catalog(&self, provider: &str, models: Option<Vec<Value>>) {
        let mut state = self.state.lock().unwrap();
        state.catalog[provider] = match models {
            Some(models) => {
                json!({"state":if models.is_empty() && provider != "claude" {"unavailable"} else {"available"},"observedAt":chrono::Utc::now().timestamp_millis(),"models":models})
            }
            None => json!({"state":"unknown","observedAt":chrono::Utc::now().timestamp_millis()}),
        };
    }
    pub(super) fn catalog_pending(&self) -> bool {
        let matrix = self.matrix();
        matrix["profiles"]
            .as_object()
            .into_iter()
            .flat_map(|profiles| profiles.values())
            .flat_map(|profile| {
                profile
                    .as_object()
                    .into_iter()
                    .flat_map(|rows| rows.values())
            })
            .flat_map(candidates)
            .any(|row| {
                let provider = word(&row["provider"]);
                if provider.is_empty() {
                    return false;
                }
                let catalog = &matrix["_catalog"][provider];
                catalog["state"] != "available"
                    || catalog["models"].as_array().is_none_or(Vec::is_empty)
            })
    }
    pub fn catalog(&self) -> Value {
        self.state.lock().unwrap().catalog.clone()
    }
    pub fn sanitize_spawn(&self, params: &mut Value) -> Result<Vec<String>> {
        sanitize(&self.matrix(), params)
    }
    pub fn select(&self, params: Value, report: &Value, now: i64) -> Result<Value> {
        let mut out = select(&self.decision_matrix(), &params, report, now)?;
        out["decisionId"] = uuid::Uuid::new_v4().to_string().into();
        let state = self.state.lock().unwrap();
        out["matrix"] = json!({"path":self.directory.join("routing.yaml"),"hash":state.stamp,"error":state.error});
        Ok(out)
    }
    pub fn usage_report(&self, report: &Value, now: i64) -> Value {
        let config = self.matrix()["thresholds"]["pacing"].clone();
        limits::projection(report, &config, now)
    }
}
fn stamp(value: &Value) -> String {
    format!("{:x}", Sha256::digest(serde_json::to_vec(value).unwrap()))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_routing_contract() {
        let corpus: Value = serde_json::from_str(include_str!(
            "../../../../../contracts/routing-policy-cases.json"
        ))
        .unwrap();
        let now = corpus["now"].as_i64().unwrap();
        fn check(name: &str, want: &Value, got: &Value) {
            if let Some(map) = want.as_object() {
                for (k, v) in map {
                    check(&format!("{name}.{k}"), v, &got[k]);
                }
            } else if let (Some(a), Some(b)) = (want.as_f64(), got.as_f64()) {
                assert!((a - b).abs() < 1e-10, "{name}: {a} != {b}");
            } else {
                assert_eq!(want, got, "{name}");
            }
        }
        for case in corpus["cases"].as_array().unwrap() {
            let mut matrix = defaults();
            merge(&mut matrix, &case["patch"]);
            normalize(&mut matrix);
            let mut providers = Vec::new();
            for (p, c) in case["capacity"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.iter())
            {
                let account = c.get("account").cloned().unwrap_or(json!(""));
                let fresh = c.get("fresh").cloned().unwrap_or(json!(true));
                let window = json!({"used_percent":{"state":"ok","value":c["used"]},"resets_at":now+c["resetIn"].as_i64().unwrap(),"window_minutes":c["minutes"],"is_current":true});
                providers.push(json!({"provider":p,"accounts":[{"is_default":account=="","account":account,"fresh":fresh,"windows":{"five_hour":window,"seven_day":window,"monthly":{"used_percent":{"state":"unavailable"}}}}]}));
            }
            let report = json!({"generated_at":now,"providers":providers});
            let got = select(&matrix, &case["request"], &report, now).unwrap();
            check(case["name"].as_str().unwrap(), &case["expect"], &got);
        }
    }
    fn uncapped() -> Value {
        let mut matrix = defaults();
        matrix["ceilings"] = json!({"default":{"max_capability":"frontier_plus"}});
        matrix
    }
    #[test]
    fn signals_only_raise_the_capability_and_ceilings_still_cap() {
        let matrix = uncapped();
        let report = json!({"providers":[]});
        let pick = |params: Value| select(&matrix, &params, &report, 0).unwrap();
        // scout is balanced; critical risk raises it to frontier_max.
        let raised = pick(json!({"role":"scout","risk":"critical"}));
        assert_eq!(raised["capability"], "frontier_max");
        assert!(raised["reason"].to_string().contains("risk critical"));
        // `extreme` is the alias of `critical`.
        assert_eq!(
            pick(json!({"role":"scout","risk":"extreme"}))["capability"],
            "frontier_max"
        );
        // A floor below the role never lowers it.
        assert_eq!(
            pick(json!({"role":"implementer","difficulty":"low","decisionDensity":"low"}))["capability"],
            "frontier"
        );
        // The strongest signal wins; a fresh reviewer stays fresh.
        let review = pick(json!({"role":"reviewer","decisionDensity":"high","risk":"medium"}));
        assert_eq!(review["capability"], "deep_reviewer");
        assert_eq!(review["fresh"], true);
        // Unknown levels are named, not guessed.
        let unknown = pick(json!({"role":"scout","risk":"apocalyptic"}));
        assert_eq!(unknown["capability"], "balanced");
        assert!(unknown["reason"].to_string().contains("unknown risk level"));
        // The shipped frontier ceiling still caps a raised floor.
        let capped = select(
            &defaults(),
            &json!({"role":"scout","risk":"critical"}),
            &report,
            0,
        )
        .unwrap();
        assert_eq!(capped["capability"], "frontier");
    }
    #[test]
    fn explicit_capability_starts_selection_without_role_mode_shifts() {
        let mut matrix = uncapped();
        matrix["modes"]["global"] = json!("conserve");
        let report = json!({"providers":[]});
        // conserve would shift scout to cheap; an explicit capability does not.
        let shifted = select(&matrix, &json!({"role":"scout"}), &report, 0).unwrap();
        assert_eq!(shifted["capability"], "cheap");
        let explicit = select(
            &matrix,
            &json!({"role":"scout","capability":"balanced"}),
            &report,
            0,
        )
        .unwrap();
        assert_eq!(explicit["capability"], "balanced");
        let roleless = select(&matrix, &json!({"capability":"frontier"}), &report, 0).unwrap();
        assert_eq!(roleless["eligible"], true);
        assert_eq!(roleless["capability"], "frontier");
        let unknown = select(&matrix, &json!({"capability":"galactic"}), &report, 0).unwrap();
        assert_eq!(unknown["eligible"], false);
        assert!(preview::validate_request(&json!({"capability":"frontier"})).is_ok());
        assert!(preview::validate_request(&json!({})).is_err());
    }
    #[test]
    fn supervisor_decisions_say_the_manager_launches_elsewhere() {
        let decision = select(&defaults(), &json!({"role":"supervisor"}), &json!({}), 0).unwrap();
        assert!(
            decision["reason"]
                .to_string()
                .contains("agents.managerProvider")
        );
    }
    #[test]
    fn signal_floors_must_be_a_mapping() {
        let mut matrix = defaults();
        assert!(validate_matrix_shape(&matrix).is_ok());
        matrix["signal_floors"] = json!("high");
        assert!(validate_matrix_shape(&matrix).is_err());
        matrix["signal_floors"] = json!({"risk":["frontier"]});
        assert!(validate_matrix_shape(&matrix).is_err());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("routing.yaml"), "signal_floors: oops\n").unwrap();
        assert!(preferences::load(dir.path()).is_err());
    }
    #[test]
    fn one_effort_ladder_clamps_to_the_floor() {
        assert_eq!(clamp_effort("claude", "low", "high"), "high");
        assert_eq!(clamp_effort("claude", "max", "high"), "max");
        assert_eq!(clamp_effort("codex", "minimal", "medium"), "medium");
        assert_eq!(clamp_effort("copilot", "low", "high"), "low");
        assert_eq!(effort_rung("codex", "xhigh"), Some(4));
    }
    #[test]
    fn bad_managed_overlay_preserves_host_ceiling_at_boot() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("routing.yaml"),
            "ceilings:\n  default: {max_capability: cheap}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("routing-preferences.json"), "broken").unwrap();
        let service = RoutingService::open(dir.path().into()).unwrap();
        assert_eq!(
            service.matrix()["ceilings"]["default"]["max_capability"],
            "cheap"
        );
    }
    #[test]
    fn concrete_ceiling_and_exact_model() {
        let matrix = defaults();
        // opus with no effort reads at its strongest (frontier_max): the
        // clamp keeps opus, in its own spelling and window, at high.
        let mut request = json!({"provider":"claude","model":"opus[1m]","capability":"cheap"});
        let changed = sanitize(&matrix, &mut request).unwrap();
        assert!(!changed.contains(&"model".to_string()), "{changed:?}");
        assert_eq!(request["model"], "opus[1m]");
        assert_eq!(request["effort"], "high");
        assert_eq!(request["capability"], "frontier");
        // A clamp to a different model reports and replaces it.
        let mut request = json!({"provider":"claude","model":"fable","effort":"high"});
        let changed = sanitize(&matrix, &mut request).unwrap();
        assert!(changed.contains(&"model".to_string()), "{changed:?}");
        assert_eq!(request["model"], "opus");
        assert_eq!(request["effort"], "high");
        assert!(
            sanitize(
                &matrix,
                &mut json!({"provider":"claude","model":"opus","exactModel":true})
            )
            .is_err()
        );
    }
    #[test]
    fn an_effort_no_row_names_ranks_by_the_providers_ladder() {
        let matrix = defaults();
        // opus is listed at high (frontier, 3) and max (frontier_max, 4).
        assert_eq!(named_rank(&matrix, "claude", "opus", "high"), 3);
        assert_eq!(named_rank(&matrix, "claude", "opus", "max"), 4);
        // xhigh ranks like max, the weakest listed effort at or above it.
        assert_eq!(named_rank(&matrix, "claude", "opus", "xhigh"), 4);
        assert_eq!(named_rank(&matrix, "claude", "opus", "medium"), 3);
        // No effort still matches every row for the model.
        assert_eq!(named_rank(&matrix, "claude", "opus", ""), 4);
        // sonnet is listed with no effort (cheap) and at high (balanced,
        // reviewer): max is above every listed effort and takes the strongest.
        assert_eq!(named_rank(&matrix, "claude", "sonnet", "max"), 2);
        // Below every effort named for sonnet, `low` is the no-effort
        // (cheap) sonnet, so a cheap ceiling keeps it rather than replacing
        // it with the provider's default effort.
        assert_eq!(named_rank(&matrix, "claude", "sonnet", "low"), 1);
        assert_eq!(named_rank(&matrix, "claude", "sonnet", "medium"), 1);
        let mut cheap = matrix.clone();
        cheap["ceilings"]["default"]["max_capability"] = json!("cheap");
        let mut low = json!({"provider":"claude","model":"sonnet","effort":"low"});
        assert!(sanitize(&cheap, &mut low).unwrap().is_empty(), "{low}");
        assert!(within_ceiling(&cheap, "", "claude", "sonnet", "low"));
        assert!(!within_ceiling(&cheap, "", "claude", "sonnet", "high"));
        // Unknown models and efforts off the ladder keep exact-or-nothing.
        assert_eq!(named_rank(&matrix, "claude", "mystery", "xhigh"), 0);
        assert_eq!(named_rank(&matrix, "claude", "opus", "turbo"), 0);
        // The ceiling scrub and the routing check agree: opus xhigh is over a
        // frontier ceiling, sonnet max is not.
        let mut explicit = json!({"provider":"claude","model":"opus","effort":"xhigh"});
        let changed = sanitize(&matrix, &mut explicit).unwrap();
        assert!(changed.contains(&"effort".to_string()), "{changed:?}");
        assert_eq!(explicit["effort"], "high");
        assert!(!within_ceiling(&matrix, "", "claude", "opus", "xhigh"));
        let mut reviewer = json!({"provider":"claude","model":"sonnet","effort":"max"});
        assert!(sanitize(&matrix, &mut reviewer).unwrap().is_empty());
        assert!(within_ceiling(&matrix, "", "claude", "sonnet", "max"));
    }
    #[test]
    fn a_window_spelling_the_matrix_lists_is_ranked_by_that_spelling() {
        // A policy that lists opus[1m] above plain opus.
        let mut matrix = defaults();
        matrix["profiles"]["mixed"]["frontier_max"] =
            json!({"provider":"claude","model":"opus[1m]","effort":"high"});
        assert_eq!(named_rank(&matrix, "claude", "opus[1m]", "high"), 4);
        assert_eq!(named_rank(&matrix, "claude", "opus-1m", "high"), 4);
        // Plain opus at high is not merged up with it.
        assert_eq!(named_rank(&matrix, "claude", "opus", "high"), 3);
        // The escalated spelling is replaced by the safe row verbatim, in
        // either request form.
        let mut legacy = json!({"provider":"claude","model":"opus[1m]","effort":"high"});
        let changed = sanitize(&matrix, &mut legacy).unwrap();
        assert!(changed.contains(&"model".to_string()), "{changed:?}");
        assert_eq!(legacy["model"], "opus");
        assert_eq!(legacy["capability"], "frontier");
        let mut pair = json!({"provider":"claude","modelIdentity":"opus",
            "contextWindow":1_000_000,"effort":"high"});
        let changed = sanitize(&matrix, &mut pair).unwrap();
        assert!(changed.contains(&"model".to_string()), "{changed:?}");
        assert!(pair.get("modelIdentity").is_none() && pair.get("contextWindow").is_none());
        // The legacy form names plain opus with the window beside it: the
        // spelling is opus[1m], and its replacement drops the window even
        // though the safe row's model text equals the requested one.
        let mut window = json!({"provider":"claude","model":"opus",
            "contextWindow":1_000_000,"effort":"high"});
        let changed = sanitize(&matrix, &mut window).unwrap();
        for field in ["model", "contextWindow"] {
            assert!(changed.contains(&field.to_string()), "{field}: {changed:?}");
        }
        assert_eq!(window["model"], "opus");
        assert!(window.get("contextWindow").is_none(), "{window}");
        let mut plain = json!({"provider":"claude","model":"opus","effort":"high"});
        assert!(sanitize(&matrix, &mut plain).unwrap().is_empty());
        // The shipped matrix lists no window spelling: unchanged.
        let shipped = defaults();
        assert_eq!(named_rank(&shipped, "claude", "opus[1m]", "high"), 3);
        let mut kept = json!({"provider":"claude","model":"opus[1m]","effort":"xhigh"});
        let changed = sanitize(&shipped, &mut kept).unwrap();
        assert!(!changed.contains(&"model".to_string()), "{changed:?}");
        assert_eq!(kept["model"], "opus[1m]");
        assert_eq!(kept["effort"], "high");
        let mut cheap = shipped.clone();
        cheap["ceilings"]["default"]["max_capability"] = json!("cheap");
        let mut sonnet = json!({"provider":"claude","model":"sonnet[1m]","effort":"high"});
        let changed = sanitize(&cheap, &mut sonnet).unwrap();
        assert!(!changed.contains(&"model".to_string()), "{changed:?}");
        assert_eq!(sonnet["model"], "sonnet[1m]");
    }
    #[test]
    fn a_window_spelling_never_ranks_below_its_model_at_the_same_effort() {
        // Policy C: the frontier Claude alternative is opus[1m] at high,
        // while opus at max stays frontier_max (the default ceiling is
        // frontier).
        let mut c = defaults();
        c["profiles"]["mixed"]["frontier"]["alternatives"] =
            json!([{"provider":"claude","model":"opus[1m]","effort":"high"}]);
        assert_eq!(named_rank(&c, "claude", "opus[1m]", "high"), 3);
        // Above every opus[1m] row, the ladder meets opus at max.
        assert_eq!(named_rank(&c, "claude", "opus[1m]", "max"), 4);
        assert_eq!(named_rank(&c, "claude", "opus[1m]", "xhigh"), 4);
        assert_eq!(named_rank(&c, "claude", "opus", "max"), 4);
        for effort in ["max", "xhigh"] {
            let mut spawn = json!({"provider":"claude","model":"opus[1m]","effort":effort});
            let changed = sanitize(&c, &mut spawn).unwrap();
            assert!(
                changed.contains(&"effort".to_string()),
                "{effort}: {changed:?}"
            );
            // The frontier row is opus[1m] itself, so the window stays.
            assert_eq!(spawn["model"], "opus[1m]");
            assert_eq!(spawn["effort"], "high");
        }
        assert!(within_ceiling(&c, "", "claude", "opus[1m]", "high"));
        assert!(!within_ceiling(&c, "", "claude", "opus[1m]", "max"));
        // Policy D: balanced lists opus[1m] at high and frontier_max lists
        // opus at high, under a balanced ceiling.
        let mut d = defaults();
        d["profiles"]["mixed"]["balanced"]["alternatives"] =
            json!([{"provider":"claude","model":"opus[1m]","effort":"high"}]);
        d["profiles"]["mixed"]["frontier_max"]["alternatives"] =
            json!([{"provider":"claude","model":"opus","effort":"high"}]);
        d["ceilings"]["default"]["max_capability"] = json!("balanced");
        assert_eq!(named_rank(&d, "claude", "opus[1m]", "max"), 4);
        // Not below opus at high, which frontier_max lists.
        assert_eq!(named_rank(&d, "claude", "opus[1m]", "high"), 4);
        // The balanced replacement (opus[1m] high) is itself above the
        // ceiling, so the spawn is refused rather than launched.
        assert!(!within_ceiling(&d, "", "claude", "opus[1m]", "high"));
        for spawn in [
            json!({"provider":"claude","model":"opus[1m]","effort":"max"}),
            json!({"provider":"claude","model":"opus[1m]","effort":"high"}),
        ] {
            let error = sanitize(&d, &mut spawn.clone()).unwrap_err().to_string();
            assert!(
                error.contains("ceiling default (balanced)")
                    && error.contains("no row within it for claude opus[1m]"),
                "{error}"
            );
        }
        // The decision refuses the same row.
        let report = json!({"providers":[]});
        let error = select(&d, &json!({"role":"scout","provider":"claude"}), &report, 0)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no row within it"), "{error}");
        // A replacement inside the ceiling still launches.
        let mut codex = json!({"provider":"codex","model":"gpt-5.6-sol","effort":"high"});
        assert!(sanitize(&d, &mut codex).is_ok());
        // Policy A stays as it was: opus[1m] high is frontier_max, plain
        // opus high is frontier.
        let mut a = defaults();
        a["profiles"]["mixed"]["frontier_max"] =
            json!({"provider":"claude","model":"opus[1m]","effort":"high"});
        assert_eq!(named_rank(&a, "claude", "opus[1m]", "high"), 4);
        assert_eq!(named_rank(&a, "claude", "opus", "high"), 3);
    }
    #[test]
    fn every_shipped_replacement_is_within_its_ceiling() {
        // Under each shipped capability as the ceiling, every provider's
        // replacement row launches: sol xhigh is listed at frontier_max and
        // frontier_plus, and a no-effort row ranks among no-effort rows.
        let shipped = defaults();
        let report = json!({"providers":[]});
        for (cap, _) in shipped["capability_ranks"].as_object().unwrap() {
            let mut matrix = shipped.clone();
            matrix["ceilings"]["default"]["max_capability"] = json!(cap);
            let limit = rank(&matrix, cap);
            for p in ["claude", "codex"] {
                let Ok(safe) = assignment(&matrix, active_profile(&matrix), cap, p) else {
                    continue;
                };
                assert!(replacement_within(&matrix, limit, &safe), "{cap} {p}");
                let mut over = json!({"provider":p,"capability":"frontier_plus"});
                assert!(sanitize(&matrix, &mut over).is_ok(), "{cap} {p}");
                let request = json!({"capability":cap,"provider":p});
                assert!(select(&matrix, &request, &report, 0).is_ok(), "{cap} {p}");
            }
        }
    }
    #[test]
    fn an_effort_above_every_row_takes_the_strongest_and_ladderless_stays_exact() {
        let matrix = json!({
            "capability_ranks": {"cheap": 1, "frontier": 3},
            "profiles": {"p": {
                // The strongest row is NOT the one with the highest effort.
                "frontier": {"provider": "claude", "model": "m", "effort": "low"},
                "cheap": {"provider": "claude", "model": "m", "effort": "medium",
                    "alternatives": [{"provider": "opencode", "model": "x", "effort": "high"}]},
            }},
        });
        assert_eq!(named_rank(&matrix, "claude", "m", "high"), 3);
        assert_eq!(named_rank(&matrix, "claude", "m", "medium"), 1);
        // A provider with no effort ladder matches exactly or not at all.
        assert_eq!(named_rank(&matrix, "opencode", "x", "high"), 1);
        assert_eq!(named_rank(&matrix, "opencode", "x", "max"), 0);
        // A row with no effort matches any effort named for its model.
        let wildcard = json!({
            "capability_ranks": {"cheap": 1, "frontier": 3},
            "profiles": {"p": {
                "cheap": {"provider": "claude", "model": "w", "effort": "max"},
                "frontier": {"provider": "claude", "model": "w"},
            }},
        });
        assert_eq!(named_rank(&wildcard, "claude", "w", "high"), 3);
    }
    #[test]
    fn freshness_and_unranked_ceilings_fail_closed() {
        let mut matrix = defaults();
        assert!(
            sanitize(
                &matrix,
                &mut json!({"role":"reviewer","resumeSessionId":"old"})
            )
            .is_err()
        );
        assert!(sanitize(&matrix, &mut json!({"resumeSessionId":"old"})).is_ok());
        matrix["ceilings"]["default"]["max_capability"] = "typo".into();
        assert!(sanitize(&matrix, &mut json!({})).is_err());
    }
    #[test]
    fn explicit_provider_survives_clamp_and_unknown_evidence_is_not_green() {
        let decision = select(
            &defaults(),
            &json!({"role":"judge","provider":"claude"}),
            &json!({}),
            100,
        )
        .unwrap();
        assert_eq!(decision["provider"], "claude");
        assert_eq!(decision["capability"], "frontier");
        assert_eq!(decision["capacity"]["health"], "unknown");
        assert_eq!(decision["capacity"]["effectiveHealth"], "yellow");
    }
    #[test]
    fn canonical_directory_boundaries_and_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("secure");
        let sibling = root.path().join("secure-old");
        std::fs::create_dir(&child).unwrap();
        std::fs::create_dir(&sibling).unwrap();
        let mut matrix = defaults();
        matrix["ceilings"][child.to_str().unwrap()] = json!({"max_capability":"cheap"});
        assert_eq!(
            ceiling(&matrix, child.to_str().unwrap()).unwrap().1["max_capability"],
            "cheap"
        );
        assert_eq!(
            ceiling(&matrix, sibling.to_str().unwrap()).unwrap().0,
            "default"
        );
        #[cfg(unix)]
        {
            let alias = root.path().join("alias");
            std::os::unix::fs::symlink(&child, &alias).unwrap();
            assert_eq!(
                ceiling(&matrix, alias.to_str().unwrap()).unwrap().1["max_capability"],
                "cheap"
            );
        }
    }

    #[test]
    fn relative_cwd_cannot_select_a_process_directory_ceiling() {
        let current = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        let mut matrix = defaults();
        matrix["ceilings"] = json!({"default":{"max_capability":"cheap"}});
        matrix["ceilings"][current.to_str().unwrap()] = json!({"max_capability":"frontier_plus"});
        assert_eq!(
            ceiling(&matrix, current.to_str().unwrap()).unwrap().0,
            current.to_str().unwrap()
        );
        for path in ["", ".", "./", "not-a-real-relative-directory"] {
            assert!(canonical(path).is_none(), "relative cwd {path:?}");
            assert_eq!(ceiling(&matrix, path).unwrap().0, "default");
            let mut request = json!({"cwd":path,"provider":"claude","capability":"frontier_plus","model":"fable"});
            assert!(!sanitize(&matrix, &mut request).unwrap().is_empty());
            assert_eq!(request["capability"], "cheap");
        }
    }
}
