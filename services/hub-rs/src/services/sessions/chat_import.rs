//! How far the engine is with saving the chats of earlier sessions, which it
//! reads from their transcripts by itself (`sessions.chatImport`), and having
//! it look through History again now (`sessions.importChats`). Both answer
//! `{running, saved, gone, gone_titles, waiting, failed: [{session_id, title,
//! why}], problem, summary}`.
use anyhow::{Result, ensure};
use claudemon::daemon::embedded::{Command, EmbeddedClient};
use serde_json::{Value, json};
use workspacer_kernel::methods;

fn sessions(n: u64) -> String {
    match n {
        1 => "1 session".into(),
        n => format!("{n} sessions"),
    }
}

/// `status` in words; empty when there is nothing to tell.
fn summary(status: &Value) -> String {
    let count = |key: &str| status[key].as_u64().unwrap_or(0);
    let (saved, waiting, gone) = (count("saved"), count("waiting"), count("gone"));
    let failed = status["failed"].as_array().map_or(0, Vec::len) as u64;
    let mut said = Vec::new();
    if waiting > 0 && status["running"] == true {
        said.push(format!(
            "Saving the chats of earlier sessions: {saved} done, {waiting} to go."
        ));
    } else if waiting > 0 {
        said.push(format!(
            "The chats of {} are still to be saved.",
            sessions(waiting)
        ));
    } else if saved > 0 {
        said.push(format!("The chats of {} are saved.", sessions(saved)));
    }
    if gone > 0 {
        let titles = status["gone_titles"].as_array().into_iter().flatten();
        let titles: Vec<_> = titles.filter_map(Value::as_str).collect();
        let more = gone.saturating_sub(titles.len() as u64);
        let named = match (titles.join(", "), more) {
            (titles, _) if titles.is_empty() => String::new(),
            (titles, 0) => format!(": {titles}"),
            (titles, more) => format!(": {titles} and {more} more"),
        };
        said.push(format!(
            "{} had no transcript left to read{named}.",
            sessions(gone)
        ));
    }
    if failed > 0 {
        said.push(format!("{} could not be read.", sessions(failed)));
    }
    said.join(" ")
}

async fn ask(engine: &EmbeddedClient, method: &str) -> Result<Value> {
    let asked = engine.request(Command::Request {
        method: method.into(),
        path: "/chats/import".into(),
        payload: None,
    });
    let mut status = asked.await?;
    status["summary"] = json!(summary(&status));
    Ok(status)
}

pub(crate) fn install(registrar: &mut crate::Registrar, engine: EmbeddedClient) {
    for (method, verb) in [
        (methods::SESSIONS_CHAT_IMPORT, "GET"),
        (methods::SESSIONS_IMPORT_CHATS, "POST"),
    ] {
        let engine = engine.clone();
        registrar.handler(method, move |caller, _: Value| {
            let engine = engine.clone();
            async move {
                ensure!(
                    !caller.federated,
                    "the chats of earlier sessions are saved on their own machine only"
                );
                ask(&engine, verb).await
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_of_the_import_is_told_in_words() {
        let told = |running: bool, saved: u64, waiting: u64, gone: u64, failed: usize| {
            summary(
                &json!({"running": running, "saved": saved, "waiting": waiting,
                "gone": gone, "failed": vec![json!({}); failed]}),
            )
        };
        assert_eq!(told(true, 0, 0, 0, 0), "");
        assert_eq!(
            told(true, 120, 80, 0, 0),
            "Saving the chats of earlier sessions: 120 done, 80 to go."
        );
        assert_eq!(
            told(false, 1, 2, 0, 0),
            "The chats of 2 sessions are still to be saved."
        );
        assert_eq!(
            told(false, 200, 0, 1, 3),
            "The chats of 200 sessions are saved. 1 session had no transcript left to read. 3 sessions could not be read."
        );
        let named =
            |gone: u64| summary(&json!({"gone": gone, "gone_titles": ["Fix it", "Tidy up"]}));
        assert_eq!(
            named(2),
            "2 sessions had no transcript left to read: Fix it, Tidy up."
        );
        assert_eq!(
            named(9),
            "9 sessions had no transcript left to read: Fix it, Tidy up and 7 more."
        );
    }
}
