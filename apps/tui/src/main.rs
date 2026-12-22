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
mod runs;
mod store;
mod terminal;
#[cfg(test)]
mod testenv;
mod theme;
mod types;
mod ui;

use std::io::{self, Stdout};
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use crossterm::event::{Event, EventStream, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::mpsc;
use workspacer_kernel::events;

use app::{App, AppMsg};
use claudemon::DaemonEvent;

#[derive(Parser, Debug)]
#[command(name = "wks-tui", about = "Terminal client for workspacer agents")]
struct Cli {
    /// claudemon REST base URL — the daemon the TUI reads and controls.
    #[arg(
        long,
        env = "WKS_CLAUDEMON_URL",
        default_value = "http://127.0.0.1:7891"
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

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    // Config is loaded before the daemons come up because it can name the hub
    // (`hubUrl` / `hubToken` in tui.json).
    let config = config::load();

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

    // When the desktop app is running it owns the hub and guards `/bus` with the
    // token it persists at `~/.config/workspacer/remote-token`. An explicit
    // `--bus-token`/`HUB_TOKEN` wins, then tui.json `hubToken`; otherwise
    // discover that token so the TUI can join a desktop-owned bus instead of
    // being rejected with 401 and hanging in reconnect. Harmless against a
    // token-less hub (it's ignored).
    let mut bus_token = cli
        .bus_token
        .clone()
        .or_else(|| config.hub_token.clone())
        .or_else(config::hub_token);

    // Start the shared Rust backend (or direct claudemon) before taking over
    // the screen. The guard stops only resources this TUI started.
    let _daemons = daemons::ensure(&cli.claudemon_url, bus_url.as_deref(), !cli.no_spawn);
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
    mut bus_events: Option<mpsc::UnboundedReceiver<bus::BusEvent>>,
    profiles: Vec<profiles::Profile>,
    library: Vec<library::LibraryItem>,
    config: config::Config,
) -> Result<()> {
    let mut daemon_rx = claudemon::spawn_events(events_url.clone());
    let mut status_rx = claudemon::spawn_status_lines(events_url.clone());
    // Conversation deltas: the steady-state feed for open chats, so a streamed
    // reply arrives item by item instead of provoking a full refetch per nudge.
    let mut conv_rx = claudemon::spawn_conversation_deltas(events_url);
    let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<AppMsg>();
    let (pty_tx, mut pty_rx) = mpsc::unbounded_channel::<claudemon::PtyChunk>();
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

    let mut keys = EventStream::new();
    // A steady tick so toasts expire and the "working…" indicator stays live
    // even when no events arrive.
    let mut tick = tokio::time::interval(Duration::from_millis(1000));

    loop {
        terminal.draw(|f| ui::render(f, &mut app))?;
        // The renderer learns the pane size; push any pending PTY resize now.
        app.flush_term_resize();
        if app.should_quit {
            break;
        }

        tokio::select! {
            ev = keys.next() => match ev {
                Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => app.handle_key(key),
                Some(Ok(_)) => {}
                Some(Err(_)) | None => break,
            },
            de = daemon_rx.recv() => match de {
                Some(DaemonEvent::Connected) => app.on_connected(),
                Some(DaemonEvent::Disconnected) => app.on_disconnected(),
                Some(DaemonEvent::Changed) => app.on_changed(),
                None => break,
            },
            am = msg_rx.recv() => if let Some(msg) = am { app.apply_msg(msg) },
            chunk = pty_rx.recv() => if let Some(c) = chunk {
                drain_ready(c, &mut pty_rx, |c| app.feed_pty(c));
            },
            sl = status_rx.recv() => if let Some(msg) = sl { app.apply_status_line(msg.session_id, msg.status_line) },
            cd = conv_rx.recv() => if let Some(delta) = cd { app.apply_msg(AppMsg::ConvDelta(Box::new(delta))) },
            // Live agent view over the bus (snapshots + statusline). The pending()
            // arm never fires when there's no bus, so this is inert off-bus.
            bev = async {
                match bus_events.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => if let (Some(ev), Some(rx)) = (bev, bus_events.as_mut()) {
                drain_ready(ev, rx, |ev| app.apply_bus_event(ev));
            },
            // The steady tick also re-reads the runs overlay's artifacts, so a
            // live workflow's progress advances without the renderer touching disk.
            _ = tick.tick() => app.refresh_runs(),
        }
    }
    Ok(())
}

/// How long queued output may be applied before the screen is drawn again.
const FRAME_WORK: Duration = Duration::from_millis(16);

/// Apply `first` and whatever else is already queued behind it. Every pass of
/// the main loop redraws the whole screen, which costs far more than applying
/// one chunk of terminal output: a program printing quickly would otherwise
/// queue output faster than one redraw per chunk could show it.
fn drain_ready<T>(first: T, rx: &mut mpsc::UnboundedReceiver<T>, mut apply: impl FnMut(T)) {
    let started = std::time::Instant::now();
    apply(first);
    while started.elapsed() < FRAME_WORK {
        match rx.try_recv() {
            Ok(next) => apply(next),
            Err(_) => break,
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// One redraw covers everything queued, in order, but a flood that never
    /// ends still hands the loop back to the keyboard and the screen.
    #[test]
    fn queued_output_is_applied_together_and_a_flood_does_not_hold_the_loop() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        (1..100).for_each(|n| tx.send(n).unwrap());
        let mut seen = Vec::new();
        drain_ready(0, &mut rx, |n| seen.push(n));
        assert_eq!(seen, (0..100).collect::<Vec<_>>());

        let mut applied = 0;
        drain_ready(0, &mut rx, |_| {
            applied += 1;
            assert!(applied < 1000, "the flood was never interrupted");
            tx.send(0).unwrap();
            std::thread::sleep(Duration::from_millis(1));
        });
        assert!(applied > 1);
    }
}
