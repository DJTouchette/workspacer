//! Usage routes: `/usage`, `/usage/report` and the refresh trigger. (Not
//! `usage`: that name is `crate::session::usage` here.)

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

use crate::session::SessionStore;

/// GET /usage — account-level rate-limit windows, independent of any session.
/// Serves the poller's cached reading while fresh; otherwise fetches on demand
/// (the usage probe has no session dependency — the background poller is
/// merely *gated* on live sessions to keep an idle daemon quiet). On-demand
/// readings go through `set_account_usage`, so live gauges refresh too.
///
/// 503 when the account can't be queried (no plan login, expired login,
/// offline) — callers must be able to tell "unknown" from "no active window".
pub(super) async fn get_usage(State(store): State<SessionStore>) -> Response {
    // The DEFAULT account's windows (root ""): this endpoint predates account
    // profiles and its callers (keep-warm, plugins) mean the primary login.
    let now = time::OffsetDateTime::now_utc();
    let usage = match store.account_usage_for("").filter(|u| u.is_fresh(now)) {
        Some(u) => u,
        None => match crate::session::account_usage::fetch_account_usage(&store, "").await {
            Ok(u) => {
                store.set_account_usage("", u.clone());
                u
            }
            Err(err) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("account usage unavailable: {err:#}"),
                )
                    .into_response();
            }
        },
    };
    Json(json!({
        "five_hour_pct": usage.five_hour_pct,
        "five_hour_resets_at": usage.five_hour_resets_at,
        "seven_day_pct": usage.seven_day_pct,
        "seven_day_resets_at": usage.seven_day_resets_at,
        "monthly_pct": usage.monthly_pct,
        "monthly_resets_at": usage.monthly_resets_at,
        "out_of_credits": usage.out_of_credits,
        "fetched_at": usage.fetched_at.unix_timestamp(),
    }))
    .into_response()
}

/// The whole usage picture: all three providers, per account, with no live
/// session and no network request.
///
/// Deliberately separate from `/usage` rather than an extension of it. `/usage`
/// answers one narrow question — "what are the DEFAULT Claude account's window
/// percentages right now" — and its callers (keep-warm, plugins) depend on that
/// flat shape and on its willingness to make a blocking fetch. This one is a
/// report: it reads what the daemon already knows plus what the other CLIs left
/// on disk, so it always answers immediately, and it says UNKNOWN where the
/// other would have blocked.
///
/// Always 200. There is no failure mode that should become an HTTP error here,
/// because "we could not read Copilot's store" is *data* in this shape, not a
/// transport problem — a 503 would collapse a per-provider unavailability into
/// a whole-document one and hand the client back exactly the ambiguity the
/// three-state encoding exists to remove.
///
/// See `session::usage_report` for the shape and for why each field is
/// three-valued.
pub(super) async fn get_usage_report(State(store): State<SessionStore>) -> Response {
    // Every transcript, rollout and foreign SQLite store it reads is blocking
    // fs work; keep it off the async workers.
    match tokio::task::spawn_blocking(move || crate::session::usage_report::build(&store)).await {
        Ok(report) => Json(report).into_response(),
        Err(err) => {
            tracing::warn!(?err, "usage report task failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// POST /usage/refresh — re-read every Claude account's plan usage now, then
/// answer with the same document as `GET /usage/report`. The reads are the
/// daemon's own fixed probe of the installed `claude` (see
/// `account_usage::refresh_all`): the caller chooses nothing, and presses
/// closer than ten seconds apart share one refresh. Codex and Copilot rows are
/// read from disk when the report is built, so they are current either way.
pub(super) async fn post_usage_refresh(State(store): State<SessionStore>) -> Response {
    crate::session::account_usage::refresh_all(&store).await;
    get_usage_report(State(store)).await
}

#[cfg(test)]
mod tests {

    use axum::http::StatusCode;

    use serde_json::Value;

    // for `oneshot`
    use crate::daemon::api::test_support::{get, request, test_state};

    /// The endpoint answers a COLD daemon — no sessions, no poller run — with
    /// the whole document rather than a 503. That is the requirement the whole
    /// data layer exists for: a desktop that has just launched can render every
    /// provider without spawning anything first.
    #[tokio::test]
    async fn usage_report_answers_a_cold_daemon_for_every_provider() {
        let (status, body) = request(test_state(), get("/usage/report")).await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_slice(&body).unwrap();
        let providers: Vec<&str> = v["providers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["provider"].as_str().unwrap())
            .collect();
        assert_eq!(providers, vec!["claude", "codex", "copilot", "antigravity"]);
        assert!(v["generated_at"].as_i64().unwrap() > 0);
    }

    /// The three-state encoding, asserted on the WIRE and not just on the Rust
    /// type — a client codes against this JSON. An unpolled Claude window must
    /// be `unknown` with a reason, never `{"state":"ok","value":0}`.
    #[tokio::test]
    async fn usage_report_never_spells_an_unread_window_as_zero() {
        let (_, body) = request(test_state(), get("/usage/report")).await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        let claude = &v["providers"][0];
        let default = claude["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["is_default"] == true)
            .expect("the default account always has a row");
        let five = &default["windows"]["five_hour"]["used_percent"];
        assert_eq!(five["state"], "unknown", "{five}");
        assert!(
            five["reason"].as_str().is_some_and(|r| !r.is_empty()),
            "an unknown must carry a reason: {five}",
        );
        assert!(
            five.get("value").is_none(),
            "unknown carries no value: {five}"
        );
        // `""` is the default account and is a real answer; `null` would be
        // "we cannot say", and the two must not be spelled the same way.
        assert_eq!(default["account"], "");
    }
}
