//! Host-selected agent-authored brief with a read-only mechanical fallback.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{future::Future, path::Path, time::Duration};
use workspacer_kernel::user_request::BRIEF_REQUEST;

fn instruction(target: &Path) -> String {
    format!(
        "{BRIEF_REQUEST}{} — another AI coding agent is about to take over this session and will read that file first. Create the file (markdown) with:\n1. The goal of this session, in one paragraph.\n2. State of the work: what's done and verified, what's in progress, what hasn't been started.\n3. Key files touched and why.\n4. Decisions and constraints your successor must respect (including approaches tried and rejected, and why).\n5. Gotchas or surprises you hit.\n6. The exact next step you would take.\nWrite only that file, then reply \"Handoff brief written.\" — do not continue any other work.",
        target.display()
    )
}

/// How the name of a brief that session `id` wrote itself ends: what it wrote
/// need not name it.
fn authored_name(id: &str) -> String {
    format!("-{id}-agent.md")
}

/// Remove the briefs written here about session `id`, which was deleted from
/// History (the engine removes its own). Whether there was any.
pub(super) fn forget(home: &Path, id: &str) -> Result<bool> {
    let entries = match std::fs::read_dir(home.join(".workspacer/handoffs")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let authored = authored_name(id);
    let mut any = false;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(&authored)
            || name.ends_with(super::summary::NAME) && super::summary::is_about(&entry.path(), id)?
        {
            std::fs::remove_file(entry.path())?;
            any = true;
        }
    }
    Ok(any)
}

/// `failed` says why the source will not write it any more: its turn ended in
/// an error, or it stopped.
pub(super) async fn authored<S, F, E, SF, FF, EF>(
    home: &Path,
    id: &str,
    wait: Duration,
    poll: Duration,
    submit: S,
    failed: E,
    fallback: F,
) -> Result<Value>
where
    S: FnOnce(String) -> SF,
    SF: Future<Output = Result<bool>>,
    E: Fn() -> EF,
    EF: Future<Output = Option<String>>,
    F: FnOnce() -> FF,
    FF: Future<Output = Result<Value>>,
{
    ensure!(home.is_absolute(), "home directory unavailable");
    let directory = home.join(".workspacer/handoffs");
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(&directory).await?;
    let target = directory.join(format!(
        "{}-{}{}",
        chrono::Utc::now().format("%Y%m%d-%H%M%S"),
        &uuid::Uuid::new_v4().to_string()[..8],
        authored_name(id),
    ));
    let accepted = submit(instruction(&target)).await.unwrap_or(false);
    let reason = if accepted {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            tokio::time::sleep(poll).await;
            if tokio::fs::symlink_metadata(&target)
                .await
                .is_ok_and(|m| m.is_file() && m.len() > 0)
            {
                return Ok(json!({"ok":true,"path":target}));
            }
            if let Some(why) = failed().await {
                break format!("Source agent did not write the brief: {why}");
            }
            if tokio::time::Instant::now() >= deadline {
                break "Source agent did not write the brief before the deadline".into();
            }
        }
    } else {
        "Source agent could not accept the brief request".to_owned()
    };
    Ok(match fallback().await {
        Ok(reply) => {
            json!({"ok":!super::text(&reply,"path").is_empty(),"path":reply["path"],"fallback":true,"error":reason})
        }
        Err(error) => super::failed(format!(
            "{reason}; mechanical fallback also failed: {error}"
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    fn target(message: &str) -> PathBuf {
        PathBuf::from(
            message
                .strip_prefix(BRIEF_REQUEST)
                .unwrap()
                .split(" — another AI")
                .next()
                .unwrap(),
        )
    }
    async fn going_on() -> Option<String> {
        None
    }
    #[test]
    fn a_search_does_not_take_the_request_for_the_users_words() {
        let text = instruction(Path::new("/h/a.md"));
        assert!(workspacer_kernel::user_request::is_generated(&text));
    }

    /// The one a session wrote itself, and one the summary model wrote of it.
    #[tokio::test]
    async fn a_deleted_sessions_briefs_go_and_no_others() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert!(!forget(dir.path(), "one")?);
        let mut paths = Vec::new();
        for id in ["one", "two"] {
            let wrote = authored(
                dir.path(),
                id,
                Duration::from_secs(5),
                Duration::from_millis(1),
                |message| async move {
                    std::fs::write(target(&message), "My own words.")?;
                    Ok(true)
                },
                going_on,
                || async { unreachable!() },
            )
            .await?;
            paths.push(PathBuf::from(wrote["path"].as_str().unwrap()));
            // It quotes the other one's source line.
            let body = "## Goal\nContinue it.\n\n- Source session: `one`\n".repeat(5);
            let summary = super::super::summary::summarized(
                dir.path(),
                id,
                "digest",
                &[],
                Duration::from_secs(5),
                |_| async move {
                    super::super::summary::Attempt {
                        provider: "claude".into(),
                        model: None,
                        text: Ok(body),
                    }
                },
                || async { unreachable!() },
            )
            .await?;
            paths.push(PathBuf::from(summary["path"].as_str().unwrap()));
        }
        // Files of an older version, and the user's own.
        let folder = dir.path().join(".workspacer/handoffs");
        for name in ["20260101-000000-12345678-agent.md", "notes.md"] {
            std::fs::write(folder.join(name), "- Source session: `one`\n")?;
            paths.push(folder.join(name));
        }
        assert!(forget(dir.path(), "one")?);
        let left: Vec<bool> = paths.iter().map(|path| path.exists()).collect();
        assert_eq!(left, [false, false, true, true, true, true]);
        assert!(!forget(dir.path(), "one")?);
        Ok(())
    }
    #[tokio::test]
    async fn a_source_whose_turn_failed_is_not_waited_for() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let started = std::time::Instant::now();
        let result = authored(
            dir.path(),
            "sess-1",
            Duration::from_secs(150),
            Duration::from_millis(1),
            |_| async { Ok(true) },
            || async { Some("it hit a usage limit".to_owned()) },
            || async { Ok(json!({"path":"quick.md"})) },
        )
        .await?;
        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!(
            (&result["ok"], &result["fallback"]),
            (&json!(true), &json!(true))
        );
        assert!(result["error"].as_str().unwrap().contains("usage limit"));
        Ok(())
    }
    #[tokio::test]
    async fn authored_regular_file_uses_host_path_and_preserves_instruction_sections() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let root = dir.path().to_owned();
        let result = authored(
            dir.path(),
            "sess-1",
            Duration::from_millis(25),
            Duration::from_millis(1),
            move |message| async move {
                for section in [
                    "1. The goal",
                    "2. State of the work",
                    "3. Key files",
                    "4. Decisions and constraints",
                    "5. Gotchas",
                    "6. The exact next step",
                ] {
                    assert!(message.contains(section));
                }
                let path = target(&message);
                assert_eq!(path.parent().unwrap(), root.join(".workspacer/handoffs"));
                std::fs::write(path, "# Actual authored handoff\n")?;
                Ok(true)
            },
            going_on,
            || async { anyhow::bail!("authored success must not invoke fallback") },
        )
        .await?;
        assert_eq!(result["ok"], true);
        assert!(result.get("fallback").is_none());
        assert_eq!(
            std::fs::read_to_string(result["path"].as_str().unwrap())?,
            "# Actual authored handoff\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(root_path(dir.path()))?
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        Ok(())
    }
    #[cfg(unix)]
    fn root_path(home: &Path) -> PathBuf {
        home.join(".workspacer/handoffs")
    }
    #[tokio::test]
    async fn refusal_timeout_and_empty_artifact_use_one_mechanical_fallback() -> Result<()> {
        for mode in ["refused", "timeout", "empty"] {
            let dir = tempfile::tempdir()?;
            let calls = Arc::new(AtomicUsize::new(0));
            let seen = calls.clone();
            let result = authored(
                dir.path(),
                "sess-1",
                Duration::from_millis(10),
                Duration::from_millis(1),
                move |message| async move {
                    if mode == "empty" {
                        std::fs::write(target(&message), "")?;
                    }
                    Ok(mode != "refused")
                },
                going_on,
                move || async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"path":"mechanical.md","markdown":"mechanical"}))
                },
            )
            .await?;
            assert_eq!(result["fallback"], true);
            assert_eq!(result["ok"], true);
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert!(
                result["error"]
                    .as_str()
                    .unwrap()
                    .contains(if mode == "refused" {
                        "could not accept"
                    } else {
                        "deadline"
                    })
            );
        }
        Ok(())
    }
    #[tokio::test]
    async fn fallback_failure_and_preparation_failure_are_not_false_successes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let result = authored(
            dir.path(),
            "sess-1",
            Duration::ZERO,
            Duration::ZERO,
            |_| async { anyhow::bail!("send failed") },
            going_on,
            || async { anyhow::bail!("mechanical unavailable") },
        )
        .await?;
        assert_eq!(result["ok"], false);
        assert!(
            result["error"]
                .as_str()
                .unwrap()
                .contains("mechanical fallback also failed")
        );
        let blocked = dir.path().join("file");
        std::fs::write(&blocked, "not a directory")?;
        assert!(
            authored(
                &blocked,
                "sess-1",
                Duration::ZERO,
                Duration::ZERO,
                |_| async { panic!("must not submit") },
                going_on,
                || async { panic!("must not fall back") }
            )
            .await
            .is_err()
        );
        Ok(())
    }
    #[tokio::test]
    async fn cancellation_does_not_start_a_mechanical_fallback() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().to_owned();
        let started = Arc::new(tokio::sync::Notify::new());
        let signal = started.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let task = tokio::spawn(async move {
            authored(
                &home,
                "sess-1",
                Duration::from_secs(150),
                Duration::from_secs(1),
                move |_| async move {
                    signal.notify_one();
                    Ok(true)
                },
                going_on,
                move || async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({}))
                },
            )
            .await
        });
        started.notified().await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        Ok(())
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn linked_artifact_never_satisfies_agent_completion() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let other = dir.path().join("other.md");
        std::fs::write(&other, "not authored")?;
        let result = authored(
            dir.path(),
            "sess-1",
            Duration::from_millis(10),
            Duration::from_millis(1),
            move |message| async move {
                std::os::unix::fs::symlink(other, target(&message))?;
                Ok(true)
            },
            going_on,
            || async { Ok(json!({"path":"fallback.md"})) },
        )
        .await?;
        assert_eq!(result["fallback"], true);
        Ok(())
    }
}
