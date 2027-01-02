//! The live ACP loop: one agent process speaking newline-delimited JSON-RPC
//! 2.0 on stdin/stdout, driven for one Workspacer session.
//!
//! What differs between agents is a [`Preset`]: how the process starts, what
//! the session is created with, how permission modes map, and what to do
//! after a turn. Everything else (the handshake, resume, prompts, approvals,
//! cancellation, model and mode switches, journal replay after an engine
//! restart) is here, shared by Antigravity and every configured ACP agent.

use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use super::protocol::{
    self as p, AgentCaps, Channels, ModeCatalog, ModeTarget, ModelChannel, ParkedPermission,
    TranslateState, UpdateMeta,
};
use super::sidecar::{PermissionState, Queue, Sidecar};
use crate::agent_shim::{AgentProcess, EngineRecord, Record, Stream};
use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use crate::providers::adapter::BoxFuture;
use crate::providers::{apply_updates, note_user_send, set_mode, AgentUpdate, Facade, UsageAcc};
use crate::session::conversation::{ConversationItem, Step};
use crate::session::state::{PendingOwner, PendingWrite, Provider, SessionMode, Transport};
use crate::session::store::{
    ConfirmedModelSwitch, Delivery, ManagedDecision, ManagedPermissionSwitch, ManagedPrompt,
    ManagedSessionControl, MessageSender, SessionControlAction,
};
use crate::session::{ConversationStore, ModelSwitch, SessionStore};

/// What every ACP session is launched with, whatever the agent.
#[derive(Clone, Default)]
pub struct Run {
    pub session_id: String,
    pub cwd: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Requested permission mode, in Workspacer's spelling.
    pub permission_mode: Option<String>,
    /// Resume this prior Workspacer session's ACP session.
    pub resume: Option<String>,
    /// The resume must rejoin that session: where it would otherwise start
    /// fresh, the session ends with an error instead.
    pub require_resume: bool,
    pub yolo: bool,
    pub facade: Facade,
    /// What the session used in its earlier lives.
    pub used: crate::session::state::Used,
}

/// What differs between ACP agents. One value per session: it owns that
/// session's launch configuration.
pub trait Preset: Send + Sync + 'static {
    /// The agent's name in errors and notices ("Antigravity", or a
    /// configured agent's `name`).
    fn label(&self) -> &str;
    fn provider(&self) -> Provider;
    fn run(&self) -> &Run;
    /// The agent's command: program, argv, cwd and env. The driver pipes it.
    fn command(&self) -> Command;
    /// What a later engine needs to drive this agent again.
    fn shim_record(&self) -> EngineRecord;
    fn sidecar(&self) -> Sidecar;
    /// `mcpServers` for `session/new`, `session/load` and `session/resume`.
    fn mcp_servers(&self, caps: &AgentCaps) -> Value;
    /// Workspacer's tools reach this agent only as HTTP MCP servers, so an
    /// agent that does not advertise them gets a notice saying so.
    fn tools_need_http_mcp(&self) -> bool {
        false
    }
    /// Refuse an agent whose `initialize` names a protocol version other
    /// than the one Workspacer speaks. Antigravity's client never checked,
    /// and keeps not checking.
    fn checks_protocol_version(&self) -> bool {
        true
    }
    /// How a recorded session is resumed: by default whatever the agent
    /// advertises (`session/load`, else `session/resume`, else none).
    fn resume_method(&self, caps: &AgentCaps) -> Option<&'static str> {
        caps.resume_method()
    }
    /// Model and effort switches the agent takes whatever its session
    /// result offers; `None` reads them from that result.
    fn pinned_channels(&self) -> Option<Channels> {
        None
    }
    /// How long `initialize` and `session/new` may take.
    fn handshake_timeout(&self) -> Duration {
        HANDSHAKE_TIMEOUT
    }
    /// How long a `session/load` or `session/resume` may go without a
    /// line from the agent: a load replays the whole history, so it is
    /// measured by progress, not by its total length.
    fn load_idle_timeout(&self) -> Duration {
        LOAD_IDLE_TIMEOUT
    }
    /// `_meta` for `session/new`, if the agent takes any.
    fn session_new_meta(&self) -> Option<Value> {
        None
    }
    /// Role instructions ride in front of the first prompt of each fresh
    /// session (the agent has no system-prompt channel).
    fn prepends_instructions(&self) -> bool {
        false
    }
    /// The permission mode a launch asks for, in Workspacer's spelling.
    fn launch_mode(&self) -> String {
        let run = self.run();
        match run
            .permission_mode
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            Some(mode) if !(run.yolo && p::canonical_mode(mode) == Some("default")) => {
                mode.to_owned()
            }
            _ if run.yolo => "bypassPermissions".into(),
            _ => "default".into(),
        }
    }
    /// Where the launch's permission mode lands, once the agent's modes are
    /// known.
    fn launch_target(&self, modes: &ModeCatalog) -> Result<ModeTarget, String> {
        self.resolve_mode(&self.launch_mode(), modes)
    }
    /// Where a requested permission mode lands on this agent.
    fn resolve_mode(&self, requested: &str, modes: &ModeCatalog) -> Result<ModeTarget, String>;
    /// Workspacer's spelling of the agent's mode `mode_id`.
    fn observed_mode(&self, mode_id: &str, yolo: bool, modes: &ModeCatalog) -> String;
    /// A model id may carry an effort suffix (`<base>-<effort>`).
    fn splits_compound_models(&self) -> bool {
        false
    }
    /// Estimate cost from token counts when the agent reports no dollars.
    fn estimates_costs(&self) -> bool {
        false
    }
    /// Send `session/close` on stop even when the agent does not advertise it.
    fn closes_sessions(&self) -> bool {
        false
    }
    /// Images ride inline as prompt blocks.
    fn inline_images(&self, caps: &AgentCaps) -> bool {
        caps.images
    }
    /// Prefix of reasoning block ids.
    fn thought_prefix(&self) -> &'static str {
        "acp-thought"
    }
    /// Call [`Self::after_turn`] once a second while the session is live.
    fn ticks(&self) -> bool {
        false
    }
    /// After a turn (`force`) or on a tick: provider-side bookkeeping.
    fn after_turn<'a>(
        &'a self,
        _store: &'a SessionStore,
        _session_id: &'a str,
        _acp_session: &'a str,
        _subagent_tool_ids: &'a [String],
        _force: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// What a reattached session says when its approval handling could not be
/// restored. Workspacer then answers no permission request itself, but an
/// agent whose own mode is a full-access one (`canonical` is
/// `bypassPermissions`) runs tool calls without asking, so the notice says
/// which mode it is in rather than promising to ask.
pub(crate) fn restore_failed_notice(label: &str, mode_id: Option<&str>, canonical: &str) -> String {
    const LEAD: &str =
        "Workspacer restarted and could not restore how this session's approvals were handled";
    if canonical == "bypassPermissions" {
        let mode = mode_id.unwrap_or(canonical);
        format!(
            "{LEAD}. {label} is in its own \"{mode}\" mode, which runs tool calls without asking. Choose another access level to change that."
        )
    } else {
        format!(
            "{LEAD}, so it asks before each tool call. Choose another access level to change that."
        )
    }
}

/// How long the agent gets to act on stop before it is terminated.
const CLOSE_GRACE: Duration = Duration::from_secs(1);
/// How long a call the agent announced waits for its input before the chat
/// shows it without. Input that comes later is only seen by who reads the chat
/// again.
const CALL_WAIT: Duration = Duration::from_secs(5);
/// How long an exit report waits for the agent's last stderr.
const STDERR_GRACE: Duration = Duration::from_millis(500);
/// How long `initialize` and `session/new` may take together before the
/// session fails instead of hanging. A load is timed by
/// [`LOAD_IDLE_TIMEOUT`] instead.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(45);
/// How long a `session/load` or `session/resume` may go without a line
/// from the agent before the session fails. Every line, a replayed history
/// update included, starts the clock again.
pub const LOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// The longest JSON-RPC line read from an agent; a longer one is dropped.
const MAX_STDOUT_LINE: usize = 8 * 1024 * 1024;
/// Stderr lines are cut to this, for the log and the exit report.
const MAX_STDERR_LINE: usize = 4 * 1024;

/// Lines from an agent's pipe, each kept to at most `max` bytes: a longer
/// line is cut there and the rest skipped up to its newline, so a flood
/// with no newline cannot grow the engine's memory without bound. Reading
/// is cancel-safe (a partial line stays here), as `select!` needs.
pub(crate) struct BoundedLines<R> {
    reader: R,
    max: usize,
    line: Vec<u8>,
    cut: bool,
}

impl<R: AsyncBufRead + Unpin> BoundedLines<R> {
    pub(crate) fn new(reader: R, max: usize) -> Self {
        BoundedLines {
            reader,
            max,
            line: Vec::new(),
            cut: false,
        }
    }

    /// The next line without its line ending, and whether it was cut;
    /// `None` at end of input.
    pub(crate) async fn next_line(&mut self) -> std::io::Result<Option<(String, bool)>> {
        loop {
            let buf = self.reader.fill_buf().await?;
            if buf.is_empty() {
                if self.line.is_empty() && !self.cut {
                    return Ok(None);
                }
                break;
            }
            let newline = buf.iter().position(|b| *b == b'\n');
            let chunk = &buf[..newline.unwrap_or(buf.len())];
            let room = self.max.saturating_sub(self.line.len());
            if chunk.len() > room {
                self.cut = true;
            }
            self.line.extend_from_slice(&chunk[..chunk.len().min(room)]);
            let used = newline.map_or(buf.len(), |at| at + 1);
            self.reader.consume(used);
            if newline.is_some() {
                break;
            }
        }
        let mut line = std::mem::take(&mut self.line);
        let cut = std::mem::take(&mut self.cut);
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Ok(Some((String::from_utf8_lossy(&line).into_owned(), cut)))
    }
}

/// Spawn a managed ACP session and drive it until it ends.
pub fn spawn<P: Preset>(store: SessionStore, conv: ConversationStore, preset: Arc<P>) {
    let session_id = preset.run().session_id.clone();
    let generation = store.claim_generation(&session_id);
    tokio::spawn(async move {
        let result = async {
            let mut cmd = preset.command();
            cmd.scrub_host_authority()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .no_console_window();
            let agent = AgentProcess::spawn(&mut cmd, Some(&preset.shim_record()))
                .await
                .with_context(|| format!("failed to launch {}", preset.label()))?;
            drive(store.clone(), conv.clone(), preset.clone(), agent, None).await
        }
        .await;
        if let Err(err) = result {
            tracing::warn!(session = %session_id, ?err, agent = preset.label(), "ACP driver failed");
            report_failure(&store, &conv, &session_id, preset.label(), &err);
        }
        if store.deregister_managed(&session_id, generation) && conv.is_saved(&session_id) {
            conv.forget(&session_id);
        }
    });
}

fn report_failure(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    label: &str,
    err: &anyhow::Error,
) {
    let mut mode = SessionMode::Responding;
    let mut acc = UsageAcc::new();
    apply_updates(
        store,
        conv,
        session_id,
        vec![
            AgentUpdate::Error(format!("{label} session error: {err:#}")),
            AgentUpdate::Idle,
        ],
        &mut mode,
        &mut acc,
    );
}

/// Whether a shim's journal holds nothing written to the agent: no engine
/// ever got as far as `initialize`, the first line a driver sends.
fn never_told(records: &[crate::agent_shim::Record]) -> bool {
    !records
        .iter()
        .any(|record| record.stream == crate::agent_shim::Stream::Stdin)
}

/// Whether the agent ever answered a request in the journal: a stdout line
/// that is a JSON-RPC response (`id` with `result` or `error`).
fn ever_answered(records: &[crate::agent_shim::Record]) -> bool {
    crate::agent_shim::journal_lines(records.to_vec())
        .into_iter()
        .filter(|(stream, _)| *stream == crate::agent_shim::Stream::Stdout)
        .filter_map(|(_, line)| serde_json::from_slice::<Value>(&line).ok())
        .any(|value| {
            value.get("id").is_some()
                && (value.get("result").is_some() || value.get("error").is_some())
        })
}

/// A reattached shim's journal, and who waits for it to be replayed.
struct Reattach {
    records: Vec<Record>,
    replayed: Option<oneshot::Sender<()>>,
    /// The shim reported a write to the agent's stdin missing from `records`
    /// (see [`crate::agent_shim::AgentProcess::stdin_unjournaled`]).
    stdin_unjournaled: bool,
    /// Something the agent wrote to stdout may be missing from `records`
    /// (see [`crate::agent_shim::AgentProcess::stdout_incomplete`]).
    stdout_incomplete: bool,
    /// The shim lost a stdout append, so an answer may be gone for good
    /// (see [`crate::agent_shim::AgentProcess::stdout_unjournaled`]). A line
    /// merely cut by the replay's end is not: its rest arrives live.
    stdout_unjournaled: bool,
}

/// Pick up an agent a previous engine left running under an agent shim:
/// revive the session row, reconnect, and replay the journal (which rebuilds
/// the conversation, the mode, parked permissions and in-flight requests)
/// before going live. The receiver resolves once the replay is done, or is
/// dropped if reattaching failed.
pub fn reattach<P: Preset>(
    store: SessionStore,
    conv: ConversationStore,
    preset: Arc<P>,
    found: crate::agent_shim::Found,
) -> oneshot::Receiver<()> {
    let (replayed, done) = oneshot::channel();
    tokio::spawn(async move {
        let run = preset.run();
        let session_id = run.session_id.clone();
        store.register_managed(&session_id, &run.cwd, preset.provider());
        store.set_transport(&session_id, Transport::Stream);
        let generation = store.claim_generation(&session_id);
        let result = match crate::agent_shim::attach(&found).await {
            Ok((agent, records)) => {
                let reattach = Reattach {
                    records,
                    replayed: Some(replayed),
                    stdin_unjournaled: agent.stdin_unjournaled(),
                    stdout_incomplete: agent.stdout_incomplete(),
                    stdout_unjournaled: agent.stdout_unjournaled(),
                };
                drive(
                    store.clone(),
                    conv.clone(),
                    preset.clone(),
                    agent,
                    Some(reattach),
                )
                .await
            }
            Err(error) => {
                tracing::warn!(?error, session = %session_id, agent = preset.label(), "ACP: a running agent could not be reached");
                Err(anyhow::anyhow!(crate::providers::OUT_OF_REACH))
            }
        };
        if let Err(err) = result {
            tracing::warn!(?err, session = %session_id, agent = preset.label(), "ACP reattach ended with error");
            // Said on the session too, as a launch's failure is: a reattach
            // that ends without a word leaves a row that looks merely idle.
            report_failure(&store, &conv, &session_id, preset.label(), &err);
        }
        if store.deregister_managed(&session_id, generation) && conv.is_saved(&session_id) {
            conv.forget(&session_id);
        }
    });
    done
}

/// The agent's stdin, or a stand-in while a journal is replayed.
type Out = Box<dyn AsyncWrite + Send + Unpin>;

pub(crate) async fn write_json_line<W: AsyncWrite + Unpin + ?Sized>(
    stdin: &mut W,
    value: &Value,
) -> anyhow::Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    stdin.write_all(&bytes).await?;
    stdin.flush().await?;
    Ok(())
}

/// Who waits for a request's outcome. Requests a reattached engine learns of
/// from the journal have no caller left (theirs went with the old engine).
struct Reply<T>(Option<oneshot::Sender<T>>);

impl<T> Reply<T> {
    fn none() -> Self {
        Reply(None)
    }

    fn send(self, value: T) {
        if let Some(sender) = self.0 {
            let _ = sender.send(value);
        }
    }
}

impl<T> From<oneshot::Sender<T>> for Reply<T> {
    fn from(sender: oneshot::Sender<T>) -> Self {
        Reply(Some(sender))
    }
}

struct QueuedPrompt {
    prompt: ManagedPrompt,
    is_compact: bool,
}

/// Marks the prompt at work in the recorded queue.
const AT_WORK: &str = "at_work";

fn is_at_work(queued: &Value) -> bool {
    queued[AT_WORK] == true
}

impl QueuedPrompt {
    /// Words to send as the user's.
    fn text(text: String) -> Self {
        QueuedPrompt {
            prompt: ManagedPrompt {
                text,
                delivery: Delivery::Steer,
                sender: MessageSender::Human,
                uuid: None,
                images: Vec::new(),
            },
            is_compact: false,
        }
    }

    /// What the chat shows for it.
    fn display(&self) -> String {
        let prompt = &self.prompt;
        if prompt.text.is_empty() && !prompt.images.is_empty() {
            crate::session::images::with_markers(String::new(), &prompt.images)
        } else {
            prompt.text.clone()
        }
    }

    /// For the engine after this one. Images by their upload.
    fn to_json(&self) -> Value {
        let images = &self.prompt.images;
        json!({
            "text": self.prompt.text,
            "images": images.iter().map(|image| &image.source).collect::<Vec<_>>(),
            "inline": images.iter().any(|image| !image.data.is_empty()),
            "compact": self.is_compact,
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        use crate::session::images::{prepare, with_path_markers, ImageUse};
        let mut queued = Self::text(value.get("text")?.as_str()?.to_owned());
        queued.is_compact = value["compact"] == true;
        let paths: Vec<String> = serde_json::from_value(value["images"].clone()).ok()?;
        let how = if value["inline"] == true {
            ImageUse::Inline
        } else {
            ImageUse::Markers
        };
        match prepare(&paths, how) {
            Ok(images) => queued.prompt.images = images,
            // An upload that is gone since: the agent is told of it.
            Err(_) => {
                let paths: Vec<_> = paths.iter().map(std::path::Path::new).collect();
                queued.prompt.text = with_path_markers(queued.prompt.text, &paths);
            }
        }
        Some(queued)
    }
}

enum PendingRpc {
    Initialize,
    SessionNew,
    /// `session/load` (replays history) or `session/resume`.
    SessionLoad {
        acp_id: String,
        replays: bool,
    },
    InitialModel {
        model: String,
    },
    InitialEffort,
    InitialMode {
        target: ModeTarget,
    },
    Prompt {
        is_compact: bool,
        pre_tokens: Option<u64>,
    },
    ModelSwitch {
        model: String,
        remaining_effort: Option<String>,
        fallback_compound: Option<(String, String)>,
        reply: Reply<Result<(), String>>,
    },
    EffortSwitch {
        reply: Reply<Result<(), String>>,
    },
    PermissionMode {
        target: ModeTarget,
        reply: Reply<Result<String, String>>,
    },
    Close,
}

/// One line for the driver loop: from the replayed journal (what the agent
/// wrote, or what the previous engine sent it) or live from the agent.
enum Incoming {
    Received(String),
    Sent(Vec<u8>),
}

async fn next_incoming<R: AsyncBufRead + Unpin>(
    replay: &mut VecDeque<(Stream, Vec<u8>)>,
    lines: &mut BoundedLines<R>,
) -> std::io::Result<Option<Incoming>> {
    if let Some((stream, line)) = replay.pop_front() {
        return Ok(Some(match stream {
            Stream::Stdin => Incoming::Sent(line),
            _ => Incoming::Received(String::from_utf8_lossy(&line).trim_end().to_owned()),
        }));
    }
    Ok(lines.next_line().await?.map(|(line, cut)| {
        if cut {
            tracing::warn!(
                limit = MAX_STDOUT_LINE,
                "dropping an ACP message longer than the limit"
            );
            Incoming::Received(String::new())
        } else {
            Incoming::Received(line)
        }
    }))
}

/// A JSON-RPC message's identity on the wire: our request `n` or our answer
/// to the agent's request `n`. Notifications have none.
fn rpc_key(value: &Value) -> Option<String> {
    let id = value.get("id")?;
    Some(if value.get("method").is_some() {
        format!("req:{id}")
    } else {
        format!("res:{id}")
    })
}

/// The session's state while its agent runs.
struct Driver<P: Preset> {
    preset: Arc<P>,
    store: SessionStore,
    conv: ConversationStore,
    session_id: String,
    cur_mode: SessionMode,
    acc: UsageAcc,
    ts: TranslateState,
    next_rpc_id: u64,
    inflight: HashMap<u64, PendingRpc>,
    acp_session: Option<String>,
    ready: bool,
    in_flight_prompt: bool,
    replaying: bool,
    suppress_replay: bool,
    terminated_by_us: bool,
    pending_prompts: VecDeque<QueuedPrompt>,
    /// The one this engine sent last, while the agent works on it.
    prompt_at_work: Option<Value>,
    /// How many messages the agent was sent.
    prompts_sent: u64,
    /// Those among them that earlier engines sent.
    replayed_prompts: Vec<String>,
    /// The queue as recorded for a later engine: its length, whether the
    /// prompt at work leads it, and how many were sent before it.
    queue_kept: (usize, bool, u64),
    /// Whose queue that is.
    stint: String,
    parked: VecDeque<ParkedPermission>,
    caps: AgentCaps,
    channels: Channels,
    modes: ModeCatalog,
    /// `configOptions[id="model"]` values (compound model splitting).
    base_models: HashSet<String>,
    yolo_live: Arc<AtomicBool>,
    /// Role instructions armed for the first prompt of a fresh session.
    instructions: Option<String>,
    /// A reattaching engine is replaying the previous engine's journal:
    /// nothing is answered on its own and nothing is recorded, because the
    /// previous engine already did both.
    journal_replay: bool,
    /// The approval handling the previous engine recorded, restored once
    /// its journal is replayed.
    restored: PermissionState,
    /// The agent mode the latest `session/set_mode` asks for, until the
    /// agent answers it: a switch compares with this, not with a mode the
    /// agent is about to leave.
    wanted_mode: Option<String>,
    /// The user switched modes since launch, so the launch's own switch,
    /// answered late, no longer says what Workspacer shows.
    user_switched: bool,
    /// The ACP session being loaded, before its result names it.
    loading: Option<String>,
    /// Requests given up on because their answer may have been lost: one
    /// that is answered after all is logged, not acted on.
    given_up: HashSet<u64>,
}

/// However the driver ends, the chat has the calls that ran last.
impl<P: Preset> Drop for Driver<P> {
    fn drop(&mut self) {
        // The next engine hears of them again.
        if !crate::agent_shim::detaching() {
            self.show_held();
        }
    }
}

impl<P: Preset> Driver<P> {
    fn show_held(&mut self) {
        let held = self.ts.show_held();
        self.apply(held);
    }

    fn label(&self) -> String {
        self.preset.label().to_owned()
    }

    fn apply(&mut self, mut updates: Vec<AgentUpdate>) {
        // A call the chat has got its input only now.
        updates.retain(|update| match update {
            AgentUpdate::ToolUse { id, input, .. } => {
                !self.conv.give_input(&self.session_id, id, input)
            }
            _ => true,
        });
        if !updates.is_empty() {
            apply_updates(
                &self.store,
                &self.conv,
                &self.session_id,
                updates,
                &mut self.cur_mode,
                &mut self.acc,
            );
        }
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_rpc_id;
        self.next_rpc_id += 1;
        id
    }

    async fn send(
        &mut self,
        out: &mut Out,
        method: &str,
        params: Value,
        pending: PendingRpc,
    ) -> anyhow::Result<()> {
        let id = self.next_id();
        self.inflight.insert(id, pending);
        write_json_line(out, &p::request(id, method, params)).await
    }

    fn yolo(&self) -> bool {
        self.yolo_live.load(Ordering::Relaxed)
    }

    /// Workspacer's approval handling changed: apply it, and record it for
    /// an engine that reattaches later (which restores it rather than
    /// guessing it from the launch).
    fn set_permission(&mut self, live: &ModeTarget) {
        self.yolo_live.store(live.yolo, Ordering::Relaxed);
        if !self.journal_replay {
            self.preset
                .sidecar()
                .record_permission(&self.session_id, live);
        }
    }

    /// The previous engine's journal is replayed: restore the approval
    /// handling it recorded, and answer what it would have answered itself.
    ///
    /// With nothing recorded (the record is missing, unreadable, could not
    /// be written, or predates this release) the handling falls back to
    /// asking: never to the launch's, which the user may have changed since
    /// and which the replay re-derives from the journal.
    async fn finish_replay(&mut self, out: &mut Out) {
        self.journal_replay = false;
        if let Some(live) = self.restored.live.take() {
            self.yolo_live.store(live.yolo, Ordering::Relaxed);
            match self.modes.current.clone() {
                Some(mode) => self.observe_mode(&mode),
                None => self
                    .store
                    .set_observed_permission_mode(&self.session_id, &live.canonical),
            }
        } else {
            self.yolo_live.store(false, Ordering::Relaxed);
            let canonical = match self.modes.current.clone() {
                Some(mode) => {
                    self.observe_mode(&mode);
                    self.preset.observed_mode(&mode, false, &self.modes)
                }
                None => {
                    self.store
                        .set_observed_permission_mode(&self.session_id, "default");
                    "default".to_owned()
                }
            };
            let notice =
                restore_failed_notice(&self.label(), self.modes.current.as_deref(), &canonical);
            self.set_permission(&ModeTarget {
                canonical,
                acp_mode: self.modes.current.clone(),
                yolo: false,
            });
            tracing::warn!(session = %self.session_id, "ACP: no approval handling recorded for a reattached session; Workspacer answers nothing itself");
            self.apply(vec![AgentUpdate::Notice(notice)]);
        }
        if self.yolo() && self.approve_parked(out).await {
            self.resolve_card();
        }
    }

    /// The agent reports (or we set) its mode `mode_id`.
    fn observe_mode(&mut self, mode_id: &str) {
        self.modes.current = Some(mode_id.to_owned());
        let canonical = self.preset.observed_mode(mode_id, self.yolo(), &self.modes);
        self.store
            .set_observed_permission_mode(&self.session_id, &canonical);
    }

    /// Show the head of the parked permission queue as the session's card.
    fn show_head(&mut self) {
        if let Some(card) = self.parked.front().map(ParkedPermission::card) {
            self.apply(vec![card]);
        }
    }

    /// Clear the session's approval card: the turn goes on, or it is over.
    fn resolve_card(&mut self) {
        let next = if self.in_flight_prompt {
            SessionMode::Responding
        } else {
            SessionMode::Input
        };
        set_mode(
            &self.store,
            &self.session_id,
            next,
            PendingWrite::Resolve(PendingOwner::Primary),
            &mut self.cur_mode,
        );
    }

    /// After the head of the queue was answered: the next card, or none.
    fn advance_cards(&mut self) {
        if self.parked.is_empty() {
            self.resolve_card();
        } else {
            self.show_head();
        }
    }

    /// Answer every parked permission request as cancelled. Returns whether
    /// there was any.
    async fn cancel_parked(&mut self, out: &mut Out) -> bool {
        let had = !self.parked.is_empty();
        while let Some(perm) = self.parked.pop_front() {
            let _ = write_json_line(out, &p::permission_reply(&perm, p::cancelled_outcome())).await;
        }
        had
    }

    /// Stop the running turn: `session/cancel` (a notification), and every
    /// parked approval answered `cancelled`, as ACP requires. Returns whether
    /// an approval card was cancelled.
    async fn cancel_turn(&mut self, out: &mut Out) -> bool {
        if let Some(sid) = self.acp_session.clone() {
            let _ = write_json_line(out, &p::cancel(&sid)).await;
        }
        self.cancel_parked(out).await
    }

    /// Approve every parked request (approvals are bypassed now).
    async fn approve_parked(&mut self, out: &mut Out) -> bool {
        let had = !self.parked.is_empty();
        while let Some(perm) = self.parked.pop_front() {
            let outcome = self.outcome(&perm, &ManagedDecision::from(true));
            let _ = write_json_line(out, &p::permission_reply(&perm, outcome)).await;
        }
        had
    }

    /// The answer to a permission request, and a notice when an approval
    /// could only be answered cancelled.
    fn outcome(&mut self, perm: &ParkedPermission, decision: &ManagedDecision) -> Value {
        let outcome = p::permission_outcome(perm, decision);
        if p::approval_unanswerable(decision, &outcome) {
            let what = perm
                .summary
                .as_deref()
                .or(perm.tool.as_deref())
                .unwrap_or("a tool call");
            self.apply(vec![AgentUpdate::Notice(format!(
                "{} offered no one-time approval for {what}, so it was cancelled.",
                self.label()
            ))]);
        }
        outcome
    }

    // ── Session start ────────────────────────────────────────────────────

    async fn on_initialize(&mut self, out: &mut Out, result: &Value) -> anyhow::Result<()> {
        let label = self.label();
        if self.preset.checks_protocol_version() {
            p::negotiate_version(result).map_err(|err| anyhow::anyhow!("{label}: {err}"))?;
        } else if let Err(err) = p::negotiate_version(result) {
            tracing::debug!(session = %self.session_id, agent = %label, %err, "ACP version not checked for this agent");
        }
        self.caps = p::AgentCaps::from_initialize(result);
        let run = self.preset.run().clone();
        if self.preset.tools_need_http_mcp() && !self.caps.mcp_http && run.facade.mcp_url.is_some()
        {
            let notice = format!(
                "{label} does not accept HTTP MCP servers, so Workspacer's tools are not available in this session."
            );
            // Once for a chat, not at every resume.
            if !crate::providers::says(&self.conv, &self.session_id, &notice) {
                self.apply(vec![AgentUpdate::Notice(notice)]);
            }
        }
        let Some(resume) = run.resume.as_deref() else {
            return self.send_new(out).await;
        };
        let recorded = self.preset.sidecar().lookup(resume);
        match (recorded, self.preset.resume_method(&self.caps)) {
            (Some(acp_id), Some(method)) => {
                let replays = method == "session/load";
                if replays {
                    self.replaying = true;
                    self.suppress_replay = self.conv.had_messages();
                }
                let params = json!({
                    "sessionId": acp_id,
                    "cwd": run.cwd,
                    "mcpServers": self.preset.mcp_servers(&self.caps),
                });
                self.loading = Some(acp_id.clone());
                self.send(
                    out,
                    method,
                    params,
                    PendingRpc::SessionLoad { acp_id, replays },
                )
                .await
            }
            (Some(_), None) if run.require_resume => {
                self.store.note_resume_refused(&self.session_id);
                anyhow::bail!(
                    "{label} cannot resume an earlier session, and this one had to continue its conversation; it was not started fresh"
                )
            }
            (None, _) if run.require_resume => {
                self.store.note_resume_refused(&self.session_id);
                anyhow::bail!(
                    "no earlier {label} session was recorded for this one, and it had to continue its conversation; it was not started fresh"
                )
            }
            (Some(_), None) => {
                self.apply(vec![AgentUpdate::Notice(format!(
                    "{label} cannot resume an earlier session, so this is a fresh one."
                ))]);
                self.send_new(out).await
            }
            (None, _) => {
                tracing::warn!(session = %self.session_id, agent = %label, "resume requested but no ACP session recorded; starting fresh");
                self.apply(vec![AgentUpdate::Notice(format!(
                    "No earlier {label} session was recorded for this one, so this is a fresh one."
                ))]);
                self.send_new(out).await
            }
        }
    }

    /// `session/new`. Every fresh session arms the role instructions for its
    /// first prompt, a resume that fell back to fresh included.
    async fn send_new(&mut self, out: &mut Out) -> anyhow::Result<()> {
        let run = self.preset.run().clone();
        if self.preset.prepends_instructions() {
            self.instructions = run
                .facade
                .instructions
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        let mut params = json!({
            "cwd": run.cwd,
            "mcpServers": self.preset.mcp_servers(&self.caps),
        });
        if let Some(meta) = self.preset.session_new_meta() {
            params["_meta"] = meta;
        }
        self.send(out, "session/new", params, PendingRpc::SessionNew)
            .await
    }

    /// The session exists: read what the agent reports (mode, model,
    /// switches), then bring it to what the launch asked for.
    async fn bootstrap(
        &mut self,
        out: &mut Out,
        result: &Value,
        sid: String,
    ) -> anyhow::Result<()> {
        self.acp_session = Some(sid.clone());
        self.preset.sidecar().record(&self.session_id, &sid);
        self.channels = self
            .preset
            .pinned_channels()
            .unwrap_or_else(|| p::model_channels(result));
        self.base_models = p::model_option_values(result);
        self.modes = ModeCatalog::from_session(result);

        let mut updates = Vec::new();
        let mut meta = UpdateMeta::default();
        if let Some(opts) = result.get("configOptions").and_then(Value::as_array) {
            p::observe_config_options(opts, &mut self.ts, &mut updates, &mut meta);
        }
        if self.ts.current_model.is_none() {
            if let Some(model) = p::current_model(result) {
                updates.push(p::model_update(&model));
                self.ts.current_model = Some(model);
            }
        }
        self.apply(updates);
        if let Some(current) = self.modes.current.clone() {
            self.observe_mode(&current);
        }

        let run = self.preset.run().clone();
        let label = self.label();
        // Model and effort: switch when the launch asked for something the
        // agent is not already running.
        let mut requested_model = run.model.clone().filter(|m| !m.trim().is_empty());
        let mut requested_effort = run.effort.clone().filter(|e| !e.trim().is_empty());
        if let Some(model) = requested_model.clone() {
            if self.preset.splits_compound_models() && !self.base_models.contains(&model) {
                if let Some((base, eff)) = p::split_compound_model(&model) {
                    if self.base_models.is_empty() || self.base_models.contains(base) {
                        requested_model = Some(base.to_owned());
                        requested_effort = requested_effort.or(Some(eff.to_owned()));
                    }
                }
            }
        }
        if let Some(model) = requested_model {
            if self.ts.current_model.as_deref() != Some(model.as_str()) {
                match p::model_request(self.channels.model, &sid, &model) {
                    Some((method, params)) => {
                        self.send(out, method, params, PendingRpc::InitialModel { model })
                            .await?;
                    }
                    None if model != "default" => {
                        self.apply(vec![AgentUpdate::Notice(format!(
                            "{label} offers no model choice, so it runs its own default instead of {model}."
                        ))]);
                    }
                    None => {}
                }
            }
        }
        if let Some(effort) = requested_effort {
            if self.channels.effort {
                let (method, params) = p::effort_request(&sid, &effort);
                self.send(out, method, params, PendingRpc::InitialEffort)
                    .await?;
            } else {
                tracing::debug!(session = %self.session_id, %effort, "agent offers no effort setting");
            }
        }
        // Permission mode.
        match self.preset.launch_target(&self.modes) {
            Ok(target) => {
                self.set_permission(&ModeTarget {
                    yolo: target.yolo || run.yolo,
                    ..target.clone()
                });
                self.store
                    .set_observed_permission_mode(&self.session_id, &target.canonical);
                let switch = match (&target.acp_mode, &self.modes.current) {
                    (Some(want), Some(have)) => want != have,
                    // Unknown current mode: assume the agent starts in its default.
                    (Some(_), None) => target.canonical != "default",
                    (None, _) => false,
                };
                if switch {
                    self.wanted_mode = target.acp_mode.clone();
                    let params = json!({
                        "sessionId": sid,
                        "modeId": target.acp_mode.clone().unwrap_or_default(),
                    });
                    self.send(
                        out,
                        "session/set_mode",
                        params,
                        PendingRpc::InitialMode { target },
                    )
                    .await?;
                }
            }
            Err(err) => {
                tracing::warn!(session = %self.session_id, %err, "launch permission mode unavailable");
                self.apply(vec![AgentUpdate::Notice(err)]);
            }
        }
        self.ready = true;
        Ok(())
    }

    // ── Prompts ──────────────────────────────────────────────────────────

    async fn dispatch_next_prompt(&mut self, out: &mut Out) -> anyhow::Result<()> {
        if !self.ready || self.in_flight_prompt {
            return Ok(());
        }
        let Some(sid) = self.acp_session.clone() else {
            return Ok(());
        };
        let Some(queued) = self.pending_prompts.pop_front() else {
            return Ok(());
        };
        // Shown and sent as one: a message is saved once the agent has it.
        self.conv.begin(Step::Sent);
        note_user_send(&self.store, &self.session_id, &mut self.cur_mode);
        let update = if queued.is_compact {
            AgentUpdate::Compacting(true)
        } else {
            AgentUpdate::UserText(queued.display())
        };
        self.apply(vec![update]);
        let mut at_work = queued.to_json();
        at_work[AT_WORK] = true.into();
        self.prompt_at_work = Some(at_work);
        let QueuedPrompt { prompt, is_compact } = queued;
        self.ts.begin_turn();
        set_mode(
            &self.store,
            &self.session_id,
            SessionMode::Responding,
            PendingWrite::Keep,
            &mut self.cur_mode,
        );
        let text = match self.instructions.take().filter(|_| !is_compact) {
            Some(instructions) => format!(
                "{instructions}{}{}",
                crate::session::launch_preamble::SEPARATOR,
                prompt.text
            ),
            None => prompt.text.clone(),
        };
        let inline = self.preset.inline_images(&self.caps);
        let blocks = p::build_prompt_blocks(&prompt, &text, inline);
        let pre_tokens = self.ts.last_context_tokens;
        self.in_flight_prompt = true;
        self.prompts_sent += 1;
        self.send(
            out,
            "session/prompt",
            json!({ "sessionId": sid, "prompt": blocks }),
            PendingRpc::Prompt {
                is_compact,
                pre_tokens,
            },
        )
        .await?;
        self.conv.end();
        Ok(())
    }

    /// Record the queue for a later engine, if it is another than the one
    /// recorded. The prompt at work leads it: what is written to the agent may
    /// still be in this process, and the journal says whether it got out.
    fn keep_queue(&mut self) {
        let at_work = self.prompt_at_work.iter();
        let sent = self.prompts_sent - at_work.len() as u64;
        let leads = at_work.len() > 0;
        let now = (at_work.len() + self.pending_prompts.len(), leads, sent);
        if now == self.queue_kept || (now.0 == 0 && self.queue_kept.0 == 0) {
            return;
        }
        let queue = Queue {
            stint: self.stint.clone(),
            sent,
            waiting: at_work
                .cloned()
                .chain(self.pending_prompts.iter().map(QueuedPrompt::to_json))
                .collect(),
        };
        let sidecar = self.preset.sidecar();
        sidecar.record_queue(&self.session_id, &queue);
        self.queue_kept = now;
    }

    /// The queue left by the engine of the stint `before` this one is ours
    /// from here on.
    fn adopt_queue(&self, before: Option<String>) {
        let sidecar = self.preset.sidecar();
        if let Some(mut queue) = sidecar.queue(&self.session_id) {
            if Some(&queue.stint) == before.as_ref() {
                queue.stint = self.stint.clone();
                sidecar.record_queue(&self.session_id, &queue);
            }
        }
    }

    /// Take up the queue the previous engine left, but for what it sent after
    /// it last recorded it. One of an earlier engine is only told of: what
    /// was said to the agent since, it does not know. `is_over`: so is all of
    /// it, as the agent gets nothing more.
    fn take_up_queue(&mut self, is_over: bool) {
        let Some(queue) = self.preset.sidecar().queue(&self.session_id) else {
            return;
        };
        let leads = queue.waiting.first().is_some_and(is_at_work);
        self.queue_kept = (queue.waiting.len(), leads, queue.sent);
        let gone = self.prompts_sent.saturating_sub(queue.sent) as usize;
        let mut left = queue.waiting.iter().filter_map(QueuedPrompt::from_json);
        if is_over || queue.stint == self.stint {
            self.pending_prompts.extend(left.skip(gone));
            return;
        }
        let since = self.replayed_prompts.iter().skip(queue.sent as usize);
        let since: HashSet<&String> = since.collect();
        let left: Vec<_> = left
            .by_ref()
            .filter(|q| !since.contains(&q.prompt.text))
            .collect();
        self.show_unsent(left, crate::providers::never_got);
    }

    /// The queue of an agent that left nothing else: the chat has the prompt
    /// it was at work on, which it was sent.
    fn leave_what_was_at_work(&mut self) {
        let queue = self.preset.sidecar().queue(&self.session_id);
        let leads = queue.is_some_and(|queue| queue.waiting.first().is_some_and(is_at_work));
        let text = self.pending_prompts.front().map(QueuedPrompt::display);
        if !leads || text.is_none() || text != self.conv.last_user_message(&self.session_id) {
            return;
        }
        self.pending_prompts.pop_front();
        let cut_off = crate::providers::cut_off(&self.conv, &self.session_id);
        self.apply(cut_off.into_iter().collect());
    }

    /// The agent stopped before it got what is still queued: the chat keeps
    /// it, and says so.
    fn leave_unsent(&mut self) {
        let left = std::mem::take(&mut self.pending_prompts);
        self.prompt_at_work = None;
        self.keep_queue();
        self.show_unsent(left.into(), crate::providers::stopped_before);
    }

    fn show_unsent(
        &mut self,
        left: Vec<QueuedPrompt>,
        why: impl Fn(&str, usize) -> Option<String>,
    ) {
        let texts = left.iter().filter(|queued| !queued.is_compact);
        let mut updates: Vec<_> = texts
            .map(|queued| AgentUpdate::UserText(queued.display()))
            .collect();
        let notice = why(&self.label(), updates.len());
        updates.extend(notice.map(AgentUpdate::Notice));
        self.apply(updates);
    }

    // ── Lines from the agent ─────────────────────────────────────────────

    async fn on_line(&mut self, out: &mut Out, line: &str) -> anyhow::Result<()> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            tracing::debug!(session = %self.session_id, line = trimmed, "ignoring non-JSON line from ACP agent");
            return Ok(());
        };

        // 1. Agent → client request (both `method` and `id`).
        if let (Some(method), Some(req_id)) =
            (msg.get("method").and_then(Value::as_str), msg.get("id"))
        {
            if method == "session/request_permission" {
                let params = msg.get("params").unwrap_or(&Value::Null);
                let call = params.get("toolCall").unwrap_or(&Value::Null);
                if let Some(call) = self.ts.show_asking(call) {
                    self.apply(vec![call]);
                }
                let mut perm = p::parse_permission_request(req_id.clone(), params);
                if let Some(call) = perm.raw["tool_use_id"].as_str() {
                    perm.raw["tool_use_id"] = self.ts.call_asking(call).into();
                }
                if self.yolo() && !self.journal_replay {
                    let outcome = self.outcome(&perm, &ManagedDecision::from(true));
                    write_json_line(out, &p::permission_reply(&perm, outcome)).await?;
                } else {
                    let was_empty = self.parked.is_empty();
                    self.parked.push_back(perm);
                    if was_empty {
                        self.show_head();
                    }
                }
            } else {
                // Workspacer offers no client methods (no fs, no terminal).
                let _ = write_json_line(
                    out,
                    &p::error_reply(
                        req_id,
                        -32601,
                        &format!("unsupported client method: {method}"),
                    ),
                )
                .await;
            }
            return Ok(());
        }

        // 2. Notification.
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            if method == "session/update" {
                let params = msg.get("params").unwrap_or(&Value::Null);
                if let Some(other) = self.foreign_session(params) {
                    tracing::debug!(session = %self.session_id, acp_session = %other, "ignoring an update for another ACP session");
                    return Ok(());
                }
                if let Some(update) = params.get("update") {
                    let (updates, meta) = p::translate_update(update, &mut self.ts, self.replaying);
                    if let Some(mode_id) = meta.observed_mode {
                        self.observe_mode(&mode_id);
                    }
                    if let Some(commands) = meta.slash_commands {
                        self.store.set_slash_commands(&self.session_id, commands);
                    }
                    if let Some(title) = meta.title {
                        self.store.set_thread_name(&self.session_id, Some(title));
                    }
                    if !(self.replaying && self.suppress_replay) {
                        self.apply(updates);
                    }
                }
            }
            return Ok(());
        }

        // 3. Response to one of our requests.
        if let Some(id) = msg.get("id").and_then(Value::as_u64) {
            if let Some(pending) = self.inflight.remove(&id) {
                let err = msg.get("error").map(p::format_rpc_error);
                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                self.on_response(out, pending, err, &result).await?;
            } else if self.given_up.remove(&id) {
                tracing::warn!(session = %self.session_id, id, error = msg.get("error").is_some(), "ACP: a request given up on as unanswered was answered after all; its answer is not acted on");
            }
        }
        Ok(())
    }

    async fn on_response(
        &mut self,
        out: &mut Out,
        pending: PendingRpc,
        err: Option<String>,
        result: &Value,
    ) -> anyhow::Result<()> {
        let label = self.label();
        match pending {
            PendingRpc::Initialize => {
                if let Some(err) = err {
                    anyhow::bail!("{label} initialize failed: {err}");
                }
                self.on_initialize(out, result).await?;
            }
            PendingRpc::SessionLoad { acp_id, replays } => {
                self.replaying = false;
                self.suppress_replay = false;
                self.loading = None;
                match err {
                    Some(err) if self.preset.run().require_resume => {
                        // Not for a login that ran out, say.
                        if says_gone(&err) {
                            self.store.note_resume_refused(&self.session_id);
                        }
                        anyhow::bail!(
                            "{label} could not resume the earlier session ({err}), and this one had to continue its conversation; it was not started fresh"
                        );
                    }
                    Some(err) => {
                        tracing::warn!(session = %self.session_id, %err, "ACP resume failed; starting a fresh session");
                        self.apply(vec![AgentUpdate::Notice(format!(
                            "{label} could not resume the earlier session ({err}), so this is a fresh one."
                        ))]);
                        self.send_new(out).await?;
                    }
                    None => {
                        let _ = replays;
                        // A loaded session already holds the instructions.
                        self.instructions = None;
                        let sid = result
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&acp_id)
                            .to_owned();
                        self.bootstrap(out, result, sid).await?;
                    }
                }
            }
            PendingRpc::SessionNew => {
                if let Some(err) = err {
                    anyhow::bail!("{label} session/new failed: {err}");
                }
                let sid = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("{label} session/new returned no sessionId"))?
                    .to_owned();
                self.bootstrap(out, result, sid).await?;
            }
            PendingRpc::InitialModel { model } => match err {
                Some(err) => {
                    tracing::warn!(session = %self.session_id, %err, "initial ACP model switch failed");
                    self.apply(vec![AgentUpdate::Notice(format!(
                        "{label} did not switch to {model}: {err}"
                    ))]);
                }
                None => self.observe_model_result(result, Some(&model)),
            },
            PendingRpc::InitialEffort => match err {
                Some(err) => {
                    tracing::warn!(session = %self.session_id, %err, "initial ACP effort switch failed")
                }
                None => self.observe_model_result(result, None),
            },
            PendingRpc::InitialMode { target } => match err {
                Some(err) => {
                    self.answered_mode(&target);
                    tracing::warn!(session = %self.session_id, %err, "initial ACP mode switch failed");
                    self.apply(vec![AgentUpdate::Notice(format!(
                        "{label} did not switch to the {} mode: {err}",
                        target.canonical
                    ))]);
                    if let Some(current) = self.modes.current.clone() {
                        self.observe_mode(&current);
                    }
                }
                None => {
                    self.answered_mode(&target);
                    if let Some(mode) = &target.acp_mode {
                        self.modes.current = Some(mode.clone());
                    }
                    // A switch the user made meanwhile already says what
                    // Workspacer shows (and its own request follows this one).
                    if !self.user_switched {
                        self.store
                            .set_observed_permission_mode(&self.session_id, &target.canonical);
                    }
                }
            },
            PendingRpc::Prompt {
                is_compact,
                pre_tokens,
            } => {
                self.in_flight_prompt = false;
                self.prompt_at_work = None;
                self.ts.close_thought_block();
                // Requests the agent left parked at turn end are moot.
                if self.cancel_parked(out).await {
                    self.resolve_card();
                }
                let mut updates = self.ts.show_held();
                if let Some(err) = err {
                    if is_compact {
                        updates.push(AgentUpdate::Compacting(false));
                    }
                    updates.push(AgentUpdate::Error(err));
                } else {
                    if let Some(usage) =
                        p::extract_prompt_usage(result, self.ts.current_model.as_deref())
                    {
                        updates.push(usage);
                    }
                    if is_compact {
                        updates.push(AgentUpdate::Compacted {
                            trigger: Some("manual".into()),
                            pre_tokens,
                            post_tokens: self.ts.last_context_tokens,
                        });
                    }
                    let reason = result["stopReason"].as_str();
                    updates.extend(reason.and_then(|r| crate::providers::cut_short(&label, r)));
                }
                if let Some(sid) = self.acp_session.clone() {
                    let ids = self.ts.subagent_tool_ids.clone();
                    self.preset
                        .after_turn(&self.store, &self.session_id, &sid, &ids, true)
                        .await;
                }
                if self.pending_prompts.is_empty() {
                    updates.push(AgentUpdate::Idle);
                }
                self.apply(updates);
            }
            PendingRpc::ModelSwitch {
                model,
                remaining_effort,
                fallback_compound,
                reply,
            } => {
                if let Some(err) = err {
                    // A compound id (`gemini-4-neon-xhigh`): retry it split.
                    match (fallback_compound, self.acp_session.clone()) {
                        (Some((base, eff)), Some(sid)) => {
                            let (method, params) =
                                p::model_request(self.channels.model, &sid, &base)
                                    .unwrap_or(("session/set_config_option", Value::Null));
                            self.send(
                                out,
                                method,
                                params,
                                PendingRpc::ModelSwitch {
                                    model: base,
                                    remaining_effort: remaining_effort.or(Some(eff)),
                                    fallback_compound: None,
                                    reply,
                                },
                            )
                            .await?;
                        }
                        _ => reply.send(Err(err)),
                    }
                } else {
                    self.observe_model_result(result, Some(&model));
                    match (remaining_effort, self.acp_session.clone()) {
                        (Some(effort), Some(sid)) if self.channels.effort => {
                            let (method, params) = p::effort_request(&sid, &effort);
                            self.send(out, method, params, PendingRpc::EffortSwitch { reply })
                                .await?;
                        }
                        _ => reply.send(Ok(())),
                    }
                }
            }
            PendingRpc::EffortSwitch { reply } => match err {
                Some(err) => reply.send(Err(err)),
                None => {
                    self.observe_model_result(result, None);
                    reply.send(Ok(()));
                }
            },
            PendingRpc::PermissionMode { target, reply } => match err {
                Some(err) => {
                    self.answered_mode(&target);
                    if !self.journal_replay {
                        self.preset.sidecar().clear_switching(&self.session_id);
                    }
                    reply.send(Err(err))
                }
                None => {
                    self.answered_mode(&target);
                    let canonical = self.finish_mode_switch(out, target).await;
                    reply.send(Ok(canonical));
                }
            },
            PendingRpc::Close => {}
        }
        Ok(())
    }

    /// A model/effort switch went through: read the agent's `configOptions`
    /// when it sent them, else take the model we asked for.
    fn observe_model_result(&mut self, result: &Value, model: Option<&str>) {
        let mut updates = Vec::new();
        let mut meta = UpdateMeta::default();
        if let Some(opts) = result.get("configOptions").and_then(Value::as_array) {
            p::observe_config_options(opts, &mut self.ts, &mut updates, &mut meta);
            if let Some(mode) = meta.observed_mode {
                self.observe_mode(&mode);
            }
        }
        if meta.model.is_none() {
            if let Some(model) = model {
                self.ts.current_model = Some(model.to_owned());
                updates.push(p::model_update(model));
            }
        }
        self.apply(updates);
    }

    /// The `sessionId` of an update that names an ACP session other than
    /// the one this driver runs (or is loading). Updates that name none
    /// are taken as ours.
    fn foreign_session(&self, params: &Value) -> Option<String> {
        let named = params.get("sessionId").and_then(Value::as_str)?;
        let ours = self.acp_session.as_deref().or(self.loading.as_deref())?;
        (named != ours).then(|| named.to_owned())
    }

    /// The agent answered the `session/set_mode` for `target`.
    fn answered_mode(&mut self, target: &ModeTarget) {
        if self.wanted_mode == target.acp_mode {
            self.wanted_mode = None;
        }
    }

    /// A mode switch took effect (or needed no request).
    async fn finish_mode_switch(&mut self, out: &mut Out, target: ModeTarget) -> String {
        self.set_permission(&target);
        if let Some(mode) = &target.acp_mode {
            self.modes.current = Some(mode.clone());
        }
        self.store
            .set_observed_permission_mode(&self.session_id, &target.canonical);
        if target.yolo && !self.journal_replay && self.approve_parked(out).await {
            self.resolve_card();
        }
        target.canonical
    }

    // ── Controls ─────────────────────────────────────────────────────────

    async fn on_prompt(&mut self, out: &mut Out, prompt: ManagedPrompt) {
        let now = self.in_flight_prompt && prompt.delivery == Delivery::Now;
        let queued = QueuedPrompt {
            prompt,
            is_compact: false,
        };
        if now {
            // Send now: stop this turn and run the message next. A parked
            // approval is cancelled with it, so its card goes too.
            if self.cancel_turn(out).await {
                self.resolve_card();
            }
            self.pending_prompts.push_front(queued);
        } else {
            self.pending_prompts.push_back(queued);
        }
    }

    async fn on_decision(
        &mut self,
        out: &mut Out,
        decision: ManagedDecision,
    ) -> anyhow::Result<()> {
        let Some(head) = self.parked.front() else {
            return Ok(());
        };
        if decision
            .request_id
            .as_deref()
            .is_some_and(|req| req != head.pending_id)
        {
            return Ok(());
        }
        if let Some(always_id) = decision.always_option.as_deref() {
            if !head.always_map.iter().any(|(id, _)| id == always_id) {
                return Ok(());
            }
        }
        let Some(head) = self.parked.pop_front() else {
            return Ok(());
        };
        let outcome = self.outcome(&head, &decision);
        write_json_line(out, &p::permission_reply(&head, outcome)).await?;
        if !decision.approve {
            if let Some(note) = decision
                .note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let tool_name = head
                    .tool
                    .as_deref()
                    .or(head.summary.as_deref())
                    .unwrap_or("tool");
                let note = format!("Denied {tool_name}: {note}");
                self.pending_prompts.push_back(QueuedPrompt::text(note));
            }
        }
        self.advance_cards();
        Ok(())
    }

    async fn on_model_switch(
        &mut self,
        out: &mut Out,
        switch: ModelSwitch,
        reply: oneshot::Sender<Result<(), String>>,
    ) -> anyhow::Result<()> {
        let label = self.label();
        let Some(sid) = self.acp_session.clone() else {
            let _ = reply.send(Err(format!("the {label} session is still starting")));
            return Ok(());
        };
        match switch {
            ModelSwitch {
                model: Some(model),
                effort,
            } => {
                let Some((method, params)) = p::model_request(self.channels.model, &sid, &model)
                else {
                    let _ = reply.send(Err(format!("{label} offers no model choice")));
                    return Ok(());
                };
                let fallback = (self.preset.splits_compound_models()
                    && self.channels.model == ModelChannel::ConfigOption)
                    .then(|| p::split_compound_model(&model))
                    .flatten()
                    .map(|(b, e)| (b.to_owned(), e.to_owned()));
                self.send(
                    out,
                    method,
                    params,
                    PendingRpc::ModelSwitch {
                        model,
                        remaining_effort: effort,
                        fallback_compound: fallback,
                        reply: reply.into(),
                    },
                )
                .await
            }
            ModelSwitch {
                model: None,
                effort: Some(effort),
            } => {
                if !self.channels.effort {
                    let _ = reply.send(Err(format!("{label} has no reasoning-effort setting")));
                    return Ok(());
                }
                let (method, params) = p::effort_request(&sid, &effort);
                self.send(
                    out,
                    method,
                    params,
                    PendingRpc::EffortSwitch {
                        reply: reply.into(),
                    },
                )
                .await
            }
            ModelSwitch {
                model: None,
                effort: None,
            } => {
                let _ = reply.send(Ok(()));
                Ok(())
            }
        }
    }

    async fn on_permission_switch(
        &mut self,
        out: &mut Out,
        mode: String,
        reply: oneshot::Sender<Result<String, String>>,
    ) -> anyhow::Result<()> {
        let target = match self.preset.resolve_mode(&mode, &self.modes) {
            Ok(target) => target,
            Err(err) => {
                let _ = reply.send(Err(err));
                return Ok(());
            }
        };
        let Some(sid) = self.acp_session.clone() else {
            let _ = reply.send(Err(format!(
                "the {} session is still starting",
                self.label()
            )));
            return Ok(());
        };
        self.user_switched = true;
        let heading_for = self
            .wanted_mode
            .clone()
            .or_else(|| self.modes.current.clone());
        match target.acp_mode.clone() {
            Some(acp_mode) if heading_for.as_deref() != Some(acp_mode.as_str()) => {
                self.preset
                    .sidecar()
                    .record_switching(&self.session_id, &target);
                self.wanted_mode = Some(acp_mode.clone());
                self.send(
                    out,
                    "session/set_mode",
                    json!({ "sessionId": sid, "modeId": acp_mode }),
                    PendingRpc::PermissionMode {
                        target,
                        reply: reply.into(),
                    },
                )
                .await
            }
            // Already there (or the agent has no modes): only Workspacer's
            // own approval handling changes.
            _ => {
                let canonical = self.finish_mode_switch(out, target).await;
                let _ = reply.send(Ok(canonical));
                Ok(())
            }
        }
    }

    fn on_session_control(
        &mut self,
        action: SessionControlAction,
        reply: oneshot::Sender<Result<Value, String>>,
    ) {
        let label = self.label();
        match action {
            SessionControlAction::Compact { instructions } => {
                let args = instructions
                    .map(|i| i.trim().to_string())
                    .filter(|i| !i.is_empty());
                let text = match &args {
                    Some(args) => format!("/compact {args}"),
                    None => "/compact".to_string(),
                };
                self.conv.push(
                    &self.session_id,
                    vec![ConversationItem::SlashCommand {
                        name: "compact".into(),
                        args,
                        timestamp: None,
                    }],
                );
                self.pending_prompts.push_back(QueuedPrompt {
                    is_compact: true,
                    ..QueuedPrompt::text(text)
                });
                let _ = reply.send(Ok(json!({ "queued": true })));
            }
            SessionControlAction::RewindFiles { .. } => {
                let _ = reply.send(Err(format!("file rewind is not supported by {label}")));
            }
            SessionControlAction::Revert { .. } => {
                let _ = reply.send(Err(format!("turn revert is not supported by {label}")));
            }
            SessionControlAction::LaunchConfig => {
                let _ = reply.send(Err(
                    "only a Claude stream session can be asked through a fork".into(),
                ));
            }
            SessionControlAction::ForkPoint { .. } => {
                let _ = reply.send(Err(format!("session fork is not supported by {label}")));
            }
        }
    }

    // ── Journal replay ───────────────────────────────────────────────────

    /// One line the previous engine wrote to the agent, met while replaying
    /// the journal. Requests of ours are remembered (continuing the id
    /// sequence) so their responses are understood; an answer to one of the
    /// agent's permission requests unparks it; a prompt marks the turn in
    /// flight, shows in the conversation, and means the instructions went
    /// out. Requests the replayed loop issues itself (the handshake,
    /// bootstrap config) are already known and left as they are.
    fn replay_sent(&mut self, value: &Value, sent_keys: &mut HashSet<String>) {
        let Some(key) = rpc_key(value) else {
            return;
        };
        sent_keys.insert(key);
        let Some(method) = value.get("method").and_then(Value::as_str) else {
            // Our answer to one of the agent's requests.
            let id = value.get("id");
            let was_head = self
                .parked
                .front()
                .is_some_and(|head| Some(&head.rpc_id) == id);
            self.parked.retain(|perm| Some(&perm.rpc_id) != id);
            if was_head {
                self.advance_cards();
            }
            return;
        };
        let Some(id) = value.get("id").and_then(Value::as_u64) else {
            return;
        };
        self.next_rpc_id = self.next_rpc_id.max(id + 1);
        if self.inflight.contains_key(&id) {
            return;
        }
        let params = value.get("params").unwrap_or(&Value::Null);
        let pending = match method {
            "initialize" => PendingRpc::Initialize,
            "session/new" => PendingRpc::SessionNew,
            "session/load" | "session/resume" => {
                let acp_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.loading = Some(acp_id.clone()).filter(|id| !id.is_empty());
                PendingRpc::SessionLoad {
                    acp_id,
                    replays: method == "session/load",
                }
            }
            "session/prompt" => {
                let text: String = params
                    .get("prompt")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n");
                // The previous engine sent the armed instructions with it.
                let text = match self.instructions.take() {
                    Some(instructions) => text
                        .strip_prefix(&format!(
                            "{instructions}{}",
                            crate::session::launch_preamble::SEPARATOR
                        ))
                        .map(str::to_owned)
                        .unwrap_or(text),
                    None => text,
                };
                let is_compact = text == "/compact" || text.starts_with("/compact ");
                self.replayed_prompts.push(text.clone());
                note_user_send(&self.store, &self.session_id, &mut self.cur_mode);
                let update = if is_compact {
                    AgentUpdate::Compacting(true)
                } else {
                    AgentUpdate::UserText(text)
                };
                self.conv.begin(Step::Sent);
                self.apply(vec![update]);
                self.conv.end();
                self.ts.begin_turn();
                set_mode(
                    &self.store,
                    &self.session_id,
                    SessionMode::Responding,
                    PendingWrite::Keep,
                    &mut self.cur_mode,
                );
                self.in_flight_prompt = true;
                self.prompts_sent += 1;
                PendingRpc::Prompt {
                    is_compact,
                    pre_tokens: self.ts.last_context_tokens,
                }
            }
            "session/set_config_option" => match params.get("configId").and_then(Value::as_str) {
                Some("model") => PendingRpc::ModelSwitch {
                    model: params
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    remaining_effort: None,
                    fallback_compound: None,
                    reply: Reply::none(),
                },
                _ => PendingRpc::EffortSwitch {
                    reply: Reply::none(),
                },
            },
            "session/set_model" => PendingRpc::ModelSwitch {
                model: params
                    .get("modelId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                remaining_effort: None,
                fallback_compound: None,
                reply: Reply::none(),
            },
            "session/set_mode" => {
                let mode_id = params
                    .get("modeId")
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_owned();
                // Whether the previous engine meant to bypass approvals is
                // not on the wire. A switch still unanswered was recorded
                // before it went out; any other only shapes the replay, and
                // the recorded handling is restored once it is done. Never
                // the launch's: the user may have switched since.
                let target = match self
                    .restored
                    .switching
                    .clone()
                    .filter(|t| t.acp_mode.as_deref() == Some(mode_id.as_str()))
                {
                    Some(target) => target,
                    None => {
                        let plain = self.preset.observed_mode(&mode_id, false, &self.modes);
                        let yolo = plain == "bypassPermissions";
                        ModeTarget {
                            canonical: self.preset.observed_mode(&mode_id, yolo, &self.modes),
                            acp_mode: Some(mode_id),
                            yolo,
                        }
                    }
                };
                self.user_switched = true;
                self.wanted_mode = target.acp_mode.clone();
                PendingRpc::PermissionMode {
                    target,
                    reply: Reply::none(),
                }
            }
            "session/close" => PendingRpc::Close,
            _ => return,
        };
        self.inflight.insert(id, pending);
    }
}

async fn drive<P: Preset>(
    store: SessionStore,
    conv: ConversationStore,
    preset: Arc<P>,
    mut agent: AgentProcess,
    reattach: Option<Reattach>,
) -> anyhow::Result<()> {
    let run = preset.run().clone();
    let session_id = run.session_id.clone();
    let label = preset.label().to_owned();
    let conv = conv.from_source(&session_id, &agent.life());
    let io = agent.take_io()?;

    // Drain stderr so the child never blocks on a full pipe; keep a bounded
    // tail for diagnostics.
    let stderr_tail = Arc::new(std::sync::Mutex::new(String::new()));
    let stderr_task = io
        .stderr
        .map(|stderr| keep_stderr(stderr, stderr_tail.clone()));

    let (prompt_tx, mut prompt_rx) = mpsc::unbounded_channel::<ManagedPrompt>();
    let (dec_tx, mut dec_rx) = mpsc::unbounded_channel::<ManagedDecision>();
    let (model_tx, mut model_rx) = mpsc::unbounded_channel::<ConfirmedModelSwitch>();
    let (perm_tx, mut perm_rx) = mpsc::unbounded_channel::<ManagedPermissionSwitch>();
    let (ctl_tx, mut ctl_rx) = mpsc::unbounded_channel::<ManagedSessionControl>();
    let (int_tx, mut int_rx) = mpsc::unbounded_channel::<()>();
    let yolo_live = Arc::new(AtomicBool::new(run.yolo));

    // Register store channels BEFORE booting so queued first messages and live
    // controls arrive cleanly even while `initialize` / `session/new` is in flight.
    store.register_managed_prompt(&session_id, prompt_tx);
    store.register_managed_decision(&session_id, dec_tx);
    store.register_managed_confirmed_model_switch(&session_id, model_tx);
    store.register_managed_permission_mode(&session_id, perm_tx);
    store.register_managed_session_control(&session_id, ctl_tx);
    store.register_managed_interrupt(&session_id, int_tx);
    store.register_managed_yolo(&session_id, yolo_live.clone(), run.yolo);

    // Seed the observed permission mode before the first turn.
    let launch = preset.launch_mode();
    let launch_canonical = p::canonical_mode(&launch).unwrap_or("default");
    yolo_live.store(
        run.yolo || launch_canonical == "bypassPermissions",
        Ordering::Relaxed,
    );
    store.set_observed_permission_mode(&session_id, launch_canonical);

    let mut acc = UsageAcc::new();
    acc.additive();
    if preset.estimates_costs() {
        acc.estimate_costs();
    }
    acc.seed_model(run.model.as_deref());
    acc.count_on_from(run.used.clone());

    // An agent whose journal shows nothing was ever written to it was never
    // initialized: `initialize` is the first thing any driver writes. The
    // engine that started it stopped in the instant between the process
    // coming up and that write. Replaying an empty conversation and then
    // waiting would leave it silent for good, so it is driven as the fresh
    // agent it is; whoever waits on the replay is told once it is under way.
    // A journal that lost a write to the agent proves nothing of the kind:
    // that write may have been `initialize`, and a second one would start a
    // second session in it. Only an agent that never answered anything
    // cannot have acted on it: that one is started afresh, and only when
    // what it wrote is all on record (no stdout append lost, no line cut
    // short), since a missing answer proves nothing. One that did answer,
    // or may have, holds a session this engine cannot place (no request of
    // ours is on record), and replaying it would leave the session silent
    // for good, never ready and never timed out: it is ended, and said so.
    let unheard = reattach.as_ref().map_or(0, |found| {
        let lines = crate::agent_shim::journal_lines(found.records.clone());
        let said = lines.iter().filter(|(stream, _)| *stream == Stream::Stdout);
        said.count()
    });
    let gone = agent.is_gone();
    let (reattach, mut untold) = match reattach {
        // Nobody to start a session with.
        Some(found) if gone => (Some(found), None),
        Some(found)
            if never_told(&found.records)
                && found.stdin_unjournaled
                && !found.stdout_incomplete
                && !ever_answered(&found.records) =>
        {
            tracing::warn!(session = %session_id, agent = %preset.label(), "ACP: the reattached agent's journal is missing a write to it, but the agent never answered one; starting its session");
            (None, found.replayed)
        }
        Some(found) if never_told(&found.records) && found.stdin_unjournaled => {
            drop(io.stdin);
            drop(io.stdout);
            let teardown = agent.shutdown(CLOSE_GRACE).await;
            tracing::warn!(session = %session_id, agent = %preset.label(), ?teardown, stdout_incomplete = found.stdout_incomplete, "ACP: the reattached agent's journal is missing a write to it, and it answered or may have; stopped");
            anyhow::bail!(
                "{} was left running by the previous engine, but its record lost a message sent to it, so its session could not be picked up; it was stopped — start the session again",
                preset.label()
            );
        }
        Some(found) if never_told(&found.records) => {
            tracing::info!(session = %session_id, agent = %preset.label(), "ACP: the reattached agent was never initialized; starting its session");
            (None, found.replayed)
        }
        other => (other, None),
    };
    if reattach.is_none() {
        // Nothing is replayed. What it wrote before anyone spoke to it counts.
        conv.skip(unheard);
        conv.caught_up();
    }

    let mut d = Driver {
        preset: preset.clone(),
        store: store.clone(),
        conv,
        session_id: session_id.clone(),
        cur_mode: SessionMode::Input,
        acc,
        // Never seeded from the launch model: see `TranslateState::current_model`.
        ts: TranslateState {
            earlier_cost_usd: run.used.cost_usd,
            ..TranslateState::with_thought_prefix(preset.thought_prefix())
        },
        next_rpc_id: 1,
        inflight: HashMap::new(),
        acp_session: None,
        ready: false,
        in_flight_prompt: false,
        replaying: false,
        suppress_replay: false,
        terminated_by_us: false,
        pending_prompts: VecDeque::new(),
        prompt_at_work: None,
        prompts_sent: 0,
        replayed_prompts: Vec::new(),
        queue_kept: (0, false, 0),
        stint: agent.stint(),
        parked: VecDeque::new(),
        caps: AgentCaps::default(),
        channels: Channels::default(),
        modes: ModeCatalog::default(),
        base_models: HashSet::new(),
        yolo_live,
        instructions: None,
        journal_replay: reattach.is_some(),
        restored: if reattach.is_some() {
            preset.sidecar().permission(&session_id)
        } else {
            PermissionState::default()
        },
        wanted_mode: None,
        user_switched: false,
        loading: None,
        given_up: HashSet::new(),
    };

    // A reattached agent was initialized by the engine that spawned it: its
    // journal is replayed through this loop first, with writes captured
    // instead of sent (the agent already got them), and only what the
    // previous engine never sent goes out once the replay is done.
    let capture = crate::agent_shim::Capture::default();
    let mut replay: VecDeque<(Stream, Vec<u8>)> = VecDeque::new();
    let mut replayed: Option<oneshot::Sender<()>> = None;
    let mut sent_keys: HashSet<String> = HashSet::new();
    let mut live_stdin: Option<Out> = None;
    // The replay may be missing answers the agent gave (see
    // `Reattach::stdout_unjournaled`): requests the previous engine sent that
    // are still unanswered once it is done may never be answered.
    let mut output_unsure = false;
    let mut out: Out;
    let picked_up = reattach.is_some() || untold.is_some();
    d.adopt_queue(agent.stint_before());
    if !picked_up {
        // Of an earlier life of the session, whose end no engine saw.
        d.take_up_queue(true);
        d.leave_what_was_at_work();
        d.leave_unsent();
    }
    if let Some(Reattach {
        records,
        replayed: waiter,
        stdout_unjournaled,
        ..
    }) = reattach
    {
        output_unsure = stdout_unjournaled;
        replay = crate::agent_shim::journal_lines(records).into();
        replayed = waiter;
        live_stdin = Some(io.stdin);
        out = Box::new(capture.clone());
    } else {
        out = io.stdin;
        d.send(
            &mut out,
            "initialize",
            p::initialize_params(),
            PendingRpc::Initialize,
        )
        .await?;
        if let Some(waiter) = untold.take() {
            d.take_up_queue(false);
            let _ = waiter.send(());
        }
    }

    let mut stdout_lines = BoundedLines::new(BufReader::new(io.stdout), MAX_STDOUT_LINE);
    // A fresh agent must start its session in time; a reattached one did.
    let handshake = preset.handshake_timeout();
    let load_idle = preset.load_idle_timeout();
    let mut handshake_deadline = tokio::time::Instant::now() + handshake;
    let mut handshake_pending = live_stdin.is_none();
    // `Some(loading)` once the session failed to start in time.
    let mut timed_out: Option<bool> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let ticks = preset.ticks();
    // Requests the previous engine sent whose answers may have been lost,
    // and when they are given up on: after `load_idle` without a line from
    // the agent, not counting time the agent waits on the user (a parked
    // permission). Each is then failed as an error answer would fail it, so
    // the session is never left waiting for good.
    let mut unanswered: HashSet<u64> = HashSet::new();
    let mut answer_deadline: Option<tokio::time::Instant> = None;
    let mut awaited_user = false;
    let mut held_until = None;
    let mut turns = crate::providers::yielding::Yielding::new();

    // Also when it cannot be written to any more: what is left is told below.
    let running = async {
        loop {
            turns.let_others().await;
            if replay.is_empty() {
                if gone {
                    d.conv.caught_up();
                    break;
                }
                if let Some(mut real) = live_stdin.take() {
                    for line in capture.lines() {
                        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
                            continue;
                        };
                        if rpc_key(&value).is_some_and(|key| !sent_keys.contains(&key)) {
                            tracing::info!(session = %session_id, "ACP: sending what the previous engine never sent");
                            write_json_line(&mut real, &value).await?;
                        }
                    }
                    out = real;
                    d.conv.caught_up();
                    d.finish_replay(&mut out).await;
                    d.take_up_queue(false);
                    if output_unsure {
                        unanswered = d
                            .inflight
                            .keys()
                            .copied()
                            .filter(|id| sent_keys.contains(&format!("req:{id}")))
                            .collect();
                        if !unanswered.is_empty() {
                            tracing::warn!(session = %session_id, agent = %label, requests = unanswered.len(), "ACP: the reattached journal may be missing answers to requests still open");
                            answer_deadline = Some(tokio::time::Instant::now() + load_idle);
                        }
                    }
                    tracing::info!(session = %session_id, agent = %label, "ACP: reattached and replayed the shim journal");
                    if let Some(waiter) = replayed.take() {
                        let _ = waiter.send(());
                    }
                }
            }
            let live = live_stdin.is_none();
            if d.ready {
                handshake_pending = false;
            }
            // The idle clock stands still while the user is asked, and starts
            // afresh once they answer.
            let awaiting_user = !d.parked.is_empty();
            if answer_deadline.is_some() && (awaiting_user || awaited_user) {
                answer_deadline = Some(tokio::time::Instant::now() + load_idle);
            }
            awaited_user = awaiting_user;
            if live {
                // Also one that is sent at once.
                d.keep_queue();
            }
            d.dispatch_next_prompt(&mut out).await?;
            if !live || d.ts.held.is_empty() {
                held_until = None;
            } else {
                held_until.get_or_insert_with(|| tokio::time::Instant::now() + CALL_WAIT);
            }

            tokio::select! {
                incoming = next_incoming(&mut replay, &mut stdout_lines) => {
                    match incoming? {
                        None => break,
                        Some(Incoming::Received(line)) => {
                            let was_loading = d.loading.is_some();
                            d.conv.begin(Step::Said);
                            d.on_line(&mut out, &line).await?;
                            d.conv.end();
                            if live && answer_deadline.is_some() {
                                unanswered.retain(|id| d.inflight.contains_key(id));
                                answer_deadline = (!unanswered.is_empty())
                                    .then(|| tokio::time::Instant::now() + load_idle);
                            }
                            // A load is timed by its progress; once it is
                            // answered, what is left of the start is timed anew.
                            if handshake_pending && live {
                                if d.loading.is_some() {
                                    handshake_deadline = tokio::time::Instant::now() + load_idle;
                                } else if was_loading {
                                    handshake_deadline = tokio::time::Instant::now() + handshake;
                                }
                            }
                        }
                        Some(Incoming::Sent(bytes)) => {
                            if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                                d.replay_sent(&value, &mut sent_keys);
                            }
                        }
                    }
                }

                prompt = prompt_rx.recv(), if live => {
                    let Some(prompt) = prompt else {
                        d.terminated_by_us = true;
                        if let Some(sid) = d.acp_session.clone() {
                            if preset.closes_sessions() || d.caps.close_session {
                                let id = d.next_id();
                                let _ = write_json_line(
                                    &mut out,
                                    &p::request(id, "session/close", json!({ "sessionId": sid })),
                                )
                                .await;
                            }
                        }
                        break;
                    };
                    d.on_prompt(&mut out, prompt).await;
                }

                Some(decision) = dec_rx.recv(), if live => {
                    d.on_decision(&mut out, decision).await?;
                }

                Some(ConfirmedModelSwitch { switch, reply }) = model_rx.recv(), if live => {
                    d.on_model_switch(&mut out, switch, reply).await?;
                }

                Some(ManagedPermissionSwitch { mode, reply }) = perm_rx.recv(), if live => {
                    d.on_permission_switch(&mut out, mode, reply).await?;
                }

                Some(ManagedSessionControl { action, reply }) = ctl_rx.recv(), if live => {
                    d.on_session_control(action, reply);
                }

                Some(()) = int_rx.recv(), if live => {
                    // Stop: the turn and any approval it is parked on.
                    if d.cancel_turn(&mut out).await {
                        d.resolve_card();
                    }
                }

                _ = tokio::time::sleep_until(answer_deadline.unwrap_or_else(tokio::time::Instant::now)), if live && answer_deadline.is_some() && d.parked.is_empty() => {
                    answer_deadline = None;
                    let reason = format!(
                        "its answer is not on record (part of what {label} said was lost before this engine took over), and it sent nothing for {} seconds",
                        load_idle.as_secs_f64()
                    );
                    for id in std::mem::take(&mut unanswered) {
                        if let Some(pending) = d.inflight.remove(&id) {
                            tracing::warn!(session = %session_id, agent = %label, id, "ACP: giving up on a request whose answer may have been lost");
                            d.given_up.insert(id);
                            d.on_response(&mut out, pending, Some(reason.clone()), &Value::Null).await?;
                        }
                    }
                }

                _ = tokio::time::sleep_until(held_until.unwrap_or_else(tokio::time::Instant::now)), if held_until.is_some() => {
                    d.show_held();
                }

                _ = tokio::time::sleep_until(handshake_deadline), if handshake_pending && !d.ready => {
                    timed_out = Some(d.loading.is_some());
                    break;
                }

                _ = tick.tick(), if live && ticks && d.acp_session.is_some() => {
                    if let Some(sid) = d.acp_session.clone() {
                        let ids = d.ts.subagent_tool_ids.clone();
                        preset.after_turn(&store, &session_id, &sid, &ids, false).await;
                    }
                }
            }
        }
        anyhow::Ok(())
    };
    let ended = running.await;

    // Reject any outstanding callers cleanly before exiting.
    for (_, pending) in d.inflight.drain() {
        match pending {
            PendingRpc::ModelSwitch { reply, .. } | PendingRpc::EffortSwitch { reply } => {
                reply.send(Err(format!("the {label} session ended")));
            }
            PendingRpc::PermissionMode { reply, .. } => {
                reply.send(Err(format!("the {label} session ended")));
            }
            _ => {}
        }
    }

    // Close the agent's stdin first: an agent that reads to EOF exits on
    // its own within the grace; one that does not is terminated, then killed.
    drop(out);
    drop(live_stdin);
    d.show_held();
    if gone {
        // When the session was started again before this was read, the queue
        // is the new agent's.
        let life = agent.life();
        let queue = d.preset.sidecar().queue(&session_id);
        let whose = queue.map(|queue| queue.stint).unwrap_or_default();
        if whose.is_empty() || whose.split('#').next() == Some(&life) {
            d.take_up_queue(true);
        }
        if d.in_flight_prompt {
            let cut_off = crate::providers::cut_off(&d.conv, &session_id);
            d.apply(cut_off.into_iter().collect());
        }
    }
    let left = crate::providers::left_in(&mut prompt_rx).map(|prompt| QueuedPrompt {
        prompt,
        is_compact: false,
    });
    d.pending_prompts.extend(left);
    d.leave_unsent();
    // Before its journal goes.
    crate::providers::save_chat(&d.conv, &session_id).await;
    if d.terminated_by_us {
        store.said_last_words(&session_id);
    }
    let teardown = agent.shutdown(CLOSE_GRACE).await;
    ended?;
    if d.terminated_by_us || gone {
        return Ok(());
    }
    // The agent went away by itself: report it, with its last words.
    if let Some(task) = stderr_task {
        let _ = tokio::time::timeout(STDERR_GRACE, task).await;
    }
    let tail = stderr_tail
        .lock()
        .ok()
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let detail = if tail.is_empty() {
        format!("{teardown:?}")
    } else {
        format!("{teardown:?}: {tail}")
    };
    if let Some(loading) = timed_out {
        let said = if tail.is_empty() {
            String::new()
        } else {
            format!("; its last output: {tail}")
        };
        if loading {
            anyhow::bail!(
                "{label} sent nothing for {} seconds while loading the earlier session, so it was stopped{said}",
                load_idle.as_secs_f64()
            );
        }
        anyhow::bail!(
            "{label} did not start its session within {} seconds, so it was stopped{said}",
            handshake.as_secs_f64()
        );
    }
    if !d.ready {
        anyhow::bail!("{label} exited before its session started ({detail})");
    }
    if d.in_flight_prompt {
        anyhow::bail!("{label} exited mid-turn ({detail})");
    }
    Ok(())
}

/// Read the agent's stderr to its end, keeping the last 2 KiB in `tail`.
fn keep_stderr(
    stderr: impl tokio::io::AsyncRead + Unpin + Send + 'static,
    tail: Arc<std::sync::Mutex<String>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut reader = BoundedLines::new(BufReader::new(stderr), MAX_STDERR_LINE);
        while let Ok(Some((line, _))) = reader.next_line().await {
            tracing::debug!(target: "acp_agent_stderr", "{line}");
            if let Ok(mut buf) = tail.lock() {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&line);
                if buf.len() > 2048 {
                    let cut = buf.len() - 2048;
                    let boundary = buf.ceil_char_boundary(cut);
                    buf.drain(..boundary);
                }
            }
        }
    })
}

/// [`probe_session`] for somebody testing the agent: it gets as long to start
/// as a session does, and a failure ends with the agent's last stderr output,
/// which may hold anything the agent was given.
pub async fn test_session(mut cmd: Command, cwd: &str, label: &str) -> anyhow::Result<Value> {
    cmd.stderr(Stdio::piped());
    let tail = Arc::new(std::sync::Mutex::new(String::new()));
    let outcome = probe(
        cmd,
        cwd,
        label,
        false,
        true,
        HANDSHAKE_TIMEOUT,
        Some(tail.clone()),
    )
    .await;
    outcome.map_err(|error| {
        let said = tail.lock().map(|s| s.trim().to_owned()).unwrap_or_default();
        if said.is_empty() {
            error
        } else {
            anyhow::anyhow!("{error:#}; its last output: {said}")
        }
    })
}

/// A short-lived handshake (`initialize` → `session/new` → `session/close`)
/// for the agent's model catalog: the `session/new` result. `cmd` is the
/// agent's command (program, argv, env); `close` sends `session/close` even
/// when the agent does not advertise it.
pub async fn probe_session(
    mut cmd: Command,
    cwd: &str,
    label: &str,
    close: bool,
    check_version: bool,
) -> anyhow::Result<Value> {
    cmd.stderr(Stdio::null());
    let within = Duration::from_secs(20);
    probe(cmd, cwd, label, close, check_version, within, None).await
}

/// The handshake behind both; the agent's stderr goes to `said` if it is
/// piped.
async fn probe(
    mut cmd: Command,
    cwd: &str,
    label: &str,
    close: bool,
    check_version: bool,
    within: Duration,
    said: Option<Arc<std::sync::Mutex<String>>>,
) -> anyhow::Result<Value> {
    cmd.current_dir(cwd)
        .scrub_host_authority()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .no_console_window();
    // Its own group: a wrapper (`npx`, a script) may leave the agent behind.
    let mut group = crate::provider_group::ProviderGroup::spawn(&mut cmd)
        .with_context(|| format!("failed to launch {label}"))?;
    let child = group.child_mut();
    let testing = said.is_some();
    let stderr_task = said
        .and_then(|tail| Some((child.stderr.take()?, tail)))
        .map(|(stderr, tail)| keep_stderr(stderr, tail));
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("{label} stdin unavailable"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("{label} stdout unavailable"))?;
    let mut lines = BoundedLines::new(BufReader::new(stdout), MAX_STDOUT_LINE);

    async fn read_reply(
        lines: &mut BoundedLines<BufReader<tokio::process::ChildStdout>>,
        expected_id: u64,
        label: &str,
    ) -> anyhow::Result<Value> {
        while let Some((line, _)) = lines.next_line().await? {
            let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if val.get("id").and_then(Value::as_u64) == Some(expected_id)
                && val.get("method").is_none()
            {
                return Ok(val);
            }
        }
        anyhow::bail!("{label} closed stdout before replying to request {expected_id}")
    }

    let work = async {
        write_json_line(
            &mut stdin,
            &p::request(1, "initialize", p::initialize_params()),
        )
        .await?;
        let init = read_reply(&mut lines, 1, label).await?;
        if let Some(err) = init.get("error") {
            anyhow::bail!("{label} initialize failed: {}", p::format_rpc_error(err));
        }
        let init = init.get("result").cloned().unwrap_or(Value::Null);
        if check_version {
            p::negotiate_version(&init).map_err(|err| anyhow::anyhow!("{label}: {err}"))?;
        }
        let caps = AgentCaps::from_initialize(&init);
        write_json_line(
            &mut stdin,
            &p::request(2, "session/new", json!({ "cwd": cwd, "mcpServers": [] })),
        )
        .await?;
        let new_reply = read_reply(&mut lines, 2, label).await?;
        if let Some(err) = new_reply.get("error") {
            anyhow::bail!("{label} session/new failed: {}", p::format_rpc_error(err));
        }
        let result = new_reply.get("result").cloned().unwrap_or(Value::Null);
        let sid = result.get("sessionId").and_then(Value::as_str);
        // As a session would refuse it.
        if testing && sid.is_none_or(str::is_empty) {
            anyhow::bail!("{label} session/new returned no sessionId");
        }
        if let Some(sid) = sid {
            if close || caps.close_session {
                let _ = write_json_line(
                    &mut stdin,
                    &p::request(3, "session/close", json!({ "sessionId": sid })),
                )
                .await;
                let _ =
                    tokio::time::timeout(Duration::from_secs(2), read_reply(&mut lines, 3, label))
                        .await;
            }
        }
        Ok::<Value, anyhow::Error>(result)
    };

    let outcome = tokio::time::timeout(within, work)
        .await
        .unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "timed out waiting for {label}'s model catalog"
            ))
        });
    // An agent that exits by itself says why just after it closes stdout.
    drop(stdin);
    let _ = group.shutdown(Duration::ZERO).await;
    if let Some(mut task) = stderr_task {
        // A process of the agent's own may hold stderr open for longer.
        if tokio::time::timeout(STDERR_GRACE, &mut task).await.is_err() {
            task.abort();
        }
    }
    outcome
}

/// The agent's `error` to a `session/load` says that it has no such session, so
/// that asking again is no use.
fn says_gone(error: &str) -> bool {
    let error = error.to_lowercase();
    let none = ["not found", "no such", "unknown", "does not exist"];
    (error.contains("session") || error.contains("resource"))
        && none.iter().any(|none| error.contains(none))
}

#[cfg(test)]
mod reattach_tests {
    use super::never_told;
    use crate::agent_shim::{Record, Stream};

    /// The smallest preset the driver loop runs: the agent is whatever the
    /// test spawns, so `command` is never used.
    struct TestPreset {
        run: super::Run,
    }

    impl super::Preset for TestPreset {
        fn label(&self) -> &str {
            "test-acp"
        }
        fn load_idle_timeout(&self) -> std::time::Duration {
            std::time::Duration::from_millis(300)
        }
        fn provider(&self) -> super::Provider {
            super::Provider::Acp
        }
        fn run(&self) -> &super::Run {
            &self.run
        }
        fn command(&self) -> super::Command {
            super::Command::new("false")
        }
        fn shim_record(&self) -> super::EngineRecord {
            super::EngineRecord {
                session_id: self.run.session_id.clone(),
                provider: "acp".into(),
                transport: "acp".into(),
                config: serde_json::Value::Null,
            }
        }
        fn sidecar(&self) -> super::Sidecar {
            super::Sidecar::agent("test-acp-reattach")
        }
        fn mcp_servers(&self, _caps: &super::AgentCaps) -> serde_json::Value {
            serde_json::json!([])
        }
        fn resolve_mode(
            &self,
            requested: &str,
            _modes: &super::ModeCatalog,
        ) -> Result<super::ModeTarget, String> {
            Err(format!("no modes: {requested}"))
        }
        fn observed_mode(&self, mode_id: &str, _yolo: bool, _modes: &super::ModeCatalog) -> String {
            mode_id.to_string()
        }
    }

    /// What the reattaching driver loop itself writes to an agent, given the
    /// journal the previous engine left, and whether it told the waiter the
    /// replay was done: run against a child that records its stdin and says
    /// nothing.
    #[cfg(unix)]
    async fn written_on_reattach(
        records: Vec<Record>,
        stdin_unjournaled: bool,
        stdout_incomplete: bool,
    ) -> (Vec<serde_json::Value>, bool, Option<String>) {
        written_on_reattach_with(
            records,
            stdin_unjournaled,
            stdout_incomplete,
            stdout_incomplete,
        )
        .await
    }

    /// [`written_on_reattach`], with whether the shim lost a stdout append
    /// given apart from whether the replay may be missing output at all.
    #[cfg(unix)]
    async fn written_on_reattach_with(
        records: Vec<Record>,
        stdin_unjournaled: bool,
        stdout_incomplete: bool,
        stdout_unjournaled: bool,
    ) -> (Vec<serde_json::Value>, bool, Option<String>) {
        let Reattached {
            driver,
            done,
            dir,
            sink,
            ..
        } = reattached(
            records,
            stdin_unjournaled,
            stdout_incomplete,
            stdout_unjournaled,
        )
        .await;
        let told = matches!(
            tokio::time::timeout(std::time::Duration::from_secs(5), done).await,
            Ok(Ok(()))
        );
        let read = || -> Vec<serde_json::Value> {
            std::fs::read_to_string(&sink)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let mut lines = read();
        while lines.is_empty() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            lines = read();
        }
        // And longer still, so a second copy would be seen.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let lines = read();
        let ended = ended(driver).await;
        let _ = std::fs::remove_dir_all(&dir);
        (lines, told, ended)
    }

    /// How a driver loop ended, if it did: still running is `None` (and it
    /// is stopped).
    #[cfg(unix)]
    async fn ended(driver: tokio::task::JoinHandle<anyhow::Result<()>>) -> Option<String> {
        if driver.is_finished() {
            Some(match driver.await {
                Ok(Ok(())) => "ok".to_string(),
                Ok(Err(err)) => format!("{err:#}"),
                Err(err) => format!("panicked: {err}"),
            })
        } else {
            driver.abort();
            None
        }
    }

    /// A driver loop reattaching to a child that records its stdin (to
    /// `sink`) and says nothing.
    #[cfg(unix)]
    struct Reattached {
        store: crate::session::SessionStore,
        session_id: String,
        driver: tokio::task::JoinHandle<anyhow::Result<()>>,
        done: tokio::sync::oneshot::Receiver<()>,
        dir: std::path::PathBuf,
        sink: std::path::PathBuf,
    }

    #[cfg(unix)]
    async fn reattached(
        records: Vec<Record>,
        stdin_unjournaled: bool,
        stdout_incomplete: bool,
        stdout_unjournaled: bool,
    ) -> Reattached {
        let dir = crate::testtmp::dir().join(format!("acp-reattach-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let sink = dir.join("stdin.jsonl");
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c")
            .arg("cat > \"$1\"")
            .arg("sh")
            .arg(&sink)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let agent = crate::agent_shim::AgentProcess::spawn(&mut cmd, None)
            .await
            .unwrap();
        let preset = std::sync::Arc::new(TestPreset {
            run: super::Run {
                session_id: format!("acp-reattach-{}", uuid::Uuid::new_v4()),
                cwd: dir.to_string_lossy().to_string(),
                model: None,
                effort: None,
                permission_mode: None,
                resume: None,
                require_resume: false,
                yolo: false,
                facade: Default::default(),
                used: Default::default(),
            },
        });
        let store = crate::session::SessionStore::new();
        store.register_managed(
            &preset.run.session_id,
            &preset.run.cwd,
            super::Provider::Acp,
        );
        let conv = crate::session::ConversationStore::new();
        let (replayed, done) = tokio::sync::oneshot::channel();
        let session_id = preset.run.session_id.clone();
        let driver = tokio::spawn(super::drive(
            store.clone(),
            conv,
            preset,
            agent,
            Some(super::Reattach {
                records,
                replayed: Some(replayed),
                stdin_unjournaled,
                stdout_incomplete,
                stdout_unjournaled,
            }),
        ));
        Reattached {
            store,
            session_id,
            driver,
            done,
            dir,
            sink,
        }
    }

    fn initializes(lines: &[serde_json::Value]) -> usize {
        lines
            .iter()
            .filter(|line| line["method"] == "initialize")
            .count()
    }

    /// The driver loop, not just the journal's verdict: an agent the previous
    /// engine never wrote to is sent `initialize` once and its waiter is told;
    /// one that was written to is sent none; and one whose journal lost a
    /// write to it is sent none either, its waiter still told.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_reattaching_acp_driver_initializes_only_an_agent_that_never_was() {
        let (untold, told, ended) = written_on_reattach(vec![], false, false).await;
        assert_eq!(initializes(&untold), 1, "sent once: {untold:?}");
        assert!(told, "the waiter is told once the agent is under way");
        assert_eq!(ended, None, "and it runs on");

        let handshake = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n";
        let (written, told, ended) =
            written_on_reattach(vec![record(Stream::Stdin, handshake)], false, false).await;
        assert_eq!(initializes(&written), 0, "not sent again: {written:?}");
        assert!(told);
        assert_eq!(ended, None);
    }

    /// A journal that lost a write to the agent: if the agent never answered
    /// anything, the lost write cannot have started a session, so it is
    /// started afresh; if it did answer, the session it holds cannot be
    /// placed, and the loop ends at once with a reason instead of replaying
    /// into a session that is never ready and never times out.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_reattached_acp_journal_that_lost_a_write_never_leaves_it_silent() {
        let (quiet, told, ended) = written_on_reattach(vec![], true, false).await;
        assert_eq!(initializes(&quiet), 1, "never answered: started: {quiet:?}");
        assert!(told);
        assert_eq!(ended, None);

        let answer = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}\n";
        let (answered, told, ended) =
            written_on_reattach(vec![record(Stream::Stdout, answer)], true, false).await;
        assert_eq!(initializes(&answered), 0, "not risked: {answered:?}");
        assert!(!told, "no replay is reported done");
        let ended = ended.expect("the loop ends instead of waiting for good");
        assert!(
            ended.contains("could not be picked up"),
            "with a reason: {ended}"
        );
    }

    /// A journal that lost a write to the agent and may also be missing
    /// what the agent wrote back (a stdout append the shim could not
    /// journal, or a last line cut short) does not prove the agent never
    /// answered: it is stopped with a reason, never initialized again. A
    /// journal whose stdin is whole and empty still proves the agent was
    /// never told anything, whatever its stdout lost.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_reattached_acp_journal_missing_output_proves_no_silence() {
        let (lost, told, ended) = written_on_reattach(vec![], true, true).await;
        assert_eq!(initializes(&lost), 0, "not risked: {lost:?}");
        assert!(!told);
        let ended = ended.expect("the loop ends instead of initializing");
        assert!(ended.contains("could not be picked up"), "{ended}");

        let (untold, told, ended) = written_on_reattach(vec![], false, true).await;
        assert_eq!(initializes(&untold), 1, "never told: started: {untold:?}");
        assert!(told);
        assert_eq!(ended, None);
    }

    /// A reattached agent that was told things, with a request still open
    /// after the replay and its output possibly incomplete: the answer may
    /// have been lost, so once the agent says nothing for the idle limit the
    /// request is failed as an error answer would fail it (here `initialize`,
    /// which ends the session with a reason) instead of waited on for good.
    /// With its output complete the request is waited on.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_request_whose_answer_may_be_lost_is_not_waited_on_for_good() {
        let handshake = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n";
        let (written, _, ended) =
            written_on_reattach(vec![record(Stream::Stdin, handshake)], false, true).await;
        assert_eq!(initializes(&written), 0, "not sent again: {written:?}");
        let ended = ended.expect("given up on, not waited on");
        assert!(ended.contains("not on record"), "with a reason: {ended}");

        let (_, _, ended) =
            written_on_reattach(vec![record(Stream::Stdin, handshake)], false, false).await;
        assert_eq!(
            ended, None,
            "a complete record: its answer is still to come"
        );
    }

    /// Only a lost stdout write can have lost an answer: a replay that
    /// merely ended inside a line hands that line on as live output, so a
    /// request still open after it is waited on.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_line_cut_by_the_replay_is_not_a_lost_answer() {
        let handshake = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n";
        let (_, _, ended) =
            written_on_reattach_with(vec![record(Stream::Stdin, handshake)], false, true, false)
                .await;
        assert_eq!(ended, None, "its answer may still come");
    }

    /// While the agent waits on the user (a parked permission), its silence
    /// is not a lost answer: nothing is given up on.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_request_is_not_given_up_on_while_the_user_is_asked() {
        let handshake = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n";
        let asks = "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"s\",\"toolCall\":{\"toolCallId\":\"t\"},\"options\":[{\"optionId\":\"allow\",\"name\":\"Allow\",\"kind\":\"allow_once\"}]}}\n";
        let (_, _, ended) = written_on_reattach(
            vec![
                record(Stream::Stdin, handshake),
                record(Stream::Stdout, asks),
            ],
            false,
            true,
        )
        .await;
        assert_eq!(ended, None, "the user is being asked");
    }

    /// Once the user answers a parked permission, the agent gets a full idle
    /// window again before a request whose answer may be lost is given up
    /// on: the time spent waiting on the user is not counted against it.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_answer_deadline_restarts_in_full_after_the_user_answers() {
        let handshake = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n";
        let asks = "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"s\",\"toolCall\":{\"toolCallId\":\"t\"},\"options\":[{\"optionId\":\"allow\",\"name\":\"Allow\",\"kind\":\"allow_once\"}]}}\n";
        let Reattached {
            store,
            session_id,
            driver,
            done,
            dir,
            ..
        } = reattached(
            vec![
                record(Stream::Stdin, handshake),
                record(Stream::Stdout, asks),
            ],
            false,
            true,
            true,
        )
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), done)
            .await
            .unwrap()
            .unwrap();
        // Asked for longer than the idle limit (300 ms here).
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert!(!driver.is_finished(), "not given up on while asked");
        assert!(store.submit_managed_decision(&session_id, true));
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert!(!driver.is_finished(), "a full window after the answer");
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let ended = ended(driver)
            .await
            .expect("given up on after a full window");
        assert!(ended.contains("not on record"), "{ended}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ever_answered_reads_only_responses_on_stdout() {
        use super::ever_answered;
        assert!(!ever_answered(&[]));
        assert!(!ever_answered(&[record(
            Stream::Stdout,
            "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{}}\n"
        )]));
        assert!(!ever_answered(&[record(Stream::Stdout, "a banner\n")]));
        assert!(ever_answered(&[record(
            Stream::Stdout,
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{\"code\":1}}\n"
        )]));
    }

    fn record(stream: Stream, data: &str) -> Record {
        Record {
            stream,
            data: data.as_bytes().to_vec(),
        }
    }

    /// A reattached agent is initialized afresh exactly when its journal
    /// shows no engine ever wrote to it. What the agent itself printed does
    /// not count, and any line written to it means a driver got as far as
    /// `initialize` (its first write), so the journal is replayed instead.
    #[test]
    fn an_agent_is_untold_only_when_nothing_was_written_to_it() {
        assert!(never_told(&[]));
        assert!(never_told(&[
            record(Stream::Stdout, "banner\n"),
            record(Stream::Stderr, "warning\n"),
        ]));
        assert!(!never_told(&[
            record(Stream::Stdout, "banner\n"),
            record(
                Stream::Stdin,
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n"
            ),
        ]));
    }
}

#[cfg(test)]
mod gone_tests {
    #[test]
    fn only_a_session_it_does_not_have_is_gone() {
        for gone in [
            "Resource not found: abc",
            "Session not found",
            "Internal error: No such session: abc",
        ] {
            assert!(super::says_gone(gone), "{gone}");
        }
        for not in ["Authentication required", "session/load timed out", ""] {
            assert!(!super::says_gone(not), "{not}");
        }
    }
}
