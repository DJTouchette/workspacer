//! claudemon REST + SSE client — the TUI's source of truth.
//!
//! A `--direct` TUI has no hub, so the hub-bus capabilities (`sessions.snapshots`,
//! etc.) are not there. claudemon, however, exposes the whole surface over plain HTTP on
//! loopback — list, transcript, approve/answer/message/signal, spawn, and a
//! `/events` SSE stream. Since it's all localhost we hand-roll the requests
//! over a TCP socket rather than pull in a full HTTP stack.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use workspacer_kernel::{methods, CodexAccess, HostName};

use crate::types::{Agent, SessionId, SessionMode};

/// A chunk of raw PTY output for a session, streamed from `/sessions/:id/stream`.
pub struct PtyChunk {
    pub session_id: String,
    pub bytes: Vec<u8>,
}

/// How a PTY stream ended.
pub enum StreamEnd {
    /// Stream closed (daemon restart, EOF) — caller should reconnect.
    Disconnected,
    /// The session has no PTY attached (404) — e.g. an external session claudemon
    /// only observes via hooks. There's nothing to stream; don't retry.
    NoPty,
}

/// A model a managed provider can launch/switch to, from
/// `GET /providers/:provider/models`. An empty list is valid (the picker falls
/// back to free-text entry).
#[derive(Debug, Clone, Deserialize)]
pub struct ProviderModel {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub default: bool,
}

/// A cross-provider handoff brief from `POST /sessions/:id/handoff`: the
/// markdown a successor agent reads, plus the file it was persisted to (absent
/// when `no_persist`).
#[derive(Debug, Clone)]
pub struct HandoffBrief {
    /// The brief markdown. The daemon already persists it to `path`, and the TUI
    /// hands the successor the file path rather than the text, so this is carried
    /// for completeness / callers that want it inline.
    #[allow(dead_code)]
    pub markdown: String,
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSwitchOutcome {
    pub queued: bool,
    pub disposition: String,
}

impl ModelSwitchOutcome {
    pub(crate) fn from_wire(value: &Value) -> Self {
        let queued = value
            .get("queued")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let disposition = value
            .get("disposition")
            .and_then(Value::as_str)
            .unwrap_or(if queued { "queued" } else { "accepted" })
            .to_string();
        Self {
            queued,
            disposition,
        }
    }
}

/// Connection-state / change notifications from the `/events` SSE stream.
#[derive(Debug)]
pub enum DaemonEvent {
    Connected,
    Disconnected,
    /// Some session changed — the app should re-pull the list.
    Changed,
}

/// The engine that runs the sessions: spoken to over its own HTTP API, or
/// through the hub in front of it when there is one. The hub may be on another
/// machine or another port, where the engine's own address leads nowhere (or
/// to a different engine), so with a hub nothing here uses `base`.
#[derive(Clone)]
pub struct Claudemon {
    /// Base URL, e.g. `http://127.0.0.1:7891`.
    base: String,
    hub: Option<crate::bus::BusClient>,
}

impl Claudemon {
    pub fn new(base: String) -> Self {
        Claudemon { base, hub: None }
    }

    /// Go through `hub` from here on, or straight to the engine.
    pub fn set_hub(&mut self, hub: Option<crate::bus::BusClient>) {
        self.hub = hub;
    }

    // ── reads ───────────────────────────────────────────────────────────────

    /// The sessions. The engine lists stopped history too; a hub lists what
    /// its sidebar has, and the rest only when `history` asks for it.
    pub async fn list(&self, history: bool) -> Result<Vec<Agent>> {
        if let Some(hub) = &self.hub {
            return hub_list(hub, history).await;
        }
        let v = self.get_json("/sessions").await?;
        // An answer that is not the list (one cut short, say) is a failed
        // read, not an empty fleet.
        Ok(serde_json::from_value(v)?)
    }

    /// What was said in any chat (`GET /search`); with `linked` on the hub's
    /// linked machines too.
    pub async fn search(&self, query: &str, limit: usize, linked: bool) -> Result<Value> {
        if let Some(hub) = &self.hub {
            let mut params = json!({ "query": query, "limit": limit });
            if linked {
                params["linked"] = json!(true);
            }
            return hub.call(methods::SESSIONS_SEARCH, params).await;
        }
        let query = encode(query);
        self.get_json(&format!("/search?q={query}&limit={limit}"))
            .await
    }

    /// The history's row of one session, on the hub's machine or on `hub`.
    /// Without a hub nothing has one.
    pub async fn past_session(&self, session_id: &str, hub: Option<&HostName>) -> Option<Agent> {
        let mut method = methods::SESSIONS_HISTORY.to_owned();
        if let Some(hub) = hub {
            method = format!("hub:{hub}/{method}");
        }
        let params = json!({ "query": session_id, "limit": 5 });
        let page = self.hub.as_ref()?.call(&method, params).await.ok()?;
        let mut rows = page["sessions"].as_array()?.iter();
        let mut row = rows.find(|row| row["sessionId"] == session_id)?.clone();
        if row["mode"] == "stopped" {
            row["status"] = json!("ended");
        }
        match hub {
            Some(hub) => crate::federation::agent_from_snapshot(hub.as_str(), &row),
            None => crate::federation::past_agent(&row),
        }
    }

    /// The newest `limit` items of a session's conversation, in the same shape
    /// as the conversation. The reply's `window_first_seq` exceeding its
    /// `first_seq` says older retained items exist; a daemon too old to know
    /// `limit` ignores it and answers whole, which reads as "nothing older".
    pub async fn conversation_window(&self, session_id: &str, limit: usize) -> Result<Value> {
        if let Some(hub) = &self.hub {
            return hub_conversation(hub, None, session_id, limit).await;
        }
        if let Some((session, agent)) = crate::app::subagent(session_id) {
            let path = format!("/sessions/{session}/subagents/{agent}/conversation?limit={limit}");
            return self.get_json(&path).await.map(as_window);
        }
        self.get_json(&format!(
            "/sessions/{session_id}/conversation?limit={limit}"
        ))
        .await
    }

    /// The files an agent changed in all of its chat, on the hub's machine or
    /// on the one `linked` to it. An older engine has no such answer.
    pub async fn changed_files(
        &self,
        session_id: &str,
        linked: Option<&HostName>,
    ) -> Result<crate::changes::Answer> {
        /// The most the engine gives: fewer, and the chat's own items would be
        /// among those it only counts.
        const LIMIT: usize = 1_000;
        let reply = match (&self.hub, linked) {
            (Some(hub), linked) => {
                let on = linked.map_or(String::new(), |linked| format!("hub:{linked}/"));
                let method = format!("{on}{}", methods::SESSIONS_CHANGED_FILES);
                let params = json!({ "sessionId": session_id, "limit": LIMIT });
                hub.call(&method, params).await?
            }
            (None, Some(_)) => bail!("a linked machine is asked through the hub"),
            (None, None) => {
                self.get_json(&format!(
                    "/sessions/{session_id}/changed-files?limit={LIMIT}"
                ))
                .await?
            }
        };
        crate::changes::Answer::of(&reply).context("not an answer")
    }

    /// The session's current mode (unknown/input/responding/approval/...), or
    /// None if it can't be read. Used to wait until a fresh agent is ready.
    pub async fn session_mode(&self, session_id: &str) -> Option<SessionMode> {
        #[derive(Deserialize)]
        struct Row {
            mode: SessionMode,
        }
        let read = match &self.hub {
            Some(hub) => {
                hub.call(
                    methods::SESSIONS_SNAPSHOT,
                    json!({ "sessionId": session_id }),
                )
                .await
            }
            None => self.get_json(&format!("/sessions/{session_id}")).await,
        };
        let v = read.ok()?;
        Row::deserialize(&v).ok().map(|row| row.mode)
    }

    // ── control ───────────────────────────────────────────────────────────

    pub async fn approve(
        &self,
        session_id: &str,
        decision: &str,
        reason: Option<String>,
        request: Option<String>,
    ) -> Result<()> {
        let mut body = json!({ "decision": decision });
        if let Some(r) = reason {
            body["reason"] = json!(r);
        }
        if let Some(id) = request {
            body["requestId"] = json!(id);
        }
        self.post_ok(&format!("/sessions/{session_id}/approve"), &body)
            .await
    }

    pub async fn answer_option(&self, session_id: &str, option: u64) -> Result<()> {
        self.post_ok(
            &format!("/sessions/{session_id}/answer"),
            &json!({ "option": option }),
        )
        .await
    }

    pub async fn answer_text(&self, session_id: &str, text: &str) -> Result<()> {
        self.post_ok(
            &format!("/sessions/{session_id}/answer"),
            &json!({ "text": text }),
        )
        .await
    }

    /// Answer a multi-question set in one shot: one raw answer per question
    /// (a 1-indexed digit string for a pick, free text otherwise, or joined
    /// labels for a multi-select). The daemon maps digits to labels on both
    /// transports and types them sequentially into the PTY picker.
    pub async fn answer_all(&self, session_id: &str, answers: &[String]) -> Result<()> {
        self.post_ok(
            &format!("/sessions/{session_id}/answer"),
            &json!({ "answers": answers }),
        )
        .await
    }

    pub async fn message(&self, session_id: &str, text: &str) -> Result<()> {
        self.post_ok(
            &format!("/sessions/{session_id}/message"),
            &json!({ "text": text }),
        )
        .await
    }

    pub async fn signal(&self, session_id: &str, signal: &str) -> Result<()> {
        if let Some(hub) = &self.hub {
            let params = json!({ "sessionId": session_id, "signal": signal });
            return hub.call(methods::SESSIONS_SIGNAL, params).await.map(drop);
        }
        self.post_ok(
            &format!("/sessions/{session_id}/signal"),
            &json!({ "signal": signal }),
        )
        .await
    }

    // ── provider parity (model / permission-mode / handoff / managed spawn) ──

    /// Live model/effort switch (`POST /sessions/:id/model`). Claudemon owns the
    /// Claude PTY compatibility command as well as managed provider controls.
    pub async fn set_model(
        &self,
        session_id: &str,
        provider: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<ModelSwitchOutcome> {
        let mut body = json!({});
        if let Some(m) = model {
            add_model_wire_fields(&mut body, provider, m);
        }
        if let Some(e) = effort {
            body["effort"] = json!(e);
        }
        let (code, resp) = self
            .post_status(&format!("/sessions/{session_id}/model"), &body)
            .await?;
        if !(200..300).contains(&code)
            && resp
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|error| {
                    error
                        .to_ascii_lowercase()
                        .contains("pty sessions switch via the /model slash command")
                })
        {
            return Err(anyhow!(
                "upgrade-required: claudemon does not support durable Claude PTY model switching"
            ));
        }
        let resp = ok_or_daemon_error(code, resp, "model switch failed")?;
        Ok(ModelSwitchOutcome::from_wire(&resp))
    }

    /// Live permission-mode switch (`POST /sessions/:id/permission-mode`). Returns
    /// the mode the daemon settled on. A capability cliff (managed yolo→ask when
    /// spawned in bypass, or a mode outside the shift+tab cycle) comes back as a
    /// 409 `{ ok:false, error }`, surfaced as an `Err`.
    pub async fn set_permission_mode(&self, session_id: &str, mode: &str) -> Result<String> {
        let (code, resp) = self
            .post_status(
                &format!("/sessions/{session_id}/permission-mode"),
                &json!({ "mode": mode }),
            )
            .await?;
        let resp = ok_or_daemon_error(code, resp, "permission-mode switch failed")?;
        Ok(resp
            .get("mode")
            .and_then(|m| m.as_str())
            .unwrap_or(mode)
            .to_string())
    }

    /// Build a cross-provider handoff brief (`POST /sessions/:id/handoff`),
    /// persisting it under `~/.workspacer/handoffs/`. Returns the markdown + path.
    pub async fn handoff(&self, session_id: &str) -> Result<HandoffBrief> {
        let (code, resp) = self
            .post_status(&format!("/sessions/{session_id}/handoff"), &json!({}))
            .await?;
        let resp = ok_or_daemon_error(code, resp, "handoff failed")?;
        Ok(HandoffBrief {
            markdown: resp
                .get("markdown")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string(),
            path: resp.get("path").and_then(|p| p.as_str()).map(String::from),
        })
    }

    /// Spawn a *managed* (adapter-driven) session — Codex / OpenCode / Pi
    /// (`POST /sessions/spawn-managed`). Returns the assigned session id.
    /// `access` is sent only where it names one of Codex's sandboxed levels.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_managed(
        &self,
        provider: &str,
        cwd: &str,
        model: Option<&str>,
        effort: Option<&str>,
        yolo: bool,
        access: Option<CodexAccess>,
        session_id: &str,
    ) -> Result<SessionId> {
        let mut body = json!({ "provider": provider, "cwd": cwd, "yolo": yolo });
        if let Some(level) = access.filter(|level| level.is_sandboxed()) {
            body["permission_mode"] = json!(level.as_str());
        }
        if let Some(m) = model {
            add_model_wire_fields(&mut body, provider, m);
        }
        if let Some(e) = effort {
            body["effort"] = json!(e);
        }
        if !session_id.is_empty() {
            body["session_id"] = json!(session_id);
        }
        let resp = self.post_json("/sessions/spawn-managed", &body).await?;
        spawned_id(resp, "spawn-managed")
    }

    /// Start a stopped managed session again, as what it was.
    pub async fn resume_managed(
        &self,
        provider: &str,
        cwd: &str,
        session_id: &str,
        model: Option<&str>,
    ) -> Result<SessionId> {
        let mut body = json!({
            "provider": provider, "cwd": cwd, "resume": session_id, "session_id": session_id,
        });
        if let Some(model) = model {
            add_model_wire_fields(&mut body, provider, model);
        }
        let resp = self.post_json("/sessions/spawn-managed", &body).await?;
        spawned_id(resp, "spawn-managed")
    }

    /// Spawn a Claude session on the **stream** transport — claudemon's headless
    /// stream-json adapter (`POST /sessions/spawn-managed` with
    /// `provider: "claude"`). Returns the assigned session id.
    ///
    /// The PTY counterpart is `spawn`, which hands over a full argv. Here the
    /// daemon builds the headless argv from these typed fields instead, so a
    /// profile is decomposed rather than concatenated: its config dir becomes
    /// `env`, and its remaining flags ride `extra_args` with the daemon-owned
    /// ones stripped (see `profiles::stream_extra_args`).
    ///
    /// `resume` reopens a prior conversation. Note claudemon keeps the CLI's
    /// *prior* id as the row id on a resume, so the caller must not also pin a
    /// fresh `session_id` — passing both is what makes hooks land on a ghost row.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_claude_stream(
        &self,
        cwd: &str,
        model: Option<&str>,
        yolo: bool,
        session_id: &str,
        resume: Option<&str>,
        extra_args: &[String],
        env: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<SessionId> {
        let mut body = json!({ "provider": "claude", "cwd": cwd, "yolo": yolo });
        if let Some(m) = model {
            let m = m.trim();
            if !m.is_empty() {
                add_model_wire_fields(&mut body, "claude", m);
            }
        }
        match resume {
            Some(prior) if !prior.is_empty() => body["resume"] = json!(prior),
            _ => {
                if !session_id.is_empty() {
                    body["session_id"] = json!(session_id);
                }
            }
        }
        if !extra_args.is_empty() {
            body["extra_args"] = json!(extra_args);
        }
        if !env.is_empty() {
            body["env"] = json!(env);
        }
        let resp = self.post_json("/sessions/spawn-managed", &body).await?;
        spawned_id(resp, "spawn-managed")
    }

    /// List the models a managed provider can launch with, live-queried from its
    /// CLI (`GET /providers/:provider/models`). An empty list is valid.
    pub async fn provider_models(&self, provider: &str, cwd: &str) -> Result<Vec<ProviderModel>> {
        if let Some(hub) = &self.hub {
            let mut params = json!({ "provider": provider });
            if !cwd.is_empty() {
                params["cwd"] = json!(cwd);
            }
            let rows = hub.call(methods::LAUNCH_MODELS, params).await?;
            return Ok(serde_json::from_value(rows)?);
        }
        let mut q = format!("/providers/{provider}/models");
        if !cwd.is_empty() {
            q.push_str(&format!("?cwd={}", encode(cwd)));
        }
        let v = self.get_json(&q).await?;
        let models = v
            .get("models")
            .cloned()
            .and_then(|m| serde_json::from_value(m).ok())
            .unwrap_or_default();
        Ok(models)
    }

    // ── terminal path (raw PTY) ─────────────────────────────────────────────

    /// Forward raw key bytes to the PTY. `bytes_b64` path sends them verbatim
    /// (no newline munging), which is what we want for a live terminal.
    pub async fn input_bytes(&self, session_id: &str, bytes: &[u8]) -> Result<()> {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        if let Some(hub) = &self.hub {
            let params = json!({ "sessionId": session_id, "bytesB64": b64 });
            return hub
                .call(methods::SESSIONS_TERMINAL_INPUT, params)
                .await
                .map(drop);
        }
        self.post_ok(
            &format!("/sessions/{session_id}/input"),
            &json!({ "bytes_b64": b64, "newline": false }),
        )
        .await
    }

    /// Tell claudemon to resize the PTY so Claude's TUI reflows to our pane.
    pub async fn resize(&self, session_id: &str, cols: u16, rows: u16) -> Result<()> {
        self.post_ok(
            &format!("/sessions/{session_id}/resize"),
            &json!({ "cols": cols, "rows": rows }),
        )
        .await
    }

    /// Stream the session's PTY bytes, sending each chunk to `sink`. The first
    /// frame is a snapshot replay of the current screen. Returns when the stream
    /// ends or errors (the caller reconnects).
    pub async fn read_pty_stream(
        &self,
        session_id: &str,
        sink: &mpsc::UnboundedSender<PtyChunk>,
    ) -> Result<StreamEnd> {
        const MAX_BUF: usize = 4 * 1024 * 1024;

        let (host, port) = split_host_port(&self.base);
        let mut stream = TcpStream::connect((host.as_str(), port)).await?;
        let req = format!(
            "GET /sessions/{session_id}/stream HTTP/1.1\r\nHost: {host}:{port}\r\n\
             Accept: text/event-stream\r\nConnection: keep-alive\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await?;
        stream.flush().await?;

        let mut buf: Vec<u8> = Vec::new();
        let mut headers_done = false;
        let mut tmp = [0u8; 16384];
        loop {
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Ok(StreamEnd::Disconnected);
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.len() > MAX_BUF {
                return Err(anyhow!("stream buffer overflow"));
            }

            if !headers_done {
                match find(&buf, b"\r\n\r\n") {
                    Some(i) => {
                        // 404 → this session has no PTY (external/observed-only).
                        let headers = String::from_utf8_lossy(&buf[..i]);
                        let code = headers
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .and_then(|c| c.parse::<u16>().ok())
                            .unwrap_or(0);
                        if code == 404 {
                            return Ok(StreamEnd::NoPty);
                        }
                        if !(200..300).contains(&code) {
                            return Ok(StreamEnd::Disconnected);
                        }
                        buf.drain(..i + 4);
                        headers_done = true;
                    }
                    None => continue,
                }
            }

            for frame in drain_sse_frames(&mut buf) {
                let text = String::from_utf8_lossy(&frame);
                for line in text.lines() {
                    if let Some(data) = line.strip_prefix("data:") {
                        if let Ok(bytes) =
                            base64::engine::general_purpose::STANDARD.decode(data.trim())
                        {
                            let _ = sink.send(PtyChunk {
                                session_id: session_id.to_string(),
                                bytes,
                            });
                        }
                    }
                }
            }
        }
    }

    /// Start plain `shell` in `cwd`. Behind a hub it is the default shell of
    /// the hub's machine: `shell` is this one's.
    pub async fn open_shell(&self, shell: String, cwd: String) -> Result<SessionId> {
        if let Some(hub) = &self.hub {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Opened {
                session_id: SessionId,
            }
            let opened = hub
                .call(methods::TERMINALS_CREATE, json!({ "cwd": cwd }))
                .await?;
            return Ok(serde_json::from_value::<Opened>(opened)?.session_id);
        }
        self.spawn(vec![shell], cwd, serde_json::Map::new(), "", None)
            .await
    }

    /// Spawn a Claude session in a fresh PTY. Returns the assigned session id.
    pub async fn spawn(
        &self,
        argv: Vec<String>,
        cwd: String,
        env: Map<String, Value>,
        session_id: &str,
        model: Option<&str>,
    ) -> Result<SessionId> {
        let mut body = json!({
            "argv": argv,
            "cwd": cwd,
            "cols": 120,
            "rows": 32,
            "env": Value::Object(env),
        });
        // Pin the id so it matches `--session-id` in argv (empty for shells).
        if !session_id.is_empty() {
            body["session_id"] = json!(session_id);
        }
        if let Some(model) = model {
            add_model_wire_fields(&mut body, "claude", model);
        }
        let resp = self.post_json("/sessions/spawn", &body).await?;
        spawned_id(resp, "spawn")
    }

    // ── HTTP plumbing ───────────────────────────────────────────────────────

    async fn get_json(&self, path: &str) -> Result<Value> {
        let (host, port) = split_host_port(&self.base);
        let mut stream = TcpStream::connect((host.as_str(), port)).await?;
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: application/json\r\n\
             Connection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await?;
        stream.flush().await?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await?;
        parse_http_json(&raw)
    }

    async fn post_json(&self, path: &str, body: &Value) -> Result<Value> {
        let (host, port) = split_host_port(&self.base);
        let mut stream = TcpStream::connect((host.as_str(), port)).await?;
        let data = serde_json::to_vec(body)?;
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            data.len()
        );
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(&data).await?;
        stream.flush().await?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await?;
        parse_http_json(&raw)
    }

    /// POST that only cares whether it succeeded.
    async fn post_ok(&self, path: &str, body: &Value) -> Result<()> {
        self.post_json(path, body).await.map(|_| ())
    }

    /// POST returning `(status_code, json_body)` *without* treating a non-2xx as
    /// an error — so callers can read a structured `{ ok:false, error }` body
    /// (the 409 capability cliffs for model / permission-mode) and surface the
    /// daemon's own message instead of a raw "claudemon 409: {...}" string.
    async fn post_status(&self, path: &str, body: &Value) -> Result<(u16, Value)> {
        let (host, port) = split_host_port(&self.base);
        let mut stream = TcpStream::connect((host.as_str(), port)).await?;
        let data = serde_json::to_vec(body)?;
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            data.len()
        );
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(&data).await?;
        stream.flush().await?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await?;
        parse_http_status(&raw)
    }
}

/// Add the additive Phase 4 model pair while retaining the old executable
/// spelling. Only Claude owns the `[1m]` compatibility suffix; provider-native
/// identifiers such as `vendor/model-1m` remain opaque everywhere else.
pub(crate) fn add_model_wire_fields(body: &mut Value, provider: &str, model: &str) {
    let legacy = model.trim();
    if legacy.is_empty() {
        return;
    }
    if provider.eq_ignore_ascii_case("claude") {
        let lower = legacy.to_ascii_lowercase();
        let (identity, one_million) = if lower.ends_with("[1m]") {
            (legacy[..legacy.len() - 4].trim_end(), true)
        } else if lower.ends_with("-1m") {
            (legacy[..legacy.len() - 3].trim_end(), true)
        } else {
            (legacy, false)
        };
        if identity.is_empty() {
            return;
        }
        let inherent_one_million = {
            let identity = identity.to_ascii_lowercase();
            identity.contains("fable") || identity.contains("mythos")
        };
        let compatibility = if one_million && !inherent_one_million {
            format!("{identity}[1m]")
        } else {
            identity.to_string()
        };
        body["model"] = json!(compatibility);
        body["model_identity"] = json!(identity);
        if one_million {
            body["context_window"] = json!(1_000_000_u64);
        }
    } else {
        body["model"] = json!(legacy);
        body["model_identity"] = json!(legacy);
    }
}

/// A hub's sessions, newest `sessions.recent` rows behind them if asked. A
/// linked machine's rows are the federated store's (see `crate::federation`).
async fn hub_list(hub: &crate::bus::BusClient, history: bool) -> Result<Vec<Agent>> {
    let rows = hub.call(methods::SESSIONS_SNAPSHOTS, json!({})).await?;
    let rows = rows
        .as_array()
        .ok_or_else(|| anyhow!("the hub's answer is not a session list"))?;
    let mut list: Vec<Agent> = rows
        .iter()
        .filter_map(crate::federation::local_agent)
        .collect();
    if history {
        let recent = hub.call(methods::SESSIONS_RECENT, json!({})).await?;
        for row in recent.as_array().into_iter().flatten() {
            let past = crate::federation::past_agent(row)
                .filter(|past| !list.iter().any(|a| a.session_id == past.session_id));
            list.extend(past);
        }
    }
    Ok(list)
}

/// The new session's id from a claudemon spawn reply (`{"session_id": …}`).
fn spawned_id(resp: Value, route: &str) -> Result<SessionId> {
    #[derive(Deserialize)]
    struct Spawned {
        session_id: SessionId,
    }
    serde_json::from_value::<Spawned>(resp)
        .map(|spawned| spawned.session_id)
        .map_err(|_| anyhow!("{route} response missing session_id"))
}

/// Fold a `(status, body)` from [`Claudemon::post_status`] into a `Result`: on a
/// 2xx return the body; otherwise pull `body.error` (the daemon's message) or
/// fall back to `fallback`.
fn ok_or_daemon_error(code: u16, body: Value, fallback: &str) -> Result<Value> {
    if (200..300).contains(&code) {
        Ok(body)
    } else {
        let msg = body
            .get("error")
            .and_then(|e| e.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| fallback.to_string());
        Err(anyhow!("{msg}"))
    }
}

/// Subscribe to claudemon's `/events` SSE stream, emitting a `Changed` on every
/// `session.update` frame and surfacing connect/disconnect transitions. Owns
/// its own reconnect loop with backoff.
pub fn spawn_events(base: String) -> mpsc::UnboundedReceiver<DaemonEvent> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut backoff = std::time::Duration::from_millis(500);
        loop {
            let was_connected = match sse_connect(&base, &tx).await {
                Ok(connected) => {
                    // Clean EOF — retry quickly.
                    backoff = std::time::Duration::from_millis(500);
                    connected
                }
                Err(_) => false,
            };
            // Only pulse Disconnected if we actually told the UI we were Connected.
            if was_connected {
                let _ = tx.send(DaemonEvent::Disconnected);
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(std::time::Duration::from_secs(8));
        }
    });
    rx
}

/// One authoritative statusLine tick for a session (model / context% / cost /
/// rate limits), streamed from `/statusline/stream`.
#[derive(Debug)]
pub struct StatusLineMsg {
    pub session_id: SessionId,
    pub status_line: crate::types::StatusLine,
}

/// The `/statusline/stream` frame shape (claudemon's `StatusLineUpdate`).
#[derive(Deserialize)]
struct StatusLineFrame {
    session_id: SessionId,
    status_line: crate::types::StatusLine,
}

/// Subscribe to `/statusline/stream`, emitting a [`StatusLineMsg`] per tick.
/// Owns its own reconnect loop with backoff, like [`spawn_events`].
pub fn spawn_status_lines(base: String) -> mpsc::UnboundedReceiver<StatusLineMsg> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut backoff = std::time::Duration::from_millis(500);
        loop {
            if status_line_connect(&base, &tx).await.is_ok() {
                // Clean EOF / healthy stream drop — retry quickly and reset the
                // backoff, just like spawn_events. Without this the delay
                // ratchets 500ms → 1s → … → 8s and stays pegged at the cap.
                backoff = std::time::Duration::from_millis(500);
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(std::time::Duration::from_secs(8));
        }
    });
    rx
}

/// Hold one SSE connection to `path`, handing each `data:` payload to
/// `on_data`. Returns `Ok(())` on a clean EOF; errors on a non-2xx status or a
/// transport failure, so the caller's reconnect loop can back off.
///
/// [`Claudemon::conversation_window`] through a hub, of a session on it or on
/// the machine `linked` to it.
pub async fn hub_conversation(
    hub: &crate::bus::BusClient,
    linked: Option<&HostName>,
    session_id: &str,
    limit: usize,
) -> Result<Value> {
    let on = linked.map_or(String::new(), |linked| format!("hub:{linked}/"));
    if let Some((session, agent)) = crate::app::subagent(session_id) {
        let params = json!({ "sessionId": session, "agentId": agent, "limit": limit });
        let method = format!("{on}{}", methods::SESSIONS_SUBAGENT_CONVERSATION);
        return hub.call(&method, params).await.map(as_window);
    }
    let params = json!({ "sessionId": session_id, "limit": limit });
    let method = format!("{on}{}", methods::SESSIONS_CONVERSATION);
    hub.call(&method, params).await
}

/// A subagent's chat, whose `first_seq` is that of what was read, as a
/// session's.
fn as_window(mut chat: Value) -> Value {
    chat["window_first_seq"] = chat["first_seq"].take();
    chat["first_seq"] = json!(1);
    chat
}

/// Shared by the statusline and conversation feeds — they differ only in the
/// path and what they do with a payload, and a third hand-rolled copy of the
/// header/buffer/frame dance was one too many.
async fn sse_read<F>(base: &str, path: &str, mut on_data: F) -> Result<()>
where
    F: FnMut(&str),
{
    const MAX_BUF: usize = 4 * 1024 * 1024;

    let (host, port) = split_host_port(base);
    let mut stream = TcpStream::connect((host.as_str(), port)).await?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: text/event-stream\r\n\
         Connection: keep-alive\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;

    let mut buf: Vec<u8> = Vec::new();
    let mut headers_done = false;
    let mut tmp = [0u8; 8192];
    loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > MAX_BUF {
            return Err(anyhow!("stream buffer overflow"));
        }

        if !headers_done {
            match find(&buf, b"\r\n\r\n") {
                Some(i) => {
                    let headers = String::from_utf8_lossy(&buf[..i]);
                    let code = headers
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .and_then(|c| c.parse::<u16>().ok())
                        .unwrap_or(0);
                    if !(200..300).contains(&code) {
                        return Err(anyhow!("HTTP {code}"));
                    }
                    buf.drain(..i + 4);
                    headers_done = true;
                }
                None => continue,
            }
        }

        for frame in drain_sse_frames(&mut buf) {
            let text = String::from_utf8_lossy(&frame);
            for line in text.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    on_data(data.trim());
                }
            }
        }
    }
}

async fn status_line_connect(base: &str, tx: &mpsc::UnboundedSender<StatusLineMsg>) -> Result<()> {
    sse_read(base, "/statusline/stream", |data| {
        if let Ok(f) = serde_json::from_str::<StatusLineFrame>(data) {
            let _ = tx.send(StatusLineMsg {
                session_id: f.session_id,
                status_line: f.status_line,
            });
        }
    })
    .await
}

/// One `conversation.delta` frame: the items claudemon appended to a session's
/// log, with the sequence of the last one. See [`crate::types::ConvFold`] for
/// how a client sequences them and when it must resync.
#[derive(Debug, Clone, Deserialize)]
pub struct ConvDelta {
    pub session_id: SessionId,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub reset: bool,
    #[serde(default)]
    pub items: Vec<serde_json::Value>,
    /// The log life `seq` counts in; absent from a daemon that predates it.
    #[serde(default)]
    pub epoch: Option<u64>,
    /// The session's reactions, when they changed.
    #[serde(default)]
    pub reactions: Option<serde_json::Value>,
}

/// Subscribe to `/conversation/stream` — the delta feed that replaces
/// refetching a whole conversation whenever anything changes. Owns its own
/// reconnect loop with backoff, like [`spawn_events`].
pub fn spawn_conversation_deltas(base: String) -> mpsc::UnboundedReceiver<ConvDelta> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut backoff = std::time::Duration::from_millis(500);
        loop {
            if conversation_connect(&base, &tx).await.is_ok() {
                backoff = std::time::Duration::from_millis(500);
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(std::time::Duration::from_secs(8));
        }
    });
    rx
}

async fn conversation_connect(base: &str, tx: &mpsc::UnboundedSender<ConvDelta>) -> Result<()> {
    sse_read(base, "/conversation/stream", |data| {
        if let Ok(delta) = serde_json::from_str::<ConvDelta>(data) {
            let _ = tx.send(delta);
        }
    })
    .await
}

/// Hold one SSE connection, forwarding a `Changed` per data frame. Returns when
/// the stream ends or errors. Returns `Ok(true)` if `Connected` was emitted,
/// `Ok(false)` if the connection failed before that point.
async fn sse_connect(base: &str, tx: &mpsc::UnboundedSender<DaemonEvent>) -> Result<bool> {
    const MAX_BUF: usize = 4 * 1024 * 1024;

    let (host, port) = split_host_port(base);
    let mut stream = TcpStream::connect((host.as_str(), port)).await?;
    let req = format!(
        "GET /events HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: text/event-stream\r\n\
         Connection: keep-alive\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;
    // NOTE: Connected is sent AFTER we confirm a 2xx response below.

    let mut buf: Vec<u8> = Vec::new();
    let mut headers_done = false;
    let mut was_connected = false;
    let mut tmp = [0u8; 8192];
    loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(was_connected); // EOF
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > MAX_BUF {
            return Err(anyhow!("stream buffer overflow"));
        }

        if !headers_done {
            match find(&buf, b"\r\n\r\n") {
                Some(i) => {
                    let headers = String::from_utf8_lossy(&buf[..i]);
                    let code = headers
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .and_then(|c| c.parse::<u16>().ok())
                        .unwrap_or(0);
                    if !(200..300).contains(&code) {
                        return Err(anyhow!("HTTP {code}"));
                    }
                    buf.drain(..i + 4);
                    headers_done = true;
                    // Confirmed 2xx — safe to signal Connected.
                    let _ = tx.send(DaemonEvent::Connected);
                    was_connected = true;
                }
                None => continue,
            }
        }

        // SSE frames are separated by a blank line.
        for frame in drain_sse_frames(&mut buf) {
            let text = String::from_utf8_lossy(&frame);
            if text.lines().any(|l| l.starts_with("data:")) {
                let _ = tx.send(DaemonEvent::Changed);
            }
        }
    }
}

/// Drain all complete SSE frames (separated by `\n\n`) from `buf`, returning
/// them as a `Vec` of raw frame byte vectors. `buf` is left with any trailing
/// incomplete frame. Behaviour-preserving: identical to the previous inline
/// `while let Some(i) = find(&buf, b"\n\n")` loop used in both stream loops.
fn drain_sse_frames(buf: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    while let Some(i) = find(buf, b"\n\n") {
        let frame: Vec<u8> = buf.drain(..i).collect();
        buf.drain(..2); // consume the trailing \n\n
        frames.push(frame);
    }
    frames
}

/// Parse a buffered HTTP/1.1 response: check the status line, return the JSON
/// body (or `Null` for an empty body).
fn parse_http_json(raw: &[u8]) -> Result<Value> {
    let text = String::from_utf8_lossy(raw);
    let (headers, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response"))?;
    let code = headers
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&code) {
        return Err(anyhow!("claudemon {code}: {}", body.trim()));
    }
    Ok(serde_json::from_str(body.trim()).unwrap_or(Value::Null))
}

/// Like [`parse_http_json`] but returns the status code alongside the body
/// instead of erroring on non-2xx, so a caller can read a structured error body.
fn parse_http_status(raw: &[u8]) -> Result<(u16, Value)> {
    let text = String::from_utf8_lossy(raw);
    let (headers, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response"))?;
    let code = headers
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    Ok((
        code,
        serde_json::from_str(body.trim()).unwrap_or(Value::Null),
    ))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Minimal percent-encoding for a query-string *value*. Keeps the unreserved
/// set plus `/` (paths are common and `/` is legal in a query), encodes
/// everything else — enough to carry cwd/path values (spaces, `&`, `=`, `#`,
/// unicode) safely to claudemon's `Query` extractor.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Pull `host` and `port` out of a `http://host:port` base.
fn split_host_port(base: &str) -> (String, u16) {
    let stripped = base
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/');
    let mut parts = stripped.splitn(2, ':');
    let host = parts.next().unwrap_or("127.0.0.1").to_string();
    let port = parts.next().and_then(|p| p.parse().ok()).unwrap_or(7891);
    (host, port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_single_frame() {
        let mut buf = b"data: hello\n\n".to_vec();
        let frames = drain_sse_frames(&mut buf);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], b"data: hello");
        assert!(buf.is_empty());
    }

    #[test]
    fn drain_multiple_frames() {
        let mut buf = b"data: a\n\ndata: b\n\n".to_vec();
        let frames = drain_sse_frames(&mut buf);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0], b"data: a");
        assert_eq!(frames[1], b"data: b");
        assert!(buf.is_empty());
    }

    #[test]
    fn drain_partial_frame_stays_in_buf() {
        let mut buf = b"data: incomplete".to_vec();
        let frames = drain_sse_frames(&mut buf);
        assert!(frames.is_empty());
        assert_eq!(buf, b"data: incomplete");
    }

    #[test]
    fn drain_one_complete_one_partial() {
        let mut buf = b"data: done\n\ndata: pending".to_vec();
        let frames = drain_sse_frames(&mut buf);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], b"data: done");
        assert_eq!(buf, b"data: pending");
    }

    #[test]
    fn http_status_and_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true}";
        assert_eq!(parse_http_json(raw).unwrap()["ok"], true);

        let err = b"HTTP/1.1 409 Conflict\r\n\r\nsession is not accepting input";
        assert!(parse_http_json(err).is_err());
    }

    /// Regression: the statusline reconnect loop must reset its backoff after a
    /// clean reconnect, exactly like `spawn_events`. The buggy version discarded
    /// `status_line_connect`'s result and ratcheted the sleep 500ms → 1s → 2s →
    /// … up to the 8s cap, so a healthy daemon that merely cycled its stream a
    /// few times ended up pinned at an 8s reconnect delay forever.
    #[tokio::test]
    async fn statusline_backoff_resets_after_clean_reconnect() {
        use std::time::{Duration, Instant};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");

        // Record the instant of each reconnect, then hand the client a clean EOF.
        let (acc_tx, mut acc_rx) = mpsc::unbounded_channel::<Instant>();
        let server = tokio::spawn(async move {
            let mut tmp = [0u8; 1024];
            while let Ok((mut sock, _)) = listener.accept().await {
                let _ = acc_tx.send(Instant::now());
                // Drain the request so the client's write completes, then
                // close: n == 0 on the client side => Ok(()) => reconnect.
                let _ = sock.read(&mut tmp).await;
                drop(sock);
            }
        });

        // Start the loop under test; keep the receiver alive.
        let _rx = spawn_status_lines(base);

        // Collect the first four reconnect timestamps. Each must arrive inside a
        // generous per-accept window; the buggy ratchet stalls the fourth.
        let mut stamps = Vec::new();
        for _ in 0..4 {
            let t = tokio::time::timeout(Duration::from_millis(1200), acc_rx.recv())
                .await
                .expect("reconnect stalled — statusline backoff never reset")
                .expect("accept channel closed unexpectedly");
            stamps.push(t);
        }
        server.abort();

        // With the reset in place every gap sits near the 500ms floor.
        let gap = stamps[3].duration_since(stamps[2]);
        assert!(
            gap < Duration::from_millis(900),
            "statusline reconnect backoff did not reset: 3rd gap was {gap:?}"
        );
    }

    #[test]
    fn host_port_parsing() {
        assert_eq!(
            split_host_port("http://127.0.0.1:7891"),
            ("127.0.0.1".into(), 7891)
        );
        assert_eq!(
            split_host_port("http://localhost:9/"),
            ("localhost".into(), 9)
        );
    }

    #[test]
    fn encode_preserves_paths_and_escapes_specials() {
        assert_eq!(encode("/home/u/rune-lang"), "/home/u/rune-lang");
        assert_eq!(encode("with space"), "with%20space");
        assert_eq!(encode("a&b=c#d"), "a%26b%3Dc%23d");
        assert_eq!(encode("src/lib.rs"), "src/lib.rs");
    }

    /// Live round-trip: spawn `cat` in a PTY, stream its output, send input,
    /// and confirm the echo comes back. Exercises spawn + read_pty_stream +
    /// input_bytes (base64 both directions). Run with:
    ///   cargo test live_pty -- --ignored --nocapture   (claudemon must be up)
    #[tokio::test]
    #[ignore]
    async fn live_pty() {
        use std::time::Duration;
        let cm = Claudemon::new("http://127.0.0.1:7891".into());
        let sid = cm
            .spawn(vec!["cat".into()], "/tmp".into(), Map::new(), "", None)
            .await
            .expect("spawn cat");

        let (tx, mut rx) = mpsc::unbounded_channel::<PtyChunk>();
        let cm2 = cm.clone();
        let s = sid.clone();
        let reader = tokio::spawn(async move {
            let _ = cm2.read_pty_stream(s.as_str(), &tx).await;
        });

        // Let the stream attach, then type a line `cat` will echo back.
        tokio::time::sleep(Duration::from_millis(300)).await;
        cm.input_bytes(sid.as_str(), b"PINGPONG\n")
            .await
            .expect("input");

        let mut buf = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(c)) = tokio::time::timeout(Duration::from_millis(250), rx.recv()).await {
                buf.extend_from_slice(&c.bytes)
            }
        }
        reader.abort();
        let _ = cm.signal(sid.as_str(), "SIGTERM").await;

        let text = String::from_utf8_lossy(&buf);
        eprintln!(
            "pty bytes: {} | contains PINGPONG: {}",
            buf.len(),
            text.contains("PINGPONG")
        );
        assert!(
            text.contains("PINGPONG"),
            "expected echoed input in PTY stream"
        );
    }

    /// Live check against a running claudemon. Run with:
    ///   cargo test live_list -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn live_list() {
        let cm = Claudemon::new("http://127.0.0.1:7891".into());
        let agents = cm.list(false).await.expect("claudemon GET /sessions");
        eprintln!("claudemon reports {} session(s):", agents.len());
        for a in &agents {
            // Usage is now returned directly by GET /sessions — no transcript
            // fetch needed.
            let extra = match &a.usage {
                Some(u) => format!(
                    "{} · {}/{} ctx · ${:.2}",
                    u.model.as_deref().unwrap_or("?"),
                    u.context_tokens,
                    u.context_limit
                        .map_or_else(|| "?".to_string(), |l| l.to_string()),
                    u.cost_usd
                ),
                None => "no usage".into(),
            };
            eprintln!(
                "  {} [{}] {} — {extra}",
                &a.session_id.as_str()[..8.min(a.session_id.as_str().len())],
                a.state(),
                a.cwd_str()
            );
        }
    }

    // ── the route table this client is allowed to talk to ──────────────────

    /// `contracts/claudemon-routes.json` — what claudemon actually serves,
    /// derived from its two axum routers by
    /// `services/claudemon/src/daemon/routes_contract.rs`. Regenerate with
    /// `make claudemon-routes`.
    const ROUTES_FIXTURE: &str = include_str!("../../../contracts/claudemon-routes.json");

    /// This file's own source, so the sweep below reads the paths this client
    /// really builds rather than a list someone remembered to update.
    const CLAUDEMON_RS: &str = include_str!("claudemon.rs");

    /// `(method, pattern)` for every route on the API port (`:7891`). The hook
    /// port is claudemon's own ingress from Claude Code and this client never
    /// touches it.
    fn api_routes() -> Vec<(String, String)> {
        let doc: Value =
            serde_json::from_str(ROUTES_FIXTURE).expect("contracts/claudemon-routes.json parses");
        let rows: Vec<(String, String)> = doc["routes"]
            .as_array()
            .expect("fixture has a routes array")
            .iter()
            .filter(|r| r["server"] == json!("claudemon-api"))
            .map(|r| {
                (
                    r["method"].as_str().unwrap_or_default().to_string(),
                    r["pattern"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        assert!(
            rows.len() >= 30,
            "the fixture yielded only {} API routes — it is stale or the shape changed, and \
             every check that reads it is now checking nothing",
            rows.len()
        );
        rows
    }

    /// Resolve a request path the way axum does: segment by segment, a static
    /// segment beating a `:wildcard` one. Returns the methods the matched route
    /// serves, or `None` when nothing serves the path at all.
    fn resolve_route(path: &str) -> Option<Vec<String>> {
        let want: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let mut wildcard: Option<Vec<String>> = None;
        let mut exact: Option<Vec<String>> = None;
        for (method, pattern) in api_routes() {
            let have: Vec<&str> = pattern.trim_start_matches('/').split('/').collect();
            if have.len() != want.len() {
                continue;
            }
            let mut is_exact = true;
            let mut ok = true;
            for (h, w) in have.iter().zip(want.iter()) {
                if h.starts_with(':') {
                    is_exact = false;
                } else if h != w {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            let slot = if is_exact { &mut exact } else { &mut wildcard };
            slot.get_or_insert_with(Vec::new).push(method);
        }
        exact.or(wildcard)
    }

    /// Fold a path this client BUILDS (`/sessions/{session_id}/model`) into the
    /// comparable form. A `{…}` hole filling a whole segment is a path
    /// parameter; a hole starting mid-segment is a query or a suffix, and the
    /// path ends there.
    fn normalize_built_path(raw: &str) -> String {
        let b = raw.as_bytes();
        let mut out = String::new();
        let mut i = 0usize;
        while i < b.len() {
            if b[i] == b'{' {
                let Some(k) = raw[i..].find('}') else { break };
                let end = i + k + 1;
                let at_start = i == 0 || b[i - 1] == b'/';
                let at_end = end == b.len() || b[end] == b'/';
                if !at_start || !at_end {
                    break;
                }
                out.push_str(":param");
                i = end;
                continue;
            }
            if b[i] == b'?' || b[i] == b'#' {
                break;
            }
            out.push(b[i] as char);
            i += 1;
        }
        out
    }

    /// THE CLIENT-SIDE HALF OF THE SEAM, checked from Rust so it fires under
    /// `cargo test` and not only under the repo-wide Go sweep in
    /// `services/hub/internal/capspec/claudemoncallers_test.go`.
    ///
    /// This is the test that was missing. Commit `37320188` deleted claudemon's
    /// `/git` routes and this file kept calling six of them for weeks; the whole
    /// suite stayed green, because `mock_server` answered any path and the four
    /// review-pane tests only ever asserted in-process dock state. Every `"/…"`
    /// literal outside this test module is a path this client puts on the wire —
    /// there is no other kind in this file — so the sweep is exhaustive by
    /// construction rather than by anyone remembering to add a case.
    #[test]
    fn every_path_this_client_builds_is_a_route_claudemon_serves() {
        let src = CLAUDEMON_RS
            .split_once("#[cfg(test)]")
            .map(|(head, _)| head)
            .unwrap_or(CLAUDEMON_RS);

        let mut checked = 0;
        let mut rest = src;
        while let Some(q) = rest.find("\"/") {
            let after = &rest[q + 1..];
            let Some(e) = after.find('"') else { break };
            let literal = &after[..e];
            rest = &after[e + 1..];
            if literal.contains('\n') {
                continue;
            }
            let path = normalize_built_path(literal);
            checked += 1;
            assert!(
                resolve_route(&path).is_some(),
                "this client builds {path:?} (from the literal {literal:?}) and claudemon \
                 serves no such route. That request 404s; the error usually dies in an \
                 `if let Ok(..)` and nothing on screen says so. Fix the call or restore the \
                 route — do not widen contracts/claudemon-routes.json to match."
            );
        }
        assert!(
            checked >= 16,
            "the sweep read only {checked} path literals out of this file — the scan broke \
             and this guard is asserting nothing"
        );

        // The hand-rolled request lines are the one place a path is spelled
        // inside a bigger format! string rather than as a bare literal, so they
        // are swept separately or `/events` and `/sessions/:id/stream` would be
        // the two calls this guard cannot see.
        let mut request_lines = 0;
        let mut rest = src;
        while let Some(i) = rest.find(" HTTP/1.1") {
            let head = &rest[..i];
            rest = &rest[i + " HTTP/1.1".len()..];
            // Walk back to the start of the request line: the opening quote of
            // the format! string, or the previous newline.
            let start = head.rfind(['"', '\n']).map(|q| q + 1).unwrap_or(0);
            let mut parts = head[start..].split_whitespace();
            let (Some(_verb), Some(raw)) = (parts.next(), parts.next()) else {
                continue;
            };
            // `GET {path} HTTP/1.1` is the generic helper — the path is a
            // variable and the literal callers of it are swept above.
            if !raw.starts_with('/') {
                continue;
            }
            let path = normalize_built_path(raw);
            request_lines += 1;
            assert!(
                resolve_route(&path).is_some(),
                "the hand-rolled request line `{raw} HTTP/1.1` targets {path:?}, which \
                 claudemon does not serve"
            );
        }
        assert!(
            request_lines >= 2,
            "found only {request_lines} hand-rolled request lines with a literal path — the \
             `GET /events HTTP/1.1` shape changed and the SSE/PTY calls are no longer checked"
        );
    }

    // ── provider-parity client round-trips (against a one-shot mock server) ──

    /// A one-shot mock HTTP server: answers the next request with
    /// `status`/`resp_body`, then hands back the parsed request as
    /// `(method, path, json_body)` for assertions.
    ///
    /// It answers the configured status ONLY for a route
    /// `contracts/claudemon-routes.json` says claudemon serves: an unknown path
    /// gets 404 and a known path with the wrong verb gets 405, exactly as axum
    /// would. That is not decoration. This mock used to answer any path, so
    /// every `assert_eq!(path, "/sessions/s1/model")` below pinned the caller's
    /// own URL against itself and could not fail — which is how six calls to a
    /// deleted `/git` family survived here for weeks with a green suite. Do not
    /// relax this back to any-path to make a test pass; a test that breaks
    /// against it is a test that was calling a route nobody serves.
    async fn mock_server(
        status: u16,
        reason: &'static str,
        resp_body: &'static str,
    ) -> (String, tokio::task::JoinHandle<(String, String, Value)>) {
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let header_end = loop {
                let n = sock.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break buf.len();
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(i) = find(&buf, b"\r\n\r\n") {
                    break i;
                }
            };
            let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let req_line = head.lines().next().unwrap_or("").to_string();
            let mut parts = req_line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let content_len = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            let mut body_bytes = buf[(header_end + 4).min(buf.len())..].to_vec();
            while body_bytes.len() < content_len {
                let n = sock.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                body_bytes.extend_from_slice(&tmp[..n]);
            }
            let body: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);

            // Route the request against the real table before answering. A path
            // claudemon does not serve gets a 404 and a served path reached with
            // the wrong verb gets a 405 — the two answers axum gives — so a
            // route assertion in a test below is now a claim about the DAEMON
            // and not just about the string this client happened to build.
            let bare = path.split('?').next().unwrap_or(&path);
            let (status, reason, resp_body) = match resolve_route(bare) {
                None => (
                    404u16,
                    "Not Found",
                    r#"{"error":"no such route (contracts/claudemon-routes.json)"}"#,
                ),
                Some(methods) if !methods.iter().any(|m| m == &method) => (
                    405u16,
                    "Method Not Allowed",
                    r#"{"error":"route exists, wrong method (contracts/claudemon-routes.json)"}"#,
                ),
                Some(_) => (status, reason, resp_body),
            };

            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
            (method, path, body)
        });
        (base, handle)
    }

    /// An engine that is too old answers 404: then there is no answer.
    #[tokio::test]
    async fn changed_files_are_asked_of_the_engine() {
        let found = r#"{"files":[{"path":"/w/a.rs","change":"added","via":"tool"}],"more":0}"#;
        for (status, body, is_answer) in [
            (200, found, true),
            (200, "{}", false),
            (404, "not found", false),
        ] {
            let (base, srv) = mock_server(status, "Said", body).await;
            let answer = Claudemon::new(base).changed_files("s1", None).await;
            assert_eq!(answer.is_ok(), is_answer, "{status} {body}: {answer:?}");
            let (method, path, _) = srv.await.unwrap();
            assert_eq!(
                (method.as_str(), path.as_str()),
                ("GET", "/sessions/s1/changed-files?limit=1000")
            );
        }
        let linked = HostName::from("den");
        let claudemon = Claudemon::new("http://127.0.0.1:9".into());
        assert!(claudemon.changed_files("s1", Some(&linked)).await.is_err());
    }

    #[tokio::test]
    async fn set_model_posts_body_and_succeeds() {
        let (base, srv) = mock_server(200, "OK", r#"{"ok":true,"model":"gpt-5"}"#).await;
        Claudemon::new(base)
            .set_model("s1", "codex", Some("gpt-5"), Some("high"))
            .await
            .expect("ok");
        let (method, path, body) = srv.await.unwrap();
        assert_eq!(method, "POST");
        assert_eq!(path, "/sessions/s1/model");
        assert_eq!(body["model"], json!("gpt-5"));
        assert_eq!(body["model_identity"], json!("gpt-5"));
        assert_eq!(body["effort"], json!("high"));
    }

    #[tokio::test]
    async fn set_model_normalizes_a_claude_marker_to_the_canonical_pair() {
        let (base, srv) = mock_server(
            200,
            "OK",
            r#"{"ok":true,"model":"opus[1m]","requested_selection":{"model":"opus","context_window":1000000}}"#,
        )
        .await;
        Claudemon::new(base)
            .set_model("s1", "claude", Some("opus[1m]"), None)
            .await
            .expect("ok");
        let (_, path, body) = srv.await.unwrap();
        assert_eq!(path, "/sessions/s1/model");
        assert_eq!(body["model"], json!("opus[1m]"));
        assert_eq!(body["model_identity"], json!("opus"));
        assert_eq!(body["context_window"], json!(1_000_000_u64));
    }

    #[tokio::test]
    async fn set_model_preserves_the_queued_distinction() {
        let (base, srv) = mock_server(
            200,
            "OK",
            r#"{"ok":true,"queued":true,"disposition":"queued","model":"opus[1m]"}"#,
        )
        .await;
        let outcome = Claudemon::new(base)
            .set_model("s1", "claude", Some("opus[1m]"), None)
            .await
            .expect("ok");
        assert!(outcome.queued);
        assert_eq!(outcome.disposition, "queued");
        let _ = srv.await;
    }

    /// The stream spawn decomposes a profile into typed payload fields rather
    /// than a command line: the config dir becomes `env`, the leftover flags
    /// ride `extra_args`, and bypass is the `yolo` flag.
    #[tokio::test]
    async fn spawn_claude_stream_posts_typed_fields_not_argv() {
        let (base, srv) = mock_server(200, "OK", r#"{"session_id":"s-77"}"#).await;
        let mut env = serde_json::Map::new();
        env.insert("CLAUDE_CONFIG_DIR".into(), json!("/home/me/.claude-work"));

        let sid = Claudemon::new(base)
            .spawn_claude_stream(
                "/w",
                Some("opus"),
                true,
                "pin-9",
                None,
                &["--add-dir".to_string(), "/srv".to_string()],
                &env,
            )
            .await
            .expect("spawn ok");

        assert_eq!(sid, "s-77");
        let (_, path, body) = srv.await.unwrap();
        assert_eq!(path, "/sessions/spawn-managed");
        assert_eq!(body["provider"], json!("claude"));
        assert_eq!(body["cwd"], json!("/w"));
        assert_eq!(body["model"], json!("opus"));
        assert_eq!(body["yolo"], json!(true));
        assert_eq!(body["session_id"], json!("pin-9"));
        assert_eq!(body["extra_args"], json!(["--add-dir", "/srv"]));
        assert_eq!(
            body["env"]["CLAUDE_CONFIG_DIR"],
            json!("/home/me/.claude-work")
        );
        // No argv on this transport — the daemon composes it.
        assert!(body.get("argv").is_none());
    }

    /// claudemon keeps the CLI's prior id as the row id on a resume, so sending
    /// a fresh pinned id alongside `resume` is what makes hooks land on a ghost
    /// row. Only one of the two may go on the wire.
    #[tokio::test]
    async fn spawn_claude_stream_resume_never_also_pins_a_fresh_id() {
        let (base, srv) = mock_server(200, "OK", r#"{"session_id":"prior-1"}"#).await;
        Claudemon::new(base)
            .spawn_claude_stream(
                "/w",
                None,
                false,
                "ignored-when-resuming",
                Some("prior-1"),
                &[],
                &serde_json::Map::new(),
            )
            .await
            .expect("resume ok");

        let (_, _, body) = srv.await.unwrap();
        assert_eq!(body["resume"], json!("prior-1"));
        assert!(body.get("session_id").is_none());
        // Empty collections stay off the wire rather than shipping [] / {}.
        assert!(body.get("extra_args").is_none());
        assert!(body.get("env").is_none());
        assert!(body.get("model").is_none());
    }

    #[tokio::test]
    async fn set_model_409_surfaces_daemon_error() {
        let (base, srv) = mock_server(
            409,
            "Conflict",
            r#"{"ok":false,"error":"opencode has no model switch"}"#,
        )
        .await;
        let err = Claudemon::new(base)
            .set_model("s1", "opencode", Some("x"), None)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("opencode has no model switch"),
            "got {err}"
        );
        let _ = srv.await;
    }

    #[tokio::test]
    async fn set_model_pre_phase5_pty_refusal_requires_an_upgrade() {
        let (base, srv) = mock_server(
            409,
            "Conflict",
            r#"{"ok":false,"error":"PTY sessions switch via the /model slash command on the message path"}"#,
        )
        .await;
        let err = Claudemon::new(base)
            .set_model("s1", "claude", Some("opus"), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("upgrade-required"), "got {err}");
        let _ = srv.await;
    }

    #[tokio::test]
    async fn set_permission_mode_returns_settled_mode() {
        let (base, srv) = mock_server(200, "OK", r#"{"ok":true,"mode":"plan"}"#).await;
        let mode = Claudemon::new(base)
            .set_permission_mode("s1", "plan")
            .await
            .expect("ok");
        assert_eq!(mode, "plan");
        let (_, path, body) = srv.await.unwrap();
        assert_eq!(path, "/sessions/s1/permission-mode");
        assert_eq!(body["mode"], json!("plan"));
    }

    #[tokio::test]
    async fn permission_mode_409_surfaces_error() {
        let (base, srv) =
            mock_server(409, "Conflict", r#"{"ok":false,"error":"session is busy"}"#).await;
        let err = Claudemon::new(base)
            .set_permission_mode("s1", "plan")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("session is busy"), "got {err}");
        let _ = srv.await;
    }

    #[tokio::test]
    async fn handoff_returns_markdown_and_path() {
        let (base, srv) = mock_server(
            200,
            "OK",
            r##"{"ok":true,"markdown":"# brief","path":"/h/x.md"}"##,
        )
        .await;
        let brief = Claudemon::new(base).handoff("s1").await.expect("ok");
        assert_eq!(brief.markdown, "# brief");
        assert_eq!(brief.path.as_deref(), Some("/h/x.md"));
        let (_, path, _) = srv.await.unwrap();
        assert_eq!(path, "/sessions/s1/handoff");
    }

    #[tokio::test]
    async fn spawn_managed_names_a_sandboxed_codex_level() {
        for (level, sent) in [
            (CodexAccess::ReadOnly, json!("read-only")),
            (CodexAccess::Ask, Value::Null),
        ] {
            let (base, srv) = mock_server(200, "OK", r#"{"session_id":"m1"}"#).await;
            Claudemon::new(base)
                .spawn_managed("codex", "/w", None, None, false, Some(level), "")
                .await
                .unwrap();
            let (_, _, body) = srv.await.unwrap();
            assert_eq!(body["permission_mode"], sent);
            assert_eq!(body["yolo"], json!(false));
        }
    }

    #[tokio::test]
    async fn a_resume_without_a_hub_keeps_the_chosen_model() {
        let profile = crate::profiles::Profile::default_profile();
        for (provider, window, model) in [
            ("claude", json!(1_000_000), "chosen[1m]"),
            ("pi", json!(null), "chosen"),
            ("acp", json!(null), ""),
        ] {
            let (base, srv) = mock_server(200, "OK", r#"{"session_id":"s"}"#).await;
            let driver = crate::bus::Driver {
                claudemon: Claudemon::new(base),
                bus: None,
                transport: crate::config::Transport::Stream,
                hub: None,
                worktree: false,
            };
            let row = json!({"session_id": "s", "mode": "stopped", "provider": provider,
                "requested_selection": {"model": "chosen", "context_window": window}});
            let agent = serde_json::from_value(row).unwrap();
            let resumed = driver.spawn_as("/w".into(), &profile, Some(agent), None);
            if provider == "acp" {
                let why = resumed.await.err().unwrap().to_string();
                assert!(why.contains("--direct"), "{why}");
                continue;
            }
            assert!(resumed.await.is_ok());
            let (_, _, body) = srv.await.unwrap();
            assert_eq!(
                (&body["model"], &body["resume"]),
                (&json!(model), &json!("s"))
            );
        }
    }

    #[tokio::test]
    async fn spawn_managed_returns_session_id_and_sends_fields() {
        let (base, srv) = mock_server(200, "OK", r#"{"session_id":"m1","cwd":"/w"}"#).await;
        let sid = Claudemon::new(base)
            .spawn_managed(
                "codex",
                "/w",
                Some("gpt-5"),
                Some("high"),
                true,
                None,
                "pin-1",
            )
            .await
            .expect("ok");
        assert_eq!(sid, "m1");
        let (_, path, body) = srv.await.unwrap();
        assert_eq!(path, "/sessions/spawn-managed");
        assert_eq!(body["provider"], json!("codex"));
        assert_eq!(body["model"], json!("gpt-5"));
        assert_eq!(body["model_identity"], json!("gpt-5"));
        assert_eq!(body["cwd"], json!("/w"));
        assert_eq!(body["yolo"], json!(true));
        assert_eq!(body["session_id"], json!("pin-1"));
    }

    #[test]
    fn model_wire_fields_only_parse_claude_compatibility_markers() {
        let mut claude = json!({});
        add_model_wire_fields(&mut claude, "claude", "opus-1M");
        assert_eq!(claude["model"], json!("opus[1m]"));
        assert_eq!(claude["model_identity"], json!("opus"));
        assert_eq!(claude["context_window"], json!(1_000_000_u64));

        let mut native_claude = json!({});
        add_model_wire_fields(&mut native_claude, "CLAUDE", "fable[1m]");
        assert_eq!(native_claude["model"], json!("fable"));
        assert_eq!(native_claude["model_identity"], json!("fable"));
        assert_eq!(native_claude["context_window"], json!(1_000_000_u64));

        let mut native = json!({});
        add_model_wire_fields(&mut native, "codex", "vendor/model-1m");
        assert_eq!(native["model"], json!("vendor/model-1m"));
        assert_eq!(native["model_identity"], json!("vendor/model-1m"));
        assert!(native.get("context_window").is_none());
    }

    #[tokio::test]
    async fn provider_models_lists_and_carries_cwd_query() {
        let (base, srv) = mock_server(
            200,
            "OK",
            r#"{"models":[{"id":"gpt-5","label":"GPT-5","default":true},{"id":"o3"}]}"#,
        )
        .await;
        let models = Claudemon::new(base)
            .provider_models("codex", "/w")
            .await
            .expect("ok");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gpt-5");
        assert!(models[0].default);
        assert_eq!(models[1].id, "o3");
        let (method, path, _) = srv.await.unwrap();
        assert_eq!(method, "GET");
        assert!(path.starts_with("/providers/codex/models"), "got {path}");
        assert!(path.contains("cwd="), "cwd query missing: {path}");
    }

    #[tokio::test]
    async fn answer_all_posts_the_raw_answers_array() {
        let (base, srv) = mock_server(200, "OK", r#"{"ok":true}"#).await;
        Claudemon::new(base)
            .answer_all("s1", &["2".to_string(), "free text".to_string()])
            .await
            .expect("ok");
        let (method, path, body) = srv.await.unwrap();
        assert_eq!(method, "POST");
        assert_eq!(path, "/sessions/s1/answer");
        assert_eq!(body["answers"], json!(["2", "free text"]));
    }

    #[tokio::test]
    async fn approve_posts_decision_and_reason() {
        let (base, srv) = mock_server(200, "OK", r#"{"ok":true}"#).await;
        Claudemon::new(base)
            .approve(
                "s1",
                "always",
                Some("trusted command".into()),
                Some("card-1".into()),
            )
            .await
            .expect("ok");
        let (method, path, body) = srv.await.unwrap();
        assert_eq!(method, "POST");
        assert_eq!(path, "/sessions/s1/approve");
        assert_eq!(body["decision"], json!("always"));
        assert_eq!(body["reason"], json!("trusted command"));
        assert_eq!(body["requestId"], json!("card-1"));
    }
}
