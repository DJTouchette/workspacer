//! `workspacer mcp`: other agents as tools, over stdio, for a Claude Code or
//! Codex that Workspacer did not start. Design: `docs/agents-as-tools.md`.
//! Each tool is an agent command (`agents.rs`) with the answer as text; the
//! hub, the credential and what a launch may do are decided where they are
//! for those.
use super::{
    CommandLine,
    agents::{self, Asked, RunArgs},
    target,
    transcript::{self, Printer},
    watch::{Outcome, State, Turn, Watch, last_reply},
};
use anyhow::Result;
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ProgressNotificationParam, ServerCapabilities,
        ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// How often a caller that waits is told so: Claude Code gives up on a call
/// that is silent for half an hour.
const PROGRESS: Duration = Duration::from_secs(10);
/// The most of a transcript `read` returns: the end of it.
const TRANSCRIPT: usize = 40_000;

const ABOUT: &str = "Other coding agents (Codex, Claude Code and more) as tools. Each runs as a \
Workspacer session the user can also see, answer and stop, and keeps running after this \
conversation ends. For when the user asks for another agent; your own subagents work as before.";
const INSIDE: &str = "No tools here: inside a Workspacer session, start agents with the \
`workspacer` server's spawn_agent.";

struct Agents {
    args: CommandLine,
    /// Runs in a Workspacer session, whose own tools do all of this.
    inside: bool,
    /// By session: what this caller last asked it and has had no answer to.
    asked: Mutex<HashMap<String, Turn>>,
    /// By session: the request this caller was last told waits for the user.
    told: Mutex<HashMap<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    prompt: String,
    agent: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    cwd: Option<PathBuf>,
    name: Option<String>,
    #[serde(default)]
    worktree: bool,
    wait: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    id: String,
    message: String,
    wait: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Id {
    id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    #[serde(default)]
    all: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    id: String,
    #[serde(default)]
    transcript: bool,
}

fn tools() -> Vec<Tool> {
    let tool = |name: &'static str, about: &'static str, properties: Value, required: Value| {
        let schema = json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
        let Value::Object(schema) = schema else {
            unreachable!()
        };
        Tool::new(name, about, schema)
    };
    let text = |about: &str| json!({"type":"string","description":about});
    let flag = |about: &str| json!({"type":"boolean","description":about});
    let id = || text("Id from start or list, or the agent's name");
    let looks = || ToolAnnotations::new().read_only(true).open_world(false);
    vec![
        tool(
            "start",
            "Start another coding agent on a task and return its reply. For several at once, \
             pass wait: false to each, then wait for them.",
            json!({
                "prompt": text("The task. The agent sees nothing of this conversation"),
                "agent": text("claude (default), codex, antigravity, copilot, or acp:ID"),
                "model": text("Default: the user's setting"),
                "effort": text("Effort level, in the agent's own words"),
                "cwd": text("Directory to work in. Default: this one"),
                "name": text("A name to call it by"),
                "worktree": flag("Work in a new git worktree and branch"),
                "wait": flag("Default true. false returns its id at once"),
            }),
            json!(["prompt"]),
        ),
        tool(
            "send",
            "Send an agent a follow-up message and return its reply.",
            json!({
                "id": id(),
                "message": text("The message"),
                "wait": flag("Default true. false returns at once"),
            }),
            json!(["id", "message"]),
        ),
        tool(
            "wait",
            "Wait until an agent finishes or needs the user, and return its reply.",
            json!({"id": id()}),
            json!(["id"]),
        )
        .with_annotations(looks()),
        tool(
            "list",
            "List agents and what each is doing.",
            json!({"all": flag("Ended ones too")}),
            json!([]),
        )
        .with_annotations(looks()),
        tool(
            "read",
            "Read an agent's last reply, or its transcript, without waiting.",
            json!({"id": id(), "transcript": flag("The whole conversation, not only the last reply")}),
            json!(["id"]),
        )
        .with_annotations(looks()),
        tool(
            "stop",
            "End an agent.",
            json!({"id": id()}),
            json!(["id"]),
        ),
    ]
}

fn parse<T: DeserializeOwned>(request: CallToolRequestParams) -> Result<T> {
    let arguments = Value::Object(request.arguments.unwrap_or_default());
    serde_json::from_value(arguments).map_err(|error| anyhow::anyhow!("invalid arguments: {error}"))
}
fn some(text: Option<String>) -> Option<String> {
    text.filter(|text| !text.trim().is_empty())
}
/// What the command line was told beside the result, as a paragraph.
fn notes(said: &[u8]) -> String {
    match String::from_utf8_lossy(said).trim() {
        "" => String::new(),
        said => format!("\n\n{said}"),
    }
}
/// A tool's answer: its text, and whether it failed.
type Said = (String, bool);

impl Agents {
    async fn call(
        &self,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> Result<Said> {
        match request.name.to_string().as_str() {
            "start" => self.start(parse(request)?, context).await,
            "send" => self.send(parse(request)?, context).await,
            "wait" => self.wait(parse(request)?, context).await,
            "list" => self.list(parse(request)?).await,
            "read" => self.read(parse(request)?).await,
            "stop" => self.stop(parse(request)?).await,
            other => anyhow::bail!("no tool called {other:?}"),
        }
    }
    async fn start(&self, start: Start, context: &RequestContext<RoleServer>) -> Result<Said> {
        anyhow::ensure!(!start.prompt.trim().is_empty(), "the prompt is empty");
        // No permission mode: the caller cannot choose one, so the hub's
        // default applies.
        let run = RunArgs {
            prompt: Vec::new(),
            name: some(start.name),
            cwd: start.cwd.filter(|cwd| !cwd.as_os_str().is_empty()),
            worktree: start.worktree,
            base: None,
            provider: some(start.agent).unwrap_or_else(|| "claude".into()),
            model: some(start.model),
            effort: some(start.effort),
            profile: None,
            permission_mode: None,
            wait: false,
            follow: false,
            timeout: None,
            no_start: false,
            allow_new_token: None,
        };
        let mut said = Vec::new();
        let asked = agents::launch(&self.args, &run, &start.prompt, &mut said).await?;
        self.answer(asked, start.wait, "Started", &said, context)
            .await
    }
    async fn send(&self, send: Send, context: &RequestContext<RoleServer>) -> Result<Said> {
        anyhow::ensure!(!send.message.trim().is_empty(), "the message is empty");
        let target = target::require(&self.args).await?;
        let picked = agents::pick(&target, &send.id).await?;
        // A message could pass for the answer.
        if State::of(&picked.row, &Value::Null).needs_you() {
            picked.client.close();
            let waits = needs_user(&picked.row, &picked.short);
            return Ok((format!("Not sent. {waits}"), true));
        }
        let mut said = Vec::new();
        let asked = agents::message(target, picked, &send.message, false, true, &mut said).await?;
        self.answer(asked, send.wait, "Sent to", &said, context)
            .await
    }
    /// The end of `start` and `send`: the reply, or how to get it later.
    async fn answer(
        &self,
        asked: Asked,
        wait: Option<bool>,
        done: &str,
        said: &[u8],
        context: &RequestContext<RoleServer>,
    ) -> Result<Said> {
        let Asked {
            target,
            turn,
            short,
            ..
        } = asked;
        self.asked().insert(turn.id.clone(), turn.again());
        let notes = notes(said);
        if wait == Some(false) {
            return Ok((
                format!("{done} {short}. Its reply: wait with id {short}.{notes}"),
                false,
            ));
        }
        let (text, failed) = self.finish(&target, turn, &short, context).await?;
        Ok((format!("{text}{notes}"), failed))
    }
    async fn wait(&self, wait: Id, context: &RequestContext<RoleServer>) -> Result<Said> {
        let target = target::require(&self.args).await?;
        let picked = agents::pick(&target, &wait.id).await?;
        picked.client.close();
        let id = agents::id_of(&picked.row);
        let turn = self.asked().get(id).map(Turn::again);
        let turn = turn.unwrap_or_else(|| Turn::new(id));
        self.finish(&target, turn, &picked.short, context).await
    }
    fn asked(&self) -> std::sync::MutexGuard<'_, HashMap<String, Turn>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn told(&self) -> std::sync::MutexGuard<'_, HashMap<String, Value>> {
        self.told.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// Whether this caller already knows that `row`'s request waits for the
    /// user: then it is waited out, not reported again.
    fn knows(&self, row: &Value) -> bool {
        // Not every provider gives its requests ids, and some use one again.
        let request = json!([row["pendingRequestId"], agents::wanted(row)]);
        let id = agents::id_of(row).to_owned();
        self.told().insert(id, request.clone()) == Some(request)
    }
    /// Wait for the turn, telling the caller every so often that it goes on.
    /// A caller that gives up ends the waiting, never the agent.
    async fn finish(
        &self,
        target: &target::Target,
        mut turn: Turn,
        short: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<Said> {
        let token = context.meta.get_progress_token();
        let began = Instant::now();
        let (mut sent, mut step) = (None::<Instant>, 0.0);
        let mut watch = Watch::open(target, None).await?;
        let outcome = loop {
            let doing = match turn.look(&mut watch).await? {
                Some(Outcome::NeedsYou(row)) if self.knows(&row) => "waits for the user",
                Some(outcome) => break outcome,
                None => {
                    if !turn.asks() {
                        // Settled: the next one is news, even if it is alike.
                        self.told().remove(&turn.id);
                    }
                    "is working"
                }
            };
            if let Some(token) = &token
                && sent.is_none_or(|at| at.elapsed() >= PROGRESS)
            {
                sent = Some(Instant::now());
                step += 1.0;
                let mut news = ProgressNotificationParam::new(token.clone(), step);
                let took = agents::ago(began.elapsed().as_secs() as i64);
                news.message = Some(format!("Agent {short} {doing} ({took})"));
                // A caller that is gone is noticed below.
                let _ = context.peer.notify_progress(news).await;
            }
            tokio::select! {
                () = context.ct.cancelled() => {
                    watch.close();
                    return Ok((format!("Stopped waiting. Agent {short} keeps running."), false));
                }
                () = watch.changed(None) => {}
            }
        };
        watch.close();
        if !matches!(outcome, Outcome::NeedsYou(_)) {
            self.told().remove(&turn.id);
            // Not one the caller has sent since.
            let mut asked = self.asked();
            if asked.get(&turn.id).is_some_and(|last| last.same(&turn)) {
                asked.remove(&turn.id);
            }
        }
        Ok(match outcome {
            Outcome::Finished => {
                let reply = turn.reply.map(|reply| transcript::clean(&reply));
                let reply = reply.as_deref().map(str::trim_end);
                let reply = reply.unwrap_or("(It finished without a reply.)");
                (format!("{reply}\n\n[Agent {short} finished]"), false)
            }
            Outcome::Failed(why) => {
                let why = transcript::line(&why, 2000);
                (format!("Agent {short} failed: {why}"), true)
            }
            Outcome::NeedsYou(row) => (needs_user(&row, short), false),
            // Nothing sets a deadline.
            Outcome::TimedOut => (format!("Agent {short} is still working."), false),
        })
    }
    async fn list(&self, list: List) -> Result<Said> {
        let target = target::require(&self.args).await?;
        let client = target.connect().await?;
        let (rows, open) = tokio::join!(agents::rows(&client), agents::open_set(&client));
        let rows = match (rows?, list.all) {
            (rows, true) => agents::with_older(&client, rows).await?,
            (rows, false) => rows,
        };
        client.close();
        let mut out = String::new();
        for (row, state) in agents::shown(&rows, &open, list.all) {
            let text = |key: &str| transcript::line(row[key].as_str().unwrap_or(""), 200);
            out.push_str(&format!(
                "{}  {}  {}  {:?}  {}\n",
                agents::short(agents::id_of(row), &rows),
                agents::says(state, row),
                text("provider"),
                agents::name_of(row),
                text("cwd"),
            ));
            if state.needs_you() {
                out.push_str(&agents::wanted(row));
            }
        }
        if out.is_empty() {
            out.push_str("No agents.");
        }
        Ok((out, false))
    }
    async fn read(&self, read: Read) -> Result<Said> {
        let target = target::require(&self.args).await?;
        let picked = agents::pick(&target, &read.id).await?;
        let open = agents::open_set(&picked.client).await;
        picked.client.close();
        let mut watch = Watch::open(&target, None).await?;
        let talk = watch.conversation(agents::id_of(&picked.row), None).await?;
        watch.close();
        let text = if read.transcript {
            let items = talk["items"].as_array().map_or(&[][..], Vec::as_slice);
            tail(&Printer::new(false).print(items), TRANSCRIPT)
        } else {
            last_reply(talk).map_or("(No reply yet.)".into(), |text| transcript::clean(&text))
        };
        let state = State::of(&picked.row, &open);
        let mut status = format!(
            "Agent {}: {}",
            picked.short,
            agents::says(state, &picked.row)
        );
        if state.needs_you() {
            status = needs_user(&picked.row, &picked.short);
        } else if let Some(why) = state.left(&picked.row).and_then(|turn| turn.reason) {
            status.push_str(&format!(", {}", transcript::line(&why, 400)));
        }
        Ok((format!("{}\n\n[{status}]", text.trim_end()), false))
    }
    async fn stop(&self, stop: Id) -> Result<Said> {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = agents::stop_all(&self.args, &[stop.id], false, &mut out, &mut err).await?;
        out.extend(err);
        Ok((String::from_utf8_lossy(&out).trim().to_owned(), code != 0))
    }
}

/// What a caller is told of an agent that waits for its user. It names the
/// ways the user has, and none for the caller.
fn needs_user(row: &Value, short: &str) -> String {
    let state = State::of(row, &Value::Null);
    let what = match state {
        State::NeedsAnswer => "asks the user",
        State::NeedsSite => "needs the user to allow a site",
        _ => "needs the user's approval",
    };
    format!(
        "Agent {short} {what}:\n{}\nOnly the user may settle this, in the Workspacer app, on their phone or \
         in a terminal of their own. Tell them, and do not do it for them. Then wait with id \
         {short} returns the reply once it is settled.",
        agents::wanted(row)
    )
}
/// The last `most` characters of `text`, from the start of a line.
fn tail(text: &str, most: usize) -> String {
    let skip = text.chars().count().saturating_sub(most);
    if skip == 0 {
        return text.to_owned();
    }
    let end: String = text.chars().skip(skip).collect();
    let end = end.split_once('\n').map_or(end.as_str(), |(_, rest)| rest);
    format!("[earlier entries left out]\n{end}")
}

impl ServerHandler for Agents {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "workspacer-agents",
                crate::version::current(),
            ))
            .with_instructions(if self.inside { INSIDE } else { ABOUT })
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut result = ListToolsResult::default();
        if !self.inside {
            result.tools = tools();
        }
        Ok(result)
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if self.inside {
            return Err(ErrorData::invalid_params(INSIDE, None));
        }
        let (text, failed) = match self.call(request, &context).await {
            Ok(said) => said,
            Err(error) => (format!("{error:#}"), true),
        };
        let content = vec![ContentBlock::text(text)];
        Ok(if failed {
            CallToolResult::error(content)
        } else {
            CallToolResult::success(content)
        }
        .into())
    }
}

/// Serve until the caller closes stdin. The agents run on.
pub(super) async fn serve(args: &CommandLine) -> Result<i32> {
    // The same hub and credential; the tools' answers are text.
    let args = CommandLine {
        config_dir: args.config_dir.clone(),
        hub: args.hub.clone(),
        host: args.host.clone(),
        hub_port: args.hub_port,
        token: args.token.clone(),
        tokens_file: args.tokens_file.clone(),
        json: false,
        command: super::Command::Mcp { command: None },
    };
    let agents = Agents {
        inside: target::in_session(),
        args,
        asked: Mutex::default(),
        told: Mutex::default(),
    };
    agents
        .serve(rmcp::transport::io::stdio())
        .await?
        .waiting()
        .await?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_tools_that_offer_no_say_over_permissions() {
        let tools = tools();
        let names: Vec<_> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        assert_eq!(names, ["start", "send", "wait", "list", "read", "stop"]);
        let schema = serde_json::to_string(&tools).unwrap().to_lowercase();
        assert!(!schema.contains("permission"), "{schema}");
        assert!(
            parse::<Start>(call(json!({"prompt":"x","permissionMode":"full-access"}))).is_err()
        );
        assert!(parse::<Start>(call(json!({"prompt":"x"}))).is_ok());
        for tool in &tools {
            let looks = tool
                .annotations
                .as_ref()
                .is_some_and(|hints| hints.read_only_hint == Some(true));
            assert_eq!(looks, ["wait", "list", "read"].contains(&&*tool.name));
        }
    }
    fn call(arguments: Value) -> CallToolRequestParams {
        serde_json::from_value(json!({"name":"start","arguments":arguments})).unwrap()
    }
    #[test]
    fn what_waits_for_the_user_is_not_the_callers_to_settle() {
        let row = json!({"mode":"approval","pendingApproval":{"toolName":"Bash","toolInput":{"command":"make release"}}});
        let said = needs_user(&row, "3f2a91c0");
        assert!(said.contains("Bash: make release"), "{said}");
        assert!(!said.contains("workspacer approve"), "{said}");
    }
    #[test]
    fn a_long_transcript_is_cut_at_a_line() {
        assert_eq!(tail("one\ntwo", 20), "one\ntwo");
        assert_eq!(
            tail("one\ntwo\nthree", 8),
            "[earlier entries left out]\nthree"
        );
    }
}
