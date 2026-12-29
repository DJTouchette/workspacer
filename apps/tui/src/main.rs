//! `wks-tui` — a terminal client for workspacer.
//!
//! Monitors every live Claude agent, reads its transcript, approves permission
//! prompts, answers questions, sends messages, interrupts, and spawns new
//! agents — all with vim-style keys. By default it is a client of the hub bus
//! (and starts a loopback hub if none is listening); `--direct` talks to the
//! **claudemon** daemon's REST + SSE API instead and needs nothing else
//! running.

mod alerts;
mod app;
mod bus;
mod claudemon;
mod composer;
mod config;
mod daemons;
mod event_loop;
mod federation;
mod keys;
mod library;
mod names;
mod nodes;
mod notes;
mod open_sessions;
mod pins;
mod profiles;
mod projects;
mod providers;
mod render;
mod running_app;
mod runs;
mod store;
mod terminal;
#[cfg(test)]
mod testenv;
mod theme;
mod types;
mod ui;

use std::io::{self, Stdout};

use anyhow::Result;
use clap::{CommandFactory, Parser};
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange,
    EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::mpsc;
use workspacer_kernel::events;

use app::{App, AppMsg};

#[derive(Parser, Debug)]
#[command(name = "wks-tui", about = "Terminal client for workspacer agents")]
struct Cli {
    /// claudemon's own address, to talk to it without a hub (default:
    /// http://127.0.0.1:7891). Not used when there is a hub.
    #[arg(long, env = "WKS_CLAUDEMON_URL", value_name = "URL")]
    claudemon_url: Option<String>,

    /// Never start a hub or claudemon. Without an address, whatever is missing
    /// on this machine is started, and stopped on exit.
    #[arg(long)]
    no_spawn: bool,

    /// The hub's address, such as wss://hub.example (default: the one running
    /// on this machine; `hubUrl` in tui.json is another way to give it).
    /// Nothing is started for an address that is given.
    #[arg(long, env = "WKS_HUB_BUS", value_name = "URL")]
    bus: Option<String>,

    /// Bypass the hub bus and talk to claudemon directly (the standalone path).
    #[arg(long)]
    direct: bool,

    /// Auth token for the hub bus (when it requires one).
    #[arg(long, env = "HUB_TOKEN")]
    bus_token: Option<String>,

    /// Print the completion script for a shell, for a package to install.
    #[arg(long, hide = true, value_name = "SHELL")]
    completions: Option<clap_complete::Shell>,
}

/// Where a hub on this machine listens unless told otherwise.
const DEFAULT_BUS_URL: &str = "ws://127.0.0.1:7895/bus";
/// The same for claudemon.
const DEFAULT_CLAUDEMON_URL: &str = "http://127.0.0.1:7891";

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(shell) = cli.completions {
        clap_complete::generate(shell, &mut Cli::command(), "wks-tui", &mut io::stdout());
        return Ok(());
    }
    // Config is loaded before the daemons come up because it can name the hub
    // (`hubUrl` / `hubToken` in tui.json).
    let config = config::load();

    let given = |address: &Option<String>| {
        let address = address.as_deref().map(str::trim);
        address.filter(|a| !a.is_empty()).map(str::to_owned)
    };
    // --bus/WKS_HUB_BUS, then tui.json `hubUrl`.
    let hub = given(&cli.bus)
        .or_else(|| given(&config.hub_url))
        .map(|url| daemons::bus_url(&url));
    let engine = given(&cli.claudemon_url);
    // An engine's address on its own asks for that engine: a hub found on this
    // machine would be in front of another one.
    let direct = cli.direct || (hub.is_none() && engine.is_some());

    // With no address or token given anywhere, join the desktop app running on
    // this machine: its hub, engine and token are its own.
    let running = (!cli.direct
        && hub.is_none()
        && engine.is_none()
        && cli.bus_token.is_none()
        && config.hub_token.is_none())
    .then(running_app::find)
    .flatten();
    let claudemon_url = engine
        .or_else(|| running.as_ref().map(|app| app.claudemon_url.clone()))
        .unwrap_or_else(|| DEFAULT_CLAUDEMON_URL.into());
    let hub_given = hub.is_some();
    let mut bus_url = (!direct).then(|| {
        hub.or_else(|| running.as_ref().map(|app| app.bus_url.clone()))
            .unwrap_or_else(|| DEFAULT_BUS_URL.into())
    });

    // A hub started by `workspacer serve` guards `/bus` with the token it
    // persists at `~/.config/workspacer/remote-token`. An explicit
    // `--bus-token`/`HUB_TOKEN` wins, then tui.json `hubToken`; otherwise
    // discover that token so the TUI can join that bus instead of being
    // rejected with 401 and hanging in reconnect. Harmless against a
    // token-less hub (it's ignored).
    let mut bus_token = cli
        .bus_token
        .clone()
        .or_else(|| running.as_ref().and_then(|app| app.token.clone()))
        .or_else(|| config.hub_token.clone())
        .or_else(config::hub_token);

    // Start the shared Rust backend (or direct claudemon) before taking over
    // the screen. The guard stops only resources this TUI started.
    let _daemons = daemons::ensure(
        &claudemon_url,
        bus_url.as_deref(),
        !cli.no_spawn && running.is_none() && (!hub_given || cli.direct),
    );
    // A backend first started above may just have created the pairing token.
    if bus_token.is_none() {
        bus_token = config::hub_token();
    }

    // Robustness: if we'd use a loopback bus but nothing's listening (e.g. the
    // hub binary isn't built), fall back to claudemon-direct so the TUI still
    // works. An address that was given is respected: the TUI waits for that hub
    // and says why it cannot reach it, never showing another machine's agents.
    if let Some(url) = bus_url.clone().filter(|_| !hub_given) {
        if daemons::loopback_bus_unreachable(&url, bus_token.as_deref()) {
            eprintln!(
                "[wks-tui] hub bus not usable at {url}; using claudemon directly \
                 (build the Rust backend with `make build-rust-backend`, or run with --direct to silence this)"
            );
            bus_url = None;
        }
    }

    let claudemon = claudemon::Claudemon::new(claudemon_url.clone());
    let profiles = profiles::load();
    let library = library::load();

    // In bus mode the TUI is a client of the hub alone: the list, chats, status
    // lines and terminals come from it, and everything is driven through it.
    // `--direct` (or an unusable default bus) talks to claudemon alone.
    let (bus, bus_events) = match bus_url.as_ref() {
        Some(url) => {
            let (client, events) = bus::BusClient::connect(url.clone(), bus_token.clone());
            let _ = client.subscribe(vec![
                events::SESSIONS_SNAPSHOT.into(),
                events::SESSIONS_STATUSLINE.into(),
                format!("{}*", events::PTY_BYTES_PREFIX),
                // Federation: peer hubs' lifecycle. Their sessions.* events arrive
                // on the subscriptions above, hub-stamped on the envelope.
                "hub.peer.*".into(),
                // Remote worker nodes: follow a wake without polling. The hub
                // publishes only on a real change (see `crate::nodes`).
                events::NODE_STATE_CHANGED.into(),
                // The hub's shared open set: which stopped sessions are Paused.
                open_sessions::TOPIC_CHANGED.into(),
            ]);
            (Some(client), Some(events))
        }
        None => (None, None),
    };

    let mut terminal = setup_terminal()?;
    let res = run(
        &mut terminal,
        claudemon_url,
        claudemon,
        bus,
        bus_events,
        profiles,
        library,
        config,
    )
    .await;
    restore_terminal(&mut terminal)?;
    res
}

// Single top-level orchestration entry point wired up once from `main`; the
// arguments are the already-constructed subsystems, not worth a params struct.
#[allow(clippy::too_many_arguments)]
async fn run(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    events_url: String,
    claudemon: claudemon::Claudemon,
    bus: Option<bus::BusClient>,
    bus_events: Option<mpsc::UnboundedReceiver<bus::BusEvent>>,
    profiles: Vec<profiles::Profile>,
    library: Vec<library::LibraryItem>,
    config: config::Config,
) -> Result<()> {
    let (msg_tx, msgs) = mpsc::unbounded_channel::<AppMsg>();
    let (pty_tx, pty) = mpsc::unbounded_channel::<claudemon::PtyChunk>();
    // Without a hub, the engine's own feeds. With one they stay silent, but
    // open: a closed daemon feed ends the loop.
    let (_daemon_tx, mut daemon) = mpsc::unbounded_channel();
    let (_status_tx, mut status) = mpsc::unbounded_channel();
    let (_conv_tx, mut conv) = mpsc::unbounded_channel();
    if bus.is_none() {
        daemon = claudemon::spawn_events(events_url.clone());
        status = claudemon::spawn_status_lines(events_url.clone());
        conv = claudemon::spawn_conversation_deltas(events_url);
    }
    let queues = event_loop::Queues {
        daemon,
        msgs,
        pty,
        status,
        conv,
        bus: bus_events,
    };
    let mut app = App::new(claudemon, profiles, library, config, msg_tx, pty_tx);
    // The list and the rest are read once it is connected (`on_connected`).
    app.set_bus(bus);

    let around = alerts::Around::read();
    let ring = |ring: alerts::Ring| {
        let _ = execute!(io::stdout(), ring.within(around));
    };
    event_loop::run(terminal, &mut app, EventStream::new(), queues, ring).await
}

// ── terminal lifecycle ────────────────────────────────────────────────────

/// Have a paste arrive as one event instead of as typed keys, and Shift+Enter
/// told apart from Enter, and hear whether the terminal has the focus. A
/// terminal ignores what it does not know; on an old Windows console they are
/// errors, and it goes without.
fn input_modes(on: bool) {
    let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
    if on {
        let _ = execute!(io::stdout(), EnableBracketedPaste);
        let _ = execute!(io::stdout(), PushKeyboardEnhancementFlags(flags));
        let _ = execute!(io::stdout(), EnableFocusChange);
    } else {
        let _ = execute!(io::stdout(), DisableFocusChange);
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
        let _ = execute!(io::stdout(), DisableBracketedPaste);
    }
}

fn setup_terminal() -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    input_modes(true);
    // Restore the terminal even if we panic, so the user isn't left in raw mode.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        input_modes(false);
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        default_hook(info);
    }));
    Ok(Terminal::new(CrosstermBackend::new(stdout))?)
}

fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    disable_raw_mode()?;
    input_modes(false);
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}
