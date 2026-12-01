//! The layout template tools (`list_layouts`, `save_layout`) over the one
//! preset store. Saved layout templates and saved sessions merged into
//! `layoutPresets.*`, whose rows are summaries and whose save answers a file
//! name. These two tools keep the template shape agents were promised:
//! `{ id, name, createdAt, agents }`, where `id` is what `delete_layout`
//! takes (the preset's file stem) and `filename` is what the saved-session
//! tools take.
use crate::client::Client;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use workspacer_kernel::methods;

pub(super) fn handles(name: &str) -> bool {
    matches!(name, "list_layouts" | "save_layout")
}

pub(super) async fn call(client: &Client, name: &str, params: Value) -> Result<Value> {
    match name {
        "list_layouts" => list(client).await,
        "save_layout" => save(client, params).await,
        _ => bail!("not a layout template tool"),
    }
}

/// One preset as a layout template.
fn template(filename: &str, document: &Value, created_at: Option<&str>) -> Value {
    let id = filename.strip_suffix(".yaml").unwrap_or(filename);
    let name = document["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let created_at = created_at
        .or_else(|| document["timestamp"].as_str())
        .unwrap_or("");
    let agents = if document["agents"].is_array() {
        document["agents"].clone()
    } else {
        json!([])
    };
    json!({"id":id,"name":name,"createdAt":created_at,"agents":agents,"filename":filename})
}

async fn list(client: &Client) -> Result<Value> {
    let rows = client.call(methods::LAYOUT_PRESETS_LIST, json!({})).await?;
    let mut templates = Vec::new();
    for row in rows.as_array().into_iter().flatten() {
        let Some(filename) = row["filename"].as_str() else {
            continue;
        };
        let document = client
            .call(methods::LAYOUT_PRESETS_LOAD, json!({"filename":filename}))
            .await?;
        if document.is_null() {
            continue;
        }
        templates.push(template(
            filename,
            &document,
            row["timestamp"].as_str().filter(|s| !s.is_empty()),
        ));
    }
    Ok(Value::Array(templates))
}

/// `save_layout { id?, name?, agents?, activeAgentId? }`: the name falls back
/// to the id, as the template store named an unnamed template.
fn save_params(params: &Value) -> Value {
    let text = |key: &str| {
        params[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let name = text("name").or_else(|| text("id")).unwrap_or("");
    let agents = if params["agents"].is_array() {
        params["agents"].clone()
    } else {
        json!([])
    };
    let mut save = json!({"name":name,"agents":agents});
    if !params["activeAgentId"].is_null() {
        save["activeAgentId"] = params["activeAgentId"].clone();
    }
    save
}

async fn save(client: &Client, params: Value) -> Result<Value> {
    let saved = client
        .call(methods::LAYOUT_PRESETS_SAVE, save_params(&params))
        .await?;
    let Some(filename) = saved.as_str() else {
        bail!("layoutPresets.save returned no file name");
    };
    let document = client
        .call(methods::LAYOUT_PRESETS_LOAD, json!({"filename":filename}))
        .await?;
    Ok(template(filename, &document, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_preset_reads_as_the_template_shape_delete_layout_takes() {
        let document = json!({"name":"Review","timestamp":"2026-01-02T03:04:05.000Z","agents":[{"id":"a"}],"schemaVersion":1});
        assert_eq!(
            template("review-2.yaml", &document, None),
            json!({"id":"review-2","name":"Review","createdAt":"2026-01-02T03:04:05.000Z","agents":[{"id":"a"}],"filename":"review-2.yaml"})
        );
        let legacy = json!({"tabs":[]});
        assert_eq!(
            template("old.yaml", &legacy, Some("t")),
            json!({"id":"old","name":"old","createdAt":"t","agents":[],"filename":"old.yaml"})
        );
    }
    #[test]
    fn an_unnamed_template_is_saved_under_its_id_and_always_as_agents() {
        assert_eq!(
            save_params(&json!({"id":"focus","agents":[{"id":"a"}],"activeAgentId":"a"})),
            json!({"name":"focus","agents":[{"id":"a"}],"activeAgentId":"a"})
        );
        assert_eq!(
            save_params(&json!({"name":" Wide ","id":"x"})),
            json!({"name":"Wide","agents":[]})
        );
    }
}
