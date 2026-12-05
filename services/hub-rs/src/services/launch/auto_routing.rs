//! Automatic limit-aware routing for local spawns (`routing.autoSelect`).
//!
//! A spawn that declares a `role` or `capability` and pins no model is given
//! the provider/model/effort the routing policy selects, before the launch
//! plan resolves defaults. Only what the CALLER sent counts as a pin; the
//! MCP facade leaves such spawns' model fields empty for this reason.
//!
//! Never routed: a caller `model`, `modelIdentity`, `contextWindow` or
//! `exactModel`; a selected profile the launch plan applies that pins
//! `--model`; a resume, a workflow step, a Fleet Manager launch, a remote or
//! forked launch (the coordinator does not call this for those), a provider
//! outside the routing matrix, or `routing.autoSelect: false`.
//!
//! Routing never silently changes the provider: a caller's provider keeps the
//! decision on that provider; a profile the launch plan applies keeps it on
//! the profile's provider; library MCP servers keep it on Claude; otherwise
//! it stays on the default provider unless `routing.crossProvider` is on.
//! A profile is judged exactly as `spawn_plan::resolve` judges it, so a
//! non-Claude profile with no provider named (which the plan ignores) never
//! moves the spawn, whether or not routing is on.
use crate::{
    model_selection::normalize_model_input,
    services::{
        accounts::profiles::Profile,
        launch::{models, spawn_plan},
        usage::routing::{self, RoutingService},
    },
};
use serde_json::{Value, json};

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("").trim()
}

/// The provider the launch plan starts when routing changes nothing: the
/// caller's, else the default provider.
fn planned_provider(params: &Value) -> String {
    match text(params, "provider").to_ascii_lowercase() {
        named if named.is_empty() => spawn_plan::DEFAULT_PROVIDER.to_owned(),
        named => named,
    }
}

/// The selected profile when the launch plan would apply it to `provider`
/// (the `spawn_plan::resolve` rule: a Claude profile has no provider, any
/// other must name the launch's provider).
fn applied<'a>(profile: Option<&'a Profile>, provider: &str) -> Option<&'a Profile> {
    profile.filter(|p| {
        if provider == "claude" {
            p.provider.is_empty()
        } else {
            p.provider.eq_ignore_ascii_case(provider)
        }
    })
}

/// Why this spawn keeps the caller's selection, or `None` to route it.
fn skipped(params: &Value, config: &Value, profile: Option<&Profile>) -> Option<&'static str> {
    if config["routing"]["autoSelect"] == false {
        return Some("routing.autoSelect is off");
    }
    if !text(params, "resumeSessionId").is_empty() {
        return Some("a resume keeps its session's model");
    }
    if !text(params, "workflowStepId").is_empty() {
        return Some("a workflow step launches its own pinned selection");
    }
    if params["manager"] == true {
        return Some("the Fleet Manager launches with agents.managerProvider and managerModels");
    }
    if !text(params, "model").is_empty()
        || !text(params, "modelIdentity").is_empty()
        || params.get("contextWindow").is_some()
    {
        return Some("the caller named a model");
    }
    if params["exactModel"] == true {
        return Some("the caller asked for an exact model");
    }
    // The plan applies a profile's --model only to a Claude launch.
    let provider = planned_provider(params);
    if provider == "claude"
        && applied(profile, &provider)
            .is_some_and(|p| spawn_plan::profile_model(&p.extra_args).is_some())
    {
        return Some("the selected profile pins --model");
    }
    None
}

/// The effort the decision itself launches at: its row's effort, else the
/// row's `min_effort` floor. Empty only when the row names neither.
fn decision_effort(decision: &Value) -> &str {
    match text(decision, "effort") {
        "" => text(decision, "minEffort"),
        routed => routed,
    }
}

/// The effort a routed spawn runs at, and the caller's effort when it was
/// changed. A caller's explicit effort survives, raised to the row's floor;
/// one the routed provider's ladder does not have (Claude's `max` on Codex)
/// gives way to the routed effort. Mode effort steps apply only when the
/// caller pinned no effort.
fn routed_effort(provider: &str, caller: &str, decision: &Value) -> (String, Option<String>) {
    let floor = text(decision, "minEffort");
    let routed = decision_effort(decision);
    if caller.is_empty() {
        return (routed.to_owned(), None);
    }
    let effort = if !routing::effort_ladder(provider).is_empty()
        && routing::effort_rung(provider, caller).is_none()
    {
        routed.to_owned()
    } else {
        routing::clamp_effort(provider, caller, floor)
    };
    let clamped = (effort != caller).then(|| caller.to_owned());
    (effort, clamped)
}

/// The `routing.auto` receipt for what actually launched. `launch` is the
/// final plan's effective selection (`provider`, `modelIdentity`/`model`,
/// `effort`, `contextWindow`) after the ceiling scrub; `scrubbed` is the
/// plan's `escalationScrubbed`. When the launch differs from the decision,
/// `proposed` keeps what routing chose.
pub(super) fn launched(auto: &Value, launch: &Value, scrubbed: Option<&Value>) -> Value {
    let mut receipt = auto.clone();
    if auto["applied"] != true {
        return receipt;
    }
    let model = match text(launch, "modelIdentity") {
        "" => text(launch, "model"),
        identity => identity,
    };
    let actual =
        json!({"provider":text(launch, "provider"),"model":model,"effort":text(launch, "effort")});
    let proposed =
        json!({"provider":auto["provider"],"model":auto["model"],"effort":auto["effort"]});
    if actual != proposed {
        receipt["proposed"] = proposed;
    }
    for key in ["provider", "model", "effort"] {
        receipt[key] = actual[key].clone();
    }
    match launch.get("contextWindow").filter(|w| !w.is_null()) {
        Some(window) => receipt["contextWindow"] = window.clone(),
        None => {
            if let Some(map) = receipt.as_object_mut() {
                map.remove("contextWindow");
            }
        }
    }
    if let Some(fields) = scrubbed.filter(|f| f.as_array().is_some_and(|f| !f.is_empty())) {
        receipt["escalationScrubbed"] = fields.clone();
    }
    receipt
}

/// Route `params` in place. `None` when the spawn declares no role or
/// capability (nothing to route); otherwise the `routing.auto` receipt.
pub(super) async fn route(
    routing: &RoutingService,
    params: &mut Value,
    config: &Value,
    profile: Option<&Profile>,
    project: &str,
) -> Option<Value> {
    if text(params, "role").is_empty() && text(params, "capability").is_empty() {
        return None;
    }
    if let Some(reason) = skipped(params, config, profile) {
        return Some(json!({"applied":false,"skipped":reason}));
    }
    let library = params["mcpItemIds"]
        .as_array()
        .is_some_and(|items| !items.is_empty());
    let named = text(params, "provider").to_ascii_lowercase();
    let profile = applied(profile, &planned_provider(params));
    let (pin, constraint) = if !named.is_empty() {
        (named, "caller provider")
    } else if let Some(profile) = profile {
        // With no provider named only a Claude profile applies.
        let provider = if profile.provider.is_empty() {
            "claude".to_owned()
        } else {
            profile.provider.to_ascii_lowercase()
        };
        (provider, "profile provider")
    } else if library {
        ("claude".to_owned(), "library MCP servers need Claude")
    } else if config["routing"]["crossProvider"] == true {
        (String::new(), "routing.crossProvider")
    } else {
        (spawn_plan::DEFAULT_PROVIDER.to_owned(), "default provider")
    };
    if library && !pin.is_empty() && pin != "claude" {
        return Some(
            json!({"applied":false,"skipped":"library MCP servers need the Claude provider"}),
        );
    }
    if !pin.is_empty() && !routing.routes_provider(&pin) {
        return Some(
            json!({"applied":false,"skipped":format!("{pin} is outside the routing matrix")}),
        );
    }
    let mut request = json!({"cwd":project,"provider":pin});
    for key in [
        "role",
        "capability",
        "difficulty",
        "risk",
        "decisionDensity",
        "profileId",
        "ticketId",
    ] {
        if let Some(value) = params[key].as_str().filter(|v| !v.trim().is_empty()) {
            request[key] = json!(value);
        }
    }
    let decision = routing
        .auto_select(request, models::readiness(config))
        .await;
    let id = decision["decisionId"].clone();
    // ALWAYS the auto decision's id: a caller-supplied decisionId would
    // break the join between this spawn's audit row and its decision row.
    params["decisionId"] = id.clone();
    let mut receipt = json!({"applied":false,"decisionId":id,"constraint":constraint,
        "mode":decision["mode"],"capability":decision["capability"],"reason":decision["reason"]});
    let provider = text(&decision, "provider").to_owned();
    let model = text(&decision, "model").to_owned();
    if decision["eligible"] != true || model.is_empty() {
        return Some(receipt);
    }
    let caller_effort = text(params, "effort").to_owned();
    let (mut effort, mut clamped) = routed_effort(&provider, &caller_effort, &decision);
    // A caller's effort above the directory ceiling (Claude `max` on opus
    // under a `frontier` ceiling) would be scrubbed at launch together with
    // the routed model; the decision's own effort (else its min_effort floor,
    // as for a caller who sent none) is kept inside the ceiling.
    if !effort.is_empty()
        && !routing::within_ceiling(&routing.matrix(), project, &provider, &model, &effort)
    {
        let routed = decision_effort(&decision);
        if !caller_effort.is_empty() && routed != caller_effort {
            clamped = Some(caller_effort.clone());
        }
        effort = routed.to_owned();
    }
    params["provider"] = json!(provider);
    params["model"] = json!(model);
    params["capability"] = decision["capability"].clone();
    // Empty only when the row names neither an effort nor a min_effort, and
    // the caller sent none (absent stays absent) or sent one above the
    // ceiling (dropped, so the provider default runs rather than an effort
    // the ceiling scrub would replace).
    if !effort.is_empty() {
        params["effort"] = json!(effort);
    } else if !caller_effort.is_empty() {
        params["effort"] = Value::Null;
    }
    // Auto keeps the configured Claude window that "Provider default" gets.
    if provider == "claude"
        && let Some(window) = config["claude"]["contextWindow"].as_u64()
        && normalize_model_input("claude", Some(&model), None, Some(window)).is_ok()
    {
        params["contextWindow"] = json!(window);
    }
    receipt["applied"] = json!(true);
    receipt["provider"] = json!(provider);
    receipt["model"] = json!(model);
    receipt["effort"] = json!(effort);
    if let Some(caller) = clamped {
        receipt["effortClampedFrom"] = json!(caller);
    }
    Some(receipt)
}

#[cfg(test)]
mod tests {
    use super::launched;
    use serde_json::json;

    #[test]
    fn the_receipt_names_the_scrubbed_launch_and_keeps_the_proposal() {
        let auto = json!({"applied":true,"provider":"claude","model":"opus","effort":"max",
            "contextWindow":1_000_000,"decisionId":"d"});
        let launch = json!({"provider":"claude","modelIdentity":"opus","model":"opus",
            "effort":"high"});
        let scrubbed = json!(["effort", "contextWindow"]);
        let receipt = launched(&auto, &launch, Some(&scrubbed));
        assert_eq!(receipt["effort"], "high");
        assert_eq!(receipt["model"], "opus");
        assert!(receipt.get("contextWindow").is_none(), "{receipt}");
        assert_eq!(receipt["escalationScrubbed"], scrubbed);
        assert_eq!(
            receipt["proposed"],
            json!({"provider":"claude","model":"opus","effort":"max"})
        );
        assert_eq!(receipt["decisionId"], "d");
        // An unrouted receipt is left as it was.
        let skipped = json!({"applied":false,"skipped":"why"});
        assert_eq!(launched(&skipped, &launch, Some(&scrubbed)), skipped);
        // A launch that matches the decision adds nothing.
        let same = launched(
            &json!({"applied":true,"provider":"codex","model":"gpt-5.6-sol","effort":"high"}),
            &json!({"provider":"codex","modelIdentity":"gpt-5.6-sol","effort":"high"}),
            None,
        );
        assert!(same.get("proposed").is_none() && same.get("escalationScrubbed").is_none());
    }
}
