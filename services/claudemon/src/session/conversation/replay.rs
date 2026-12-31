//! What is read from a finished transcript without storing it: a session's
//! plan, and fork points.

use serde_json::Value;

use crate::session::state::Plan;
use crate::session::transcript::path_is_allowed;

use super::rows::plan_from_row;
use super::tasks::TaskFold;
use super::ConversationItem;

/// Rebuild a transcript's task-tool state and its current plan, for a resumed
/// stream session whose live [`TaskFold`] must CONTINUE the prior life's list
/// (later `TaskUpdate`s name ids created then; a fresh fold would drop them,
/// and the first new `TaskCreate` would replace the row's plan with one task).
///
/// This walks the WHOLE file: a task created in the first minute of a long
/// session is still on the list. Rows are streamed, and only rows that can touch a plan are parsed. The plan is
/// last-write-wins across task tools and `TodoWrite`, as the tailer does.
pub async fn replay_transcript_plan(path: &str) -> std::io::Result<(TaskFold, Option<Plan>)> {
    if !path_is_allowed(std::path::Path::new(path)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("transcript path is outside every known transcript root: {path}"),
        ));
    }
    // On one blocking thread, in large reads: a resume waits for this, and a
    // long session's transcript is hundreds of megabytes.
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || transcript_plan(&path))
        .await
        .map_err(std::io::Error::other)?
}

fn transcript_plan(path: &str) -> std::io::Result<(TaskFold, Option<Plan>)> {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(path)?);
    let mut fold = TaskFold::default();
    let mut plan = None;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if !(line.contains("Task") || line.contains("\"task") || line.contains("TodoWrite")) {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if fold.fold_row(&value) {
            let ts = value
                .get("timestamp")
                .and_then(Value::as_str)
                .map(str::to_owned);
            plan = Some(fold.to_plan(ts));
        }
        if let Some(todo) = plan_from_row(&value) {
            plan = Some(todo);
        }
    }
    Ok((fold, plan))
}

/// Where a fork that continues from BEFORE the transcript entry `uuid` must
/// resume (`--resume-session-at` keeps through the named entry, inclusive):
/// the nearest MESSAGE entry (`user` / `assistant`) up its parent chain.
/// `Some(Some(entry))` for that entry, `Some(None)` when nothing precedes
/// it, `None` when no entry has that uuid.
///
/// The direct parent is often not a message: a turn's `system` rows
/// (durations, hooks) chain between the reply and the next prompt, and
/// CLI 2.1.299 refused a resume at one live (`error_during_execution`, no
/// turn), so system / attachment rows are skipped.
pub async fn transcript_parent_of(
    path: &str,
    uuid: &str,
) -> std::io::Result<Option<Option<String>>> {
    use tokio::io::AsyncBufReadExt;
    if !path_is_allowed(std::path::Path::new(path)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("transcript path is outside every known transcript root: {path}"),
        ));
    }
    let file = tokio::fs::File::open(path).await?;
    let mut lines = tokio::io::BufReader::new(file).lines();
    // uuid -> (parentUuid, is a message entry)
    let mut chain: std::collections::HashMap<String, (Option<String>, bool)> =
        std::collections::HashMap::new();
    while let Some(line) = lines.next_line().await? {
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = row.get("uuid").and_then(Value::as_str) else {
            continue;
        };
        let parent = row
            .get("parentUuid")
            .and_then(Value::as_str)
            .map(str::to_owned);
        // `attachment` rows chain between turns too (seen live beside
        // `system/stop_hook_summary`); only real messages are fork points.
        let message = matches!(
            row.get("type").and_then(Value::as_str),
            Some("user" | "assistant")
        ) && row.get("isMeta").and_then(Value::as_bool) != Some(true);
        chain.insert(id.to_owned(), (parent, message));
    }
    let Some((mut next, _)) = chain.get(uuid).cloned() else {
        return Ok(None);
    };
    // Bounded walk: a cyclic or broken chain ends the search, never loops.
    for _ in 0..chain.len() {
        let Some(id) = next else {
            return Ok(Some(None));
        };
        match chain.get(&id) {
            Some((_, true)) => return Ok(Some(Some(id))),
            Some((parent, false)) => next = parent.clone(),
            None => return Ok(Some(None)),
        }
    }
    Ok(Some(None))
}

/// The items before the user message `uuid`, or `None` when no user message
/// in `items` carries it.
pub fn items_before_user(items: &[ConversationItem], uuid: &str) -> Option<Vec<ConversationItem>> {
    let at = items.iter().position(
        |i| matches!(i, ConversationItem::UserMessage { uuid: Some(u), .. } if u == uuid),
    )?;
    Some(items[..at].to_vec())
}
