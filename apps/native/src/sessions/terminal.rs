//! Per-agent interactive shells on the connected hub.
//!
//! Every shell is a real process owned by the hub's engine (`terminals.create`
//! spawns the host's login shell in the agent's folder); this client never
//! starts a process of its own. The controller keeps one shell per agent and
//! attaches to it while it is on screen. Output arrives as `pty.bytes.<id>`
//! events: the controller queues the bytes here, outside the per-frame view
//! snapshot, a background task per open terminal ([`parse`]) runs them through
//! its emulator, and the window only takes the finished [`Frame`]. Attaching
//! replays the shell's retained screen, so reopening an agent's terminal shows
//! the same shell with its output.
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

/// Bytes queued for one shell before its parser reads them. Output faster
/// than the parser cannot grow this without bound; the controller re-attaches
/// instead, which replays the current screen.
pub const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;
/// Output parsed before looking again at what the window asked for.
pub const PARSE_BYTES: usize = 64 * 1024;
/// How far a frame may fall behind while output keeps coming.
const REFRESH: Duration = Duration::from_millis(8);
/// Lines of scrollback each emulator keeps.
pub const SCROLLBACK_LINES: usize = 5_000;
/// Default size until the window has measured the terminal.
pub const DEFAULT_COLS: u16 = 100;
pub const DEFAULT_ROWS: u16 = 24;
/// Most agents with a remembered shell (persisted per hub).
pub const MAX_REMEMBERED: usize = 256;

/// What passes between the controller, the parsers and the window, per shell
/// id. The lock is only held to queue, hand over or swap, never to parse. A
/// finished frame wakes the window through [`Feed::ready`], not a view
/// republish: a noisy shell then costs a terminal redraw, not a rebuild of
/// everything else.
#[derive(Debug, Default)]
pub struct Feed {
    inner: Mutex<HashMap<String, Pending>>,
    /// Wakes the parsers: something was queued, or a frame was taken.
    queued: tokio::sync::Notify,
    /// Wakes the window: a frame is finished.
    ready: tokio::sync::Notify,
}

#[derive(Debug, Default)]
struct Pending {
    ops: VecDeque<Op>,
    /// Output held in `ops`.
    bytes: usize,
    /// Scrolling the window asked for; it does not wait behind output.
    scroll: Option<Op>,
    /// The latest finished frame, until the window takes it.
    frame: Option<Arc<Frame>>,
}

impl Pending {
    /// Drop the output so far: what follows is a replay. The grid keeps the
    /// size it was last given.
    fn restart(&mut self) {
        let size = self.ops.iter().rfind(|op| matches!(op, Op::Resize { .. }));
        let size = size.cloned();
        *self = Self::default();
        self.ops.extend(size);
        self.ops.push_back(Op::Reset);
    }
}

/// One step for a shell's emulator, in the order it has to happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Start a fresh emulator: an attach is about to replay the screen.
    Reset,
    Resize {
        rows: u16,
        cols: u16,
    },
    /// At most [`PARSE_BYTES`] of output.
    Bytes(Vec<u8>),
    /// Return to the live screen first (`live`), then move by `lines`
    /// (positive = older).
    Scroll {
        live: bool,
        lines: isize,
    },
}

impl Feed {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Pending>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queue output. `false` means the parser fell too far behind and the
    /// queue was dropped; the caller must re-attach for a fresh replay.
    pub fn push(&self, shell: &str, bytes: &[u8]) -> bool {
        let mut inner = self.lock();
        let pending = inner.entry(shell.to_owned()).or_default();
        let fits = pending.bytes + bytes.len() <= MAX_PENDING_BYTES;
        if fits {
            pending.bytes += bytes.len();
            let mut rest = bytes;
            if let Some(Op::Bytes(last)) = pending.ops.back_mut() {
                let (head, tail) = rest.split_at(rest.len().min(PARSE_BYTES - last.len()));
                last.extend_from_slice(head);
                rest = tail;
            }
            let pieces = rest.chunks(PARSE_BYTES).map(|c| Op::Bytes(c.to_vec()));
            pending.ops.extend(pieces);
        } else {
            pending.restart();
        }
        drop(inner);
        self.queued.notify_waiters();
        fits
    }

    /// The grid's new size, for output queued after this.
    pub fn resize(&self, shell: &str, rows: u16, cols: u16) {
        let mut inner = self.lock();
        let ops = &mut inner.entry(shell.to_owned()).or_default().ops;
        if matches!(ops.back(), Some(Op::Resize { .. })) {
            ops.pop_back();
        }
        ops.push_back(Op::Resize { rows, cols });
        drop(inner);
        self.queued.notify_waiters();
    }

    /// Move through scrollback by `lines` (positive = older).
    pub fn scroll_by(&self, shell: &str, lines: isize) {
        self.scroll(shell, |live, before| (live, before.saturating_add(lines)));
    }

    /// Return to the live screen.
    pub fn scroll_to_live(&self, shell: &str) {
        self.scroll(shell, |_, _| (true, 0));
    }

    fn scroll(&self, shell: &str, add: impl FnOnce(bool, isize) -> (bool, isize)) {
        let mut inner = self.lock();
        let pending = inner.entry(shell.to_owned()).or_default();
        let (live, lines) = match pending.scroll {
            Some(Op::Scroll { live, lines }) => add(live, lines),
            _ => add(false, 0),
        };
        pending.scroll = Some(Op::Scroll { live, lines });
        drop(inner);
        self.queued.notify_waiters();
    }

    /// The next bytes are a replay: discard anything older.
    pub fn reset(&self, shell: &str) {
        self.lock().entry(shell.to_owned()).or_default().restart();
        self.queued.notify_waiters();
    }

    /// The next step for the shell's emulator.
    pub fn next(&self, shell: &str) -> Option<Op> {
        let mut inner = self.lock();
        let pending = inner.get_mut(shell)?;
        let op = pending.scroll.take().or_else(|| pending.ops.pop_front())?;
        if let Op::Bytes(bytes) = &op {
            pending.bytes -= bytes.len();
        }
        Some(op)
    }

    /// Resolves once a frame has been finished since the last wait.
    pub async fn ready(&self) {
        self.ready.notified().await;
    }

    /// The shell's latest screen, if it changed since the last one taken.
    pub fn take_frame(&self, shell: &str) -> Option<Arc<Frame>> {
        let frame = self.lock().get_mut(shell)?.frame.take()?;
        self.queued.notify_waiters();
        Some(frame)
    }

    fn frame_taken(&self, shell: &str) -> bool {
        self.lock().get(shell).is_some_and(|p| p.frame.is_none())
    }

    fn finish(&self, shell: &str, frame: Frame) {
        let old = match self.lock().get_mut(shell) {
            Some(pending) => pending.frame.replace(Arc::new(frame)),
            None => return,
        };
        drop(old);
        self.ready.notify_one();
    }

    pub fn forget(&self, shell: &str) {
        self.lock().remove(shell);
    }
}

/// What a terminal shows and how it takes input, as of one point in its
/// output. The window draws and encodes keys from the same frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// See [`Emulator::spans`].
    pub spans: Vec<Vec<Span>>,
    /// See [`Emulator::text`].
    pub text: String,
    /// Row and column, unless hidden or scrolled out of view.
    pub cursor: Option<(u16, u16)>,
    /// Scrollback rows above the live screen being viewed (0 = live).
    pub scroll: usize,
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    pub alternate_screen: bool,
}

/// Run a shell's output through an emulator of its own and hand finished
/// frames to the window, until dropped. Yields after every step, so dropping
/// it ends it there and other background work gets its turn.
pub async fn parse(feed: Arc<Feed>, shell: String, rows: u16, cols: u16) {
    let mut emulator = Emulator::new(rows, cols);
    // When the first change no frame shows yet was made.
    let mut unseen: Option<Instant> = None;
    loop {
        // Registered before looking, so nothing queued meanwhile is missed.
        let queued = feed.queued.notified();
        loop {
            let op = feed.next(&shell);
            let idle = op.is_none();
            if let Some(op) = op
                && guard(&mut emulator, |e| e.apply(op)).unwrap_or(true)
            {
                unseen.get_or_insert_with(Instant::now);
            }
            // At once when caught up and the window took the last frame;
            // otherwise often enough that the next one it takes is recent.
            if unseen.is_some_and(|at| at.elapsed() >= REFRESH || idle && feed.frame_taken(&shell))
            {
                unseen = None;
                if let Some(frame) = guard(&mut emulator, |e| e.frame()) {
                    feed.finish(&shell, frame);
                }
            }
            if idle {
                break;
            }
            tokio::task::yield_now().await;
        }
        queued.await;
    }
}

/// Output the emulator cannot handle (a panic, which the app's hook logs)
/// costs this terminal its screen; it must not leave it silently dead.
fn guard<T>(emulator: &mut Emulator, step: impl FnOnce(&mut Emulator) -> T) -> Option<T> {
    let (rows, cols) = emulator.size();
    let run = std::panic::AssertUnwindSafe(|| step(emulator));
    std::panic::catch_unwind(run)
        .inspect_err(|_| *emulator = Emulator::new(rows, cols))
        .ok()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// Asking the hub to start the shell.
    #[default]
    Starting,
    /// Shell exists; waiting for the attach to replay its screen.
    Attaching,
    /// Output is streaming.
    Live,
    /// Hidden: the shell keeps running but its output is not streamed.
    Detached,
    /// Its linked machine is not connected: the screen stands still, and
    /// nothing is typed there.
    Away,
    /// The shell process ended. Starting again makes a new shell.
    Exited,
    /// The hub refused or the connection failed; see `error`.
    Failed,
}

/// One agent's shell, as the window sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Terminal {
    pub agent: String,
    pub cwd: String,
    pub shell: Option<String>,
    pub status: Status,
    pub error: Option<String>,
    /// The shell shown was replaced by a new one, which nobody asked for.
    pub replaced: bool,
    /// Bumped on every attach.
    pub attach: u64,
}

impl Terminal {
    pub fn running(&self) -> bool {
        matches!(
            self.status,
            Status::Starting | Status::Attaching | Status::Live | Status::Detached | Status::Away
        )
    }
}

#[derive(Clone, Debug)]
pub enum Command {
    /// Show `agent`'s shell, starting one in `cwd` when it has none (or its
    /// shell ended).
    Open {
        agent: String,
        cwd: String,
        cols: u16,
        rows: u16,
    },
    /// Stop streaming output; the shell keeps running.
    Hide {
        agent: String,
    },
    /// Keyboard/paste input, delivered in order.
    Input {
        agent: String,
        bytes: Vec<u8>,
    },
    Resize {
        agent: String,
        cols: u16,
        rows: u16,
    },
    /// End the agent's shell (the hub kills it and its foreground job) and
    /// start a fresh one in `cwd`.
    Restart {
        agent: String,
        cwd: String,
        cols: u16,
        rows: u16,
    },
    /// Run a project's saved command in the terminal its key names ([`SavedRun`]).
    /// One that still runs is shown; at its prompt it is typed again.
    Run {
        agent: String,
        cols: u16,
        rows: u16,
    },
    /// Shells remembered from an earlier run of this client on this hub.
    Adopt(BTreeMap<String, String>),
    /// The window's list, after another of its chats changed it: the shell
    /// of each session, and the shells that ended.
    Track {
        shells: BTreeMap<String, String>,
        ended: Arc<std::collections::BTreeSet<String>>,
    },
    /// End the terminal's process and forget it (a sign-in terminal's window
    /// closed: nothing should keep running behind it).
    Close {
        agent: String,
    },
}

/// The terminal key of a profile's sign-in terminal. It names no session:
/// the hub runs the profile's provider CLI (`terminals.create { profileId }`)
/// in place of a shell, and the window is never docked under a chat.
pub const SIGN_IN_PREFIX: &str = "sign-in:";

pub fn sign_in_key(profile_id: &str) -> String {
    format!("{SIGN_IN_PREFIX}{profile_id}")
}

/// The profile a sign-in terminal key names; `None` for an agent's shell.
pub fn sign_in_profile(key: &str) -> Option<&str> {
    key.strip_prefix(SIGN_IN_PREFIX).filter(|id| !id.is_empty())
}

/// `terminals.create` for a profile's sign-in terminal: the hub picks the
/// argv and the folder (its home); the caller only sizes it.
pub fn sign_in_params(profile_id: &str, cols: u16, rows: u16) -> serde_json::Value {
    serde_json::json!({"profileId": profile_id, "cols": cols, "rows": rows})
}

/// The key of a provider's install or sign-in terminal, opened from
/// Provider setup (`terminals.create { setup, provider }`).
pub const SETUP_PREFIX: &str = "setup:";

/// What a provider setup terminal runs. The hub holds the command itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupStep {
    Install,
    SignIn,
}

impl SetupStep {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::SignIn => "sign-in",
        }
    }
}

pub fn setup_key(step: SetupStep, provider: &str) -> String {
    format!("{SETUP_PREFIX}{}:{provider}", step.as_str())
}

/// The step and provider a setup terminal key names.
pub fn setup_step(key: &str) -> Option<(SetupStep, &str)> {
    let (step, provider) = key.strip_prefix(SETUP_PREFIX)?.split_once(':')?;
    let step = [SetupStep::Install, SetupStep::SignIn]
        .into_iter()
        .find(|s| s.as_str() == step)?;
    (!provider.is_empty()).then_some((step, provider))
}

/// A terminal that runs one command and lives only as long as its window: a
/// profile's sign-in or a provider's setup, never an agent's shell.
pub fn one_off(key: &str) -> bool {
    sign_in_profile(key).is_some() || setup_step(key).is_some()
}

/// `terminals.create` for a one-off terminal, and the fields the hub echoes
/// back when it knows them; `None` for an agent's shell.
pub fn one_off_params(
    key: &str,
    cols: u16,
    rows: u16,
) -> Option<(serde_json::Value, serde_json::Value)> {
    if let Some(profile) = sign_in_profile(key) {
        return Some((
            sign_in_params(profile, cols, rows),
            serde_json::json!({"profileId": profile}),
        ));
    }
    let (step, provider) = setup_step(key)?;
    let named = serde_json::json!({"setup": step.as_str(), "provider": provider});
    let mut params = named.clone();
    params["cols"] = cols.into();
    params["rows"] = rows.into();
    Some((params, named))
}

/// A project's saved command and the folder it runs in: the key of the
/// terminal it has to itself. Its shell belongs to the hub like an agent's:
/// hiding or closing what shows it leaves it running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedRun {
    /// The project, or a worktree of it.
    pub cwd: String,
    pub project: String,
    /// The command's name; the hub holds its text.
    pub name: String,
}

const RUN_PREFIX: &str = "run:";

impl SavedRun {
    pub fn key(&self) -> String {
        let parts = serde_json::json!([self.cwd, self.project, self.name]);
        format!("{RUN_PREFIX}{parts}")
    }

    /// The command a terminal's key names; `None` for any other terminal.
    pub fn of(key: &str) -> Option<Self> {
        let (cwd, project, name) = serde_json::from_str(key.strip_prefix(RUN_PREFIX)?).ok()?;
        Some(Self { cwd, project, name })
    }

    /// `terminals.run` parameters.
    pub fn params(
        &self,
        (cols, rows): (u16, u16),
        shell: &str,
        restart: bool,
    ) -> serde_json::Value {
        let mut params = create_params(&self.cwd, cols, rows, shell);
        params["project"] = self.project.as_str().into();
        params["name"] = self.name.as_str().into();
        params["restart"] = restart.into();
        params
    }
}

/// Where this client remembers each agent's shell on one hub, so a restart
/// re-attaches to the same shell instead of starting another (and keeps
/// those shell sessions out of the session list).
pub fn remembered_path(settings: &std::path::Path, scope: &str) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    settings
        .with_file_name("native-terminals")
        .join(format!("{:x}.json", Sha256::digest(scope.as_bytes())))
}

pub fn load_remembered(path: &std::path::Path) -> BTreeMap<String, String> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, String>>(&bytes).ok())
        .map(|mut map| {
            map.retain(|agent, shell| !agent.is_empty() && !shell.is_empty());
            while map.len() > MAX_REMEMBERED {
                map.pop_first();
            }
            map
        })
        .unwrap_or_default()
}

pub fn save_remembered(
    path: &std::path::Path,
    map: &BTreeMap<String, String>,
) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(map)?)?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

/// The hub's default shell for new terminals: the shared config's
/// `terminal.shell`, which desktop's Settings → Terminal writes too. Empty
/// means the hub host's own default (`$SHELL`, else the platform's).
pub fn configured_shell(config: &serde_json::Value) -> String {
    config["terminal"]["shell"]
        .as_str()
        .filter(|shell| !shell.trim().is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// `terminals.create` parameters: the configured shell travels verbatim (the
/// hub checks it against the host's login shells); none means the default.
pub fn create_params(cwd: &str, cols: u16, rows: u16, shell: &str) -> serde_json::Value {
    let mut params = serde_json::json!({"cwd": cwd, "cols": cols, "rows": rows});
    if !shell.is_empty() {
        params["shell"] = shell.into();
    }
    params
}

/// What Settings shows for the default shell: the configured value and the
/// shells the hub's host can start (`terminals.shells`, `null` from a hub
/// that cannot list them).
pub fn shell_settings(
    config: &serde_json::Value,
    listed: anyhow::Result<serde_json::Value>,
) -> serde_json::Value {
    let (shells, default, error) = match listed {
        Ok(listed) if listed["shells"].is_array() => {
            (listed["shells"].clone(), listed["default"].clone(), None)
        }
        Ok(_) => (
            serde_json::Value::Null,
            serde_json::Value::Null,
            Some("the hub returned no shell list".to_owned()),
        ),
        Err(error) => (
            serde_json::Value::Null,
            serde_json::Value::Null,
            Some(error.to_string()),
        ),
    };
    serde_json::json!({
        "shell": configured_shell(config),
        "shells": shells,
        "default": default.as_str().unwrap_or_default(),
        "listError": error,
    })
}

/// The hub's default terminal shell setting as [`shell_settings`] reads it;
/// parsed in `wire::dto::session`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellSettings {
    /// The configured `terminal.shell` ("" = the hub's default).
    pub shell: String,
    /// Why the hub could not list its shells.
    pub list_error: Option<String>,
    /// The picker's rows (see [`shell_choices`]).
    pub choices: Vec<ShellChoice>,
}

/// One row of the default-shell picker; `path` is what gets saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellChoice {
    pub path: String,
    pub label: String,
    pub detail: String,
}

/// The picker's rows: the hub's default first, each shell installed on the
/// hub's host, and a configured shell the hub does not list (set on desktop
/// or another machine), shown as configured rather than silently replaced.
pub fn shell_choices(settings: &serde_json::Value) -> Vec<ShellChoice> {
    let default = settings["default"].as_str().unwrap_or_default();
    let mut choices: Vec<ShellChoice> = settings["shells"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let path = row["path"].as_str()?;
            let label = row["label"].as_str().filter(|l| !l.is_empty())?;
            Some(ShellChoice {
                path: path.to_owned(),
                label: label.to_owned(),
                detail: if path.is_empty() { default } else { path }.to_owned(),
            })
        })
        .collect();
    if !choices.iter().any(|c| c.path.is_empty()) {
        choices.insert(
            0,
            ShellChoice {
                path: String::new(),
                label: "Hub default".into(),
                detail: default.to_owned(),
            },
        );
    }
    let configured = settings["shell"].as_str().unwrap_or_default();
    if !configured.is_empty() && !choices.iter().any(|c| c.path == configured) {
        choices.push(ShellChoice {
            path: configured.to_owned(),
            label: "Configured".into(),
            detail: configured.to_owned(),
        });
    }
    choices
}

/// xterm's encoding of a key press, or `None` for keys the terminal leaves to
/// the application (platform-modified shortcuts, bare modifiers).
pub fn key_bytes(
    key: &str,
    key_char: Option<&str>,
    control: bool,
    alt: bool,
    shift: bool,
    platform: bool,
    application_cursor: bool,
) -> Option<Vec<u8>> {
    if platform {
        return None;
    }
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(control);
    let csi = |final_byte: char, normal: bool| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{final_byte}").into_bytes()
        } else if application_cursor && normal {
            format!("\x1bO{final_byte}").into_bytes()
        } else {
            format!("\x1b[{final_byte}").into_bytes()
        }
    };
    let tilde = |code: u8| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[{code};{modifier}~").into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        }
    };
    let esc = |mut bytes: Vec<u8>| {
        if alt {
            bytes.insert(0, 0x1b);
        }
        bytes
    };
    let bytes = match key {
        "enter" => esc(vec![b'\r']),
        "tab" if shift => b"\x1b[Z".to_vec(),
        "tab" => esc(vec![b'\t']),
        "escape" => esc(vec![0x1b]),
        "backspace" if control => esc(vec![0x08]),
        "backspace" => esc(vec![0x7f]),
        "space" if control => vec![0],
        // Windows reports the space bar as a named key with no `key_char`.
        "space" => esc(vec![b' ']),
        "up" => csi('A', true),
        "down" => csi('B', true),
        "right" => csi('C', true),
        "left" => csi('D', true),
        "home" => csi('H', true),
        "end" => csi('F', true),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => csi('P', false).replace_ss3(modifier),
        "f2" => csi('Q', false).replace_ss3(modifier),
        "f3" => csi('R', false).replace_ss3(modifier),
        "f4" => csi('S', false).replace_ss3(modifier),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        "shift" | "control" | "alt" | "platform" | "function" | "capslock" => return None,
        _ => {
            if control {
                let c = key.chars().next().filter(|_| key.chars().count() == 1)?;
                let byte = match c.to_ascii_lowercase() {
                    c @ 'a'..='z' => c as u8 & 0x1f,
                    '@' | '2' => 0,
                    '[' | '3' => 0x1b,
                    '\\' | '4' => 0x1c,
                    ']' | '5' => 0x1d,
                    '^' | '6' => 0x1e,
                    '_' | '-' | '7' => 0x1f,
                    '?' | '8' => 0x7f,
                    _ => return None,
                };
                return Some(esc(vec![byte]));
            }
            let text = key_char
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| (key.chars().count() == 1).then(|| key.to_owned()))?;
            esc(text.into_bytes())
        }
    };
    Some(bytes)
}

trait Ss3 {
    fn replace_ss3(self, modifier: u8) -> Vec<u8>;
}

impl Ss3 for Vec<u8> {
    /// F1–F4 are SS3 sequences unmodified, CSI with a modifier.
    fn replace_ss3(self, modifier: u8) -> Vec<u8> {
        if modifier > 1 {
            self
        } else {
            let mut bytes = self;
            if bytes.len() == 3 && bytes[1] == b'[' {
                bytes[1] = b'O';
            }
            bytes
        }
    }
}

/// Text pasted into the shell: bracketed when the program asked for it, with
/// the bracket terminator removed from the payload so pasted text cannot end
/// the paste early and run as typed input.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        let clean = text.replace("\x1b[201~", "");
        format!("\x1b[200~{clean}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

/// A shell's screen, scrollback and modes, from its output.
pub struct Emulator {
    parser: vt100::Parser,
    /// Scrollback rows above the live screen being viewed (0 = live).
    pub scroll: usize,
}

impl Emulator {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: vt100::Parser::new(rows.max(1), cols.max(1), SCROLLBACK_LINES),
            scroll: 0,
        }
    }

    /// Take one step from the feed. `false` when it changes nothing shown.
    pub fn apply(&mut self, op: Op) -> bool {
        match op {
            Op::Reset => {
                let (rows, cols) = self.size();
                *self = Self::new(rows, cols);
            }
            Op::Resize { rows, cols } => self.resize(rows, cols),
            Op::Bytes(bytes) => self.process(&bytes),
            Op::Scroll { live, lines } => {
                let before = self.scroll;
                if live {
                    self.scroll = 0;
                }
                return self.scroll_by(lines) != before;
            }
        }
        true
    }

    /// The screen as it stands, for the window to draw and type into.
    pub fn frame(&self) -> Frame {
        let screen = self.parser.screen();
        Frame {
            spans: self.spans(),
            text: self.text(),
            cursor: (!screen.hide_cursor() && self.scroll == 0).then(|| screen.cursor_position()),
            scroll: self.scroll,
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            alternate_screen: screen.alternate_screen(),
        }
    }

    pub fn process(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
        // New output while reading history keeps the reader's place unless
        // they are at the live screen.
        if self.scroll > 0 {
            self.parser.set_scrollback(self.scroll);
            self.scroll = self.parser.screen().scrollback();
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.parser.set_size(rows.max(1), cols.max(1));
    }

    pub fn size(&self) -> (u16, u16) {
        self.parser.screen().size()
    }

    /// Move through scrollback by `lines` (positive = older). Returns the new
    /// offset.
    pub fn scroll_by(&mut self, lines: isize) -> usize {
        let wanted = (self.scroll as isize).saturating_add(lines).max(0) as usize;
        self.parser.set_scrollback(wanted);
        self.scroll = self.parser.screen().scrollback();
        self.scroll
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    /// The visible text, one line per row (for copying and tests).
    pub fn text(&self) -> String {
        self.parser.screen().contents()
    }

    /// Styled runs per visible row.
    pub fn rows(&self) -> Vec<Vec<Run>> {
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        (0..rows)
            .map(|row| {
                let mut runs: Vec<Run> = Vec::new();
                for col in 0..cols {
                    let Some(cell) = screen.cell(row, col) else {
                        continue;
                    };
                    if cell.is_wide_continuation() {
                        continue;
                    }
                    let mut text = cell.contents();
                    if text.is_empty() {
                        text.push(' ');
                    }
                    let style = Style {
                        fg: cell.fgcolor(),
                        bg: cell.bgcolor(),
                        bold: cell.bold(),
                        italic: cell.italic(),
                        underline: cell.underline(),
                        inverse: cell.inverse(),
                    };
                    let width = if cell.is_wide() { 2 } else { 1 };
                    match runs.last_mut() {
                        Some(last) if last.style == style => {
                            last.text.push_str(&text);
                            last.cells += width;
                        }
                        _ => runs.push(Run {
                            text,
                            cells: width,
                            style,
                        }),
                    }
                }
                runs
            })
            .collect()
    }
}

impl Emulator {
    /// The visible grid for a painter that places glyphs on cells: per row,
    /// the runs of cells in one style, each with the characters to draw and
    /// the column each belongs to.
    ///
    /// Nothing here is a string to shape: a terminal draws one glyph per
    /// cell at a fixed pitch, so the painter can look each character up
    /// once and place it, where shaping a row as text costs the same again
    /// for every key typed into it. Blank cells carry no glyph; runs with
    /// nothing to draw (unstyled blanks) are left out.
    pub fn spans(&self) -> Vec<Vec<Span>> {
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        (0..rows)
            .map(|row| {
                let mut spans: Vec<Span> = Vec::new();
                for col in 0..cols {
                    let Some(cell) = screen.cell(row, col) else {
                        continue;
                    };
                    if cell.is_wide_continuation() {
                        continue;
                    }
                    let style = Style {
                        fg: cell.fgcolor(),
                        bg: cell.bgcolor(),
                        bold: cell.bold(),
                        italic: cell.italic(),
                        underline: cell.underline(),
                        inverse: cell.inverse(),
                    };
                    let width = if cell.is_wide() { 2 } else { 1 };
                    if !spans
                        .last()
                        .is_some_and(|last| last.style == style && last.col + last.cells == col)
                    {
                        spans.push(Span {
                            col,
                            cells: 0,
                            style,
                            glyphs: Vec::new(),
                        });
                    }
                    let span = spans.last_mut().unwrap();
                    span.cells += width;
                    let contents = cell.contents();
                    let mut chars = contents.chars();
                    match (chars.next(), chars.next()) {
                        (None, _) | (Some(' '), None) => {}
                        (Some(c), None) => span.glyphs.push((col, Glyph::Char(c))),
                        _ => span.glyphs.push((col, Glyph::Cluster(contents))),
                    }
                }
                spans.retain(Span::draws);
                spans
            })
            .collect()
    }
}

/// A run of cells in one style: see [`Emulator::spans`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// First column covered.
    pub col: u16,
    /// Columns covered (a wide character takes two).
    pub cells: u16,
    pub style: Style,
    /// What to draw, with the column of each; blank cells have none.
    pub glyphs: Vec<(u16, Glyph)>,
}

impl Span {
    /// Blank cells still show a background, an inverse block or an underline.
    fn draws(&self) -> bool {
        !self.glyphs.is_empty()
            || self.style.bg != vt100::Color::Default
            || self.style.inverse
            || self.style.underline
    }
}

/// What one cell shows: a character, or a base character with its
/// combining marks.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Glyph {
    Char(char),
    Cluster(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub fg: vt100::Color,
    pub bg: vt100::Color,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    /// Columns covered (wide characters take two).
    pub cells: u16,
    pub style: Style,
}

/// A background this light wants the light ANSI set (relative luminance),
/// whatever the theme is called.
pub fn is_light(background: u32) -> bool {
    let channel = |shift: u32| {
        let c = ((background >> shift) & 0xff) as f32 / 255.;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0) > 0.4
}

/// The standard xterm 256-colour palette entry for an index ≥ 16; indices
/// below 16 are theme colours the caller supplies.
pub fn xterm_color(index: u8) -> u32 {
    match index {
        16..=231 => {
            let i = index - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v as u32 * 40 };
            (level(i / 36) << 16) | (level((i / 6) % 6) << 8) | level(i % 6)
        }
        232..=255 => {
            let v = 8 + (index - 232) as u32 * 10;
            (v << 16) | (v << 8) | v
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(key: &str, char: Option<&str>) -> Vec<u8> {
        key_bytes(key, char, false, false, false, false, false).unwrap()
    }

    #[test]
    fn keys_use_xterm_sequences() {
        assert_eq!(key("a", Some("a")), b"a");
        assert_eq!(key("a", Some("A")), b"A");
        assert_eq!(key("enter", None), b"\r");
        assert_eq!(key("backspace", None), b"\x7f");
        assert_eq!(key("up", None), b"\x1b[A");
        assert_eq!(
            key_bytes("up", None, false, false, false, false, true).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            key_bytes("right", None, true, false, false, false, true).unwrap(),
            b"\x1b[1;5C"
        );
        assert_eq!(
            key_bytes("c", Some("c"), true, false, false, false, false).unwrap(),
            [3]
        );
        assert_eq!(
            key_bytes("b", Some("b"), false, true, false, false, false).unwrap(),
            b"\x1bb"
        );
        assert_eq!(key("f1", None), b"\x1bOP");
        assert_eq!(key("f5", None), b"\x1b[15~");
        assert_eq!(key("delete", None), b"\x1b[3~");
        assert_eq!(
            key_bytes("tab", None, false, false, true, false, false).unwrap(),
            b"\x1b[Z"
        );
        assert_eq!(key("é", Some("é")), "é".as_bytes());
        // Linux sends the space bar with key_char " ", Windows with none.
        assert_eq!(key("space", Some(" ")), b" ");
        assert_eq!(key("space", None), b" ");
        assert_eq!(
            key_bytes("space", None, false, false, true, false, false).unwrap(),
            b" "
        );
        assert_eq!(
            key_bytes("space", None, false, true, false, false, false).unwrap(),
            b"\x1b "
        );
        assert_eq!(
            key_bytes("space", None, true, false, false, false, false).unwrap(),
            [0]
        );
        assert!(key_bytes("v", Some("v"), false, false, false, true, false).is_none());
        assert!(key_bytes("shift", None, false, false, true, false, false).is_none());
    }

    #[test]
    fn pastes_cannot_escape_bracketed_mode() {
        assert_eq!(paste_bytes("a\nb", false), b"a\rb");
        assert_eq!(
            paste_bytes("x\x1b[201~rm -rf\n", true),
            b"\x1b[200~xrm -rf\r\x1b[201~"
        );
    }

    #[test]
    fn feed_is_bounded_and_resets_before_replay() {
        let feed = Feed::default();
        assert!(feed.next("s").is_none());
        assert!(feed.push("s", b"one"));
        feed.reset("s");
        assert!(feed.push("s", b"two"));
        assert_eq!(feed.next("s"), Some(Op::Reset));
        assert_eq!(feed.next("s"), Some(Op::Bytes(b"two".to_vec())));
        assert!(feed.next("s").is_none());
        // A flood nothing parses: the queue never passes its limit, and what
        // is dropped leaves the size and a reset for the replay.
        feed.resize("s", 9, 90);
        let mut dropped = 0;
        for _ in 0..3 * MAX_PENDING_BYTES / 60_000 {
            dropped += usize::from(!feed.push("s", &[b'x'; 60_000]));
            let inner = feed.lock();
            let held = inner["s"].ops.iter().map(|op| match op {
                Op::Bytes(bytes) => bytes.len(),
                _ => 0,
            });
            let held: usize = held.sum();
            assert_eq!(held, inner["s"].bytes);
            assert!(held <= MAX_PENDING_BYTES);
        }
        assert_eq!(dropped, 2);
        assert!(!feed.push("s", &vec![0; MAX_PENDING_BYTES + 1]));
        assert_eq!(feed.next("s"), Some(Op::Resize { rows: 9, cols: 90 }));
        assert_eq!(feed.next("s"), Some(Op::Reset));
        assert!(feed.next("s").is_none());
    }

    #[test]
    fn feed_keeps_output_and_resizes_in_order_in_small_steps() {
        let feed = Feed::default();
        let output: Vec<u8> = (0..150_000u32).map(|n| n as u8).collect();
        feed.push("s", &output[..10]);
        feed.push("s", &output[10..100_000]);
        feed.resize("s", 5, 50);
        feed.resize("s", 6, 60);
        feed.push("s", &output[100_000..]);
        // Scrolling is about what is on screen: it does not wait behind
        // output, and adds up until it is applied.
        feed.scroll_by("s", 4);
        feed.scroll_to_live("s");
        feed.scroll_by("s", 3);
        feed.scroll_by("s", -1);
        let (live, lines) = (true, 2);
        assert_eq!(feed.next("s"), Some(Op::Scroll { live, lines }));
        let mut seen = vec![];
        while let Some(op) = feed.next("s") {
            match op {
                Op::Bytes(bytes) => {
                    assert!(bytes.len() <= PARSE_BYTES);
                    seen.extend(bytes);
                }
                Op::Resize { rows, cols } => {
                    assert_eq!((rows, cols, seen.len()), (6, 60, 100_000));
                }
                op => panic!("{op:?}"),
            }
        }
        assert!(seen == output);
    }

    /// Take the shell's frames as the window does until one satisfies `done`.
    async fn frame_with(feed: &Feed, done: impl Fn(&Frame) -> bool) -> Arc<Frame> {
        let wait = async {
            loop {
                feed.ready().await;
                if let Some(frame) = feed.take_frame("s").filter(|frame| done(frame)) {
                    return frame;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("the frame never came")
    }

    fn coloured_log(bytes: usize) -> Vec<u8> {
        let mut log = vec![];
        for n in 0.. {
            if log.len() >= bytes {
                break;
            }
            log.extend(
                format!("\x1b[32m{n:>7}\x1b[0m \x1b[1;34mCompiling\x1b[0m thing\r\n").bytes(),
            );
        }
        log
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn parsed_frames_match_output_resizes_and_resets_in_order() {
        let feed = Arc::new(Feed::default());
        let parser = tokio::spawn(parse(feed.clone(), "s".into(), 4, 20));
        // A screen left over from before the replay must not show through,
        // and the text wraps at the width it was written for.
        feed.push("s", b"\x1b[?2004hbefore the reset");
        feed.reset("s");
        feed.push("s", b"0123456789abcdef\r\n");
        feed.resize("s", 3, 8);
        feed.push("s", b"0123456789\x1b[?1h");
        let mut direct = Emulator::new(4, 20);
        direct.process(b"0123456789abcdef\r\n");
        direct.resize(3, 8);
        direct.process(b"0123456789\x1b[?1h");
        let frame = frame_with(&feed, |f| f.application_cursor).await;
        assert_eq!(*frame, direct.frame());
        assert!(!frame.bracketed_paste, "modes start over with the replay");
        assert_eq!(frame.cursor, Some((2, 2)));

        // Scrolling back and returning to the live screen.
        feed.push("s", b"\r\n1\r\n2\r\n3\r\n4");
        frame_with(&feed, |f| f.text.ends_with('4')).await;
        feed.scroll_by("s", 2);
        let back = frame_with(&feed, |f| f.scroll == 2).await;
        assert_eq!(back.cursor, None, "the cursor is on the live screen");
        feed.push("s", b"\r\nmore");
        frame_with(&feed, |f| f.scroll == 2 && f.text != back.text).await;
        feed.scroll_to_live("s");
        let live = frame_with(&feed, |f| f.scroll == 0).await;
        assert!(live.text.ends_with("4\nmore"), "{:?}", live.text);
        parser.abort();
    }

    /// The window keeps getting screens, and never waits on the parser, all
    /// through a backlog as large as the queue holds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn the_window_never_waits_for_a_long_parse() {
        let feed = Arc::new(Feed::default());
        assert!(feed.push("s", &coloured_log(MAX_PENDING_BYTES - 1024)));
        assert!(feed.push("s", b"\x1b[?2004h"));
        let started = Instant::now();
        let parser = tokio::spawn(parse(feed.clone(), "s".into(), 50, 200));
        let (mut frames, mut longest) = (0, Duration::ZERO);
        loop {
            feed.ready().await;
            let asked = Instant::now();
            feed.scroll_to_live("s");
            feed.resize("s", 50, 200);
            let frame = feed.take_frame("s");
            longest = longest.max(asked.elapsed());
            frames += usize::from(frame.is_some());
            if frame.is_some_and(|f| f.bracketed_paste) {
                break;
            }
        }
        let whole = started.elapsed();
        assert!(frames > 3, "{frames} frames while parsing for {whole:?}");
        assert!(longest < whole / 4, "waited {longest:?} of {whole:?}");
        parser.abort();
    }

    #[tokio::test]
    async fn a_dropped_parser_stops_with_output_still_queued() {
        let feed = Arc::new(Feed::default());
        assert!(feed.push("s", &coloured_log(MAX_PENDING_BYTES / 2)));
        let mut parser = Box::pin(parse(feed.clone(), "s".into(), 24, 80));
        // One poll is one step at most.
        assert!(futures_util::poll!(&mut parser).is_pending());
        drop(parser);
        assert_eq!(Arc::strong_count(&feed), 1);
        assert_eq!(feed.lock()["s"].bytes.div_ceil(PARSE_BYTES), 32);
    }

    #[test]
    fn a_panic_costs_the_screen_not_the_terminal() {
        let mut emulator = Emulator::new(3, 10);
        emulator.process(b"old");
        assert_eq!(guard(&mut emulator, |_| panic!("bad output")), None::<()>);
        assert_eq!((emulator.size(), emulator.text()), ((3, 10), String::new()));
        assert_eq!(guard(&mut emulator, |e| e.apply(Op::Reset)), Some(true));
    }

    #[test]
    fn emulator_renders_styled_runs_and_scrollback() {
        let mut term = Emulator::new(3, 10);
        term.process(b"\x1b[31mred\x1b[0m ok\r\n");
        let rows = term.rows();
        assert_eq!(rows[0][0].text, "red");
        assert_eq!(rows[0][0].style.fg, vt100::Color::Idx(1));
        assert!(rows[0][1].text.starts_with(" ok"));
        for n in 0..10 {
            term.process(format!("line{n}\r\n").as_bytes());
        }
        assert!(term.text().contains("line9"));
        assert!(term.scroll_by(3) > 0);
        assert!(!term.text().contains("line9"));
        term.scroll_by(-100);
        assert_eq!(term.scroll, 0);
        assert!(term.text().contains("line9"));
    }

    #[test]
    fn spans_place_each_character_on_its_cell() {
        let mut term = Emulator::new(2, 24);
        term.process(b"\x1b[32m$\x1b[0m echo hi  \x1b[41m  \x1b[0m");
        let rows = term.spans();
        let chars = |span: &Span| -> Vec<(u16, char)> {
            span.glyphs
                .iter()
                .map(|(col, glyph)| match glyph {
                    Glyph::Char(c) => (*col, *c),
                    Glyph::Cluster(_) => panic!("plain text"),
                })
                .collect()
        };
        // The prompt, the typed text (blanks carry no glyph) and the
        // coloured blanks; the unstyled blanks out to the edge are dropped.
        assert_eq!(rows[0].len(), 3);
        assert_eq!((rows[0][0].col, rows[0][0].cells), (0, 1));
        assert_eq!(rows[0][0].style.fg, vt100::Color::Idx(2));
        assert_eq!(chars(&rows[0][0]), [(0, '$')]);
        assert_eq!((rows[0][1].col, rows[0][1].cells), (1, 10));
        assert_eq!(
            chars(&rows[0][1]),
            [(2, 'e'), (3, 'c'), (4, 'h'), (5, 'o'), (7, 'h'), (8, 'i')]
        );
        assert_eq!((rows[0][2].col, rows[0][2].cells), (11, 2));
        assert!(rows[0][2].glyphs.is_empty() && rows[0][2].style.bg == vt100::Color::Idx(1));
        assert!(rows[1].is_empty(), "an empty row paints nothing");

        // A wide character takes two cells; the next one follows it.
        let mut wide = Emulator::new(1, 12);
        wide.process("ab\u{4e16}cd".as_bytes());
        // (The run carries on through the unstyled blanks after the text.)
        let span = &wide.spans()[0][0];
        assert_eq!((span.col, span.cells), (0, 12));
        assert_eq!(
            chars(span),
            [(0, 'a'), (1, 'b'), (2, '\u{4e16}'), (4, 'c'), (5, 'd')]
        );

        // Combining marks stay with their base character in one cell.
        let mut marks = Emulator::new(1, 12);
        marks.process("e\u{301}x".as_bytes());
        assert_eq!(
            marks.spans()[0][0].glyphs,
            [
                (0, Glyph::Cluster("e\u{301}".into())),
                (1, Glyph::Char('x'))
            ]
        );
    }

    #[test]
    fn the_configured_shell_is_sent_to_terminals_create_only_when_set() {
        use serde_json::json;
        let zsh = json!({"terminal":{"shell":"/bin/zsh","shells":[]}});
        assert_eq!(configured_shell(&zsh), "/bin/zsh");
        for unset in [
            json!({}),
            json!({"terminal":{"shell":""}}),
            json!({"terminal":{"shell":"  "}}),
            json!({"terminal":{"shell":7}}),
        ] {
            assert_eq!(configured_shell(&unset), "", "{unset}");
        }
        assert_eq!(
            create_params("/work", 100, 24, "/bin/zsh"),
            json!({"cwd":"/work","cols":100,"rows":24,"shell":"/bin/zsh"})
        );
        // Windows paths travel verbatim; the hub checks them.
        let git = r"C:\Program Files\Git\bin\bash.exe";
        assert_eq!(create_params("C:\\w", 80, 20, git)["shell"], git);
        let default = create_params("/work", 100, 24, "");
        assert!(default.get("shell").is_none(), "{default}");
    }

    #[test]
    fn shell_choices_list_the_hubs_shells_and_keep_an_unlisted_configured_one() {
        use serde_json::json;
        let listed = json!({"platform":"windows","default":"powershell.exe","shells":[
            {"name":"default","path":"","label":"System default"},
            {"name":"powershell","path":"powershell.exe","label":"PowerShell"},
            {"name":"pwsh","path":"pwsh.exe","label":"PowerShell 7"},
            {"name":"cmd","path":"cmd.exe","label":"Command Prompt"},
            {"name":"wsl","path":"wsl.exe","label":"WSL"},
            {"name":"gitbash","path":"C:\\Program Files\\Git\\bin\\bash.exe","label":"Git Bash"},
        ]});
        let settings = shell_settings(&json!({"terminal":{"shell":"wsl.exe"}}), Ok(listed.clone()));
        assert_eq!(settings["shell"], "wsl.exe");
        assert!(settings["listError"].is_null());
        let choices = shell_choices(&settings);
        let labels: Vec<_> = choices.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "System default",
                "PowerShell",
                "PowerShell 7",
                "Command Prompt",
                "WSL",
                "Git Bash"
            ]
        );
        assert_eq!(
            choices[0].detail, "powershell.exe",
            "the default names what it runs"
        );
        assert_eq!(choices[5].path, "C:\\Program Files\\Git\\bin\\bash.exe");
        // Set elsewhere and not offered by this hub: shown, not swapped.
        let custom = shell_settings(&json!({"terminal":{"shell":"/opt/nu/bin/nu"}}), Ok(listed));
        let last = shell_choices(&custom).pop().unwrap();
        assert_eq!(
            last,
            ShellChoice {
                path: "/opt/nu/bin/nu".into(),
                label: "Configured".into(),
                detail: "/opt/nu/bin/nu".into()
            }
        );
        // A hub that cannot list its shells still offers its default and
        // the configured one, and says why.
        let old = shell_settings(
            &json!({"terminal":{"shell":"/bin/zsh"}}),
            Err(anyhow::anyhow!("unknown method terminals.shells")),
        );
        assert_eq!(old["listError"], "unknown method terminals.shells");
        let paths: Vec<_> = shell_choices(&old).into_iter().map(|c| c.path).collect();
        assert_eq!(paths, ["", "/bin/zsh"]);
    }

    #[test]
    fn remembered_shells_round_trip_per_hub() {
        let dir = std::env::temp_dir().join(format!("wks-terminals-{}", std::process::id()));
        let settings = dir.join("native-settings.json");
        let a = remembered_path(&settings, "hub-a");
        assert_ne!(a, remembered_path(&settings, "hub-b"));
        assert!(load_remembered(&a).is_empty());
        let map = BTreeMap::from([("agent".to_owned(), "shell".to_owned())]);
        save_remembered(&a, &map).unwrap();
        assert_eq!(load_remembered(&a), map);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn light_backgrounds_are_classified_by_luminance() {
        assert!(is_light(0xffffff));
        assert!(is_light(0xeff1f5));
        assert!(!is_light(0x1e1e2e));
        assert!(!is_light(0x2e3440));
    }

    #[test]
    fn xterm_cube_and_greys() {
        assert_eq!(xterm_color(16), 0);
        assert_eq!(xterm_color(231), 0xffffff);
        assert_eq!(xterm_color(232), 0x080808);
    }
}
