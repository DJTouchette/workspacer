//! MCP transport adapter over the same in-memory capability runtime.
//! The catalog is the Go reference's schema, filtered to migrated handlers.
pub(crate) mod access;
pub use access::UntokenedAccess;
mod agent_rows;
mod assistant;
mod boards;
mod browser;
mod chat_schema;
mod config_save;
pub(crate) mod conversation;
mod fleet;
mod gate;
mod help;
mod hosts;
mod layouts;
mod legacy_sse;
mod manager_context;
mod pending;
mod plugin_catalog;
#[cfg(test)]
mod presentation;
mod project_status;
mod pull_request;
mod references;
mod respawn;
pub(crate) mod spawn;
mod tickets;
mod ui;
mod wire;
mod workflow_dispatch;
mod workflows;
use crate::{
    Handle,
    auth::{Scope, Store},
    client::Client,
};
use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult,
        ContentBlock as Content, Implementation, ListPromptsResult, ListResourceTemplatesResult,
        ListResourcesResult, ListToolsResult, PaginatedRequestParams, ServerCapabilities,
        ServerConfig, Tool,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone)]
struct Identity {
    token: String,
    scope: Scope,
    session_id: String,
    ephemeral: Option<access::Lease>,
    /// Launched with the shared memory: its catalog has those tools.
    memory: bool,
    /// Launched as the Lookout: its catalog says which tools to load at once.
    lookout: bool,
}
/// The credential record's mark of a session launched as the Lookout.
pub(crate) const LOOKOUT_RECORD_KEY: &str = "lookout";
#[derive(Clone)]
struct Adapter {
    upstream: Option<Arc<crate::provider_relay::UpstreamCaller>>,
    hub: Handle,
    plugins: Arc<plugin_catalog::Catalog>,
}
/// What a tool answers with.
enum Answer {
    /// The bus's JSON, sent as its text.
    Value(Value),
    /// Content the tool wrote itself: prose, or a picture.
    Blocks(Vec<Content>),
}
#[derive(Clone)]
struct Gate {
    policy: crate::server::policy::Policy,
    token: String,
    store: Option<PathBuf>,
    access: Arc<access::Policy>,
}
impl Identity {
    /// Whether this caller's catalog has the built-in tool `name`: the memory
    /// tools are only for a session launched with that memory, and cost the
    /// others nothing. The Lookout does without some ([`assistant`]).
    fn offers(&self, name: &str) -> bool {
        (self.memory || !method(name).is_some_and(|method| method.starts_with("memory.")))
            && (!self.lookout || assistant::offers(name))
    }
    async fn connection(
        &self,
        hub: &Handle,
        facade: bool,
        plugin: Option<&str>,
    ) -> anyhow::Result<crate::Connection> {
        if let Some(lease) = &self.ephemeral {
            let lease = if facade {
                lease.for_facade()
            } else {
                lease.clone()
            };
            let lease = plugin
                .map(|method| lease.for_plugin(method))
                .unwrap_or(lease);
            hub.connect_ephemeral_facade(lease).await
        } else if facade {
            hub.connect_facade(self.token.clone()).await
        } else {
            hub.connect_authenticated(self.token.clone(), false).await
        }
    }
}
impl Gate {
    fn resolve(&self, token: Option<String>) -> Option<Identity> {
        let Some(token) = token else {
            let lease = self.access.guest()?;
            return Some(Identity {
                token: String::new(),
                scope: lease.scope(),
                session_id: String::new(),
                ephemeral: Some(lease),
                memory: false,
                lookout: false,
            });
        };
        if token.is_empty() {
            return None;
        }
        if !self.token.is_empty() && crate::auth::credential_eq(&self.token, &token) {
            return Some(Identity {
                token,
                scope: Scope::Operator,
                session_id: String::new(),
                ephemeral: None,
                memory: false,
                lookout: false,
            });
        }
        if let Some(lease) = self.access.static_credential(&token) {
            return Some(Identity {
                token,
                scope: lease.scope(),
                session_id: String::new(),
                ephemeral: Some(lease),
                memory: false,
                lookout: false,
            });
        }
        if let Some(record) = self
            .store
            .as_ref()
            .and_then(|path| Store { path: path.clone() }.lookup(&token))
        {
            return Some(Identity {
                token,
                scope: record.scope()?,
                session_id: record
                    .label
                    .strip_prefix("session:")
                    .unwrap_or("")
                    .trim()
                    .into(),
                ephemeral: None,
                memory: record
                    .metadata
                    .contains_key(crate::services::workspace::memory::RECORD_KEY),
                lookout: record.metadata.get(LOOKOUT_RECORD_KEY) == Some(&Value::Bool(true)),
            });
        }
        None
    }
}

fn catalogs() -> &'static BTreeMap<String, Vec<Tool>> {
    static CATALOG: OnceLock<BTreeMap<String, Vec<Tool>>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../assets/mcp-effective-tools.json"))
            .expect("generated Rust MCP catalog")
    })
}
fn method(name: &str) -> Option<&'static str> {
    if ui::topic(name).is_some() {
        return Some("__facade.ui");
    }
    if workflows::op(name).is_some() {
        return Some("workflows.request");
    }
    Some(match name {
        "help" => "__facade.help",
        "chat_schema" => "__facade.chatSchema",
        "spawn_agent" => "launch.spawn",
        "notify_when" => "fleet.notifyWhen",
        "close_session" => "sessions.close",
        "list_orphans" => "sessions.orphans",
        "adopt_workers" => "sessions.reparent",
        "brief_append" => "briefs.append",
        "brief_archive" => "briefs.archive",
        "brief_check" => "briefs.check",
        "manager_context" => "workflows.request",
        "dispatch_workflow_step" => "launch.spawn",
        "respawn_with" => "launch.spawn",
        "project_status" => "git.status",
        "analytics_summary" => "analytics.summary",
        "analytics_recent" => "analytics.recent",
        "create_terminal" => "terminals.create",
        "open_terminal" => "terminals.open",
        "notify" => "notifications.post",
        "list_resumable_sessions" => "sessions.forDirectory",
        "set_approval_gate" => "sessions.gate",
        "list_dispatch_targets" => "fleet.dispatchTargets",
        "list_hosts" => "queue.targets",
        "get_snapshot" => "sessions.snapshot",
        "list_agents" => "sessions.snapshots",
        "get_conversation" => "sessions.conversation",
        "search_conversations" => "sessions.search",
        "list_snapshots" => "sessions.snapshots",
        "get_transcript" => "sessions.transcript",
        "get_host_cwd" => "fs.cwd",
        "read_file" => "fs.read",
        "write_file" => "fs.write",
        "list_dir" => "fs.listDir",
        "list_entries" => "fs.listEntries",
        "search_project" => "search.project",
        "get_config" => "config.get",
        "get_config_path" => "config.getPath",
        "save_config" => "config.save",
        "reload_config" => "config.reload",
        "list_profiles" => "profiles.list",
        "add_profile" => "profiles.add",
        "update_profile" => "profiles.update",
        "remove_profile" => "profiles.remove",
        "list_models" => "launch.models",
        "list_providers" => "launch.providers",
        "list_provider_models" => "launch.models",
        "list_layouts" => "layoutPresets.list",
        "save_layout" => "layoutPresets.save",
        "delete_layout" => "layoutPresets.delete",
        "list_saved_sessions" => "layoutPresets.list",
        "load_saved_session" => "layoutPresets.load",
        "save_saved_session" => "layoutPresets.save",
        "delete_saved_session" => "layoutPresets.delete",
        "list_library" => "library.list",
        "save_library" => "library.save",
        "remove_library" => "library.remove",
        "approve" => "sessions.approve",
        "signal" => "sessions.signal",
        "answer" => "sessions.answer",
        "send_message" => "sessions.sendMessage",
        "report_progress" => "fleet.reportProgress",
        "lookout_briefing" => "lookout.briefing",
        "lookout_recall" => "lookout.recall",
        "lookout_note" => "lookout.note",
        "lookout_forget" => "lookout.forget",
        "ask_peer_lookout" => "lookout.ask",
        "tell_peer_lookout" => "lookout.tell",
        "triage_lineage" => "lookout.triage",
        "catch_up_lineage" => "lookout.catchUp",
        "ask_fork" => "lookout.askFork",
        "react" => "lookout.react",
        "resume_session" => "lookout.resume",
        "list_skills" => "lookout.skills",
        "write_skill" => "lookout.skillWrite",
        "remove_skill" => "lookout.skillRemove",
        "write_job" => "lookout.jobWrite",
        "remove_own_job" => "lookout.jobRemove",
        "memory_note" => "memory.note",
        "memory_recall" => "memory.recall",
        "memory_forget" => "memory.forget",
        "set_model" => "sessions.setModel",
        "terminal_input" => "sessions.terminalInput",
        "terminal_resize" => "sessions.terminalResize",
        "list_jobs" => "jobs.list",
        "job_history" => "jobs.history",
        "propose_job" => "jobs.propose",
        "run_job" => "jobs.run",
        "remove_job" => "jobs.remove",
        name if boards::handles(name) => return boards::method(name),
        name if browser::handles(name) => return browser::method(name),
        name if pull_request::handles(name) => return pull_request::method(name),
        name if references::handles(name) => return references::method(name),
        name if tickets::handles(name) => return tickets::method(name),
        _ => return None,
    })
}
/// Migration diagnostics only: a mapped facade still needs its host handler
/// and behavioral tests. This performs no network or service startup.
pub fn migration_inventory() -> Value {
    let tools: Vec<_> = catalogs()
        .get("operator")
        .into_iter()
        .flatten()
        .map(|tool| json!({"name":tool.name,"method":method(&tool.name)}))
        .collect();
    let unmapped: Vec<_> = tools
        .iter()
        .filter(|tool| tool["method"].is_null())
        .map(|tool| tool["name"].clone())
        .collect();
    json!({"note":"Mapping coverage only; this is not runtime availability or behavior parity.","total":tools.len(),"mapped":tools.len()-unmapped.len(),"unmapped":unmapped,"tools":tools})
}
pub(crate) fn supports_owned_launch() -> bool {
    [
        "spawn_agent",
        "list_agents",
        "get_conversation",
        "send_message",
        "report_progress",
        "list_workflows",
    ]
    .iter()
    .all(|name| method(name).is_some())
}
/// Whether `session` is the hub's current Lookout (`lookout.status`), or
/// an error when the hub could not say. A session-less caller never is.
async fn lookout_check(client: &Client, session: &str) -> anyhow::Result<bool> {
    Ok(lookout_name(client, session).await?.is_some())
}
/// The assistant's display name when `session` is the hub's current Lookout.
async fn lookout_name(client: &Client, session: &str) -> anyhow::Result<Option<String>> {
    if session.is_empty() {
        return Ok(None);
    }
    let status = client
        .call_with_timeout(
            "lookout.status",
            json!({}),
            std::time::Duration::from_secs(5),
        )
        .await?;
    Ok((status["sessionId"] == session).then(|| {
        status["name"]
            .as_str()
            .unwrap_or(crate::services::shell::config::DEFAULT_LOOKOUT_NAME)
            .to_owned()
    }))
}
/// [`lookout_check`] for a path the Lookout must not take: an unknown
/// answer refuses (fails closed) with an error the caller may retry.
async fn not_the_lookout(client: &Client, session: &str, tool: &str) -> anyhow::Result<()> {
    lookout_refusal(lookout_check(client, session).await, tool)
}
fn lookout_refusal(check: anyhow::Result<bool>, tool: &str) -> anyhow::Result<()> {
    match check {
        Ok(false) => Ok(()),
        Ok(true) => anyhow::bail!(
            "as the user's assistant, write a job with write_job and remove one you wrote with remove_own_job"
        ),
        Err(error) => anyhow::bail!(
            "{tool}: the hub could not confirm who is calling ({error}); try again in a moment"
        ),
    }
}
fn identity(context: &RequestContext<RoleServer>) -> Result<Identity, ErrorData> {
    context
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|p| p.extensions.get::<Identity>())
        .cloned()
        .filter(|identity| {
            identity
                .ephemeral
                .as_ref()
                .is_none_or(|lease| lease.valid())
        })
        .ok_or_else(|| ErrorData::invalid_request("unauthorized", None))
}
impl ServerHandler for Adapter {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("workspacer", "0.1.0"))
    }
    fn get_tool(&self, name: &str) -> Option<Tool> {
        if method(name).is_none() {
            return self.plugins.tool(name).map(|entry| entry.0);
        }
        catalogs()["operator"]
            .iter()
            .find(|t| t.name == name)
            .cloned()
            .or_else(|| self.plugins.tool(name).map(|entry| entry.0))
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let identity = identity(&context)?;
        if !self.plugins.ready() {
            self.plugins
                .refresh(&self.hub)
                .await
                .map_err(|_| ErrorData::internal_error("plugin catalog unavailable", None))?;
        }
        let health = if let Some(upstream) = &self.upstream {
            if !upstream.connected() {
                return Err(ErrorData::internal_error(
                    "upstream facade unavailable",
                    None,
                ));
            }
            json!({})
        } else {
            self.hub
                .health()
                .await
                .map_err(|_| ErrorData::internal_error("hub unavailable", None))?
        };
        let registered = health["methodNames"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        // MCP 2026-07-28 requires both cache hints. rmcp's list defaults omit
        // them, unlike server/discover. Catalogs depend on caller identity and
        // live registrations, so never share or retain them across requests.
        let mut result = ListToolsResult::default()
            .with_ttl_ms(0)
            .with_cache_scope(CacheScope::Private);
        result.tools = catalogs()
            .get(identity.scope.name())
            .into_iter()
            .flatten()
            .filter(|tool| identity.offers(&tool.name))
            .filter(|tool| {
                matches!(tool.name.as_ref(), "help" | "chat_schema")
                    || ui::topic(&tool.name).is_some()
                    || method(&tool.name).is_some_and(|m| {
                        self.upstream.is_some() || registered.iter().any(|v| v == m)
                    })
            })
            .cloned()
            .collect();
        if identity.lookout {
            result.tools.iter_mut().for_each(assistant::present);
        }
        if identity.scope != Scope::Provider {
            result.tools.extend(self.plugins.tools());
        }
        Ok(result)
    }
    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult::default()
            .with_ttl_ms(0)
            .with_cache_scope(CacheScope::Private))
    }
    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::default()
            .with_ttl_ms(0)
            .with_cache_scope(CacheScope::Private))
    }
    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult::default()
            .with_ttl_ms(0)
            .with_cache_scope(CacheScope::Private))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let identity = identity(&context)?;
        let allowed = catalogs()
            .get(identity.scope.name())
            .is_some_and(|tools| tools.iter().any(|tool| tool.name == request.name))
            && identity.offers(&request.name);
        let resolved = method(&request.name)
            .filter(|_| allowed)
            .map(|method| (method.to_owned(), false))
            .or_else(|| {
                (identity.scope != Scope::Provider)
                    .then(|| self.plugins.tool(&request.name))
                    .flatten()
                    .map(|(_, method)| (method, true))
            });
        let Some((method, plugin)) = resolved else {
            return Err(ErrorData::invalid_params(
                "unknown or unavailable tool",
                None,
            ));
        };
        let mut params = Value::Object(request.arguments.unwrap_or_default());
        if let Some(tool) = self.get_tool(&request.name) {
            let validator = jsonschema::validator_for(&Value::Object((*tool.input_schema).clone()))
                .map_err(|_| ErrorData::internal_error("tool schema is unavailable", None))?;
            if let Err(error) = validator.validate(&params) {
                return Ok(CallToolResult::error(vec![Content::text(format!(
                    "invalid tool arguments: {error}"
                ))])
                .into());
            }
        }
        if !plugin {
            wire::project(&request.name, &mut params);
        }
        if request.name == "save_config"
            && let Some(path) = config_save::invalid_wholesale(&params)
        {
            return Ok(CallToolResult::error(vec![Content::text(format!(
                    "save_config refused: {path} is REPLACED wholesale and must be a JSON object. Nothing was written. Send the full map to retain, or {{}} to empty it."
                ))]).into());
        }
        if request.name == "help" {
            let tools = self.list_tools(None, context).await?.tools;
            return Ok(CallToolResult::success(vec![Content::text(help::render(
                identity.scope.name(),
                &tools,
                params["topic"].as_str().unwrap_or(""),
            ))])
            .into());
        }
        if request.name == "chat_schema" {
            return Ok(match chat_schema::render(params["kind"].as_str()) {
                Ok(text) => CallToolResult::success(vec![Content::text(text)]),
                Err(error) => CallToolResult::error(vec![Content::text(error)]),
            }
            .into());
        }
        if let Some(event) = ui::event(&request.name, &params) {
            let mut connection =
                identity
                    .connection(&self.hub, false, None)
                    .await
                    .map_err(|_| {
                        ErrorData::invalid_request("tool credential is no longer authorized", None)
                    })?;
            if !connection.recv().await.is_some_and(|hello| {
                hello.op == "hello" && matches!(hello.scope.as_str(), "triage" | "operator")
            }) {
                return Err(ErrorData::invalid_request(
                    "UI actions require triage or operator authority",
                    None,
                ));
            }
            let published = if let Some(upstream) = &self.upstream {
                match upstream.client().await {
                    Ok(client) => client.publish(event).await,
                    Err(error) => Err(error),
                }
            } else {
                self.hub.publish_wait(event).await
            };
            let result = match published {
                Ok(()) => CallToolResult::success(vec![Content::text("ok")]),
                Err(error) => CallToolResult::error(vec![Content::text(error.to_string())]),
            };
            return Ok(result.into());
        }
        let progress = request.name == "report_progress";
        // The Lookout's tools answer only the current Lookout, named here from
        // the session credential (never the agent's own claim); a Peer tool's
        // `hub` goes to the local handler, which applies the one-hop and tell
        // guards before it routes.
        let lookout = method.starts_with("lookout.");
        // An agent's message never reads as the user's own (the Lookout's
        // "Since you last looked" goes only on the user's).
        let stamped =
            progress || lookout || request.name == "send_message" || method.starts_with("memory.");
        if stamped {
            params
                .as_object_mut()
                .unwrap()
                .retain(|key, _| !key.eq_ignore_ascii_case("callerSessionId"));
            if !identity.session_id.is_empty() || !request.name.eq("send_message") {
                params["callerSessionId"] = identity.session_id.clone().into();
            }
        }
        let delegated_send = request.name == "send_message" && !identity.session_id.is_empty();
        let workflow = workflows::op(&request.name).is_some();
        let spawning = request.name == "spawn_agent";
        let manager_context = request.name == "manager_context";
        let dispatching = request.name == "dispatch_workflow_step";
        let respawning = request.name == "respawn_with";
        if spawning && identity.lookout {
            assistant::spawn_defaults(&mut params);
        }
        if spawning && let Err(error) = spawn::prepare(&mut params, &identity.session_id) {
            return Ok(CallToolResult::error(vec![Content::text(error.to_string())]).into());
        }
        let compact = workflow && params["compact"] == true;
        if workflow
            && let Err(error) = workflows::prepare(&request.name, &mut params, &identity.session_id)
        {
            return Ok(CallToolResult::error(vec![Content::text(error)]).into());
        }
        let conversation = request.name == "get_conversation";
        let files = if conversation {
            match conversation::changed_files(&mut params) {
                Ok(files) => files,
                Err(error) => {
                    return Ok(CallToolResult::error(vec![Content::text(error)]).into());
                }
            }
        } else {
            false
        };
        let kinds = if conversation {
            match conversation::of_kinds(&mut params) {
                Ok(kinds) => kinds,
                Err(error) => {
                    return Ok(CallToolResult::error(vec![Content::text(error)]).into());
                }
            }
        } else {
            None
        };
        // The files and a subagent's chat have methods of their own.
        let method = if files {
            workspacer_kernel::methods::SESSIONS_CHANGED_FILES.into()
        } else if conversation && params["agentId"].as_str().is_some_and(|id| !id.is_empty()) {
            workspacer_kernel::methods::SESSIONS_SUBAGENT_CONVERSATION.into()
        } else {
            method
        };
        let last_message = conversation && params["lastMessage"] == true;
        let text_only = conversation && params["textOnly"] == true;
        let session = params["sessionId"].clone();
        // `limit` counts what the caller gets back, so for `textOnly` it is
        // applied after the tool calls are gone; one message needs none.
        let newest = (text_only && !last_message)
            .then(|| params["limit"].as_u64())
            .flatten();
        if conversation {
            params.as_object_mut().unwrap().remove("lastMessage");
            params.as_object_mut().unwrap().remove("textOnly");
            if last_message || text_only {
                params.as_object_mut().unwrap().remove("limit");
            }
        }
        if request.name == "search_conversations" {
            params["linked"] = true.into();
        }
        let include_ended = request.name == "list_agents"
            && params
                .as_object_mut()
                .and_then(|params| params.remove("includeEnded"))
                == Some(Value::Bool(true));
        if request.name == "answer"
            && let Err(error) = pending::answer_kinds(&mut params)
        {
            return Ok(CallToolResult::error(vec![Content::text(error)]).into());
        }
        // A watch an agent arms wakes that agent, unless it names another.
        if request.name == "notify_when"
            && !identity.session_id.is_empty()
            && params["notifySessionId"].is_null()
        {
            params["notifySessionId"] = identity.session_id.clone().into();
        }
        let fleet = matches!(request.name.as_ref(), "list_agents" | "list_snapshots");
        let routed = matches!(
            request.name.as_ref(),
            "get_snapshot"
                | "get_transcript"
                | "get_conversation"
                | "approve"
                | "signal"
                | "answer"
                | "send_message"
                | "set_model"
                | "spawn_agent"
                | "close_session"
        );
        let method = if routed && let Some(peer) = params["hub"].as_str().filter(|s| !s.is_empty())
        {
            format!("hub:{peer}/{method}")
        } else {
            method
        };
        if routed {
            params.as_object_mut().unwrap().remove("hub");
        }
        // Scope is revalidated while opening this connection, not trusted from
        // an earlier initialize request or a user-supplied session identifier.
        let result = async {
            if let Some(lease) = &identity.ephemeral {
                anyhow::ensure!(lease.valid(), "facade access policy changed");
                let lease = if spawning || workflow || manager_context || dispatching || respawning
                {
                    lease.for_facade()
                } else {
                    lease.clone()
                };
                let bare = method
                    .strip_prefix("hub:")
                    .and_then(|name| name.split_once('/').map(|(_, method)| method))
                    .unwrap_or(&method);
                params = crate::admission::sanitize(&lease.identity()?, bare, params)?;
                if plugin {
                    anyhow::ensure!(
                        lease.for_plugin(&method).allows_plugin(&method),
                        "plugin method requires authenticated host authority"
                    );
                }
            }
            let _upstream_authorization;
            let client = if let Some(upstream) = &self.upstream {
                let mut connection = identity.connection(&self.hub, false, None).await?;
                anyhow::ensure!(
                    connection.recv().await.is_some_and(
                        |hello| hello.op == "hello" && hello.scope == identity.scope.name()
                    ),
                    "tool credential changed or is no longer authorized"
                );
                _upstream_authorization = Some(connection);
                upstream.client().await?
            } else {
                _upstream_authorization = None;
                if identity.ephemeral.is_some() {
                    Client::from_connection(
                        identity
                            .connection(
                                &self.hub,
                                spawning
                                    || workflow
                                    || manager_context
                                    || dispatching
                                    || respawning,
                                plugin.then_some(method.as_str()),
                            )
                            .await?,
                    )
                } else if spawning
                    || workflow
                    || manager_context
                    || dispatching
                    || respawning
                    || delegated_send
                {
                    // An agent's send_message carries its stamped session
                    // over the facade's delegated connection: the bus drops
                    // a callerSessionId from the session credential itself.
                    Client::from_connection(identity.connection(&self.hub, true, None).await?)
                } else {
                    let mut connection = identity.connection(&self.hub, false, None).await?;
                    if plugin || progress || lookout || method.starts_with("jobs.") {
                        // Explicit facade delegation: plugin tools use their declared
                        // namespace; progress carries the authenticated session label;
                        // jobs expose propose/run/remove but no enable/upsert tool.
                        // Re-check the current credential before using the host.
                        anyhow::ensure!(
                            connection
                                .recv()
                                .await
                                .is_some_and(|hello| hello.op == "hello"
                                    && if plugin || progress || method == "lookout.briefing" {
                                        matches!(
                                            hello.scope.as_str(),
                                            "view" | "triage" | "operator"
                                        )
                                    } else {
                                        hello.scope == "operator"
                                    }),
                            "tool credential is no longer authorized"
                        );
                        Client::connect(&self.hub).await?
                    } else {
                        Client::from_connection(connection)
                    }
                }
            };
            if browser::handles(&request.name) {
                return browser::call(&client, &request.name, params, &identity.session_id)
                    .await
                    .map(Answer::Blocks);
            }
            if boards::handles(&request.name) {
                return boards::call(&client, &request.name, params, &identity.session_id)
                    .await
                    .map(Answer::Blocks);
            }
            let value = if request.name == "set_approval_gate" {
                gate::call(&client, params.clone()).await?
            } else if request.name == "project_status" {
                project_status::call(&client, params.clone()).await?
            } else if layouts::handles(&request.name) {
                layouts::call(&client, &request.name, params.clone()).await?
            } else if pull_request::handles(&request.name) {
                pull_request::call(&client, &request.name, params.clone(), &identity.session_id)
                    .await?
            } else if references::handles(&request.name) {
                references::call(&client, &request.name, params.clone(), &identity.session_id)
                    .await?
            } else if tickets::handles(&request.name) {
                tickets::call(&client, &request.name, params.clone(), &identity.session_id).await?
            } else if request.name == "list_hosts" {
                hosts::call(&client, params.clone()).await?
            } else if respawning {
                respawn::call(&client, params.clone(), &identity.session_id).await?
            } else if dispatching {
                workflow_dispatch::call(&client, params.clone(), &identity.session_id).await?
            } else if manager_context {
                manager_context::call(&client, params.clone(), &identity.session_id).await?
            } else if matches!(method.as_str(), "jobs.propose" | "jobs.remove") {
                // The assistant writes and removes only its own jobs, which
                // never launch wider than it could itself (write_job,
                // remove_own_job); a proposal from propose_job would not be
                // marked as its own. Fails closed: when the hub cannot say
                // whether this is the Lookout, the call is refused.
                not_the_lookout(&client, &identity.session_id, &request.name).await?;
                client
                    .call_with_timeout(
                        &method,
                        params.clone(),
                        crate::protocol::provider_timeout(
                            &method,
                            std::time::Duration::from_secs(30),
                        ),
                    )
                    .await?
            } else if spawning {
                // Sessions the Lookout starts belong to the user, not to it.
                // This hub's launcher drops the claim itself, and for one on a
                // linked machine its dispatch does: both need it to know who
                // asked.
                spawn::call(&client, &method, params.clone()).await?
            } else {
                let stopped = if identity.lookout
                    && method == "sessions.close"
                    && let Some(id) = params["sessionId"].as_str()
                {
                    assistant::stop(&client, id).await?
                } else {
                    false
                };
                if pending::handles(&request.name) {
                    pending::named(&client, &request.name, &method, &params).await?;
                }
                // A linked machine drops the stamp that names the sender, so
                // the assistant's message carries its name from here.
                if delegated_send
                    && method.starts_with("hub:")
                    && let Ok(Some(name)) = lookout_name(&client, &identity.session_id).await
                    && let Some(text) = params["text"].as_str().filter(|text| !text.is_empty())
                {
                    params["text"] = format!(
                        "{}{text}",
                        workspacer_kernel::agent_message::assistant_message_header(
                            &identity.session_id,
                            &format!("{name} on a linked machine"),
                        )
                    )
                    .into();
                }
                // An agent's message (stamped with its session) never
                // starts the Lookout's fresh conversation, only the user's
                // own does: it keeps the base budget the hub holds every
                // delivery to.
                let budget = if delegated_send && method == "sessions.sendMessage" {
                    crate::protocol::CALL_BUDGET
                } else {
                    crate::protocol::provider_timeout(&method, crate::protocol::CALL_BUDGET)
                };
                let mut value = client
                    .call_with_timeout(&method, params.clone(), budget)
                    .await
                    .map_err(|error| match files {
                        true => conversation::files_error(&method, error),
                        false => error,
                    })?;
                if stopped {
                    crate::services::sessions::agent_ops::stopped_first(&mut value);
                }
                value
            };
            let empty = files && value["seq"] == 0;
            let mut value = value;
            if empty {
                conversation::no_files(&client, &method, &session, &mut value).await?;
            }
            // A place kept from before its engine counted the conversation as
            // it does now: what came since cannot be told from it.
            let since = params["sinceSeq"].as_u64();
            let lost = conversation
                && !empty
                && since.is_some_and(|since| value["seq"].as_u64().is_some_and(|seq| seq < since));
            let value = if lost {
                if let Some(params) = params.as_object_mut() {
                    params.remove("sinceSeq");
                }
                client.call(&method, params.clone()).await?
            } else {
                value
            };
            let (value, missing) = if fleet {
                fleet::merge(&client, &method, params, value).await
            } else {
                (value, Vec::new())
            };
            let value = if request.name == "list_agents" {
                agent_rows::overview(value, include_ended, &identity.session_id, identity.lookout)
            } else {
                value
            };
            let value = if compact {
                workflows::compact(value)
            } else {
                value
            };
            let mut value = match &kinds {
                Some(kinds) => kinds.answer(value),
                None => conversation::reduce(value, last_message, text_only, newest),
            };
            if lost {
                let note = "sinceSeq is past the end of this conversation, which was counted anew since: this answer is not limited to what came after it. Go on from this seq.";
                conversation::add_note(&mut value, note);
            }
            if last_message && value["seq"].is_u64() {
                conversation::fell_short(&client, &method, &session, &mut value).await;
            }
            if !missing.is_empty() {
                let missing = format!(
                    "Not in this list, because they do not answer now: the agents on {}.",
                    missing.join(", ")
                );
                let list = [value.to_string(), missing].map(Content::text);
                return Ok(Answer::Blocks(list.into()));
            }
            Ok::<_, anyhow::Error>(Answer::Value(value))
        }
        .await;
        let result = match result {
            Ok(Answer::Blocks(blocks)) => CallToolResult::success(blocks),
            Ok(Answer::Value(value)) if dispatching && value["ok"] == false => {
                CallToolResult::error(vec![Content::text(value.to_string())])
            }
            Ok(Answer::Value(value)) => {
                CallToolResult::success(vec![Content::text(if value.is_null() {
                    "ok".into()
                } else {
                    value.to_string()
                })])
            }
            Err(error) => CallToolResult::error(vec![Content::text(error.to_string())]),
        };
        Ok(result.into())
    }
}

async fn authenticate(State(gate): State<Gate>, mut request: Request, next: Next) -> Response {
    let local = request
        .extensions()
        .get::<axum::extract::ConnectInfo<crate::server::policy::Socket>>()
        .and_then(|socket| socket.0.local);
    if !gate.policy.host(request.headers(), local) || !gate.policy.origin(request.headers(), local)
    {
        return (StatusCode::FORBIDDEN, "host or origin not allowed").into_response();
    }
    let query = request.uri().query().and_then(|q| {
        url::form_urlencoded::parse(q.as_bytes())
            .find(|(key, _)| key == "t")
            .map(|(_, v)| v.into_owned())
    });
    let token = request
        .headers()
        .get("authorization")
        .map(|header| {
            header
                .to_str()
                .ok()
                .and_then(|h| h.strip_prefix("Bearer "))
                .unwrap_or("")
                .to_owned()
        })
        .or(query);
    let Some(identity) = gate.resolve(token) else {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    };
    request.extensions_mut().insert(identity);
    if request.method() == axum::http::Method::POST {
        let (parts, body) = request.into_parts();
        let bytes = match axum::body::to_bytes(body, 64 * 1024 * 1024).await {
            Ok(bytes) => bytes,
            Err(_) => {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "request body unavailable or too large",
                )
                    .into_response();
            }
        };
        request = Request::from_parts(parts, axum::body::Body::from(bytes));
    }
    next.run(request).await
}

// Its one caller (the runtime) hands over eight independent handles; a
// struct would only rename them.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve(
    listener: tokio::net::TcpListener,
    hub: Handle,
    token: String,
    store: Option<PathBuf>,
    ready: Arc<AtomicBool>,
    trusted_hosts: Vec<String>,
    upstream: Option<Arc<crate::provider_relay::UpstreamCaller>>,
    access: Arc<access::Policy>,
) -> anyhow::Result<()> {
    struct ReadyGuard(Arc<AtomicBool>);
    impl Drop for ReadyGuard {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let _ready_guard = ReadyGuard(ready.clone());
    let address = listener.local_addr()?;
    let policy = crate::server::policy::Policy::new(address.ip(), &trusted_hosts)?;
    let plugins = Arc::new(plugin_catalog::Catalog::with_readiness(
        ready,
        upstream.clone(),
    ));
    let adapter = Adapter {
        hub: hub.clone(),
        plugins: plugins.clone(),
        upstream: upstream.clone(),
    };
    let legacy = legacy_sse::LegacySse::new(
        adapter.clone(),
        Gate {
            token: token.clone(),
            store: store.clone(),
            policy: policy.clone(),
            access: access.clone(),
        },
    );
    let service = StreamableHttpService::new(
        move || Ok(adapter.clone()),
        Arc::new(LocalSessionManager::default()),
        // Our outer socket-aware policy and authenticated gate validate Host
        // and Origin for all MCP transports. RMCP's static loopback-only Host
        // allowlist would independently reject an explicitly trusted proxy.
        StreamableHttpServerConfig::default()
            .disable_allowed_hosts()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    let router = Router::new()
        .nest_service("/mcp", service)
        .merge(legacy.router())
        .layer(middleware::from_fn_with_state(
            Gate {
                token,
                store,
                policy: policy.clone(),
                access,
            },
            authenticate,
        ));
    // Keep the existing facade identity and report the actual hub endpoint;
    // the transport field identifies how this adapter reaches that hub.
    let catalog_hub = hub.clone();
    let health_catalog = plugins.clone();
    let health=Router::new().route("/health",axum::routing::get(move ||{let hub=hub.clone();let upstream=upstream.clone();let plugins=health_catalog.clone();async move{
        let launch_ready=hub.health().await.ok().is_some_and(|health|health["launchReady"]==true);
        let hub_bus_url=if let Some(upstream)=&upstream{Some(upstream.url().to_owned())}else{match *hub.status().borrow(){crate::Status::Ready{address:Some(address),..}=>{let address=crate::net_address::dial_addr(address);Some(format!("ws://{address}/bus"))},_=>None}};
        axum::Json(json!({"status":"ok","service":"workspacer-mcp-facade","implementation":"rust","hubConnected":upstream.as_ref().map(|upstream|upstream.connected()).unwrap_or_else(||matches!(*hub.status().borrow(),crate::Status::Ready {..})),"pluginCatalogReady":plugins.ready(),"launchReady":launch_ready,"listenAddr":address.to_string(),"hubBusUrl":hub_bus_url,"hubTransport":if upstream.is_some(){"websocket"}else{"embedded"},"hubUrl":hub_bus_url.as_deref().unwrap_or("in-process"),"migrationComplete":crate::MIGRATION_COMPLETE})).into_response()
    }}));
    let router = router.merge(health).layer(middleware::from_fn_with_state(
        policy,
        crate::server::policy::guard,
    ));
    let result = tokio::select! {
        result = axum::serve(listener, router.into_make_service_with_connect_info::<crate::server::policy::Socket>()).tcp_nodelay(true) => result.map_err(anyhow::Error::from),
        result = plugins.run(catalog_hub) => result.and_then(|_|Err(anyhow::anyhow!("plugin catalog observer stopped"))),
    };
    legacy.shutdown().await;
    result
}

#[cfg(test)]
mod lookout_refusal_tests {
    use super::lookout_refusal;

    #[test]
    fn the_lookouts_job_tools_fail_closed() {
        assert!(lookout_refusal(Ok(false), "propose_job").is_ok());
        let error = lookout_refusal(Ok(true), "propose_job")
            .unwrap_err()
            .to_string();
        assert!(error.contains("write_job"), "{error}");
        // The hub could not say (lookout.status timed out): refused, retryable.
        let error = lookout_refusal(Err(anyhow::anyhow!("timed out")), "remove_job")
            .unwrap_err()
            .to_string();
        assert!(error.contains("could not confirm"), "{error}");
        assert!(error.contains("try again"), "{error}");
    }
}

#[cfg(test)]
mod agent_timeout_tests {
    use super::{catalogs, method, pull_request};

    /// The agent's CLI must outwait the hub, or a launch it was told had
    /// failed happens anyway. Every tool's own budget, and up to five plain
    /// calls around it (a respawn reads the old session first), fits in what
    /// the CLIs are told to wait.
    #[test]
    fn an_agents_cli_waits_longer_than_any_tool_takes() {
        let waits = std::time::Duration::from_secs(workspacer_kernel::AGENT_TOOL_SECONDS);
        let around = crate::protocol::CALL_BUDGET * 5;
        let mut names: Vec<_> = catalogs().values().flatten().map(|t| &*t.name).collect();
        names.sort_unstable();
        names.dedup();
        assert!(names.contains(&"spawn_agent") && names.contains(&"browser_open"));
        for name in names {
            let Some(called) = method(name) else { continue };
            for called in [called.to_owned(), format!("hub:peer/{called}")] {
                let budget =
                    crate::protocol::provider_timeout(&called, crate::protocol::CALL_BUDGET);
                assert!(budget + around <= waits, "{name} ({called}): {budget:?}");
            }
        }
        for own in [
            pull_request::CREATE_TIMEOUT,
            crate::services::browser::Tuning::default().ask_wait,
        ] {
            assert!(own + around <= waits, "{own:?}");
        }
    }
}
