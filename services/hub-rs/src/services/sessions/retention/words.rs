//! What the engine does about old chats and backups, in the sentences that
//! every client shows as they are.
use crate::services::workspace::memory_db::backup::{BackedUp, Restored};
use serde_json::{Value, json};

pub(super) fn chats(n: u64) -> String {
    match n {
        1 => "1 chat".into(),
        n => format!("{n} chats"),
    }
}

fn bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let (mut size, mut unit) = (n as f64 / 1000.0, 0);
    while size >= 999.5 && unit + 1 < UNITS.len() {
        (size, unit) = (size / 1000.0, unit + 1);
    }
    match size < 9.95 && unit > 0 {
        true => format!("{size:.1} {}", UNITS[unit]),
        false => format!("{} {}", size.ceil(), UNITS[unit]),
    }
}

fn day(at: &Value) -> String {
    at.as_i64()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%-d %b %Y")
                .to_string()
        })
        .unwrap_or_default()
}

/// `n` chats that go and `m` others that lose their tool output.
pub(super) fn both(deleted: u64, trimmed: u64) -> String {
    match (deleted, trimmed) {
        (n, 0) => chats(n),
        (0, m) => format!("the tool output in {}", chats(m)),
        (n, m) => format!("{} and the tool output in {m} more", chats(n)),
    }
}

/// `status` in sentences. `broken` is why the settings cannot be followed.
/// What waits for the user (`held`, `unconfirmed`) the app words itself, beside
/// its button.
pub(super) fn summary(status: &Value, broken: Option<&str>, now: i64) -> Value {
    let count = |row: &Value, key: &str| row[key].as_u64().unwrap_or(0);
    let text = |row: &Value, key: &str| row[key].as_str().unwrap_or("").to_owned();
    let mut said = Vec::new();
    let mut say = |tone: &str, text: String| said.push(json!({"text": text, "tone": tone}));

    let problem = text(status, "problem");
    if let Some(broken) = broken {
        say(
            "error",
            format!("Nothing is removed until the settings are corrected: {broken}."),
        );
    } else if !problem.is_empty() {
        say("error", problem.clone());
    }
    let work = &status["work"];
    if !work.is_null() {
        let doing = match work["what"].as_str() {
            Some("backup") => "Backing up chats",
            Some("import") => "Importing a backup",
            Some("expiry") => "Deleting old chats",
            _ => "Removing old tool output",
        };
        let text = match (count(work, "done"), count(work, "of")) {
            (_, 0) => format!("{doing}."),
            (done, of) => format!("{doing}: {done} of {of} done."),
        };
        say("loading", text);
    }
    let saved = count(status, "saved");
    if saved > 0 {
        say(
            "info",
            match saved {
                1 => "1 chat is saved on this computer.".into(),
                saved => format!("{} are saved on this computer.", chats(saved)),
            },
        );
    }
    let days = count(&status["policy"], "tool_output_days");
    if days > 0 && status["trims_from"].as_i64().is_some_and(|from| from > now) {
        say(
            "info",
            format!(
                "From {} on, tool output older than {days} days is removed from chats. What was said stays.",
                day(&status["trims_from"])
            ),
        );
    }
    let last = &status["last"];
    let (deleted, trimmed) = (count(last, "chats"), count(last, "tool_outputs"));
    if deleted + trimmed > 0 {
        let mut text = format!(
            "Last removed on {}: {}.",
            day(&last["at"]),
            both(deleted, trimmed)
        );
        if count(last, "freed_bytes") > 0 {
            let freed = bytes(count(last, "freed_bytes"));
            text.push_str(&format!(" That freed {freed}."));
        }
        say("info", text);
    }
    let backup = &status["last_backup"];
    let failed = text(backup, "problem");
    if !failed.is_empty() {
        if !problem.contains(&failed) {
            say("error", format!("The last backup failed: {failed}"));
        }
    } else if !backup.is_null() {
        let mut text = format!(
            "Last backup on {}: {} ({}) in {}",
            day(&backup["at"]),
            chats(count(backup, "chats")),
            bytes(count(backup, "bytes")),
            text(backup, "path")
        );
        let failed = count(backup, "failed");
        if failed > 0 {
            text.push_str(&format!(", {failed} could not be read"));
        }
        text.push('.');
        say(if failed == 0 { "success" } else { "warning" }, text);
    }
    let import = &status["last_import"];
    let stopped = text(import, "problem");
    let found = count(import, "added") + count(import, "there");
    if !stopped.is_empty() && found == 0 {
        say("error", format!("The last import failed: {stopped}"));
    } else if !import.is_null() {
        let mut text = format!(
            "Last import on {}: {} added",
            day(&import["at"]),
            chats(count(import, "added"))
        );
        if count(import, "there") > 0 {
            text.push_str(&format!(", {} already here", count(import, "there")));
        }
        let failed = count(import, "failed");
        if failed > 0 {
            text.push_str(&format!(", {failed} could not be read"));
        }
        text.push('.');
        if !stopped.is_empty() {
            text.push_str(&format!(" What went wrong: {stopped}."));
        }
        let whole = failed == 0 && stopped.is_empty();
        say(if whole { "success" } else { "warning" }, text);
    }
    said.into()
}

fn notes(n: u64) -> String {
    match n {
        1 => "1 note".into(),
        n => format!("{n} notes"),
    }
}

/// `None`: there was nothing to write.
pub(super) fn notes_backed_up(made: Option<&BackedUp>, now: i64) -> Value {
    match made {
        None => Value::Null,
        Some(BackedUp { path, notes: n }) => json!({
            "text": format!(
                "Saved notes backed up on {}: {} in {}.",
                day(&now.into()),
                notes(*n),
                path.display()
            ),
            "tone": "success",
        }),
    }
}

pub(super) fn notes_imported(restored: &Restored, now: i64) -> Value {
    let mut text = format!(
        "Saved notes imported on {}: {} added",
        day(&now.into()),
        notes(restored.added)
    );
    if restored.there > 0 {
        text.push_str(&format!(
            ", {} already here or changed since",
            restored.there
        ));
    }
    if restored.left_out > 0 {
        text.push_str(&format!(
            ", {} left out because there are too many",
            restored.left_out
        ));
    }
    text.push('.');
    let tone = if restored.left_out > 0 {
        "warning"
    } else {
        "success"
    };
    json!({"text": text, "tone": tone})
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 24 * 60 * 60 * 1000;
    /// 10 Jan 2026, at noon.
    const NOW: i64 = 1_768_046_400_000;

    fn told(status: Value) -> Vec<(String, String)> {
        let said = summary(&status, None, NOW);
        let said = said.as_array().unwrap().iter();
        said.map(|line| {
            let of = |key: &str| line[key].as_str().unwrap().to_owned();
            (of("tone"), of("text"))
        })
        .collect()
    }

    fn one(status: Value) -> (String, String) {
        let mut told = told(status);
        assert_eq!(told.len(), 1, "{told:?}");
        told.remove(0)
    }

    #[test]
    fn what_goes_on_and_what_waits_is_told_in_words() {
        assert!(told(json!({})).is_empty());
        let (tone, text) = one(json!({"work": {"what": "backup", "done": 12, "of": 300}}));
        assert_eq!(
            (tone.as_str(), text.as_str()),
            ("loading", "Backing up chats: 12 of 300 done.")
        );
        let (_, text) = one(json!({"work": {"what": "tool_output", "done": 0, "of": 0}}));
        assert_eq!(text, "Removing old tool output.");
        let waits = json!({"held": {"chats": 40, "tool_outputs": 1}, "unconfirmed": true});
        assert!(told(waits).is_empty());
        // Only until it begins.
        let trims = |from: i64, days: Value| {
            told(json!({"trims_from": from, "policy": {"tool_output_days": days}}))
        };
        assert_eq!(
            trims(NOW + 7 * DAY, json!(90))[0].1,
            "From 17 Jan 2026 on, tool output older than 90 days is removed from chats. What was said stays."
        );
        assert!(trims(NOW - DAY, json!(90)).is_empty());
        assert!(trims(NOW + DAY, json!(null)).is_empty());
    }

    #[test]
    fn what_was_done_and_what_failed_is_told_in_words() {
        let (_, text) = one(
            json!({"last": {"at": NOW, "chats": 1, "tool_outputs": 0, "freed_bytes": 1_250_000}}),
        );
        assert_eq!(
            text,
            "Last removed on 10 Jan 2026: 1 chat. That freed 1.2 MB."
        );
        let (tone, text) = one(
            json!({"last_backup": {"at": NOW, "path": "/b/chats.db", "chats": 2, "bytes": 400, "problem": null}}),
        );
        assert_eq!(tone, "success");
        assert_eq!(
            text,
            "Last backup on 10 Jan 2026: 2 chats (1 KB) in /b/chats.db."
        );
        let (tone, text) = one(
            json!({"last_backup": {"at": NOW, "path": "/b/chats.db", "chats": 2, "bytes": 400, "failed": 1}}),
        );
        assert_eq!(tone, "warning");
        assert!(
            text.ends_with("in /b/chats.db, 1 could not be read."),
            "{text}"
        );
        let (tone, text) =
            one(json!({"last_import": {"at": NOW, "added": 3, "there": 7, "failed": 1}}));
        assert_eq!(tone, "warning");
        assert_eq!(
            text,
            "Last import on 10 Jan 2026: 3 chats added, 7 already here, 1 could not be read."
        );
        let (tone, text) =
            one(json!({"last_import": {"at": NOW, "added": 3, "failed": 1, "problem": "no name"}}));
        assert_eq!(tone, "warning");
        assert!(text.ends_with("1 could not be read. What went wrong: no name."));
        let failed = json!({"last_import": {"at": NOW, "problem": "it is damaged"}});
        assert_eq!(one(failed).1, "The last import failed: it is damaged");
        // Said once, though the engine gives it twice.
        let failed = json!({"problem": "No chat was deleted: the disk is full.",
            "last_backup": {"problem": "the disk is full."}});
        assert_eq!(one(failed).0, "error");
        let broken = summary(&json!({"problem": "the settings"}), Some("chats is 5"), NOW);
        assert_eq!(broken.as_array().unwrap().len(), 1);
        assert_eq!(
            broken[0]["text"],
            "Nothing is removed until the settings are corrected: chats is 5."
        );
    }
}
