//! The models a Claude login may run, as its own CLI lists them.
//!
//! Claude Code answers the stream-json `initialize` control request with a
//! `models` array: the same rows its `/model` picker shows, filtered by the
//! account's entitlements and any `availableModels` policy (`value` is what
//! `--model` takes, `displayName` the picker's name). Workspacer used to
//! offer a fixed alias list instead, so a model only some accounts get never
//! appeared in its pickers.
//!
//! Two sources fill one cache per config root (see
//! [`SessionStore::set_claude_models`]): every Claude stream session's own
//! `initialize` reply, and, when nothing fresh is cached, a probe that starts
//! the user's `claude`, sends `initialize` and nothing else
//! ([`super::account_usage::probe_cli_control`]). No user message is written,
//! so neither costs a model call.
//!
//! [`SessionStore::set_claude_models`]: super::store::SessionStore::set_claude_models

use serde_json::{json, Value};
use time::OffsetDateTime;

/// How long a list is served without asking the CLI again. A session start
/// refreshes it for free in between.
pub const FRESH_FOR: time::Duration = time::Duration::minutes(30);
/// Rows kept from one reply.
const MAX_MODELS: usize = 200;

/// One login's model list and when it was read.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeModels {
    /// The CLI's rows as it sent them, each with a non-empty `value`.
    pub models: Vec<Value>,
    pub fetched_at: OffsetDateTime,
}

impl ClaudeModels {
    pub fn is_fresh(&self, now: OffsetDateTime) -> bool {
        now - self.fetched_at < FRESH_FOR
    }
}

/// The rows of an `initialize` reply's payload, or `None` when it lists none
/// (a CLI too old to say).
pub fn from_initialize(payload: &Value) -> Option<Vec<Value>> {
    let rows: Vec<Value> = payload
        .get("models")?
        .as_array()?
        .iter()
        .filter(|row| row["value"].as_str().is_some_and(|v| !v.trim().is_empty()))
        .take(MAX_MODELS)
        .cloned()
        .collect();
    (!rows.is_empty()).then_some(rows)
}

/// Ask `root`'s CLI for its model list.
pub async fn fetch(
    store: &super::store::SessionStore,
    bin: &str,
    root: &str,
) -> Result<Vec<Value>, String> {
    // Marked like the usage probe's: a policy hook that fires anyway never
    // makes the probe a session row.
    let session_id = uuid::Uuid::new_v4().to_string();
    store.mark_heartbeat(&session_id);
    let reply = super::account_usage::probe_cli_control(
        bin,
        root,
        &session_id,
        json!({ "subtype": "initialize", "hooks": null }),
    )
    .await;
    store.unmark_heartbeat(&session_id);
    let reply = reply.map_err(|err| err.to_string())?;
    if reply["subtype"] != "success" {
        return Err(format!(
            "initialize failed: {}",
            reply["error"].as_str().unwrap_or("unknown error")
        ));
    }
    from_initialize(&reply["response"])
        .ok_or_else(|| "this Claude Code version does not list its models".into())
}

/// One probe at a time: a burst of pickers opening shares the first answer.
static PROBING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The list for `root`: the cached one while fresh, else a new read. A read
/// that fails falls back to the last list, however old.
pub async fn current(
    store: &super::store::SessionStore,
    bin: &str,
    root: &str,
) -> Result<ClaudeModels, String> {
    let fresh = |store: &super::store::SessionStore| {
        store
            .claude_models_for(root)
            .filter(|c| c.is_fresh(OffsetDateTime::now_utc()))
    };
    if let Some(cached) = fresh(store) {
        return Ok(cached);
    }
    let _probing = PROBING.lock().await;
    if let Some(cached) = fresh(store) {
        return Ok(cached);
    }
    match fetch(store, bin, root).await {
        Ok(models) => {
            store.set_claude_models(root, models);
            store
                .claude_models_for(root)
                .ok_or_else(|| "model list was not kept".into())
        }
        Err(err) => {
            tracing::warn!(root, error = %err, "reading Claude's model list failed");
            store.claude_models_for(root).ok_or(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(value: &str, name: &str) -> Value {
        json!({ "value": value, "displayName": name, "description": "" })
    }

    #[test]
    fn rows_without_a_value_are_dropped_and_an_empty_list_is_none() {
        let payload = json!({ "models": [
            row("opus", "Opus 5.5"),
            { "displayName": "nameless" },
            { "value": "  ", "displayName": "blank" },
            row("claude-mythos-1", "Mythos [CVE]"),
        ]});
        let rows = from_initialize(&payload).unwrap();
        let values: Vec<_> = rows.iter().map(|r| r["value"].as_str().unwrap()).collect();
        assert_eq!(values, ["opus", "claude-mythos-1"]);
        assert_eq!(rows[1]["displayName"], "Mythos [CVE]");
        assert_eq!(from_initialize(&json!({ "models": [] })), None);
        assert_eq!(from_initialize(&json!({ "commands": [] })), None);
    }

    #[test]
    fn a_list_goes_stale_after_its_window() {
        let now = OffsetDateTime::now_utc();
        let at = |ago| ClaudeModels {
            models: vec![],
            fetched_at: now - ago,
        };
        assert!(at(time::Duration::minutes(5)).is_fresh(now));
        assert!(!at(FRESH_FOR + time::Duration::seconds(1)).is_fresh(now));
    }

    /// A stand-in `claude` that records its stdin and config root, then
    /// answers with `answer`.
    #[cfg(unix)]
    fn stub_cli(dir: &std::path::Path, answer: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("claude");
        let script = format!(
            "#!/bin/sh\nprintf '%s' \"$CLAUDE_CONFIG_DIR\" > '{d}/root.txt'\n\
             IFS= read -r line\nprintf '%s\\n' \"$line\" > '{d}/stdin.jsonl'\n{answer}\n",
            d = dir.display(),
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    /// Over a real pipe: only `initialize` goes in, the root travels as
    /// `CLAUDE_CONFIG_DIR`, the list is cached for the root, and a later
    /// failure serves the last list instead of nothing.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_probe_sends_only_initialize_and_caches_per_root() {
        let dir = std::env::temp_dir().join(format!("claudemon-models-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = stub_cli(
            &dir,
            r#"echo '{"type":"control_response","response":{"subtype":"success","request_id":"wks-usage-1","response":{"models":[{"value":"opus","displayName":"Opus 5.5"},{"value":"claude-mythos-1","displayName":"Mythos [CVE]"}]}}}'"#,
        );
        let store = crate::session::SessionStore::new();
        let got = current(&store, &bin, "/profiles/work").await.unwrap();
        assert_eq!(got.models.len(), 2);
        assert_eq!(got.models[1]["displayName"], "Mythos [CVE]");
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(read("root.txt"), "/profiles/work");
        let sent: Value = serde_json::from_str(read("stdin.jsonl").trim()).unwrap();
        assert_eq!(
            sent["request"],
            json!({ "subtype": "initialize", "hooks": null })
        );
        assert!(
            store.claude_models_for("").is_none(),
            "another login's list"
        );

        // Stale, and the CLI now fails: the last list still answers.
        store.age_claude_models("/profiles/work", FRESH_FOR + time::Duration::minutes(1));
        let failing = stub_cli(&dir, "exit 1");
        let stale = current(&store, &failing, "/profiles/work").await.unwrap();
        assert_eq!(stale.models, got.models);
        assert!(
            current(&store, &failing, "").await.is_err(),
            "nothing to fall back to"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
