//! Automatic limit-aware routing for local spawns (`routing.autoSelect`).
//!
//! A spawn that declares a `role` or `capability` and pins no model is given
//! the provider/model/effort the routing policy selects, before the launch
//! plan resolves defaults. Only what the CALLER sent counts as a pin; the
//! MCP facade leaves such spawns' model fields empty for this reason.
//!
//! Never routed: a caller `model`, `modelIdentity`, `contextWindow` or
//! `exactModel`; a selected profile that pins `--model`; a resume, a workflow
//! step, a Fleet Manager launch, a remote or forked launch (the coordinator
//! does not call this for those), a provider outside the routing matrix, or
//! `routing.autoSelect: false`.
//!
//! Routing never silently changes the provider: a caller's provider, or the
//! selected profile's, keeps the decision on that provider; library MCP
//! servers keep it on Claude; with no provider named it stays on the default
//! provider unless `routing.crossProvider` is on.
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
    if profile.is_some_and(|p| spawn_plan::profile_model(&p.extra_args).is_some()) {
        return Some("the selected profile pins --model");
    }
    None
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
    let (pin, constraint) = if !named.is_empty() {
        (named, "caller provider")
    } else if let Some(profile) = profile {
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
    // A caller's explicit effort survives, raised to the row's floor; mode
    // effort steps apply only when the caller pinned no effort.
    let caller_effort = text(params, "effort").to_owned();
    let floor = text(&decision, "minEffort");
    let effort = match (caller_effort.as_str(), text(&decision, "effort")) {
        ("", "") => floor.to_owned(),
        ("", routed) => routed.to_owned(),
        (caller, _) => routing::clamp_effort(&provider, caller, floor),
    };
    let map = params.as_object_mut()?;
    map.insert("provider".into(), json!(provider));
    map.insert("model".into(), json!(model));
    map.insert("capability".into(), decision["capability"].clone());
    if effort.is_empty() {
        map.remove("effort");
    } else {
        map.insert("effort".into(), json!(effort));
    }
    // Auto keeps the configured Claude window that "Provider default" gets.
    if provider == "claude"
        && let Some(window) = config["claude"]["contextWindow"].as_u64()
        && normalize_model_input("claude", Some(&model), None, Some(window)).is_ok()
    {
        map.insert("contextWindow".into(), json!(window));
    }
    receipt["applied"] = json!(true);
    receipt["provider"] = json!(provider);
    receipt["model"] = json!(model);
    receipt["effort"] = json!(effort);
    if caller_effort != effort && !caller_effort.is_empty() {
        receipt["effortClampedFrom"] = json!(caller_effort);
    }
    Some(receipt)
}
