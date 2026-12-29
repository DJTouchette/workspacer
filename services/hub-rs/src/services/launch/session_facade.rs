//! Lifecycle-bound facade credentials and provider injection. Configured facade
//! readiness is verified for every launch; a migration-only listener is refused.
use crate::auth;
use crate::services::{
    launch::agent_lifecycle::{LaunchPreparation, Operation},
    launch::spawn_plan::Plan,
    platform::atomic_json,
    workspace::memory::{self, Memory},
};
use anyhow::{Result, bail};
use base64::Engine;
use rand::RngCore;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};

/// The Workspacer session a process runs in, for a `workspacer` command an
/// agent starts. Names nothing secret; see [`SessionFacade::identify`].
pub const SESSION_ID_ENV: &str = "WORKSPACER_SESSION_ID";
/// The bus address of the hub that runs it.
pub const HUB_URL_ENV: &str = "WORKSPACER_HUB_URL";
/// The scoped token store holding its credential (`session:<id>`). Not called
/// a token: Codex keeps variables so named from the commands it runs.
pub const ACCESS_FILE_ENV: &str = "WORKSPACER_SESSION_ACCESS_FILE";

pub enum Readiness {
    /// The owning host deliberately has no Workspacer facade listener.
    Disabled,
    /// Compatibility with a separately owned production facade.
    Legacy,
    /// An owned Rust listener, proven through its in-process actor rather than
    /// trusting an HTTP responder to assert migration/launch capabilities.
    OwnedRust(crate::Handle),
}
pub struct SessionFacade {
    pub endpoint: Option<url::Url>,
    pub expected_hub: String,
    pub readiness: Readiness,
    pub tokens: PathBuf,
    pub directory: PathBuf,
    pub home: PathBuf,
    /// Additional trusted launch contract. Built-in skill pointers and manager
    /// doctrine are composed per session, never inferred from permission grants.
    pub instructions: String,
    /// The projects' shared notes, for launches that take them
    /// ([`Plan::shared_memory`]).
    pub memory: Option<Arc<Memory>>,
}
impl SessionFacade {
    async fn ready(&self) -> Result<()> {
        let endpoint = self
            .endpoint
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("configured facade has no endpoint"))?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
        {
            bail!("invalid facade endpoint");
        }
        if let Readiness::OwnedRust(hub) = &self.readiness {
            let status = hub.status().borrow().clone();
            let crate::Status::Ready {
                mcp_address: Some(address),
                ..
            } = status
            else {
                bail!("owned facade runtime is not ready");
            };
            let ip = match endpoint.host() {
                Some(url::Host::Ipv4(ip)) => std::net::IpAddr::V4(ip),
                Some(url::Host::Ipv6(ip)) => std::net::IpAddr::V6(ip),
                _ => bail!("owned facade requires its bound IP address"),
            };
            if endpoint.scheme() != "http"
                || std::net::SocketAddr::new(ip, endpoint.port_or_known_default().unwrap_or(0))
                    != crate::net_address::dial_addr(address)
                || endpoint.path() != "/mcp"
                || endpoint.query().is_some()
                || endpoint.fragment().is_some()
            {
                bail!("owned facade endpoint differs from its bound listener");
            }
            let health = tokio::time::timeout(Duration::from_millis(1200), hub.health())
                .await
                .map_err(|_| anyhow::anyhow!("owned facade readiness timed out"))??;
            if health["status"] != "ok" || health["launchReady"] != true {
                bail!("owned facade launch capabilities are not ready");
            }
            return Ok(());
        }
        let mut url = endpoint.clone();
        url.set_path("/health");
        url.set_query(None);
        url.set_fragment(None);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(1200))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        // Readiness is a public, nonsecret endpoint. Never disclose the host
        // bearer to a listener whose identity has not yet been established.
        let response = client.get(url).send().await?;
        if response.status() != reqwest::StatusCode::OK {
            bail!("configured facade health returned {}", response.status());
        }
        let health: Value = response.json().await?;
        let listen = &endpoint[url::Position::BeforeHost..url::Position::AfterPort];
        if health["status"] != "ok"
            || health["service"] != "workspacer-mcp-facade"
            || health["hubConnected"] != true
            || health["pluginCatalogReady"] != true
            || health["listenAddr"] != listen
            || (!self.expected_hub.is_empty() && health["hubUrl"] != self.expected_hub)
        {
            bail!("configured facade is not ready or does not match the expected hub");
        }
        Ok(())
    }
    /// A fresh bearer, not yet valid: [`Self::mint`] records it.
    fn bearer() -> Result<String> {
        let mut bytes = [0; 24];
        rand::rngs::OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| anyhow::anyhow!("credential random source unavailable"))?;
        Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
    }
    /// Tell the session's own commands who they are, so `workspacer` run by
    /// the agent acts as this session: its id, its hub, and the store its
    /// credential is recorded in. None of them is a secret.
    fn identify(&self, plan: &mut Plan) -> Result<()> {
        let Readiness::OwnedRust(hub) = &self.readiness else {
            return Ok(());
        };
        let crate::Status::Ready {
            address: Some(address),
            ..
        } = hub.status().borrow().clone()
        else {
            return Ok(());
        };
        let tokens = std::path::absolute(&self.tokens)?;
        let session = plan.session_id.clone();
        if !plan.request["env"].is_object() {
            plan.request["env"] = json!({});
        }
        let env = &mut plan.request["env"];
        env[SESSION_ID_ENV] = json!(session);
        env[HUB_URL_ENV] = json!(format!(
            "ws://{}/bus",
            crate::net_address::dial_addr(address)
        ));
        env[ACCESS_FILE_ENV] = json!(tokens.to_string_lossy());
        Ok(())
    }
    /// The project and opening notes this launch takes, if it takes the shared
    /// memory. When they cannot be had it keeps its Provider's own.
    async fn shared_memory(&self, plan: &Plan, cwd: &std::path::Path) -> Option<(String, String)> {
        if !plan.shared_memory || plan.isolated || plan.metadata["lookout"] == true {
            return None;
        }
        let memory = self.memory.as_ref()?;
        match memory.opening(cwd).await {
            Ok(opening) => Some(opening),
            Err(error) => {
                tracing::warn!(session = %plan.session_id, %error, "launching without the shared memory");
                None
            }
        }
    }
    fn mint(
        &self,
        plan: &Plan,
        project: Option<&str>,
        generation: &str,
        token: &str,
    ) -> Result<()> {
        let label = format!("session:{}", plan.session_id);
        auth::update_records(&self.tokens, |records| {
            records.retain(|r| r.label != label);
            let mut record = auth::Record {
                token: token.to_owned(),
                scope: "operator".into(),
                label,
                created: crate::protocol::now(),
                ..Default::default()
            };
            record
                .metadata
                .insert("generation".into(), json!(generation));
            record.metadata.insert("plugins".into(), json!(["*"]));
            if plan.metadata["isWakeTarget"] == true {
                record.metadata.insert("role".into(), json!("manager"));
            }
            if plan.metadata["lookout"] == true {
                record
                    .metadata
                    .insert(crate::mcp::LOOKOUT_RECORD_KEY.into(), json!(true));
            }
            // What `memory.*` lets this session touch, and why its MCP
            // catalog has the memory tools.
            if let Some(project) = project {
                let access = memory::Access {
                    project: project.to_owned(),
                    provider: plan.provider.clone(),
                };
                record
                    .metadata
                    .insert(memory::RECORD_KEY.into(), serde_json::to_value(access)?);
            }
            records.push(record);
            Ok(())
        })
    }
}
/// What a session that reads what strangers wrote may call without asking: it
/// reads the pull request or the ticket it works on, and tells of its own work.
/// Not every tool marked read-only: `read_file` opens any path.
const UNASKED_TOOLS: &[&str] = &[
    "help",
    "pull_request",
    "get_ticket",
    "search_tickets",
    "session_references",
    "report_progress",
    "link_pull_request",
];
impl LaunchPreparation for SessionFacade {
    fn sweep<'a>(&'a self, live: &'a std::collections::BTreeSet<String>) -> Operation<'a, ()> {
        Box::pin(async move {
            if matches!(self.readiness, Readiness::Disabled) && !self.tokens.try_exists()? {
                return Ok(());
            }
            auth::update_records(&self.tokens, |records| {
                records.retain(|record| {
                    record
                        .label
                        .strip_prefix("session:")
                        .is_none_or(|id| live.contains(id))
                });
                Ok(())
            })
        })
    }
    fn prepare<'a>(&'a self, plan: &'a mut Plan, generation: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            if plan.session_id.is_empty()
                || matches!(plan.session_id.as_str(), "." | "..")
                || !plan
                    .session_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            {
                bail!("invalid session identifier");
            }
            if generation.is_empty() {
                bail!("launch generation is required");
            }
            let enabled = !matches!(self.readiness, Readiness::Disabled);
            if enabled {
                self.ready().await?;
            }
            let cwd = std::path::PathBuf::from(
                plan.request["cwd"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("launch requires cwd"))?,
            );
            let library = crate::services::workspace::library::Library::new(
                self.directory
                    .parent()
                    .ok_or_else(|| anyhow::anyhow!("session MCP directory has no config parent"))?
                    .to_owned(),
            );
            let selected = library.selected_mcp(&cwd, &plan.mcp_item_ids, !plan.isolated)?;
            let token = if enabled { Some(Self::bearer()?) } else { None };
            if enabled {
                self.identify(plan)?;
            }
            // Its tools come with the facade, so not without it.
            let (project, notes) = match enabled {
                true => self.shared_memory(plan, &cwd).await,
                false => None,
            }
            .unzip();
            // A session that reads what strangers wrote: this hub's tools can
            // start agents, message others and read any file, so all but
            // [`UNASKED_TOOLS`] ask, as do the library's servers.
            let ask = plan.metadata["settings"]["toolsAsk"] == true;
            // Claude reads its MCP servers from a per-session file.
            let mut allowed = vec![];
            let config = if plan.provider == "claude" {
                let mut servers = json!({});
                if let Some(token) = &token {
                    servers["workspacer"] = json!({"type":"http","url":self.endpoint.as_ref().unwrap().as_str(),"headers":{"Authorization":format!("Bearer {token}")},"timeout":workspacer_kernel::AGENT_TOOL_SECONDS*1000});
                    if ask {
                        let tools = UNASKED_TOOLS.iter();
                        allowed.extend(tools.map(|tool| format!("mcp__workspacer__{tool}")));
                    } else {
                        allowed.push("mcp__workspacer".to_string());
                    }
                }
                for (id, config) in &selected {
                    servers[id] = config.clone();
                    if !ask {
                        allowed.push(format!("mcp__{id}"));
                    }
                }
                servers
                    .as_object()
                    .is_some_and(|all| !all.is_empty())
                    .then(|| {
                        (
                            self.directory.join(format!("{}.json", plan.session_id)),
                            json!({"mcpServers":servers}),
                        )
                    })
            } else {
                None
            };
            // The role's skills, and the user's own, ride the same readiness
            // gate as the facade they drive: Claude gets `--plugin-dir`,
            // Codex `skill_roots`. The Lookout (set by `lookout_role` before
            // preparation) gets its own plugin.
            //
            // Skill preparation, the credential record and the MCP file are
            // independent file work (two of them an fsync each), so they run
            // side by side. Scoped threads inside one blocking section: all
            // three have finished before this returns, so a launch that is
            // abandoned here can never record a credential afterwards.
            let prepared = &*plan;
            let (launch, minted, written) = crate::services::platform::blocking(|| {
                std::thread::scope(|scope| {
                    let launch = enabled.then(|| {
                        scope.spawn(|| {
                            crate::services::launch::launch_instructions::launch(
                                &prepared.session_id,
                                &prepared.provider,
                                &cwd,
                                &self.home,
                                if prepared.metadata["lookout"] == true {
                                    crate::services::launch::launch_instructions::SkillRole::Lookout
                                } else if prepared.metadata["isWakeTarget"] == true {
                                    crate::services::launch::launch_instructions::SkillRole::Manager
                                } else {
                                    crate::services::launch::launch_instructions::SkillRole::Ordinary
                                },
                            )
                        })
                    });
                    let written = config
                        .as_ref()
                        .map(|(path, document)| scope.spawn(|| atomic_json(path, document, true)));
                    let minted = token.as_deref().map_or(Ok(()), |token| {
                        self.mint(prepared, project.as_deref(), generation, token)
                    });
                    let panicked = || anyhow::anyhow!("launch preparation panicked");
                    (
                        launch.map(|work| work.join().map_err(|_| panicked())),
                        minted,
                        written.map_or(Ok(()), |work| work.join().map_err(|_| panicked())?),
                    )
                })
            });
            minted?;
            written?;
            let (mut instructions, skills) = match launch.transpose()? {
                Some(launch) => (launch.text, launch.skills),
                None => Default::default(),
            };
            if !self.instructions.trim().is_empty() {
                if !instructions.is_empty() {
                    instructions.push_str("\n\n");
                }
                instructions.push_str(&self.instructions);
            }
            if let Some(notes) = notes {
                if !instructions.is_empty() {
                    instructions.push_str("\n\n");
                }
                instructions.push_str(&notes);
                crate::services::launch::spawn_plan::provider_memory_off(plan);
                // Claude is allowed the whole facade; Codex would stop at
                // the first note and ask the user.
                if plan.provider == "codex"
                    && !ask
                    && let Some(extras) = plan.request["extra_args"].as_array_mut()
                {
                    for tool in memory::TOOLS {
                        extras.extend([
                            json!("-c"),
                            json!(format!(
                                "mcp_servers.workspacer.tools.{tool}.approval_mode=\"approve\""
                            )),
                        ]);
                    }
                }
            }
            if plan.provider == "claude" {
                let key = if plan.endpoint == "/sessions/spawn" {
                    "argv"
                } else {
                    "extra_args"
                };
                if plan.request.get(key).is_none() {
                    plan.request[key] = json!([]);
                }
                let argv = plan.request[key]
                    .as_array_mut()
                    .ok_or_else(|| anyhow::anyhow!("invalid provider arguments"))?;
                if let Some((path, _)) = &config {
                    argv.extend([json!("--mcp-config"), json!(path)]);
                }
                // Reading its own skill folders never asks.
                allowed.extend(skills.read_rules.iter().cloned());
                if !allowed.is_empty() {
                    argv.extend([json!("--allowedTools"), json!(allowed.join(","))]);
                }
                argv.extend(skills.args.iter().map(|arg| json!(arg)));
                if !instructions.is_empty() {
                    argv.extend([json!("--append-system-prompt"), json!(instructions)]);
                }
                if !selected.is_empty() || plan.strict_mcp {
                    argv.push(json!("--strict-mcp-config"));
                }
                compose_instructions(argv)?;
            } else if let Some(token) = &token
                // Codex asks by itself; the others either cannot ask or are
                // not known to, so they go without.
                && (!ask || plan.provider == "codex")
            {
                let mut endpoint = self.endpoint.as_ref().unwrap().clone();
                let pairs: Vec<_> = endpoint
                    .query_pairs()
                    .filter(|(k, _)| k != "t")
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                endpoint.set_query(None);
                endpoint
                    .query_pairs_mut()
                    .extend_pairs(pairs)
                    .append_pair("t", token);
                plan.request["mcp"] = json!(endpoint.as_str());
            }
            if plan.endpoint == "/sessions/spawn-managed" && !skills.skill_roots.is_empty() {
                plan.request["skill_roots"] = json!(skills.skill_roots);
            }
            // Claude already has them in its argv (`--append-system-prompt`
            // above); a copy in `instructions` was the same text delivered a
            // second time. The engine takes Claude's `instructions` (the
            // launch's result contracts) as system prompt too, never as part
            // of the first user message. The providers with no system-prompt
            // channel get them here, and their engine adapter prepends them.
            if plan.endpoint == "/sessions/spawn-managed"
                && plan.provider != "claude"
                && !instructions.is_empty()
            {
                let existing = plan.request["instructions"].as_str().unwrap_or("");
                plan.request["instructions"] = json!(if existing.is_empty() {
                    instructions
                } else {
                    format!("{instructions}\n\n{existing}")
                });
            }
            Ok(())
        })
    }
    fn revoke<'a>(&'a self, session: &'a str, generation: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            if matches!(self.readiness, Readiness::Disabled) && !self.tokens.try_exists()? {
                return Ok(());
            }
            let label = format!("session:{session}");
            auth::update_records(&self.tokens, |records| {
                records.retain(|r| {
                    !(r.label == label
                        && r.metadata
                            .get("generation")
                            .is_some_and(|g| g == generation))
                });
                Ok(())
            })?;
            // A config may belong to a successor generation. Credentials are
            // revoked by identity; artifact sweeping is a separate operation.
            Ok(())
        })
    }
}
/// Claude consumes one additive prompt flag. Preserve all existing fragments in
/// order instead of allowing the final facade flag to erase a profile's prompt.
pub fn compose_instructions(argv: &mut Vec<Value>) -> Result<()> {
    let mut output = Vec::new();
    let mut prompts = Vec::new();
    let mut index = 0;
    while index < argv.len() {
        let arg = argv[index]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("provider argument must be a string"))?;
        if arg == "--append-system-prompt" {
            // A malformed profile pin must not consume a following host flag.
            // Go drops only the valueless pin, preserving later arguments.
            if let Some(next) = argv.get(index + 1) {
                let next = next
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("provider argument must be a string"))?;
                if !next.starts_with("--") {
                    prompts.push(next.to_owned());
                    index += 1;
                }
            }
        } else if let Some(value) = arg.strip_prefix("--append-system-prompt=") {
            if !value.is_empty() {
                prompts.push(value.into());
            }
        } else {
            output.push(argv[index].clone());
        }
        index += 1;
    }
    if !prompts.is_empty() {
        output.extend([json!("--append-system-prompt"), json!(prompts.join("\n\n"))]);
    }
    *argv = output;
    Ok(())
}
