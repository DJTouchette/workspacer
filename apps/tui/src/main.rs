//! `wks-tui` — a terminal client for workspacer.
//!
//! Monitors every live Claude agent, reads its transcript, approves permission
//! prompts, answers questions, sends messages, interrupts, and spawns new
//! agents — all with vim-style keys. By default it is a client of the hub bus
//! (and starts a loopback hub if none is listening); `--direct` talks to the
//! **claudemon** daemon's REST + SSE API instead and needs nothing else
//! running.

mod app;
mod bus;
mod claudemon;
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
use clap::Parser;
use crossterm::event::EventStream;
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
    /// claudemon REST base URL — the daemon the TUI reads and controls.
    #[arg(
        long,
        env = "WKS_CLAUDEMON_URL",
        default_value = DEFAULT_CLAUDEMON_URL
    )]
    claudemon_url: String,

    /// Don't auto-launch claudemon if it isn't already listening. By default a
    /// loopback URL starts it and stops it on exit; pass this to connect only
    /// to a daemon started elsewhere (e.g. by a `workspacer serve`).
    #[arg(long)]
    no_spawn: bool,

    /// Hub bus URL. The default local bootstrap owns the standalone Rust
    /// backend; existing or remote servers are only adopted. This overrides the
    /// address (as does `hubUrl` in tui.json); pass `--direct` to bypass the
    /// bus entirely.
    #[arg(long, env = "WKS_HUB_BUS", default_value = DEFAULT_BUS_URL)]
    bus: String,

    /// Bypass the hub bus and talk to claudemon directly (the standalone path).
    #[arg(long)]
    direct: bool,

    /// Auth token for the hub bus (when it requires one).
    #[arg(long, env = "HUB_TOKEN")]
    bus_token: Option<String>,
}

/// The built-in hub bus address. Also the sentinel for "the user didn't pass
/// `--bus`": only then may tui.json's `hubUrl` take over.
const DEFAULT_BUS_URL: &str = "ws://127.0.0.1:7895/bus";
/// The same for `--claudemon-url`.
const DEFAULT_CLAUDEMON_URL: &str = "http://127.0.0.1:7891";

#[tokio::main]
async fn main() -> Result<()> {
    let mut cli = Cli::parse();
    // Config is loaded before the daemons come up because it can name the hub
    // (`hubUrl` / `hubToken` in tui.json).
    let config = config::load();

    // With no address or token given anywhere, join the desktop app running on
    // this machine: its hub, engine and token are its own.
    let running = (cli.bus == DEFAULT_BUS_URL
        && cli.claudemon_url == DEFAULT_CLAUDEMON_URL
        && cli.bus_token.is_none()
        && config.hub_url.is_none()
        && config.hub_token.is_none())
    .then(running_app::find)
    .flatten();
    if let Some(app) = &running {
        cli.bus = app.bus_url.clone();
        cli.claudemon_url = app.claudemon_url.clone();
        cli.bus_token = app.token.clone();
    }

    // Bus by default; `--direct` opts back into talking to claudemon directly.
    // Address precedence: --bus/WKS_HUB_BUS, then tui.json `hubUrl`, then the
    // loopback default.
    let mut bus_url = (!cli.direct).then(|| {
        if cli.bus == DEFAULT_BUS_URL {
            config.hub_url.clone().unwrap_or_else(|| cli.bus.clone())
        } else {
            cli.bus.clone()
        }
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
        .or_else(|| config.hub_token.clone())
        .or_else(config::hub_token);

    // Start the shared Rust backend (or direct claudemon) before taking over
    // the screen. The guard stops only resources this TUI started.
    let _daemons = daemons::ensure(
        &cli.claudemon_url,
        bus_url.as_deref(),
        !cli.no_spawn && running.is_none(),
    );
    // A backend first started above may just have created the pairing token.
    if bus_token.is_none() {
        bus_token = config::hub_token();
    }

    // Robustness: if we'd use a loopback bus but nothing's listening (e.g. the
    // hub binary isn't built), fall back to claudemon-direct so the TUI still
    // works. An explicitly-remote bus is the user's responsibility — respected.
    if let Some(url) = bus_url.clone() {
        if daemons::loopback_bus_unreachable(&url, bus_token.as_deref()) {
            eprintln!(
                "[wks-tui] hub bus not usable at {url}; using claudemon directly \
                 (build the Rust backend with `make build-rust-backend`, or run with --direct to silence this)"
            );
            bus_url = None;
        }
    }

    let claudemon = claudemon::Claudemon::new(cli.claudemon_url.clone());
    let profiles = profiles::load();
    let library = library::load();

    // In bus mode the TUI is a thin bus client: driving routes through the brain
    // and terminals stream over pty.bytes. The agent *list* stays claudemon-owned
    // (the bus serves the desktop's enriched, camelCase shape the TUI can't read),
    // so sessions.snapshot is just a nudge to re-pull. `--direct` (or an unreachable
    // bus) keeps the pure claudemon path.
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
        cli.claudemon_url,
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
    let queues = event_loop::Queues {
        daemon: claudemon::spawn_events(events_url.clone()),
        msgs,
        pty,
        status: claudemon::spawn_status_lines(events_url.clone()),
        conv: claudemon::spawn_conversation_deltas(events_url),
        bus: bus_events,
    };
    let mut app = App::new(claudemon, profiles, library, config, msg_tx, pty_tx);
    app.set_bus(bus);
    // Seed the agent list from the bus when in bus mode (works even with no
    // direct claudemon, e.g. a remote hub). Live updates arrive as events below.
    if app.has_bus() {
        app.refresh();
    }
    // Project identities are config, and the bus is the only way to reach it —
    // the call queues until the socket is up. Off-bus this is a no-op and every
    // mark is derived from its path, which is the design (see `projects.rs`).
    app.refresh_projects();

    event_loop::run(terminal, &mut app, EventStream::new(), queues).await
}

// ── terminal lifecycle ────────────────────────────────────────────────────

fn setup_terminal() -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    // Restore the terminal even if we panic, so the user isn't left in raw mode.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        default_hook(info);
    }));
    Ok(Terminal::new(CrosstermBackend::new(stdout))?)
}

fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}
