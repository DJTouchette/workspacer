use crate::client::Client;
use serde_json::Value;
use std::time::Duration;

/// `local` with the rows of the linked machines, and the machines that sent
/// none.
pub(super) async fn merge(
    client: &Client,
    method: &str,
    params: Value,
    local: Value,
) -> (Value, Vec<String>) {
    let mut missing = Vec::new();
    if !local.is_array() && !local.is_null() {
        return (local, missing);
    }
    let Ok(peers) = client
        .call_with_timeout("federation.peers", Value::Null, Duration::from_secs(10))
        .await
    else {
        return (local, missing);
    };
    let Some(peers) = peers.as_array() else {
        return (local, missing);
    };
    let mut names = Vec::new();
    for peer in peers {
        match peer["name"].as_str().filter(|name| !name.is_empty()) {
            Some(name) if peer["connected"] == true => names.push(name),
            Some(name) => missing.push(name.to_owned()),
            None => {}
        }
    }
    if names.is_empty() {
        return (local, missing);
    }
    let results = futures_util::future::join_all(names.iter().map(|name| {
        let params = params.clone();
        async move {
            client
                .call_with_timeout(
                    &format!("hub:{name}/{method}"),
                    params,
                    Duration::from_secs(10),
                )
                .await
        }
    }))
    .await;
    let mut merged = local.as_array().cloned().unwrap_or_default();
    for (name, result) in names.into_iter().zip(results) {
        let rows = match result {
            Ok(Value::Array(rows)) if rows.iter().all(Value::is_object) => rows,
            _ => {
                missing.push(name.to_owned());
                continue;
            }
        };
        merged.extend(rows.into_iter().map(|mut row| {
            row["hub"] = name.into();
            row
        }));
    }
    (Value::Array(merged), missing)
}
