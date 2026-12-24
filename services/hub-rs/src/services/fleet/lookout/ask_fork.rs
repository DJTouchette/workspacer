//! `lookout.askFork`: the Lookout asks a thread a question while the thread
//! works. The engine forks the thread's conversation as it stands, asks the
//! read-only fork, and throws it away (`POST /sessions/:id/ask-fork`,
//! claudemon's `claude_stream::ask`): the thread is neither messaged nor
//! interrupted, and no Session appears.
//!
//! A fork knows what the thread knew when it was asked, its reasoning
//! included, and nothing after; it re-reads the thread's whole context from
//! the prompt cache, so it costs more than a narrow read (one message), and
//! far less than the Lookout reading through a long conversation. It is for running Claude stream Sessions; others are refused, naming what to
//! read instead.
use super::Lookout;
use crate::{
    Caller,
    services::sessions::{
        roster,
        row::SessionRow,
        session_seen::{Phase, phase, valid_id},
    },
};
use anyhow::{Result, anyhow, bail};
use claudemon::daemon::embedded::{Command, EmbeddedClient};
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

const METHOD: &str = "lookout.askFork";

/// The longest question, in bytes (the engine's own bound).
pub const MAX_QUESTION_BYTES: usize = 16 * 1024;

/// Forks answering at once, across all threads.
pub const MAX_ASKS: usize = 2;

const READ_INSTEAD: &str = "read it with get_conversation instead";

/// `lookout.askFork` parameters: the thread and the question for its fork.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct AskFork {
    pub session_id: Option<String>,
    pub question: Option<String>,
    pub caller_session_id: Option<String>,
}

/// Where a fork is asked (tests); else the engine.
pub(crate) trait Forker: Send + Sync {
    /// The engine's answer: `{answer, model?, firstRequest, usage, …}`.
    fn ask<'a>(&'a self, session: &'a str, question: &'a str) -> BoxFuture<'a, Result<Value>>;
}

struct EngineForker(EmbeddedClient);

impl Forker for EngineForker {
    fn ask<'a>(&'a self, session: &'a str, question: &'a str) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            // `session` passed `valid_id`: no path of its own.
            let mut reply = self
                .0
                .request(Command::Request {
                    method: "POST".into(),
                    path: format!("/sessions/{session}/ask-fork"),
                    payload: Some(json!({"question": question})),
                })
                .await?;
            Ok(reply["result"].take())
        })
    }
}

/// Clears an ask in progress when the call ends, however it ends.
struct Asking<'a>(&'a Lookout, String);

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        self.0.forking.lock().unwrap().remove(&self.1);
    }
}

impl Lookout {
    /// Let the Lookout ask forks through `engine`.
    pub(crate) fn attach_engine(&self, engine: EmbeddedClient) {
        let _ = self.forker.set(Arc::new(EngineForker(engine)));
    }

    /// Ask forks through `forker` instead of the engine (tests).
    #[cfg(test)]
    pub(crate) fn set_forker(&self, forker: Arc<dyn Forker>) {
        let _ = self.forker.set(forker);
    }

    /// `lookout.askFork`: ask a read-only fork of a running thread
    /// `question`. Returns `{sessionId, working, answer, note, model?,
    /// firstRequest, usage, requests, costUsd?, toolsUsed, toolsRefused,
    /// durationMs}`.
    pub async fn ask_fork(&self, caller: &Caller, params: AskFork) -> Result<Value> {
        let record = self.require_lookout(caller, params.caller_session_id.as_deref(), METHOD)?;
        let id = params
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow!("{METHOD} requires {{ sessionId, question }}"))?;
        const PEER: &str =
            "a Peer's sessions are asked on their own hub; ask its assistant with ask_peer_lookout";
        if id.starts_with("hub:") || id.contains(['/', '\\']) {
            bail!("{METHOD}: {PEER}");
        }
        if !valid_id(id) {
            bail!("{METHOD}: invalid session id");
        }
        let question = params.question.as_deref().map(str::trim).unwrap_or("");
        if question.is_empty() {
            bail!("{METHOD} requires {{ question }}");
        }
        if question.len() > MAX_QUESTION_BYTES {
            bail!("{METHOD}: question must be at most {MAX_QUESTION_BYTES} bytes");
        }
        if id == record.session_id || self.was_lookout(id) {
            bail!("{METHOD}: {id} is an assistant's own session, not one of the user's threads");
        }
        let Some((row, resident)) = self.session_row(id) else {
            bail!("{METHOD}: no session {id} on this hub");
        };
        let session = SessionRow::new(&row);
        if row["lookout"] == true {
            bail!("{METHOD}: {id} is an assistant's own session, not one of the user's threads");
        }
        if session.is_remote() {
            bail!("{METHOD}: {PEER}");
        }
        if !resident || roster::ended(&row) {
            bail!("{METHOD}: {id} is not running; {READ_INSTEAD}");
        }
        // Another Provider (or a terminal) has no fork the engine can hold
        // read-only.
        if session.provider_wire().is_some_and(|p| p != "claude") || !session.is_stream() {
            bail!("{METHOD}: only a Claude session in chat mode can be asked; {READ_INSTEAD}");
        }
        let forker = self
            .forker
            .get()
            .cloned()
            .ok_or_else(|| anyhow!("{METHOD}: this hub runs no sessions of its own"))?;
        {
            let mut forking = self.forking.lock().unwrap();
            if forking.contains(id) {
                bail!("{METHOD}: {id} is already being asked; wait for that answer");
            }
            if forking.len() >= MAX_ASKS {
                bail!("{METHOD}: {MAX_ASKS} sessions are being asked already; wait for an answer");
            }
            forking.insert(id.to_owned());
        }
        let _asking = Asking(self, id.to_owned());
        let working = phase(&row) == Some(Phase::Working);
        let mut reply = forker.ask(id, question).await.map_err(|error| {
            anyhow!("{METHOD}: {id} could not be asked ({error:#}); {READ_INSTEAD}")
        })?;
        if !reply["answer"].is_string() {
            bail!("{METHOD}: {id} gave no answer; {READ_INSTEAD}");
        }
        reply["sessionId"] = json!(id);
        reply["working"] = json!(working);
        reply["note"] = json!(if working {
            "From a copy made when you asked, while the session was working: it knows nothing the session did since, nor how a step then running ended. The session was not told."
        } else {
            "From a copy made when you asked. The session was not told."
        });
        Ok(reply)
    }
}
