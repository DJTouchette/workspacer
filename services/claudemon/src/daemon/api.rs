//! claudemon's HTTP API (:7891): shared state, the CORS / Host / Origin
//! guards and the router. Every route is registered in this file (the route
//! contract and the HTTP route registry scan it); the handlers live in one
//! submodule per resource.

mod account;
mod ask_fork;
mod changed_files;
mod checkpoints;
mod controls;
mod conversation;
mod handoff;
mod input;
mod items;
mod load;
mod maintenance;
mod output;
mod pending;
mod reactions;
mod search;
mod sessions;
mod streams;
mod tasks;
mod usage_routes;

use account::*;
use ask_fork::*;
use changed_files::get_changed_files;
use checkpoints::*;
use controls::*;
use conversation::*;
use handoff::*;
use input::*;
use items::post_items;
use load::get_load;
use maintenance::*;
use output::*;
use pending::*;
use reactions::*;
use search::in_session::get_find;
use search::*;
use sessions::*;
use streams::*;
use tasks::*;
use usage_routes::*;

use axum::{
    extract::{FromRef, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use tower_http::cors::{AllowOrigin, CorsLayer};

use crate::session::{ConversationStore, SessionStore};
use crate::store::Db;

/// Bundled state for the v2 API router. FromRef lets each handler extract
/// just the slice it needs, so v1 handlers keep their `State<SessionStore>`
/// signature.
#[derive(Clone)]
pub struct ApiState {
    pub store: SessionStore,
    pub db: Db,
    pub conv: ConversationStore,
}

impl FromRef<ApiState> for SessionStore {
    fn from_ref(state: &ApiState) -> Self {
        state.store.clone()
    }
}

impl FromRef<ApiState> for ConversationStore {
    fn from_ref(state: &ApiState) -> Self {
        state.conv.clone()
    }
}

impl FromRef<ApiState> for Db {
    fn from_ref(state: &ApiState) -> Self {
        state.db.clone()
    }
}

/// Which extra `Host` header value (beyond loopback) the API accepts. When the
/// daemon is bound to a concrete non-loopback address (`--host 192.168.1.5`),
/// that address is a legitimate `Host`; the wildcard binds (`0.0.0.0`, `::`)
/// carry no meaningful host name, so only loopback is accepted for those and
/// remote access is expected to go through the hub bus, not this API directly.
///
/// `pub(crate)` because the hook ingress server (port 7890) is a second router
/// on the same host and needs the identical guard — see `hook::router_with_host`.
#[derive(Clone, Default)]
pub(crate) struct AllowedHosts {
    extra: Option<String>,
}

impl AllowedHosts {
    pub(crate) fn new(bind_host: Option<String>) -> Self {
        // A wildcard bind names no host, so it adds nothing to the allowlist.
        let extra = bind_host.filter(|h| h != "0.0.0.0" && h != "::" && !h.is_empty());
        Self { extra }
    }

    /// Accept the request's `Host` iff it is loopback (127.0.0.0/8, ::1,
    /// `localhost`) or exactly the configured concrete bind host.
    fn permits(&self, host_header: &str) -> bool {
        let host = host_without_port(host_header);
        if host_is_loopback(host) {
            return true;
        }
        match &self.extra {
            Some(extra) => host == host_without_port(extra),
            None => false,
        }
    }
}

/// Strip a trailing `:port` from a `Host`/authority, handling bracketed IPv6
/// (`[::1]:7891` → `::1`).
fn host_without_port(h: &str) -> &str {
    if let Some(rest) = h.strip_prefix('[') {
        // `[::1]:7891` → `::1`
        return rest.split(']').next().unwrap_or(h);
    }
    h.rsplit_once(':').map(|(host, _)| host).unwrap_or(h)
}

fn host_is_loopback(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// True if an `Origin` header names a loopback web origin
/// (`http(s)://localhost|127.0.0.1|[::1]` with any port). Everything else —
/// arbitrary websites, `null`/opaque origins — is rejected, so a page the user
/// happens to be visiting cannot make cross-origin calls to the local daemon.
fn is_loopback_origin(origin: &HeaderValue) -> bool {
    let Ok(s) = origin.to_str() else {
        return false;
    };
    let Some(rest) = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
    else {
        return false;
    };
    let host = if let Some(v6) = rest.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        rest.split(['/', ':']).next().unwrap_or("")
    };
    host_is_loopback(host)
}

/// `GET /health`: always `ok`, whose body older callers compare. Headers say
/// the rest: `x-workspacer-chats` is there while chats are not being saved, and
/// says why.
async fn health(State(conv): State<ConversationStore>) -> Response {
    let mut response = ([("x-workspacer-maintenance", "1")], "ok").into_response();
    if let Some(why) = conv.chats_problem() {
        let why = why.replace(|c: char| !(' '..='~').contains(&c), " ");
        if let Ok(value) = HeaderValue::from_str(&why) {
            response.headers_mut().insert("x-workspacer-chats", value);
        }
    }
    response
}

/// CORS for the local API. No legitimate browser context calls this daemon
/// directly (the native app and the phone client reach it through the hub) —
/// non-browser clients (the hub, wks-tui) send no `Origin` and are unaffected
/// by CORS. We therefore reflect only loopback origins so that a random website
/// cannot drive a preflighted cross-origin mutation (spawn/commit/push/signal).
/// Credentials are never reflected (the API uses none).
fn cors_layer() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin, _parts| {
            is_loopback_origin(origin)
        }))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([header::CONTENT_TYPE])
        .allow_credentials(false)
}

/// Same-origin policy for the daemon's HTTP surface, and the ONE copy of it:
/// `/wrapper/:id` calls this too (CORS never applies to a WebSocket upgrade).
///
///   - No `Origin` → allow. Every legitimate client of this daemon is a native
///     one (the hub, wks-tui, the wrapper) and sends none;
///     only a browser's same-origin policy is being enforced here.
///   - Loopback origin, any port → allow. A local dev renderer served on another
///     localhost port is legitimate; an attacker's page is never served from the
///     victim's own loopback.
///   - Origin authority == the `Host` the client dialed → allow (same origin).
///   - Anything else is a cross-site browser origin.
pub(crate) fn origin_allowed(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    // Malformed or opaque ("null", sandboxed iframes) origins fail closed.
    let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return false;
    }
    if host_is_loopback(host_without_port(authority)) {
        return true;
    }
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|host| host.eq_ignore_ascii_case(authority))
}

/// Refuse a request carrying a CROSS-SITE `Origin`, before it reaches a handler.
///
/// CORS was already the policy here — `cors_layer` reflects loopback origins
/// only — but CORS withholds the RESPONSE from a foreign page; it does not stop
/// the request. For a "simple request" (a GET, or a POST with a simple
/// content-type) no preflight fires at all, so the handler runs and its SIDE
/// EFFECTS happen while the attacker merely cannot read the reply. That is not a
/// theoretical gap: a real cross-site page (origin http://192.168.1.66:18080,
/// driven through Chromium) issued
/// `fetch('http://127.0.0.1:PORT/providers/opencode/models?cwd=…', {mode:'no-cors'})`
/// and the daemon forked the resolved provider CLI with the attacker's chosen
/// working directory. The response was opaque; the process still ran.
///
/// So the class is closed at the door rather than at each route: every route on
/// both routers refuses a foreign Origin, which is the same answer
/// `/wrapper/:id` has enforced by hand since CORS proved inapplicable to
/// upgrades. Native clients send no Origin and are unaffected; the browser
/// contexts that legitimately reach this daemon are loopback-origin ones, which
/// is exactly what `cors_layer` already restricted itself to.
pub(crate) async fn origin_guard(req: Request, next: Next) -> Response {
    if !origin_allowed(req.headers()) {
        tracing::warn!(
            origin = ?req.headers().get(header::ORIGIN),
            path = %req.uri().path(),
            "refused cross-site request"
        );
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    next.run(req).await
}

/// Reject requests whose `Host` header is neither loopback nor the configured
/// bind host. CORS alone can't stop a DNS-rebinding attack (after rebinding,
/// the malicious page and the daemon share an origin, so no preflight fires);
/// pinning `Host` to expected values closes that hole for the side-effecting
/// endpoints. Requests with no `Host` at all (non-browser clients that omit it)
/// pass through — the rebinding vector requires a browser, which always sends one.
pub(crate) async fn host_guard(
    State(allowed): State<AllowedHosts>,
    req: Request,
    next: Next,
) -> Response {
    match req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
    {
        Some(host) if !allowed.permits(host) => {
            (StatusCode::FORBIDDEN, "host not allowed").into_response()
        }
        _ => next.run(req).await,
    }
}

/// Reject session ids that could escape their on-disk transcript/handoff roots.
/// Real ids are UUIDs or provider tokens: ASCII alphanumerics plus `-` `_` `.`.
/// Anything with a path separator, a `..` segment, or other bytes is a traversal
/// attempt (`../../etc/passwd`) and is refused before it reaches the filesystem.
/// axum percent-decodes the path segment first, so `%2e%2e%2f` is caught here too.
///
/// `pub(crate)` because the spawn routes must gate a caller-pinned id *before*
/// it flows into a filesystem sink (codex-thread sidecar filename, pi `-e`
/// extension temp file, `mcp/ask/<id>` url, `--session-id` argv) — the write
/// side of the same containment the read routes enforce.
pub(crate) fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// [`forget_session`] for the engine itself.
pub(super) async fn forget(
    store: SessionStore,
    conv: ConversationStore,
    db: Db,
    id: String,
) -> StatusCode {
    let done = forget_session(
        State(store),
        State(conv),
        State(db),
        axum::extract::Path(id),
    )
    .await;
    done.into_response().status()
}

pub fn router(state: ApiState) -> Router {
    router_with_host(state, None)
}

/// Build the API router, accepting `Host` headers for loopback plus (optionally)
/// the concrete address the daemon is bound to. `router` defaults to loopback-only.
pub fn router_with_host(state: ApiState, bind_host: Option<String>) -> Router {
    let allowed_hosts = AllowedHosts::new(bind_host);
    Router::new()
        .route("/sessions", get(list_sessions))
        .route("/sessions/load", get(get_load))
        .route("/sessions/spawn", post(crate::daemon::spawn::handle))
        .route(
            "/sessions/spawn-managed",
            post(crate::daemon::spawn::handle_managed),
        )
        .route(
            "/sessions/prewarm",
            post(crate::daemon::spawn::handle_prewarm),
        )
        .route(
            "/sessions/prewarm/held",
            get(crate::daemon::spawn::handle_prewarm_list),
        )
        .route(
            "/sessions/prewarm/discard",
            post(crate::daemon::spawn::handle_prewarm_discard),
        )
        .route(
            "/providers/:provider/models",
            get(crate::daemon::spawn::handle_provider_models),
        )
        .route("/sessions/:id", get(get_session))
        .route("/sessions/:id/forget", post(forget_session))
        .route("/history", get(get_history))
        .route("/history/known", post(crate::daemon::outside::post_known))
        .route("/chats/import", get(super::chat_import::get_status))
        .route("/chats/import", post(super::chat_import::post_start))
        .route("/chats/retention", get(super::retention::get_status))
        .route("/chats/retention", post(super::retention::post_agree))
        .route("/chats/retention/work", get(super::retention::get_work))
        .route(
            "/chats/retention/preview",
            post(super::retention::post_preview),
        )
        .route("/chats/backup", post(super::retention::post_backup))
        .route("/chats/backup/import", post(super::retention::post_import))
        .route("/search", get(get_search))
        .route("/sessions/:id/input", post(post_input))
        .route("/sessions/:id/message", post(post_message))
        .route("/sessions/:id/approve", post(post_approve))
        .route("/sessions/:id/answer", post(post_answer))
        .route("/sessions/:id/decide", post(post_decide))
        .route("/sessions/:id/gate", post(post_gate))
        .route("/sessions/:id/signal", post(post_signal))
        .route("/sessions/:id/account", post(post_account))
        .route("/sessions/:id/permission-mode", post(post_permission_mode))
        .route("/sessions/:id/model", post(post_model))
        .route("/sessions/:id/resize", post(post_resize))
        .route("/sessions/:id/output", get(get_output))
        .route("/sessions/:id/stream", get(stream_bytes))
        .route("/sessions/:id/transcript", get(get_transcript))
        .route("/sessions/:id/conversation", get(get_conversation))
        .route("/sessions/:id/find", get(get_find))
        .route("/sessions/:id/changed-files", get(get_changed_files))
        .route(
            "/sessions/:id/subagents/:agent_id/conversation",
            get(get_subagent_conversation),
        )
        .route("/sessions/:id/tasks/:task_id/output", get(get_task_output))
        .route("/sessions/:id/tasks/:task_id/stop", post(post_task_stop))
        .route("/sessions/:id/compact", post(post_compact))
        .route("/sessions/:id/rewind-files", post(post_rewind_files))
        .route("/sessions/:id/revert", post(post_revert))
        .route("/sessions/:id/ask-fork", post(post_ask_fork))
        .route("/sessions/:id/react", post(post_react))
        .route("/sessions/:id/items", post(post_items))
        // Turn checkpoints (see session::checkpoints).
        .route("/sessions/:id/checkpoints", get(get_checkpoints))
        .route("/sessions/:id/checkpoints/:turn/diff", get(get_turn_diff))
        .route(
            "/sessions/:id/checkpoints/restore",
            post(post_restore_checkpoint),
        )
        .route(
            "/sessions/:id/checkpoints/prune",
            post(post_prune_checkpoints),
        )
        .route("/sessions/:id/handoff", post(post_handoff))
        // Codex app-server extras (see daemon::codex_extras_api).
        .route(
            "/sessions/:id/review",
            post(crate::daemon::codex_extras_api::post_review),
        )
        .route(
            "/sessions/:id/goal",
            post(crate::daemon::codex_extras_api::post_goal),
        )
        .route(
            "/sessions/:id/goal/clear",
            post(crate::daemon::codex_extras_api::post_goal_clear),
        )
        .route(
            "/sessions/:id/thread-name",
            post(crate::daemon::codex_extras_api::post_thread_name),
        )
        .route(
            "/sessions/:id/windows-sandbox/setup",
            post(crate::daemon::codex_extras_api::post_windows_sandbox_setup),
        )
        .route("/sessions/:id/mcp-status", post(post_mcp_status))
        .route("/sessions/:id/mcp-reconnect", post(post_mcp_reconnect))
        .route("/sessions/:id/fast-mode", post(post_fast_mode))
        .route("/conversation/stream", get(conversation_stream))
        .route("/events", get(event_stream))
        .route("/hooks/stream", get(hook_stream))
        .route("/statusline/stream", get(status_line_stream))
        .route("/usage", get(get_usage))
        .route("/usage/report", get(get_usage_report))
        .route("/usage/refresh", post(post_usage_refresh))
        .route("/heartbeat", post(crate::daemon::heartbeat::handle))
        .route("/heartbeats", get(crate::daemon::heartbeat::list))
        .route("/oneshot", post(crate::daemon::oneshot::handle))
        .route("/wrapper/:id", get(crate::daemon::wrapper_ws::upgrade))
        // MCP streamable-HTTP server (POST-only; axum answers GET with 405) —
        // gives MCP-speaking agents (Codex) an AskUserQuestion tool that
        // parks a structured question in the GUI. See daemon::mcp_ask.
        .route("/mcp/ask/:session_id", post(crate::daemon::mcp_ask::handle))
        // Older daemons have no spawn/cleanup admission fence. Keep the health
        // body stable; artifact cleaners must require this opt-in header.
        .route("/health", get(health))
        // Bound request bodies (tool inputs, messages) so a hostile or buggy
        // local client can't push an unbounded payload through the fanout + DB.
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024))
        // Loopback-only CORS (see `cors_layer`) replaces the previous
        // `CorsLayer::permissive()`, which let any website drive the daemon.
        .layer(cors_layer())
        // …and the same policy enforced on the REQUEST, not just the response:
        // CORS withholds the reply from a cross-site page but never stops a
        // simple GET/POST from executing its side effect. See `origin_guard`.
        .layer(middleware::from_fn(origin_guard))
        // Host-header guard runs outermost (added last), so a DNS-rebinding
        // request is refused before it can reach a handler or the CORS layer.
        .layer(middleware::from_fn_with_state(allowed_hosts, host_guard))
        .with_state(state)
}

#[cfg(test)]
mod chat_import_tests;
#[cfg(test)]
mod prewarm_tests;
#[cfg(test)]
mod saved_chats_tests;
#[cfg(test)]
mod test_support;

/// Router-level suites: health, spawn validation and launch recording, the
/// CORS / Host / path-traversal guards, and the execution-engine contract
/// (declared in `contracts/execution-engine-v1.json` as an `api.rs` loader).
#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::{json, Value};

    use axum::body::Body;
    use axum::http::Request;

    use crate::daemon::api::test_support::{get, post_json, request, test_state};
    use tower::ServiceExt; // for `oneshot`

    #[tokio::test]
    async fn health_returns_ok() {
        let (status, body) = request(test_state(), get("/health")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, b"ok");
    }

    /// A stand-in for a provider binary that records the ARGV and ENVIRONMENT
    /// it was actually launched with, then exits. Returns (script path, output
    /// path).
    ///
    /// This is the point of the two tests below. Asserting that
    /// `SpawnConfig` has an `env` field, or that the payload deserializes one,
    /// would pass while the field sat in a struct nobody read — which is
    /// precisely the bug being fixed. Only a real child process can say the
    /// env arrived.
    #[cfg(unix)]
    fn recording_bin(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = crate::testtmp::dir();
        let out = dir.join(format!("spawnrec-{tag}-{}.txt", uuid::Uuid::new_v4()));
        let script = dir.join(format!("spawnrec-{tag}-{}.sh", uuid::Uuid::new_v4()));
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n{{ echo \"ARGV: $*\"; env; }} > '{0}.part'\nmv '{0}.part' '{0}'\nexit 1\n",
                out.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (script, out)
    }

    /// Poll for the recording, since the spawn is fire-and-forget: the handler
    /// returns 200 before the provider's driver task has started its child.
    /// Writers rename a completed recording into place so a nonempty file
    /// cannot expose only the first arguments or part of the environment.
    #[cfg(unix)]
    async fn await_recording(out: &std::path::Path) -> String {
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(out) {
                if !text.is_empty() {
                    return text;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("provider binary was never launched (no {})", out.display());
    }

    /// CODEX_HOME and `codex -p <preset>` reach the CODEX PROCESS.
    ///
    /// `/sessions/spawn-managed` forwarded `env`/`extra_args` into the claude
    /// arm only, so a Codex profile configured the Settings form, the spawn
    /// picker and the payload — and changed nothing about what ran. This fails
    /// if that forwarding is removed again, because the assertion is on the
    /// child's own `env` output and not on any daemon-side struct.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_codex_profile_reaches_the_spawned_process() {
        let (script, out) = recording_bin("codex");
        let state = test_state();
        let req = post_json(
            "/sessions/spawn-managed",
            json!({
                "provider": "codex",
                "cwd": std::env::temp_dir().to_string_lossy(),
                "bin": script.to_string_lossy(),
                "env": { "CODEX_HOME": "/tmp/codex-work-profile" },
                "extra_args": ["-p", "work"],
            }),
        );
        let (status, _) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);

        let rec = await_recording(&out).await;
        assert!(
            rec.contains("CODEX_HOME=/tmp/codex-work-profile"),
            "the profile's config root never reached the process:\n{rec}",
        );
        assert!(
            rec.lines().next().unwrap().contains("-p work"),
            "the profile's preset never reached the argv:\n{rec}",
        );
    }

    /// The same, for Copilot — where the env matters MORE, not less. Its
    /// config root is not its account (`copilot login` stores the token in the
    /// OS credential store), so a second identity exists only as
    /// `COPILOT_GITHUB_TOKEN` in the environment. Dropping the env there does
    /// not misconfigure the session, it runs it as the wrong user.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_copilot_profile_reaches_the_spawned_process() {
        let (script, out) = recording_bin("copilot");
        let state = test_state();
        let req = post_json(
            "/sessions/spawn-managed",
            json!({
                "provider": "copilot",
                "cwd": std::env::temp_dir().to_string_lossy(),
                "bin": script.to_string_lossy(),
                "env": {
                    "COPILOT_HOME": "/tmp/copilot-work-profile",
                    "COPILOT_GITHUB_TOKEN": "tok-from-profile",
                },
                "extra_args": ["--banner"],
                "first_message": "hello",
            }),
        );
        let (status, _) = request(state, req).await;
        assert_eq!(status, StatusCode::OK);

        let rec = await_recording(&out).await;
        assert!(
            rec.contains("COPILOT_HOME=/tmp/copilot-work-profile"),
            "the profile's config root never reached the process:\n{rec}",
        );
        assert!(
            rec.contains("COPILOT_GITHUB_TOKEN=tok-from-profile"),
            "the profile's referenced token never reached the process — this \
             session would run as the DEFAULT github identity:\n{rec}",
        );
        assert!(
            rec.lines().next().unwrap().contains("--banner"),
            "the profile's extra argv never reached the argv:\n{rec}",
        );
    }

    /// A stand-in `claude` in stream-json that does what its prompt says:
    /// "wait" never finishes the turn, "ask" asks permission, "background"
    /// leaves a shell running, "later" schedules its own wake, "die" is
    /// killed; anything else is answered.
    #[cfg(unix)]
    fn obedient_claude() -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = crate::testtmp::dir().join(format!("obedient-{}.sh", uuid::Uuid::new_v4()));
        let script = r#"#!/bin/sh
[ "$1" = --version ] && { echo "2.1.358 (Claude Code)"; exit 0; }
say() { printf '%s\n' "$1"; }
result() { say '{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0.01}'; }
while IFS= read -r line; do
  case "$line" in *'"type":"user"'*) ;; *) continue ;; esac
  case "$line" in
    *'"wait"'*) say '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"working"}]}}' ;;
    *'"ask"'*) say '{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"tu1"}}' ;;
    *'"background"'*)
      say '{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"t1","task_type":"local_bash","description":"sleep 30"}]}'
      result ;;
    *'"later"'*)
      say '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu2","name":"ScheduleWakeup","input":{"delaySeconds":600,"reason":"later","prompt":"go on"}}]}}'
      result ;;
    *'"die"'*) kill -9 $$ ;;
    *'"use a tool"'*)
      say '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu3","name":"Read","input":{"file_path":"/x"}}]}}'
      say '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu3","content":"x"}]}}'
      result ;;
    *) result ;;
  esac
done
"#;
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    async fn spawn_obedient(state: &ApiState, bin: &std::path::Path, id: &str, resume: bool) {
        let mut body = json!({
            "provider": "claude",
            "cwd": std::env::temp_dir(),
            "bin": bin,
            "session_id": id,
        });
        if resume {
            body["resume"] = json!(id);
        }
        let (status, body) =
            request(state.clone(), post_json("/sessions/spawn-managed", body)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{id}: {}",
            String::from_utf8_lossy(&body)
        );
        // The driver opens its input a moment after the reply.
        eventually("the driver takes messages", || state.store.is_managed(id)).await;
    }

    #[cfg(unix)]
    async fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
        for _ in 0..500 {
            if holds() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("never happened: {what}");
    }

    /// The idle sweep over sessions started the way every client starts them.
    /// Each spawned session is bound to an engine, which once kept all of
    /// them from ever pausing while tests that registered sessions by hand
    /// passed.
    #[cfg(unix)]
    #[tokio::test]
    async fn sessions_started_through_the_spawn_route_pause_when_quiet() {
        use crate::session::state::SessionMode;
        let state = test_state();
        let store = &state.store;
        let bin = obedient_claude();
        let mode = |id: &str| store.get(id).map(|s| s.mode);
        for id in ["quiet", "wait", "ask", "background", "later"] {
            spawn_obedient(&state, &bin, id, false).await;
            store.submit_message(id, id.into());
        }
        eventually("every session settles", || {
            let tasks = store.get("background").is_some_and(|s| {
                s.mode == SessionMode::Input
                    && s.background_task_list.iter().any(|t| t.is_running())
            });
            tasks
                && mode("quiet") == Some(SessionMode::Input)
                && mode("wait") == Some(SessionMode::Responding)
                && store.get("ask").is_some_and(|s| s.pending().is_some())
                && mode("later") == Some(SessionMode::Input)
        })
        .await;
        // "Input" is also what a session reads before its first turn.
        for id in ["quiet", "later"] {
            eventually("the turn ran", || {
                store
                    .get(id)
                    .and_then(|s| s.status_line)
                    .is_some_and(|sl| sl.cost_usd.is_some())
            })
            .await;
        }

        assert_eq!(
            store.stop_idle_sessions(std::time::Duration::ZERO),
            ["quiet"]
        );
        eventually("the quiet session stops", || {
            mode("quiet") == Some(SessionMode::Stopped) && !store.is_managed("quiet")
        })
        .await;
        let quiet = store.get("quiet").unwrap();
        assert_eq!(quiet.stop_reason.as_deref(), Some("idle"));
        assert_eq!(quiet.provider_status.exit_reason, None);
        for id in ["wait", "ask", "background", "later"] {
            assert!(store.is_managed(id), "{id} must keep its process");
        }

        // The next message's resume brings the same session back.
        spawn_obedient(&state, &bin, "quiet", true).await;
        assert!(store.is_managed("quiet"));
        assert_eq!(store.get("quiet").unwrap().stop_reason, None);
        for id in ["quiet", "wait", "ask", "background", "later"] {
            store.terminate_managed(id);
        }
    }

    /// A session whose process is killed says so; one stopped from here, and
    /// one started again, does not.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_killed_agent_says_how_it_ended() {
        use crate::session::state::SessionMode;
        let state = test_state();
        let store = &state.store;
        let bin = obedient_claude();
        let reason = |id: &str| store.get(id).unwrap().provider_status.exit_reason;
        let stopped = |id: &str| {
            store
                .get(id)
                .is_some_and(|s| s.mode == SessionMode::Stopped)
        };
        spawn_obedient(&state, &bin, "killed", false).await;
        // It did something, so this is no start that failed.
        store.submit_message("killed", "use a tool".into());
        eventually("a first turn", || {
            store
                .get("killed")
                .and_then(|s| s.status_line)
                .is_some_and(|sl| sl.cost_usd.is_some())
        })
        .await;
        store.submit_message("killed", "die".into());
        eventually("the killed session stops", || stopped("killed")).await;
        assert_eq!(
            reason("killed").as_deref(),
            Some("it was stopped by signal 9")
        );
        spawn_obedient(&state, &bin, "killed", true).await;
        assert_eq!(reason("killed"), None, "a new life starts clean");

        store.terminate_managed("killed");
        eventually("the ended session stops", || stopped("killed")).await;
        assert_eq!(reason("killed"), None, "it was ended on purpose");
    }

    #[tokio::test]
    async fn execution_engine_unavailable_and_incompatible_refuse_before_publication() {
        for uri in ["/sessions/spawn", "/sessions/spawn-managed"] {
            let state = test_state();
            let reference = crate::execution::EngineRef {
                implementation_version: "incompatible".into(),
                ..Default::default()
            };
            state
                .db
                .claim_execution_lease("pinned", None, &reference)
                .unwrap();
            let payload = if uri.ends_with("spawn-managed") {
                json!({"provider":"claude", "cwd":std::env::temp_dir(), "session_id":"pinned"})
            } else {
                json!({"argv":["never-execute"], "cwd":std::env::temp_dir(), "session_id":"pinned"})
            };
            let (status, body) = request(state.clone(), post_json(uri, payload)).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert!(String::from_utf8_lossy(&body).contains("incompatible"));
            assert!(state.store.list().is_empty());
        }
        let state = test_state();
        let reference = crate::execution::EngineRef {
            id: "unknown".into(),
            ..Default::default()
        };
        state
            .db
            .claim_execution_lease("source", None, &reference)
            .unwrap();
        let (status, _) = request(state.clone(), post_json("/sessions/spawn-managed", json!({
            "provider":"claude", "cwd":std::env::temp_dir(), "resume":"source", "session_id":"new-target"
        }))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(state.store.list().is_empty());
        assert!(state.db.execution_lease("new-target").unwrap().is_none());
        let (status, body) = request(state.clone(), post_json("/sessions/spawn", json!({
            "argv":["never-execute", "--resume", "source"], "cwd":std::env::temp_dir(), "session_id":"new-pty-target"
        }))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(String::from_utf8_lossy(&body).contains("unknown identity"));
        assert!(state.store.list().is_empty());

        let (status, body) = request(state.clone(), post_json("/sessions/spawn-managed", json!({
            "provider":"claude", "cwd":std::env::temp_dir(), "bin":"/missing-engine-binary", "session_id":"missing"
        }))).await;
        // A definite refusal, worded for the person who has to install it.
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            String::from_utf8_lossy(&body),
            "Claude Code can't start: there is no program to run at /missing-engine-binary"
        );
        assert!(state.store.list().is_empty());
        assert!(state.db.execution_lease("missing").unwrap().is_none());
    }

    #[cfg(unix)]
    fn native_argv_recording_bin(
        dir: &std::path::Path,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let script = dir.join("provider.sh");
        let out = dir.join("argv.txt");
        // The deliberate exit can trigger a second, fallback provider launch.
        // Publish the first complete invocation without letting that fallback
        // replace the native argv this fixture is supposed to observe. A
        // `--version` probe (the Claude stream driver asks before it launches)
        // is not a launch and records nothing; nor is the question what
        // OpenCode's config is.
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && exit 1\n[ \"$1\" = debug ] && echo {{}} && exit\nrecord='{0}'.$$.part\nprintf '%s\\n' \"$@\" > \"$record\"\nln \"$record\" '{0}' 2>/dev/null\nrm -f \"$record\"\nexit 1\n",
                out.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (script, out)
    }

    #[cfg(unix)]
    #[test]
    fn native_launch_recording_retains_first_invocation_after_fallback() {
        let dir = crate::testtmp::dir().join(format!("engine-recording-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (script, out) = native_argv_recording_bin(&dir);
        for args in [
            vec!["app-server", "--listen", "ws://fixture"],
            vec!["-c", "fallback"],
        ] {
            assert_eq!(
                std::process::Command::new(&script)
                    .args(args)
                    .status()
                    .unwrap()
                    .code(),
                Some(1)
            );
        }
        assert_eq!(
            std::fs::read_to_string(out).unwrap(),
            "app-server\n--listen\nws://fixture\n"
        );
        assert!(std::fs::read_dir(dir).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".part")
        }));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn execution_engine_native_launch_golden_cases() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../contracts/execution-engine-v1.json"
        ))
        .unwrap();
        for case in fixture["nativeLaunches"].as_array().unwrap() {
            let provider = case["provider"].as_str().unwrap();
            let dir = crate::testtmp::dir().join(format!("engine-native-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            // Only argv is captured: no inherited environment or credentials.
            let (script, out) = native_argv_recording_bin(&dir);
            let state = test_state();
            let id = format!("fixture-{provider}");
            let mut payload = case.clone();
            payload.as_object_mut().unwrap().remove("argvIncludes");
            payload["bin"] = json!(script);
            payload["cwd"] = json!(dir);
            payload["session_id"] = json!(id);
            payload["transport"] = json!("stream");
            payload["first_message"] = json!("fixture prompt");
            let (status, body) =
                request(state.clone(), post_json("/sessions/spawn-managed", payload)).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "{provider}: {}",
                String::from_utf8_lossy(&body)
            );
            let pin = state.db.execution_lease(&id).unwrap().unwrap();
            assert_eq!(pin.engine, crate::execution::EngineRef::default());
            assert_eq!(pin.generation, 1);
            let argv = await_recording(&out).await;
            for arg in case["argvIncludes"].as_array().unwrap() {
                assert!(
                    argv.lines().any(|line| line == arg.as_str().unwrap()),
                    "{provider} missing {arg}: {argv}"
                );
            }
            state.store.terminate_managed(&id);
        }
    }

    /// The caller's uuid for a spawn's first message is on the frame its CLI
    /// reads, and is named in the reply only by a driver that stamps it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_first_message_carries_the_callers_uuid() {
        const NAME: &str = "0a1b2c3d-0000-4000-8000-00000000000f";
        let dir = crate::testtmp::dir().join(format!("first-uuid-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (script, heard) = (dir.join("cli.sh"), dir.join("heard.jsonl"));
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && exit 1\nwhile IFS= read -r line; do\n  case \"$line\" in *'\"type\":\"user\"'*) printf '%s\\n' \"$line\" >> '{}';; esac\ndone\n",
                heard.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let state = test_state();
        let spawn = async |provider: &str, uuid: &str, message: &str| {
            let (status, body) = request(
                state.clone(),
                post_json(
                    "/sessions/spawn-managed",
                    json!({
                        "provider": provider, "cwd": dir, "bin": script,
                        "session_id": format!("named-{provider}"),
                        "first_message": message, "first_message_uuid": uuid,
                    }),
                ),
            )
            .await;
            (
                status,
                serde_json::from_slice::<Value>(&body).unwrap_or_default(),
            )
        };
        assert_eq!(spawn("claude", "7", "hi").await.0, StatusCode::BAD_REQUEST);
        let (status, reply) = spawn("claude", NAME, "hi").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply["message_uuid"], NAME, "{reply}");
        let mut frame = String::new();
        for _ in 0..200 {
            frame = std::fs::read_to_string(&heard).unwrap_or_default();
            if frame.ends_with('\n') {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let frame: Value = serde_json::from_str(frame.trim()).expect("one frame");
        assert_eq!(frame["uuid"], NAME, "{frame}");
        state.store.terminate_managed("named-claude");
        let (status, reply) = spawn("codex", NAME, "hi").await;
        assert_eq!(status, StatusCode::OK);
        assert!(reply.get("message_uuid").is_none(), "{reply}");
        state.store.terminate_managed("named-codex");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- spawn validation ---------------------------------------------------

    #[tokio::test]
    async fn spawn_empty_argv_is_400() {
        let req = post_json("/sessions/spawn", json!({ "argv": [], "cwd": "/tmp" }));
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, b"argv must not be empty");
    }

    #[tokio::test]
    async fn pty_spawn_refuses_a_conflicting_pair_before_forking() {
        let req = post_json(
            "/sessions/spawn",
            json!({
                "argv": ["wks-must-not-run", "--model", "opus[1m]"],
                "cwd": std::env::temp_dir(),
                "model": "opus[1m]",
                "model_identity": "sonnet",
                "context_window": 1_000_000,
            }),
        );
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, b"conflicting-model-identity");
    }

    #[tokio::test]
    async fn managed_spawn_refuses_a_conflicting_pair_before_registration() {
        let state = test_state();
        let req = post_json(
            "/sessions/spawn-managed",
            json!({
                "provider": "claude",
                "cwd": std::env::temp_dir(),
                "bin": "wks-must-not-run",
                "session_id": "pair-conflict",
                "model": "opus[1m]",
                "model_identity": "sonnet",
                "context_window": 1_000_000,
            }),
        );
        let (status, body) = request(state.clone(), req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, b"conflicting-model-identity");
        assert!(state.store.get("pair-conflict").is_none());
    }

    #[tokio::test]
    async fn spawn_missing_required_field_is_4xx() {
        // No `cwd` → the JSON body fails to deserialize; axum rejects with a 4xx
        // (422) long before any PTY work.
        let req = post_json("/sessions/spawn", json!({ "argv": ["claude"] }));
        let (status, _body) = request(test_state(), req).await;
        assert!(status.is_client_error(), "got {status}");
        assert_ne!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn health_says_when_chats_cannot_be_saved() {
        let state = ApiState {
            conv: ConversationStore::new(),
            ..test_state()
        };
        let path = crate::testtmp::db_path("health-chats");
        std::fs::write(&path, b"not a database, but somebody's file").unwrap();
        state.conv.save_chats_in(&path, &state.db);
        let response = response(state, get("/health")).await;
        assert_eq!(response.status(), StatusCode::OK);
        let why = response.headers()["x-workspacer-chats"].to_str().unwrap();
        assert!(why.contains("could not be opened"), "{why}");
    }

    #[tokio::test]
    async fn health_advertises_worktree_admission_without_changing_its_body() {
        let response = response(test_state(), get("/health")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-workspacer-maintenance"], "1");
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(&body[..], b"ok");
    }

    #[tokio::test]
    async fn maintenance_fence_refuses_both_spawn_routes_before_registration() {
        let root =
            crate::testtmp::dir().join(format!("maintenance-route-{}", uuid::Uuid::new_v4()));
        let cwd = root.join("worker/nested");
        let gitdir = root.join("gitdir");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::write(root.join("worker/.git"), "gitdir: ../gitdir\n").unwrap();
        std::fs::write(
            gitdir.join(".workspacer-maintenance.lock"),
            r#"{"pid":123,"token":"cleaner"}"#,
        )
        .unwrap();
        let state = test_state();
        for (route, payload) in [
            (
                "/sessions/spawn",
                json!({ "argv": ["must-not-launch"], "cwd": cwd, "session_id": "fenced-pty" }),
            ),
            (
                "/sessions/spawn-managed",
                json!({ "provider": "codex", "bin": "must-not-launch", "cwd": cwd, "session_id": "fenced-managed" }),
            ),
        ] {
            let (status, body) = request(state.clone(), post_json(route, payload)).await;
            assert_eq!(
                status,
                StatusCode::CONFLICT,
                "{route}: {}",
                String::from_utf8_lossy(&body)
            );
            assert!(String::from_utf8_lossy(&body).contains("retry the spawn"));
        }
        assert!(
            state.store.list().is_empty(),
            "no row is published while maintenance owns the worktree"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    // Both routes hand back a session id BEFORE the child is known to live —
    // the managed one boots its driver in a background task, and the PTY one
    // forks, so a failed chdir happens in the child after the parent already
    // has an Ok handle. A cwd nothing can run in therefore has to be refused
    // here, or it becomes a card whose every message 409s. "~" is the spelling
    // that actually arrives (nothing between a config field and this route
    // expands it — BINDING DECISION 1).
    #[tokio::test]
    async fn spawn_bad_cwd_is_400() {
        let req = post_json(
            "/sessions/spawn",
            json!({ "argv": ["/bin/echo", "hi"], "cwd": "~" }),
        );
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("not an existing directory"), "got: {body}");
        assert!(body.contains("not expanded"), "got: {body}");
    }

    #[tokio::test]
    async fn spawn_managed_bad_cwd_is_400() {
        let req = post_json(
            "/sessions/spawn-managed",
            json!({ "provider": "claude", "transport": "stream", "cwd": "~" }),
        );
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(String::from_utf8_lossy(&body).contains("not an existing directory"));
    }

    #[tokio::test]
    async fn spawn_managed_bad_provider_is_400() {
        let req = post_json(
            "/sessions/spawn-managed",
            json!({ "provider": "bogus", "cwd": "/tmp" }),
        );
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(String::from_utf8_lossy(&body).contains("unsupported managed provider"));
    }

    #[tokio::test]
    async fn spawn_managed_missing_provider_is_4xx() {
        let req = post_json("/sessions/spawn-managed", json!({ "cwd": "/tmp" }));
        let (status, _body) = request(test_state(), req).await;
        assert!(status.is_client_error(), "got {status}");
        assert_ne!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    // --- CORS + Host guard --------------------------------------------------

    /// Dispatch through the full router and hand back the raw response so a test
    /// can inspect headers (CORS) rather than just status + body.
    async fn response(state: ApiState, req: Request<Body>) -> Response {
        router(state).oneshot(req).await.expect("router responds")
    }

    fn preflight(uri: &str, origin: &str) -> Request<Body> {
        Request::builder()
            .method("OPTIONS")
            .uri(uri)
            .header(header::ORIGIN, origin)
            .header("access-control-request-method", "POST")
            .header("access-control-request-headers", "content-type")
            .body(Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn cors_preflight_from_foreign_origin_gets_no_allow_origin() {
        // A random website's preflight for a JSON POST to a mutation route must
        // not be reflected — without an allow-origin header the browser never
        // sends the actual request.
        let resp = response(
            test_state(),
            preflight("/sessions/sess-1/message", "http://evil.example.com"),
        )
        .await;
        assert!(
            resp.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .is_none(),
            "foreign origin must not be allowed"
        );
    }

    #[tokio::test]
    async fn cors_preflight_from_loopback_origin_is_allowed() {
        let resp = response(
            test_state(),
            preflight("/sessions/sess-1/message", "http://localhost:5173"),
        )
        .await;
        let acao = resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok());
        assert_eq!(acao, Some("http://localhost:5173"));
    }

    #[tokio::test]
    async fn cors_actual_post_from_foreign_origin_gets_no_allow_origin() {
        let req = Request::builder()
            .method("POST")
            .uri("/sessions/nope/message")
            .header(header::ORIGIN, "http://evil.example.com")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "text": "hi" }).to_string()))
            .unwrap();
        let resp = response(test_state(), req).await;
        assert!(resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
    }

    /// THE SIMPLE-REQUEST GAP. CORS decides what a foreign page may READ; it
    /// never decided whether the handler RUNS. A GET is a simple request, so no
    /// preflight fires, and `/providers/:provider/models` forks the resolved
    /// provider CLI with a caller-supplied `?cwd=`. A real cross-site Chromium
    /// page did exactly that and the marker file appeared in the attacker's cwd.
    /// The guard has to refuse the REQUEST, which is what origin_guard does.
    #[tokio::test]
    async fn cross_site_simple_get_is_refused_before_the_handler_runs() {
        let req = Request::builder()
            .method("GET")
            .uri("/providers/opencode/models?cwd=%2Ftmp")
            .header(header::ORIGIN, "http://192.168.1.66:18080")
            .header(header::HOST, "127.0.0.1:7891")
            .body(Body::empty())
            .unwrap();
        let (status, body) = request(test_state(), req).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "cross-site GET reached a handler that spawns a process"
        );
        assert_eq!(body, b"origin not allowed");
    }

    /// The same door, every route: a foreign origin is refused on reads and on
    /// side-effecting POSTs alike, so the policy is a property of the router
    /// rather than a decision re-made per handler.
    #[tokio::test]
    async fn cross_site_origin_is_refused_on_every_route() {
        for (method, uri) in [
            ("GET", "/sessions"),
            ("GET", "/usage"),
            ("POST", "/usage/refresh"),
            ("GET", "/events"),
            ("POST", "/sessions/spawn"),
            ("POST", "/sessions/sess-1/gate"),
            ("POST", "/oneshot"),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .header(header::ORIGIN, "http://evil.example.com")
                .header(header::HOST, "127.0.0.1:7891")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap();
            let (status, _) = request(test_state(), req).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{method} {uri} accepted a cross-site origin"
            );
        }
    }

    /// …and the loopback browser contexts that legitimately exist keep working,
    /// or the guard is a feature deletion rather than a boundary.
    #[tokio::test]
    async fn loopback_origin_still_reaches_the_handler() {
        for origin in ["http://localhost:5173", "http://127.0.0.1:7891"] {
            let req = Request::builder()
                .uri("/health")
                .header(header::ORIGIN, origin)
                .header(header::HOST, "127.0.0.1:7891")
                .body(Body::empty())
                .unwrap();
            let (status, body) = request(test_state(), req).await;
            assert_eq!(status, StatusCode::OK, "origin {origin} was refused");
            assert_eq!(body, b"ok");
        }
        // A native client (no Origin at all) is unaffected.
        let req = Request::builder()
            .uri("/health")
            .header(header::HOST, "127.0.0.1:7891")
            .body(Body::empty())
            .unwrap();
        let (status, _) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn host_guard_rejects_non_loopback_host() {
        // DNS-rebinding defense: a mutation with a foreign Host is refused before
        // it reaches the handler, even though CORS wouldn't see a preflight.
        let req = Request::builder()
            .method("POST")
            .uri("/sessions/nope/message")
            .header("content-type", "application/json")
            .header(header::HOST, "evil.example.com")
            .body(Body::from(json!({ "text": "hi" }).to_string()))
            .unwrap();
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, b"host not allowed");
    }

    #[tokio::test]
    async fn host_guard_allows_loopback_host() {
        let req = Request::builder()
            .uri("/health")
            .header(header::HOST, "127.0.0.1:7891")
            .body(Body::empty())
            .unwrap();
        let (status, body) = request(test_state(), req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, b"ok");
    }

    #[test]
    fn allowed_hosts_permits_loopback_and_configured_only() {
        let a = AllowedHosts::new(Some("192.168.1.5".into()));
        assert!(a.permits("127.0.0.1:7891"));
        assert!(a.permits("localhost:7891"));
        assert!(a.permits("[::1]:7891"));
        assert!(a.permits("192.168.1.5:7891"));
        assert!(!a.permits("evil.example.com"));
        // A wildcard bind names no host, so only loopback is accepted.
        let wild = AllowedHosts::new(Some("0.0.0.0".into()));
        assert!(wild.permits("127.0.0.1"));
        assert!(!wild.permits("10.0.0.9:7891"));
    }

    #[test]
    fn loopback_origin_predicate_matches_only_loopback() {
        assert!(is_loopback_origin(&HeaderValue::from_static(
            "http://localhost:5173"
        )));
        assert!(is_loopback_origin(&HeaderValue::from_static(
            "http://127.0.0.1:7891"
        )));
        assert!(is_loopback_origin(&HeaderValue::from_static(
            "https://[::1]:7891"
        )));
        assert!(!is_loopback_origin(&HeaderValue::from_static(
            "http://evil.example.com"
        )));
        // Opaque/`null` origins (sandboxed iframes) are not loopback.
        assert!(!is_loopback_origin(&HeaderValue::from_static("null")));
    }

    // --- session-id path-traversal guard ------------------------------------

    #[test]
    fn valid_session_id_accepts_ids_rejects_traversal() {
        assert!(valid_session_id("abc12345-1234-5678-9abc-def012345678"));
        assert!(valid_session_id("sess-1"));
        assert!(valid_session_id("rollout.2026.jsonl_id")); // dots/underscores ok
        assert!(!valid_session_id(""));
        assert!(!valid_session_id("../../etc/passwd"));
        assert!(!valid_session_id(".."));
        assert!(!valid_session_id("a/b"));
        assert!(!valid_session_id("a\\b"));
        assert!(!valid_session_id("foo..bar")); // any `..` segment is refused
    }

    #[tokio::test]
    async fn get_transcript_with_traversal_id_is_rejected() {
        // `%2e%2e%2f…` decodes to `../…`. Whether the router refuses the encoded
        // separators (404) or the handler's id guard does (400), the request is
        // rejected with a 4xx and never reaches the filesystem. A plain id like
        // `sess-1` still 200s (see get_transcript_with_no_file_returns_empty).
        let (status, _body) = request(
            test_state(),
            get("/sessions/..%2f..%2f..%2f..%2fetc%2fpasswd/transcript"),
        )
        .await;
        assert!(status.is_client_error(), "got {status}");
        assert_ne!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn get_transcript_with_dotdot_segment_id_is_400() {
        // A single-segment id carrying `..` routes cleanly to the handler, so the
        // id guard itself is exercised and returns 400.
        let (status, body) = request(test_state(), get("/sessions/..evil/transcript")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, b"invalid session id");
    }

    #[tokio::test]
    async fn post_handoff_with_dotdot_segment_id_is_400() {
        let (status, body) = request(
            test_state(),
            post_json("/sessions/..evil/handoff", json!({ "no_persist": true })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, b"invalid session id");
    }
}
