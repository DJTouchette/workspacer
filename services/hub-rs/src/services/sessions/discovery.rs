//! The sessions of one folder, for a resume picker: Claude's files, by their
//! 8KiB heads (Claude run outside Workspacer writes them too), and the engine's
//! history for every other session.
use claudemon::{
    daemon::embedded::{Command, EmbeddedClient},
    session::transcript::project_dir_name as directory_name,
};
use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};
use workspacer_kernel::methods;
fn summary(session: &str, bytes: &[u8]) -> String {
    let mut first = String::new();
    for line in bytes.split(|byte| *byte == b'\n') {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if value["type"] == "summary"
            && let Some(text) = value["summary"].as_str().filter(|text| !text.is_empty())
        {
            return text.chars().take(100).collect();
        }
        if first.is_empty() && value["type"] == "user" {
            let content = &value["message"]["content"];
            let text = content.as_str().map(str::to_owned).unwrap_or_else(|| {
                content
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            });
            // An older Claude stream session's first message starts with
            // Workspacer's private launch preamble; name it by what the
            // user typed instead.
            let text =
                claudemon::session::launch_preamble::strip_guarded(session, &text).unwrap_or(&text);
            first = text
                .chars()
                .take(100)
                .collect::<String>()
                .replace('\n', " ");
        }
    }
    first
}
/// How many sessions a folder's list holds.
const LISTED: usize = 20;
fn time_of(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
/// Claude's files of a folder, the last changed first.
fn claude_files(home: &Path, cwd: &str) -> Vec<(SystemTime, String, PathBuf)> {
    let Some(name) = directory_name(cwd) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(home.join(".claude/projects").join(name)) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name
            .strip_suffix(".jsonl")
            .filter(|id| !id.starts_with("agent-"))
        else {
            continue;
        };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        candidates.push((modified, id.to_owned(), entry.path()));
    }
    // Go sorts the millisecond wire timestamps after os.ReadDir's filename
    // ordering. Sub-millisecond differences must not reorder equal wire dates.
    let millis = |time| chrono::DateTime::<chrono::Utc>::from(time).timestamp_millis();
    candidates.sort_by(|a, b| millis(b.0).cmp(&millis(a.0)).then_with(|| a.1.cmp(&b.1)));
    candidates
}
fn claude_rows(files: Vec<(SystemTime, String, PathBuf)>) -> Vec<Value> {
    files.into_iter().take(LISTED).map(|(modified,id,path)|{
        let read=||->std::io::Result<Vec<u8>>{
            let mut options=std::fs::OpenOptions::new();options.read(true);
            #[cfg(unix)]{use std::os::unix::fs::OpenOptionsExt;options.custom_flags(libc::O_NONBLOCK);}
            let file=options.open(path)?;if !file.metadata()?.is_file(){return Ok(Vec::new());}
            let mut bytes=Vec::new();file.take(8192).read_to_end(&mut bytes)?;Ok(bytes)
        };
        let text=summary(&id,&read().unwrap_or_default());
        json!({"sessionId":id,"provider":"claude","timestamp":time_of(modified),"summary":if text.is_empty(){id}else{text}})
    }).collect()
}
/// `history`'s sessions (rows of the engine's `/history`) that `rows` has not,
/// put among them by age. The others go by the name they have there.
fn with_history(mut rows: Vec<Value>, history: &Value) -> Vec<Value> {
    let text = |row: &Value, key: &str| row[key].as_str().unwrap_or("").to_owned();
    for past in history["sessions"].as_array().into_iter().flatten() {
        let id = text(past, "session_id");
        if id.is_empty() {
            continue;
        }
        let summary = ["title", "first_prompt"]
            .map(|key| text(past, key).replace('\n', " "))
            .into_iter()
            .find(|words| !words.trim().is_empty())
            .map(|words| words.chars().take(100).collect::<String>());
        if let Some(row) = rows.iter_mut().find(|row| row["sessionId"] == id.as_str()) {
            if let Some(summary) = summary {
                row["summary"] = json!(summary);
            }
            continue;
        }
        let at = chrono::DateTime::parse_from_rfc3339(&text(past, "updated_at"));
        let Ok(at) = at else { continue };
        let summary = summary.unwrap_or_else(|| id.clone());
        rows.push(json!({"sessionId": id, "provider": past["provider"],
            "timestamp": time_of(at.into()), "summary": summary}));
    }
    // One spelling of time, so text order is its order.
    rows.sort_by_key(|row| std::cmp::Reverse(text(row, "timestamp")));
    rows.truncate(LISTED);
    rows
}
async fn history(engine: &EmbeddedClient, cwd: &str) -> Value {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("cwd", cwd)
        .append_pair("limit", &LISTED.to_string())
        .finish();
    let asked = engine.request(Command::Request {
        method: "GET".into(),
        path: format!("/history?{query}"),
        payload: None,
    });
    asked.await.unwrap_or_default()
}
pub(crate) fn install(
    registrar: &mut crate::Registrar,
    home: std::path::PathBuf,
    engine: Option<EmbeddedClient>,
    outside: Option<Arc<super::outside::Outside>>,
) {
    registrar.handler(methods::SESSIONS_FOR_DIRECTORY, move |_, params| {
        let (home, engine, outside) = (home.clone(), engine.clone(), outside.clone());
        async move {
            let cwd = match params.get("cwd") {
                None | Some(Value::Null) => "",
                Some(value) => value
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("cwd must be text"))?,
            }
            .to_owned();
            let history = match &engine {
                Some(engine) if !cwd.is_empty() => history(engine, &cwd).await,
                _ => Value::Null,
            };
            let mut files = tokio::task::spawn_blocking(move || claude_files(&home, &cwd)).await?;
            if let Some(outside) = outside {
                let ids = files.iter().map(|(_, id, _)| id.clone()).collect();
                let deleted = outside.deleted(ids).await?;
                files.retain(|(_, id, _)| !deleted.contains(id));
            }
            let rows = tokio::task::spawn_blocking(move || claude_rows(files)).await?;
            Ok(json!(with_history(rows, &history)))
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_dir_names_match_reference_corpus() {
        let corpus: Value = serde_json::from_str(include_str!(
            "../../../../../contracts/path-containment-cases.json"
        ))
        .unwrap();
        let cases = corpus["projectDirNames"]["cases"].as_array().unwrap();
        assert!(cases.len() >= 8);
        let mut accepted = 0;
        let mut refused = 0;
        for case in cases {
            if case["expect"].is_null() {
                refused += 1;
            } else {
                accepted += 1;
            }
            assert_eq!(
                directory_name(case["cwd"].as_str().unwrap())
                    .map(Value::String)
                    .unwrap_or(Value::Null),
                case["expect"],
                "{case}"
            );
        }
        assert!(
            accepted > 0 && refused > 0,
            "projectDirNames lost a verdict class"
        );
    }
    #[test]
    fn summary_names_win_and_unicode_clipping_preserves_scalar_boundaries() {
        let first=json!({"type":"user","message":{"content":[{"type":"text","text":"🦀".repeat(99)},{"type":"image"},{"type":"text","text":"end"}]}}).to_string();
        let result = summary("s", first.as_bytes());
        assert_eq!(result.chars().count(), 100);
        assert!(result.ends_with(' '));
        assert_eq!(
            summary(
                "s",
                format!("{first}\n{{\"type\":\"summary\",\"summary\":\"Actual title\"}}\n{{broken")
                    .as_bytes()
            ),
            "Actual title"
        );
    }
    /// The resume picker names an older Claude stream session by what the
    /// user typed, not by the launch preamble its transcript recorded first;
    /// another session's look-alike text is left alone. Also the contract
    /// between the hub's launch text and claudemon's guarded fallback: every
    /// launch that writes a skills line (all but Pi's) strips, manager
    /// doctrine and its blank lines included.
    #[test]
    fn summaries_skip_the_launch_preamble() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let launch = |id: &str, provider: &str, manager: bool| {
            crate::services::launch::launch_instructions::launch(
                id,
                provider,
                project.path(),
                home.path(),
                manager,
            )
            .text
        };
        let row = |text: String| json!({"type":"user","message":{"content":text}}).to_string();
        for provider in ["claude", "codex", "copilot", "opencode"] {
            for manager in [false, true] {
                let text = launch("abc", provider, manager);
                assert_eq!(
                    text.contains("\n\n"),
                    manager,
                    "the doctrine has blank lines"
                );
                assert_eq!(
                    summary("abc", row(format!("{text}\n\nsay hi")).as_bytes()),
                    "say hi",
                    "{provider} manager={manager}"
                );
            }
        }
        // Pi writes no skills line: only its header-only launch is placeable.
        let pi = launch("abc", "pi", false);
        assert_eq!(
            summary("abc", row(format!("{pi}\n\nsay hi")).as_bytes()),
            "say hi"
        );
        let other = row(format!("{}\n\nsay hi", launch("other", "claude", false)));
        assert!(summary("abc", other.as_bytes()).starts_with("You are running inside"));
    }

    #[test]
    fn legacy_clip_vectors_count_scalars_for_both_user_text_and_summary() {
        for (text, expected) in [
            (
                format!("{}é", "a".repeat(99)),
                format!("{}é", "a".repeat(99)),
            ),
            (
                format!("a{}", "😀".repeat(150)),
                format!("a{}", "😀".repeat(99)),
            ),
            ("😀".repeat(150), "😀".repeat(100)),
        ] {
            for entry in [
                json!({"type":"summary","summary":text}),
                json!({"type":"user","message":{"content":text}}),
            ] {
                let actual = summary("s", entry.to_string().as_bytes());
                assert_eq!(actual, expected);
                assert_eq!(actual.chars().count(), 100);
            }
        }
    }
    #[test]
    fn equal_wire_timestamps_keep_filename_order_and_head_reads_are_bounded() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".claude/projects/-repo");
        std::fs::create_dir_all(&dir).unwrap();
        for (name, nanos, body) in [
            (
                "a",
                1000,
                json!({"type":"user","message":{"content":"first\nline"}}).to_string(),
            ),
            (
                "z",
                9000,
                format!(
                    "{}\n{}",
                    " ".repeat(8192),
                    json!({"type":"summary","summary":"past peek budget"})
                ),
            ),
        ] {
            let path = dir.join(format!("{name}.jsonl"));
            std::fs::write(&path, body).unwrap();
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(
                    std::fs::FileTimes::new()
                        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::new(100, nanos)),
                )
                .unwrap();
        }
        std::fs::create_dir(dir.join("directory.jsonl")).unwrap();
        std::fs::write(dir.join("agent-hidden.jsonl"), "{}").unwrap();
        std::fs::write(dir.join("ignored.txt"), "{}").unwrap();
        let rows = claude_rows(claude_files(home.path(), "/repo"));
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            json!({"sessionId":"a","provider":"claude","timestamp":"1970-01-01T00:01:40.000Z","summary":"first line"})
        );
        assert_eq!(rows[1]["sessionId"], "z");
        assert_eq!(rows[1]["summary"], "z");
        assert_eq!(rows[1]["timestamp"], rows[0]["timestamp"]);
    }
    #[test]
    fn real_picker_reads_only_selected_directory_and_newest_twenty() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".claude/projects/-repo");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..25 {
            let path = dir.join(format!("session-{i:02}.jsonl"));
            std::fs::write(
                &path,
                format!("{{\"type\":\"user\",\"message\":{{\"content\":\"task {i}\"}}}}\n"),
            )
            .unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(i + 100)),
            )
            .unwrap();
        }
        std::fs::write(dir.join("agent-subagent.jsonl"), "{}").unwrap();
        std::fs::write(
            home.path().join(".claude/history.jsonl"),
            "{\"type\":\"summary\",\"summary\":\"outside\"}",
        )
        .unwrap();
        let rows = claude_rows(claude_files(home.path(), "/repo"));
        assert_eq!(rows.len(), 20);
        assert_eq!(rows[0]["sessionId"], "session-24");
        assert_eq!(rows[19]["summary"], "task 5");
        assert!(claude_files(home.path(), "..").is_empty());
        assert!(claude_files(home.path(), "").is_empty());
    }
    #[test]
    fn a_folder_lists_the_sessions_of_every_provider_by_age() {
        let file = |id: &str, at: &str| json!({"sessionId": id, "provider": "claude", "timestamp": at, "summary": id});
        let past = |id: &str, provider: &str, at: &str| {
            json!({"session_id": id, "provider": provider, "updated_at": at,
                "title": "", "first_prompt": "fix\nit"})
        };
        let rows = with_history(
            vec![
                file("both", "2026-12-03T00:00:00.000Z"),
                file("old", "2026-12-01T00:00:00.000Z"),
            ],
            &json!({"sessions": [
                past("both", "claude", "2026-12-09T00:00:00Z"),
                past("wrapped", "acp", "2026-12-02T01:00:00.5+01:00"),
                past("cloud", "copilot", "2026-12-04T00:00:00Z"),
            ]}),
        );
        let ids: Vec<_> = rows
            .iter()
            .map(|r| r["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["cloud", "both", "wrapped", "old"]);
        // A file's own words are for a conversation Workspacer does not know.
        assert_eq!(rows[1]["summary"], "fix it");
        assert_eq!(rows[3]["summary"], "old");
        assert_eq!(
            rows[2],
            json!({"sessionId": "wrapped", "provider": "acp",
                "timestamp": "2026-12-02T00:00:00.500Z", "summary": "fix it"})
        );
        assert_eq!(with_history(Vec::new(), &Value::Null), Vec::<Value>::new());
    }
}
