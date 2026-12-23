//! `sessions.snapshots` for clients on a slow link (the /m-next phone client
//! over a tailnet): a slim row shape and a reply that carries only the rows
//! the caller does not already hold.
//!
//! Both are opt-in. A call with neither `view` nor `known` gets the plain row
//! array every existing caller reads, so desktop, TUI, federation peers and
//! older clients are unaffected, and a newer client talking to an older hub
//! (which ignores the unknown keys) still gets the array and reads it as a
//! full list.
//!
//! With either option the reply is an object:
//!
//! ```json
//! { "rows": [ …rows the caller lacks or holds stale… ],
//!   "same": [ "id", … ],            // held rows that are still current
//!   "hashes": { "id": "8-byte hex" } // for every row in `rows` }
//! ```
//!
//! The listed fleet is `rows` plus `same`; anything else the caller holds has
//! left the list. A hash is over the row as sent (after the view), so it
//! changes exactly when what the caller would receive changes. The hub keeps
//! no per-client state: a caller that sends no `known` simply gets every row.
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Keys the fleet view leaves out: per-session detail no fleet or chat
/// screen of the phone client renders. Everything else, including keys this
/// list does not know about yet, is sent.
pub(crate) const FLEET_OMITS: &[&str] = &[
    "activeHooks",
    "configRoot",
    "executionEngine",
    "goal",
    "mcpServers",
    "messageReceipts",
    "slashCommands",
    "transcriptPath",
    "windowsSandbox",
];

/// Where a row holds the status line's capability inventory: every MCP
/// server, skill, plugin and agent of the Claude Code install (~40K per
/// Claude row). `compat` copies `capabilities` into `statusLine` and leaves
/// `status_line` in place, so it is there twice.
pub(crate) const INVENTORIES: &[&str] = &[
    "/statusLine/capabilities/inventory",
    "/status_line/capabilities/inventory",
];

/// Also the MCP `list_agents` overview (`mcp::agent_rows`), so the phone and
/// the fleet tools agree on what a fleet row is.
pub(crate) fn fleet_view(mut row: Value) -> Value {
    if let Some(object) = row.as_object_mut() {
        for key in FLEET_OMITS {
            object.remove(*key);
        }
        // The counts beside the inventory stay.
        for key in ["statusLine", "status_line"] {
            if let Some(capabilities) = object
                .get_mut(key)
                .and_then(|line| line.get_mut("capabilities"))
                .and_then(Value::as_object_mut)
            {
                capabilities.remove("inventory");
            }
        }
    }
    row
}

pub(super) fn row_hash(row: &Value) -> String {
    use sha2::Digest;
    let bytes = serde_json::to_vec(row).unwrap_or_default();
    let digest = sha2::Sha256::digest(&bytes);
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// The reply for a call that asked for a view or sent `known`.
pub(super) fn delta(rows: Vec<Value>, fleet: bool, known: &BTreeMap<String, String>) -> Value {
    let mut sent = Vec::new();
    let mut same = Vec::new();
    let mut hashes = Map::new();
    for row in rows {
        let row = if fleet { fleet_view(row) } else { row };
        let Some(id) = row
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
        else {
            // A row without an id cannot be matched: always send it.
            sent.push(row);
            continue;
        };
        let hash = row_hash(&row);
        if known.get(&id) == Some(&hash) {
            same.push(Value::String(id));
        } else {
            hashes.insert(id, Value::String(hash));
            sent.push(row);
        }
    }
    serde_json::json!({ "rows": sent, "same": same, "hashes": hashes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rows() -> Vec<Value> {
        vec![
            json!({"sessionId":"a","mode":"idle","slashCommands":[{"name":"x"}],"mcpServers":[]}),
            json!({"sessionId":"b","mode":"working","cwd":"/p"}),
        ]
    }

    #[test]
    fn fleet_view_drops_only_the_listed_keys() {
        let slim = fleet_view(rows()[0].clone());
        assert_eq!(slim, json!({"sessionId":"a","mode":"idle"}));
        // A key the list does not name is kept.
        let kept = fleet_view(json!({"sessionId":"c","somethingNew":1}));
        assert_eq!(kept["somethingNew"], 1);
    }

    #[test]
    fn fleet_view_drops_the_capability_inventory_but_keeps_its_counts() {
        let slim = fleet_view(json!({
            "sessionId":"a",
            "statusLine":{"contextUsedPct":12,"capabilities":{"skills":43,"inventory":{"skills":[{"name":"x"}]}}},
            "status_line":{"capabilities":{"skills":43,"inventory":{}}}
        }));
        assert_eq!(
            slim,
            json!({
                "sessionId":"a",
                "statusLine":{"contextUsedPct":12,"capabilities":{"skills":43}},
                "status_line":{"capabilities":{"skills":43}}
            })
        );
    }

    #[test]
    fn a_caller_with_nothing_held_gets_every_row_and_its_hash() {
        let reply = delta(rows(), true, &BTreeMap::new());
        assert_eq!(reply["rows"].as_array().unwrap().len(), 2);
        assert!(reply["same"].as_array().unwrap().is_empty());
        assert!(reply["rows"][0].get("slashCommands").is_none());
        assert_eq!(
            reply["hashes"]["a"],
            row_hash(&fleet_view(rows()[0].clone()))
        );
    }

    #[test]
    fn held_current_rows_are_named_not_sent_and_changed_ones_are_sent() {
        let first = delta(rows(), true, &BTreeMap::new());
        let mut known: BTreeMap<String, String> = first["hashes"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
            .collect();
        let again = delta(rows(), true, &known);
        assert!(again["rows"].as_array().unwrap().is_empty());
        assert_eq!(again["same"], json!(["a", "b"]));
        assert_eq!(again["hashes"], json!({}));

        // b changed; a stale hash for a is sent again; a gone row is simply absent.
        known.insert("a".into(), "stale".into());
        let changed = vec![
            rows()[0].clone(),
            json!({"sessionId":"b","mode":"idle","cwd":"/p"}),
        ];
        let reply = delta(changed, true, &known);
        let sent: Vec<_> = reply["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(sent, ["a", "b"]);
        assert_eq!(reply["same"], json!([]));
    }

    #[test]
    fn a_hidden_key_changing_does_not_resend_a_fleet_row() {
        let first = delta(rows(), true, &BTreeMap::new());
        let known = BTreeMap::from([(
            "a".to_owned(),
            first["hashes"]["a"].as_str().unwrap().to_owned(),
        )]);
        let mut moved = rows()[0].clone();
        moved["slashCommands"] = json!([{"name":"y"}]);
        let reply = delta(vec![moved], true, &known);
        assert_eq!(reply["same"], json!(["a"]));
    }

    #[test]
    fn the_full_view_keeps_every_key() {
        let reply = delta(rows(), false, &BTreeMap::new());
        assert!(reply["rows"][0].get("slashCommands").is_some());
    }
}
