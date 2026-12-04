//! `list_agents` is the fleet overview. It shares `sessions.snapshots` with
//! `list_snapshots`, whose catalog entry promises the full verbose rows, and
//! the native app reads the capability inventory and slash commands from the
//! plain rows, so the overview is cut down here, per row.
//!
//! Each row gets the hub's fleet view (`sessions::service::fleet_list`, the
//! phone client's `view:"fleet"`): no slash commands, MCP servers, hooks,
//! receipts, engine, sandbox, goal, or status-line capability inventory, which
//! together cost ~40-60K characters per Claude row. The bus's `view:"fleet"`
//! itself is not used: it answers an object, which the federation merge
//! (`mcp::fleet`) would not combine with peer rows.
//!
//! `cwd` is shown without the Win32 verbatim prefix (`\\?\C:\x` -> `C:\x`,
//! `\\?\UNC\host\share` -> `\\host\share`) so callers that compare it with a
//! path they typed, or with `git` output, match. Stored identity keeps the
//! canonical spelling (see `platform::paths::git_argument`); every tool that
//! takes a cwd canonicalizes it again, so either spelling is accepted back.
use crate::services::sessions::service::fleet_list::fleet_view;
use serde_json::Value;

pub(super) fn overview(rows: Value) -> Value {
    let Value::Array(rows) = rows else {
        return rows;
    };
    rows.into_iter()
        .map(|row| {
            let mut row = fleet_view(row);
            if let Some(object) = row.as_object_mut()
                && let Some(cwd) = object.get("cwd").and_then(Value::as_str).map(plain_path)
            {
                object.insert("cwd".into(), cwd.into());
            }
            row
        })
        .collect()
}

/// Drop the verbatim prefix only where it adds nothing: a drive path or a UNC
/// share. Device namespaces (`\\?\GLOBALROOT`, `\\?\Volume{..}`) keep it,
/// because they have no other spelling.
fn plain_path(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}");
    }
    match path.strip_prefix(r"\\?\") {
        Some(rest)
            if rest.as_bytes().get(1) == Some(&b':')
                && rest.as_bytes()[0].is_ascii_alphabetic() =>
        {
            rest.to_owned()
        }
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn overview_drops_install_inventory_and_keeps_agent_state() {
        let rows = json!([
            {
                "sessionId": "a",
                "mode": "input",
                "cwd": r"\\?\C:\Users\me\work\leroy",
                "slashCommands": [{"name": "checkpoint", "description": "long"}],
                "mcpServers": [{"name": "workspacer", "status": "connected"}],
                "statusLine": {
                    "contextUsedPct": 12,
                    "capabilities": {"skills": 43, "mcp_servers": 25, "inventory": {"skills": [{"name": "x"}]}}
                },
                "status_line": {"capabilities": {"skills": 43, "inventory": {}}},
                "pending": null
            },
            {"sessionId": "b", "hub": "worker", "cwd": "/srv/repo", "slashCommands": [], "statusLine": {"capabilities": {"inventory": {}}}},
            "not-an-object"
        ]);
        assert_eq!(
            overview(rows),
            json!([
                {
                    "sessionId": "a",
                    "mode": "input",
                    "cwd": r"C:\Users\me\work\leroy",
                    "statusLine": {"contextUsedPct": 12, "capabilities": {"skills": 43, "mcp_servers": 25}},
                    "status_line": {"capabilities": {"skills": 43}},
                    "pending": null
                },
                {"sessionId": "b", "hub": "worker", "cwd": "/srv/repo", "statusLine": {"capabilities": {}}},
                "not-an-object"
            ])
        );
    }

    #[test]
    fn only_drive_and_unc_verbatim_prefixes_are_dropped() {
        assert_eq!(plain_path(r"\\?\C:\work"), r"C:\work");
        assert_eq!(plain_path(r"\\?\UNC\server\share\x"), r"\\server\share\x");
        assert_eq!(
            plain_path(r"\\?\GLOBALROOT\Device\HarddiskVolume1"),
            r"\\?\GLOBALROOT\Device\HarddiskVolume1"
        );
        assert_eq!(plain_path(r"C:\work"), r"C:\work");
        assert_eq!(plain_path("/home/me"), "/home/me");
    }

    #[test]
    fn non_array_results_pass_through() {
        assert_eq!(overview(json!({"error": "x"})), json!({"error": "x"}));
        assert_eq!(overview(Value::Null), Value::Null);
    }
}
