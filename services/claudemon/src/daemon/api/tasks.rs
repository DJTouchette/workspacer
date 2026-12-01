//! Background task routes: task output and task stop.

use std::time::Duration;

use super::*;
use axum::{
    extract::{Path, Query},
    Json,
};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Default, Deserialize)]
pub(super) struct TaskOutputQuery {
    /// Resume from this byte offset (the previous read's `next_offset`);
    /// absent = the tail of the file.
    pub(super) offset: Option<u64>,
    /// Bytes to return, capped at `background_tasks::MAX_READ_BYTES`.
    pub(super) max: Option<u64>,
    /// `redirect`: the file the shell's command redirects its output into
    /// (resolved daemon-side from the task's command); absent = the CLI's
    /// own task file.
    pub(super) source: Option<String>,
}

pub(super) fn task_not_found(error: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "ok": false, "error": error })),
    )
        .into_response()
}

/// A bounded, follow-able read of ONE background task's log. The caller names
/// a session and a task id, never a path: the file is the one the CLI named
/// for that task on that session (`…/<claude session>/tasks/<task id>.output`,
/// see `background_tasks::confined_output_path`), and the read refuses a
/// symlink or anything but a regular file. When the task's process is proven
/// (Linux), the reply also carries its re-verified liveness and CPU/RSS.
pub(super) async fn get_task_output(
    State(store): State<SessionStore>,
    Path((id, task_id)): Path<(String, String)>,
    Query(q): Query<TaskOutputQuery>,
) -> Response {
    use crate::session::background_tasks as bg;
    if !valid_session_id(&id) || !bg::valid_task_id(&task_id) {
        return (StatusCode::BAD_REQUEST, "invalid session or task id").into_response();
    }
    let Some(state) = store.get(&id) else {
        return task_not_found("session not found");
    };
    let Some(mut task) = state
        .background_task_list
        .iter()
        .find(|t| t.id == task_id)
        .cloned()
    else {
        return task_not_found("background task not found for that session");
    };
    let redirect = match q.source.as_deref() {
        None | Some("task") => false,
        Some("redirect") => true,
        Some(_) => return (StatusCode::BAD_REQUEST, "unknown output source").into_response(),
    };
    // A shell's log that is not there YET (not announced, not created, the
    // redirect target not written) is a wait, not a failure, while the task
    // runs: the reply says why and the client keeps reading. Once the task
    // has ended the same condition is final and answers 404. A path holding
    // a symlink or other non-regular file is refused (404) at once: waiting
    // never turns it into the task's log.
    let waiting = |task: &bg::BackgroundTask, reason: &str| -> Response {
        if !task.is_running() {
            return task_not_found(reason);
        }
        Json(json!({
            "session_id": id,
            "task_id": task_id,
            "source": if redirect { "redirect" } else { "task" },
            "status": task.status,
            "running": true,
            "offset": q.offset.unwrap_or(0),
            "next_offset": q.offset,
            "size": 0,
            "text": "",
            "reset": false,
            "done": false,
            "waiting": reason,
        }))
        .into_response()
    };
    let path = if redirect {
        let cwd = state.cwd.clone();
        let probe = task.clone();
        match tokio::task::spawn_blocking(move || {
            crate::session::task_redirect::redirect_file(&probe, cwd.as_deref())
        })
        .await
        {
            Ok(Ok(path)) => path,
            Ok(Err(bg::OutputError::NoOutput)) => {
                return task_not_found("this task's command redirects its output nowhere known")
            }
            Ok(Err(bg::OutputError::Unavailable(error))) => return waiting(&task, &error),
            Ok(Err(bg::OutputError::Refused(error))) => return task_not_found(&error),
            Err(error) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
            }
        }
    } else {
        if task.task_type == "local_agent" {
            return task_not_found("this task has no log (agents open their own transcript)");
        }
        // No frame named the file (a subagent's shell, or a read that beat
        // the launch result): find it by session and id in the CLI's layout.
        let known = task.output_file.clone().filter(|_| task.has_output);
        let needs_lookup = known
            .as_deref()
            .is_none_or(|p| std::fs::symlink_metadata(p).is_err());
        let found = match (needs_lookup, task.claude_session.clone()) {
            (true, Some(session)) => {
                let tid = task_id.clone();
                tokio::task::spawn_blocking(move || bg::discover_output_file(&session, &tid))
                    .await
                    .ok()
                    .flatten()
            }
            _ => None,
        };
        if let Some(path) = &found {
            let path = path.clone();
            let tid = task_id.clone();
            store.update_background_task_list(&id, |tasks| {
                let Some(t) = tasks.iter_mut().find(|t| t.id == tid) else {
                    return false;
                };
                let changed = !t.has_output || t.output_file.as_ref() != Some(&path);
                t.output_file = Some(path);
                t.has_output = true;
                changed
            });
        }
        match found.or(known) {
            Some(path) => path,
            None => return waiting(&task, "the CLI has not named this task's log file yet"),
        }
    };
    let max = q.max.unwrap_or(bg::DEFAULT_READ_BYTES);
    let offset = q.offset;
    let chunk = match tokio::task::spawn_blocking(move || bg::read_output(&path, offset, max)).await
    {
        Ok(Ok(chunk)) => chunk,
        Ok(Err(bg::OutputError::NoOutput)) => return task_not_found("no log for this task"),
        Ok(Err(bg::OutputError::Refused(error))) => return task_not_found(&error),
        Ok(Err(bg::OutputError::Unavailable(error))) => {
            return waiting(
                &task,
                &format!("the log file is not readable yet ({error})"),
            )
        }
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
    };
    // A running shell whose process was not provable at launch gets one more
    // try now; the proof (not this request) decides.
    let provider_pid = store.managed_task_control(&id).and_then(|c| c.provider_pid);
    if let (Some(pid), true, None) = (provider_pid, task.is_running(), task.process) {
        store.update_background_task_list(&id, |tasks| {
            crate::providers::claude_stream::prove_task_processes(pid, tasks)
        });
        if let Some(fresh) = store
            .get(&id)
            .and_then(|s| s.background_task_list.into_iter().find(|t| t.id == task_id))
        {
            task = fresh;
        }
    }
    let process = match (provider_pid, task.process) {
        (Some(pid), Some(vp)) if task.is_running() => Some(bg::sample_process(&id, pid, &task, vp)),
        _ => None,
    };
    let running = task.is_running();
    Json(json!({
        "session_id": id,
        "task_id": task_id,
        "source": if redirect { "redirect" } else { "task" },
        "status": task.status,
        "running": running,
        "offset": chunk.offset,
        "next_offset": chunk.next_offset,
        "size": chunk.size,
        "text": chunk.text,
        "reset": chunk.reset,
        // Nothing more will ever be appended.
        "done": !running && chunk.next_offset >= chunk.size,
        "process": process,
    }))
    .into_response()
}

/// Stop ONE background task through the CLI's own `stop_task` control
/// request — the same request its task UI sends. No signal is ever sent from
/// here: the CLI owns its task processes and reports the outcome through the
/// usual `task_updated` / `task_notification` frames. Stream transport only.
pub(super) async fn post_task_stop(
    State(store): State<SessionStore>,
    Path((id, task_id)): Path<(String, String)>,
) -> Response {
    use crate::session::background_tasks as bg;
    if !valid_session_id(&id) || !bg::valid_task_id(&task_id) {
        return (StatusCode::BAD_REQUEST, "invalid session or task id").into_response();
    }
    let Some(state) = store.get(&id) else {
        return task_not_found("session not found");
    };
    let Some(task) = state.background_task_list.iter().find(|t| t.id == task_id) else {
        return task_not_found("background task not found for that session");
    };
    if !task.is_running() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "error": format!("task already {}", task.status) })),
        )
            .into_response();
    }
    let Some(control) = store.managed_task_control(&id) else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "ok": false, "error": "stopping a background task needs a live stream-transport session" })),
        )
            .into_response();
    };
    let (reply, verdict) = tokio::sync::oneshot::channel();
    if control
        .stop
        .send(crate::session::store::ManagedTaskStop {
            task_id: task_id.clone(),
            reply,
        })
        .is_err()
    {
        return (StatusCode::GONE, "session driver is gone").into_response();
    }
    match tokio::time::timeout(Duration::from_secs(10), verdict).await {
        Ok(Ok(Ok(()))) => Json(json!({ "ok": true, "task_id": task_id })).into_response(),
        Ok(Ok(Err(error))) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response(),
        Ok(Err(_)) => (StatusCode::GONE, "session driver is gone").into_response(),
        Err(_) => (
            StatusCode::GATEWAY_TIMEOUT,
            Json(json!({ "ok": false, "error": "the CLI did not answer stop_task" })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::{json, Value};

    use tokio::sync::mpsc;
    // for `oneshot`
    use crate::daemon::api::test_support::{get, post_json, request, test_state};

    // --- /tasks ---------------------------------------------------------------

    /// Seed a stream session's task list the way the driver does: the live set
    /// names a shell and an agent, the shell's launch result names its file.
    fn seed_tasks(state: &ApiState, sid: &str, dir: &std::path::Path) -> std::path::PathBuf {
        use crate::session::background_tasks::{apply, TaskEvent};
        state.store.register_managed(sid, "/project", "claude");
        state
            .store
            .set_transport(sid, crate::session::Transport::Stream);
        let tasks_dir = dir.join(sid).join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();
        let file = tasks_dir.join("sh1.output");
        std::fs::write(&file, "line one\nline two\n").unwrap();
        let out = file.clone();
        state.store.update_background_task_list(sid, move |tasks| {
            apply(
                tasks,
                TaskEvent::LiveSet(vec![
                    (
                        "sh1".into(),
                        "local_bash".into(),
                        Some("npm run dev".into()),
                        false,
                    ),
                    (
                        "ag1".into(),
                        "local_agent".into(),
                        Some("explore".into()),
                        false,
                    ),
                ]),
                1,
            );
            apply(
                tasks,
                TaskEvent::Output {
                    id: "sh1".into(),
                    tool_use_id: None,
                    output_file: Some(out),
                    create: false,
                },
                2,
            )
        });
        file
    }

    /// A running shell whose log is not known yet is a wait the client keeps
    /// polling through, with the reason; the same shell once ended is a 404.
    #[tokio::test]
    async fn task_output_waits_for_a_running_shells_log_and_404s_once_it_ends() {
        use crate::session::background_tasks::{apply, TaskEvent};
        let state = test_state();
        let sid = "s-wait";
        state.store.register_managed(sid, "/project", "claude");
        state.store.update_background_task_list(sid, |tasks| {
            apply(
                tasks,
                TaskEvent::LiveSet(vec![(
                    "shw".into(),
                    "local_bash".into(),
                    Some("Run tests".into()),
                    false,
                )]),
                1,
            )
        });
        let (status, body) = request(state.clone(), get("/sessions/s-wait/tasks/shw/output")).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["text"], "");
        assert_eq!(reply["done"], false);
        assert!(reply["waiting"].as_str().unwrap().contains("not named"));

        state.store.update_background_task_list(sid, |tasks| {
            tasks[0].status = "completed".into();
            true
        });
        let (status, _) = request(state.clone(), get("/sessions/s-wait/tasks/shw/output")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn task_output_reads_only_the_named_tasks_own_log() {
        let dir = std::env::temp_dir().join(format!("claudemon-task-api-{}", uuid::Uuid::new_v4()));
        let state = test_state();
        let file = seed_tasks(&state, "s-tasks", &dir);

        // The snapshot carries the row, without the path.
        let (status, body) = request(state.clone(), get("/sessions/s-tasks")).await;
        assert_eq!(status, StatusCode::OK);
        let snap: Value = serde_json::from_slice(&body).unwrap();
        let rows = snap["background_task_list"]
            .as_array()
            .expect("task list on the wire");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["hasOutput"], true);
        assert_eq!(rows[1]["subagentId"], "ag1");
        assert!(!String::from_utf8_lossy(&body).contains(".output"));

        let (status, body) = request(
            state.clone(),
            get("/sessions/s-tasks/tasks/sh1/output?offset=0&max=9"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let first: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(first["text"], "line one\n");
        assert_eq!(first["running"], true);
        assert_eq!(first["done"], false);
        let next = first["next_offset"].as_u64().unwrap();
        let (_, body) = request(
            state.clone(),
            get(&format!("/sessions/s-tasks/tasks/sh1/output?offset={next}")),
        )
        .await;
        let rest: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(rest["text"], "line two\n");

        // Agents have no log here (their transcript is the child view).
        for (url, want) in [
            ("/sessions/s-tasks/tasks/ag1/output", StatusCode::NOT_FOUND),
            ("/sessions/s-tasks/tasks/nope/output", StatusCode::NOT_FOUND),
            ("/sessions/other/tasks/sh1/output", StatusCode::NOT_FOUND),
            (
                "/sessions/s-tasks/tasks/a.b/output",
                StatusCode::BAD_REQUEST,
            ),
        ] {
            assert_eq!(request(state.clone(), get(url)).await.0, want, "{url}");
        }

        // A file swapped for a symlink is refused, whatever it points at.
        #[cfg(unix)]
        {
            let secret = dir.join("secret");
            std::fs::write(&secret, "nope").unwrap();
            std::fs::remove_file(&file).unwrap();
            std::os::unix::fs::symlink(&secret, &file).unwrap();
            let (status, body) =
                request(state.clone(), get("/sessions/s-tasks/tasks/sh1/output")).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert!(!String::from_utf8_lossy(&body).contains("nope"));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn task_output_can_follow_the_file_the_command_redirects_into() {
        use crate::session::background_tasks::{apply, TaskEvent};
        let dir =
            std::env::temp_dir().join(format!("claudemon-task-redirect-{}", uuid::Uuid::new_v4()));
        let state = test_state();
        seed_tasks(&state, "s-redir", &dir);
        let log = dir.join("deploy.log");
        std::fs::write(&log, "step 1\nstep 2\n").unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let command = format!(
            "$log = \"{}\"; deploy *> $log; \"rc=$LASTEXITCODE\"",
            log.display()
        );
        state
            .store
            .update_background_task_list("s-redir", move |tasks| {
                apply(
                    tasks,
                    TaskEvent::LiveSet(vec![(
                        "sh2".into(),
                        "local_bash".into(),
                        Some(command),
                        false,
                    )]),
                    now,
                )
            });

        // The row names the file, never its directory.
        let (_, body) = request(state.clone(), get("/sessions/s-redir")).await;
        let snap: Value = serde_json::from_slice(&body).unwrap();
        let row = snap["background_task_list"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == "sh2")
            .unwrap()
            .clone();
        assert_eq!(row["redirectFile"], "deploy.log");
        assert!(snap["background_task_list"][0]
            .get("redirectFile")
            .is_none());

        let (status, body) = request(
            state.clone(),
            get("/sessions/s-redir/tasks/sh2/output?source=redirect"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let read: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(read["text"], "step 1\nstep 2\n");
        assert_eq!(read["source"], "redirect");

        // A command without a redirect, or an unknown source, has no such log.
        for (url, want) in [
            (
                "/sessions/s-redir/tasks/sh1/output?source=redirect",
                StatusCode::NOT_FOUND,
            ),
            (
                "/sessions/s-redir/tasks/sh2/output?source=elsewhere",
                StatusCode::BAD_REQUEST,
            ),
        ] {
            assert_eq!(request(state.clone(), get(url)).await.0, want, "{url}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn task_stop_routes_through_the_driver_and_reports_its_verdict() {
        let dir =
            std::env::temp_dir().join(format!("claudemon-task-stop-{}", uuid::Uuid::new_v4()));
        let state = test_state();
        seed_tasks(&state, "s-stop", &dir);
        let url = "/sessions/s-stop/tasks/sh1/stop";
        // No live stream driver: nothing to ask.
        assert_eq!(
            request(state.clone(), post_json(url, json!({}))).await.0,
            StatusCode::NOT_IMPLEMENTED
        );
        let (tx, mut rx) = mpsc::unbounded_channel::<crate::session::store::ManagedTaskStop>();
        state.store.register_managed_task_control(
            "s-stop",
            crate::session::store::ManagedTaskControl {
                provider_pid: None,
                stop: tx,
            },
        );
        let driver = tokio::spawn(async move {
            let first = rx.recv().await.unwrap();
            assert_eq!(first.task_id, "sh1");
            let _ = first.reply.send(Ok(()));
            let second = rx.recv().await.unwrap();
            let _ = second.reply.send(Err("Task sh1 is not running".into()));
        });
        let (status, body) = request(state.clone(), post_json(url, json!({}))).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let (status, body) = request(state.clone(), post_json(url, json!({}))).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(String::from_utf8_lossy(&body).contains("not running"));
        driver.await.unwrap();

        // A finished task is refused before the driver is asked.
        state.store.update_background_task_list("s-stop", |tasks| {
            crate::session::background_tasks::end_all(tasks, 5)
        });
        assert_eq!(
            request(state.clone(), post_json(url, json!({}))).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            request(
                state,
                post_json("/sessions/s-stop/tasks/zzz/stop", json!({}))
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
