//! Spawn-time selection (`routing.autoSelect`). The launch coordinator asks
//! for a route when a spawn declares a role or capability and pins no model
//! (`launch::auto_routing` decides that). It is the same policy as
//! `routing.select`, over the sampler's bounded usage observation and the
//! host's provider readiness.
//!
//! Each call records exactly one `decision` row with `auto:true`. Its
//! `decisionId` is minted here and the coordinator writes it onto the spawn,
//! replacing any caller-supplied one, so the spawn row always joins this
//! decision. It does NOT publish `routing.decision`: that event reports
//! explicit selections (`routing.select` / `select_model`).
use super::*;

/// How old a usage observation a spawn may reuse. A spawn never waits on a
/// fresh provider probe when a recent answer exists.
const SPAWN_USAGE_AGE: Duration = Duration::from_secs(60);

impl RoutingService {
    /// Select a route for a spawn. `ready` is the `launch.providers`
    /// readiness map (`{provider: bool}`) for the config the spawn launches
    /// with. Never fails: a policy error is an ineligible decision.
    pub async fn auto_select(&self, request: Value, ready: Value) -> Value {
        let (report, warning) = match self.sampler.get() {
            Some(sampler) => match sampler.report(SPAWN_USAGE_AGE).await {
                Ok(report) => (report, None),
                Err(error) => (
                    json!({"providers":[]}),
                    Some(format!(
                        "usage unavailable: {error}; capacity remains unknown"
                    )),
                ),
            },
            None => (
                json!({"providers":[]}),
                Some(
                    "usage unavailable: this host has no usage sampler; capacity remains unknown"
                        .into(),
                ),
            ),
        };
        let mut matrix = self.matrix();
        matrix["_ready"] = ready;
        let now = chrono::Utc::now().timestamp();
        let mut decision = select(&matrix, &request, &report, now).unwrap_or_else(|error| {
            json!({"role":word(&request["role"]),"capability":"","provider":"","mode":"normal",
                "eligible":false,"decidedAt":now,"reason":[format!("routing policy unavailable: {error}")]})
        });
        if let Some(warning) = warning
            && let Some(reasons) = decision["reason"].as_array_mut()
        {
            reasons.push(warning.into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        decision["decisionId"] = json!(id);
        decision["auto"] = json!(true);
        {
            let state = self.state.lock().unwrap();
            decision["matrix"] = json!({"path":self.directory.join("routing.yaml"),"hash":state.stamp,"error":state.error});
        }
        self.log.append(
            json!({"kind":"decision","auto":true,"at":chrono::Utc::now().to_rfc3339(),
            "decisionId":id,"decision":decision}),
        );
        decision
    }
    /// Whether any routing profile can place work on `provider`. A provider
    /// outside the matrix (Copilot, OpenCode, Antigravity, ACP agents) is
    /// never routed.
    pub fn routes_provider(&self, provider_name: &str) -> bool {
        let wanted = provider(provider_name);
        let matrix = self.matrix();
        matrix["profiles"]
            .as_object()
            .into_iter()
            .flat_map(|profiles| profiles.values())
            .flat_map(|rows| rows.as_object().into_iter().flat_map(|m| m.values()))
            .flat_map(candidates)
            .any(|row| word(&row["provider"]) == wanted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ready(claude: bool, codex: bool) -> Value {
        json!({"claude":claude,"codex":codex,"pi":false})
    }
    #[tokio::test]
    async fn one_auto_decision_row_and_no_event_sink() {
        let dir = tempfile::tempdir().unwrap();
        let service = RoutingService::open(dir.path().into()).unwrap();
        let decision = service
            .auto_select(json!({"role":"implementer"}), ready(true, true))
            .await;
        assert_eq!(decision["auto"], true);
        let raw = std::fs::read_to_string(dir.path().join("routing-decisions.jsonl")).unwrap();
        let rows: Vec<Value> = raw
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["kind"], "decision");
        assert_eq!(rows[0]["auto"], true);
        assert_eq!(rows[0]["decisionId"], decision["decisionId"]);
    }
    #[tokio::test]
    async fn readiness_falls_back_and_an_unready_pin_is_ineligible() {
        let dir = tempfile::tempdir().unwrap();
        let service = RoutingService::open(dir.path().into()).unwrap();
        // mixed frontier is codex first, Claude opus as the alternative.
        let decision = service
            .auto_select(json!({"role":"implementer"}), ready(true, false))
            .await;
        assert_eq!(decision["eligible"], true, "{decision}");
        assert_eq!(decision["provider"], "claude");
        assert_eq!(decision["model"], "opus");
        let pinned = service
            .auto_select(
                json!({"role":"implementer","provider":"codex"}),
                ready(true, false),
            )
            .await;
        assert_eq!(pinned["eligible"], false);
        assert!(
            pinned["reason"].to_string().contains("not ready"),
            "{pinned}"
        );
        assert!(service.routes_provider("codex"));
        assert!(service.routes_provider("Anthropic"));
        assert!(!service.routes_provider("copilot"));
        assert!(!service.routes_provider("opencode"));
    }
}
