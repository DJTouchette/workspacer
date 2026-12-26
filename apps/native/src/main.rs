#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod ui;

use anyhow::{Context as _, Result};
use clap::Parser;
use gpui::{AppContext, Application, Bounds, WindowBounds, WindowOptions, px, size};
use gpui_component::Root;
use std::{cell::RefCell, path::PathBuf, rc::Rc};
use wks_native::shell::appearance::{Appearance, preference_path};
use wks_native::shell::navigation::{Settings, settings_path};
use wks_native::{
    embedded::{EmbeddedBackend, Mode},
    wire::bus::Config,
};

#[derive(Parser)]
#[command(about = "Experimental native Workspacer client (connects to an existing hub)")]
struct Args {
    /// Print the licenses for the fonts embedded in this executable and exit.
    #[arg(long)]
    font_licenses: bool,
    #[arg(long, env = "WKS_HUB_BUS", conflicts_with = "local")]
    bus: Option<String>,
    /// Own an embedded local engine and its hub services.
    #[arg(long, conflicts_with_all = ["bus", "demo", "token_file"])]
    local: bool,
    /// Own the Rust backend with isolated state in this directory.
    #[cfg(feature = "rust-hub")]
    #[arg(long, conflicts_with_all = ["bus", "demo", "token_file", "services_dir", "database"])]
    rust_local_dir: Option<PathBuf>,
    /// Leave the hooks earlier versions put in Claude's settings files (yours
    /// and each profile's) alone: they are removed neither at startup nor when
    /// an agent is launched. It turns off nothing else: normal sessions use no
    /// hooks, and a terminal-mode session gets its own for that launch only.
    #[cfg(feature = "rust-hub")]
    #[arg(long)]
    no_claude_hooks: bool,
    /// Import the Electron app's settings and sessions over this install's
    /// own (which are moved to a backup beside them first). A fresh default
    /// install does this by itself on first launch.
    #[cfg(feature = "rust-hub")]
    #[arg(long, requires = "local", conflicts_with = "rust_local_dir")]
    import_electron: bool,
    /// Retired service-bundle override; local ownership uses Rust in process.
    #[arg(long, requires = "local")]
    services_dir: Option<PathBuf>,
    #[arg(long, requires = "local")]
    database: Option<PathBuf>,
    #[arg(long, default_value_t = 7895)]
    hub_port: u16,
    #[arg(long, default_value_t = 7897)]
    mcp_port: u16,
    /// Minimize on window close; explicit Quit still stops owned services.
    #[arg(long)]
    keep_running: bool,
    /// Read credentials from a file. HUB_TOKEN takes precedence over discovery.
    #[arg(long)]
    token_file: Option<PathBuf>,
    /// Run against an isolated local fixture, without agents or credentials.
    #[arg(long)]
    demo: bool,
    /// Pin initial conversation selection; New session explicitly leaves the pin.
    #[arg(long)]
    session: Option<String>,
}

fn token_path() -> Option<PathBuf> {
    let home = directories::BaseDirs::new()?.home_dir().to_path_buf();
    let base = if cfg!(target_os = "windows") {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
    };
    Some(base.join("workspacer/remote-token"))
}

struct BackendLifetime {
    host: Option<EmbeddedBackend>,
    stopped: Option<Result<()>>,
}

impl BackendLifetime {
    fn stop(&mut self) {
        if let Some(host) = self.host.take() {
            let result = host.shutdown_blocking();
            if let Err(error) = &result {
                eprintln!("Native backend shutdown failed: {error:#}");
            }
            self.stopped = Some(result);
        }
    }
}

fn stop_backend_on_quit(owner: Rc<RefCell<BackendLifetime>>, cx: &gpui::App) {
    cx.on_app_quit(move |_| {
        // macOS termination need not return from Application::run. GPUI gives
        // the returned future only 100ms, so join during this synchronous hook
        // after termination is committed, never during ordinary UI rendering.
        owner.borrow_mut().stop();
        // With the engine stopped, an armed update or rollback is swapped in.
        wks_native::shell::updates::after_quit();
        std::future::ready(())
    })
    .detach();
}

/// Ctrl-C, a closed terminal or a plain `kill` quits like the Quit command, so
/// the quit hook stops the agents the backend owns. Without this the process
/// died without it, and every provider that does not notice its parent dying
/// (Codex's app-server) was left running with nothing connected. A second
/// signal while shutting down exits at once.
fn quit_on_termination_signals(cx: &mut gpui::App) {
    let (tx, rx) = async_channel::bounded::<()>(1);
    let watcher = std::thread::Builder::new()
        .name("wks-signals".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            if let Err(error) = runtime.block_on(termination_signals(tx)) {
                eprintln!("Could not watch for termination signals: {error}");
            }
        });
    if watcher.is_err() {
        return;
    }
    cx.spawn(async move |cx| {
        if rx.recv().await.is_ok() {
            let _ = cx.update(|cx| cx.quit());
        }
    })
    .detach();
}

/// Forwards the first termination signal; the receiver takes only one, so a
/// later one finds the channel full or closed and exits.
async fn termination_signals(tx: async_channel::Sender<()>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let mut hangup = signal(SignalKind::hangup())?;
        loop {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
                _ = hangup.recv() => {}
            }
            if tx.try_send(()).is_err() {
                std::process::exit(130);
            }
        }
    }
    #[cfg(windows)]
    {
        let mut ctrl_c = tokio::signal::windows::ctrl_c()?;
        let mut ctrl_break = tokio::signal::windows::ctrl_break()?;
        loop {
            tokio::select! {
                _ = ctrl_c.recv() => {}
                _ = ctrl_break.recv() => {}
            }
            if tx.try_send(()).is_err() {
                std::process::exit(130);
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = tx;
        Ok(())
    }
}

fn log_directory(data_dir: PathBuf, demo: bool) -> PathBuf {
    if demo {
        data_dir.join("demo").join("logs")
    } else {
        data_dir.join("logs")
    }
}

/// The backend's own logs (startup timings, provider spawns, failures) in
/// `logs/wks-native.log` under the native data directory (or the
/// `--rust-local-dir` override, so two instances never rotate one log),
/// replaced each launch with the previous run kept as `wks-native.log.1`.
/// `--demo` keeps its own under `demo/`: it is no run of the user's app.
/// `RUST_LOG` overrides the default filter. `perf.jsonl` beside it samples
/// what the app and its agents cost the machine (see `wks_native::shell::perf`).
fn log_to_file(data_dir: Option<PathBuf>, demo: bool) {
    use tracing_subscriber::EnvFilter;
    let Some(directory) =
        data_dir.or_else(|| wks_native::embedded::RustOptions::default_directory().ok())
    else {
        return;
    };
    let directory = log_directory(directory, demo);
    if std::fs::create_dir_all(&directory).is_err() {
        return;
    }
    let path = directory.join("wks-native.log");
    let _ = std::fs::rename(&path, directory.join("wks-native.log.1"));
    let Ok(file) = std::fs::File::create(&path) else {
        return;
    };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new("warn,claudemon=info,workspacer_hub=info,wks_native=info")
    });
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(file))
        .try_init();
    log_panics();
    wks_native::shell::perf::start(directory);
}

/// Put every panic in the log before the default hook runs. A panic in UI
/// code runs inside the window procedure on Windows, where it cannot unwind
/// and aborts the app; the default hook's message goes to a stderr a GUI app
/// does not have, so without this a crash left no trace in the log.
fn log_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("(non-string panic payload)");
        let location = info
            .location()
            .map(|at| format!("{}:{}:{}", at.file(), at.line(), at.column()))
            .unwrap_or_default();
        tracing::error!(
            thread = thread.name().unwrap_or("unnamed"),
            location,
            backtrace = %std::backtrace::Backtrace::force_capture(),
            "panic: {message}"
        );
        previous(info);
    }));
}

/// The update helper starts in its own process group, which makes Windows
/// ignore Ctrl+C in it and in everything it launches, this app included. A
/// relaunched app would hand that on to every terminal shell, where Ctrl+C
/// then does nothing. Restore normal Ctrl+C handling before anything spawns.
#[cfg(windows)]
fn restore_ctrl_c() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(handler: *const std::ffi::c_void, add: i32) -> i32;
    }
    // SAFETY: a null handler with FALSE only clears this process's
    // ignore-Ctrl+C attribute; no callback is registered.
    unsafe {
        SetConsoleCtrlHandler(std::ptr::null(), 0);
    }
}

/// Finder and the Dock start `Workspacer.app` with no arguments (older macOS
/// adds a `-psn_…` process serial number) and launchd's bare PATH. An app
/// bundle opened that way runs like the Windows and Linux launchers: owning
/// its local engine, with the user's login-shell PATH so `claude`, `codex`,
/// `node` and Homebrew `git` resolve the same as in a terminal.
#[cfg(target_os = "macos")]
fn macos_bundle_launch(mut args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    args.retain(|arg| !arg.to_string_lossy().starts_with("-psn_"));
    let in_bundle = std::env::current_exe()
        .ok()
        .is_some_and(|exe| exe.to_string_lossy().contains(".app/Contents/MacOS/"));
    if !in_bundle || args.len() > 1 {
        return args;
    }
    args.push("--local".into());
    if let Some(path) = login_shell_path() {
        // SAFETY: called first thing in main, before any thread is spawned.
        unsafe { std::env::set_var("PATH", path) };
    }
    args
}

/// A desktop launcher starts the app with the session's PATH, which on most
/// Linux desktops lacks what the user's shell profile adds: mise, asdf and
/// nvm shims, `~/.local/bin`, `~/.cargo/bin`. Started with `--local` and no
/// terminal, the app takes the login shell's PATH, so `claude`, `codex`,
/// `node` and `git` resolve the same as in a terminal. A launch from a
/// terminal already has that PATH and keeps it.
#[cfg(all(unix, not(target_os = "macos")))]
fn launcher_path() {
    use std::io::IsTerminal;
    let local = std::env::args_os().any(|arg| arg == "--local");
    if !local
        || std::io::stdin().is_terminal()
        || std::env::var_os("WKS_NATIVE_KEEP_PATH").is_some()
    {
        return;
    }
    if let Some(path) = login_shell_path() {
        // SAFETY: called first thing in main, before any thread is spawned.
        unsafe { std::env::set_var("PATH", path) };
    }
}

#[cfg(unix)]
fn login_shell_path() -> Option<String> {
    use std::{process::Command, time::Duration};
    let shell = std::env::var("SHELL").unwrap_or_else(|_| {
        if cfg!(target_os = "macos") {
            "/bin/zsh".into()
        } else {
            "/bin/sh".into()
        }
    });
    let mut child = Command::new(shell)
        .args(["-ilc", "printf '\\n__WKS_PATH__%s\\n' \"$PATH\""])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    // A broken shell profile must not hang the launch.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while child.try_wait().ok()?.is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let output = child.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .find_map(|line| line.strip_prefix("__WKS_PATH__"))
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
}

fn main() -> Result<()> {
    // The update watcher is this executable started by an updating app
    // (see `shell::updates::relaunch`); it never becomes the app.
    #[cfg(unix)]
    if let Some(plan) = std::env::var_os(wks_native::shell::updates::relaunch::WATCH_ENV) {
        std::process::exit(wks_native::shell::updates::relaunch::watch_main(
            std::path::Path::new(&plan),
        ));
    }
    // Before anything reads the install: finish or undo a swap a crash
    // interrupted.
    wks_native::shell::updates::recover_at_launch();
    #[cfg(windows)]
    restore_ctrl_c();
    #[cfg(target_os = "macos")]
    let args = Args::parse_from(macos_bundle_launch(std::env::args_os().collect()));
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    #[cfg(all(unix, not(target_os = "macos")))]
    launcher_path();
    #[cfg(not(target_os = "macos"))]
    let args = Args::parse();
    #[cfg(feature = "rust-hub")]
    log_to_file(args.rust_local_dir.clone(), args.demo);
    #[cfg(not(feature = "rust-hub"))]
    log_to_file(None, args.demo);
    if args.font_licenses {
        println!(
            "Inter\n{}\nJetBrains Mono\n{}",
            include_str!("../assets/fonts/Inter-LICENSE.txt"),
            include_str!("../assets/fonts/JetBrainsMono-LICENSE.txt")
        );
        return Ok(());
    }
    // With no hub named, join the app already running here: its token and
    // port live in its own data folder, not where `workspacer serve` keeps them.
    let joining = args.bus.is_none()
        && !args.local
        && args.rust_local_dir.is_none()
        && !args.demo
        && args.token_file.is_none()
        && std::env::var_os("HUB_TOKEN").is_none();
    let running = joining
        .then(directories::BaseDirs::new)
        .flatten()
        .and_then(|base| {
            wks_native::shell::instance::running(&wks_native::shell::data_dir::located(
                base.data_local_dir(),
            ))
        });
    let bus_url = args
        .bus
        .clone()
        .or_else(|| running.as_ref().map(|app| app.bus_url.clone()))
        .unwrap_or_else(|| "ws://127.0.0.1:7895/bus".into());
    // Nobody said where: when nothing answers there, the window offers to
    // start the app's own backend instead of waiting.
    let offer_local =
        cfg!(feature = "rust-hub") && args.bus.is_none() && !args.demo && running.is_none();
    let local_requested = args.local;
    #[cfg(feature = "rust-hub")]
    let local_requested = local_requested || args.rust_local_dir.is_some();
    #[cfg(feature = "rust-hub")]
    let rust_mode = if local_requested {
        anyhow::ensure!(
            args.services_dir.is_none() && args.database.is_none(),
            "Rust local mode uses --rust-local-dir, not legacy service/database paths"
        );
        anyhow::ensure!(
            args.hub_port == 7895 && args.mcp_port == 7897,
            "Rust native local mode owns an in-process bus; port overrides are unavailable"
        );
        let directory = match &args.rust_local_dir {
            Some(directory) => directory.clone(),
            None => wks_native::embedded::RustOptions::default_directory()?,
        };
        let default_install = args.rust_local_dir.is_none();
        let mut options = wks_native::embedded::RustOptions::isolated(directory)?;
        options.claude_hooks = !args.no_claude_hooks;
        options.preferred_mcp_port =
            default_install.then_some(wks_native::embedded::DEFAULT_MCP_PORT);
        options.preferred_hub_port =
            default_install.then_some(wks_native::embedded::DEFAULT_HUB_PORT);
        options.electron_import = {
            use wks_native::embedded::electron_import::ElectronImport;
            match (args.import_electron, default_install) {
                (true, _) => ElectronImport::Force,
                (false, true)
                    if wks_native::embedded::electron_import::take_request(&options.directory) =>
                {
                    ElectronImport::Requested
                }
                (false, true) => ElectronImport::IfFresh,
                (false, false) => ElectronImport::Off,
            }
        };
        Some(Mode::Rust(options))
    } else {
        None
    };
    #[cfg(not(feature = "rust-hub"))]
    let rust_mode: Option<Mode> = None;
    let mode = if let Some(mode) = rust_mode {
        mode
    } else if args.local {
        anyhow::bail!("This build does not include the Rust backend; build with rust-hub");
    } else if args.demo {
        Mode::Demo
    } else {
        let token = if let Some(path) = &args.token_file {
            Some(std::fs::read_to_string(path).context("Read token file")?)
        } else if let Ok(token) = std::env::var("HUB_TOKEN") {
            Some(token)
        } else if let Some(app) = running {
            app.token
        } else {
            // Local identity is never implicitly forwarded to a remote endpoint.
            let url = url::Url::parse(&bus_url).context("Invalid hub URL")?;
            if matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")) {
                token_path().and_then(|p| std::fs::read_to_string(p).ok())
            } else {
                None
            }
        }
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty());
        Mode::Remote(Config::new(bus_url.clone(), token)?)
    };
    let appearance = preference_path()
        .and_then(|path| match Appearance::load(&path) {
            Ok(appearance) => Some(appearance),
            Err(error) => {
                eprintln!("Could not load native theme; using Dark: {error}");
                None
            }
        })
        .unwrap_or_default();
    // Aliases read as the version earlier runs saw ("Opus 5.5") from the
    // first frame, not only once a session reports again. The demo's
    // fixture sessions are not the person's, so it neither reads nor saves.
    if !args.demo
        && let Some(path) = wks_native::launch::model_catalog::alias_versions_path()
        && let Err(error) = wks_native::launch::model_catalog::remember_alias_versions(path)
    {
        eprintln!("Could not load model versions: {error}");
    }
    let (settings_path, settings, settings_problem) = match settings_path() {
        None => (None, Settings::default(), None),
        Some(path) => match Settings::load_with_problem(&path) {
            Ok((settings, problem)) => (Some(path), settings, problem),
            // Never saved over: the file may hold settings that are only
            // out of reach right now.
            Err(error) => (
                None,
                Settings::default(),
                Some(format!(
                    "The settings in {} could not be read, so this run uses the defaults and changes are not saved: {error}",
                    path.display()
                )),
            ),
        },
    };
    if let Some(problem) = &settings_problem {
        eprintln!("{problem}");
    }
    let project_scope = if args.demo {
        "demo".to_owned()
    } else if local_requested {
        #[cfg(feature = "rust-hub")]
        {
            let Mode::Rust(options) = &mode else {
                unreachable!("local mode has a Rust owner")
            };
            options.settings_scope(args.rust_local_dir.is_none())
        }
        #[cfg(not(feature = "rust-hub"))]
        {
            unreachable!("local mode requires the Rust feature")
        }
    } else {
        let url = url::Url::parse(&bus_url)?;
        format!(
            "{}://{}:{}{}",
            url.scheme(),
            url.host_str().unwrap_or(""),
            url.port_or_known_default().unwrap_or(0),
            url.path()
        )
    };
    // Settings → About offers the Electron import for the default install.
    #[cfg(feature = "rust-hub")]
    let electron_offer = match &mode {
        Mode::Rust(options) if args.rust_local_dir.is_none() => {
            wks_native::embedded::electron_import::offer(&options.directory)
                .map(|imported| (options.directory.clone(), imported))
        }
        _ => None,
    };
    #[cfg(not(feature = "rust-hub"))]
    let electron_offer: Option<(PathBuf, bool)> = None;
    let keep_running = Rc::new(std::cell::Cell::new(
        args.keep_running || settings.keep_running,
    ));
    // One app per data folder: a second launch brings the first forward.
    #[cfg(feature = "rust-hub")]
    let raise_requests = match &mode {
        Mode::Rust(options) => match wks_native::shell::instance::claim(&options.directory) {
            wks_native::shell::instance::Claim::Running if args.import_electron => anyhow::bail!(
                "Workspacer is already running. Quit it, then run --import-electron again."
            ),
            wks_native::shell::instance::Claim::Running => {
                eprintln!("Workspacer is already running; its window was brought forward.");
                return Ok(());
            }
            wks_native::shell::instance::Claim::Owner(requests) => Some(requests),
        },
        _ => None,
    };
    #[cfg(not(feature = "rust-hub"))]
    let raise_requests: Option<async_channel::Receiver<()>> = None;
    // This process owns its data folder now: count a start of a version on
    // trial, and start the kept version instead when this one was rolled
    // back.
    #[cfg(feature = "rust-hub")]
    let database = match &mode {
        Mode::Rust(options) => Some(options.database.clone()),
        _ => None,
    };
    #[cfg(not(feature = "rust-hub"))]
    let database: Option<PathBuf> = None;
    if let Some(kept) = wks_native::shell::updates::launch(database) {
        restart_as(&kept)?;
    }
    #[cfg(feature = "rust-hub")]
    claudemon::memory::keep_trimmed();
    let host = EmbeddedBackend::start(mode)?;
    let controller = host.controller();
    let backend = Rc::new(RefCell::new(BackendLifetime {
        host: Some(host),
        stopped: None,
    }));
    let quitting_backend = backend.clone();
    Application::new().with_assets(ui::Assets).run(move |cx| {
        stop_backend_on_quit(quitting_backend, cx);
        quit_on_termination_signals(cx);
        gpui_component::init(cx);
        ui::configure_theme(appearance, None, cx);
        ui::bind_keys(cx);
        let bounds = Bounds::centered(None, size(px(1120.), px(780.)), cx);
        let main = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(720.), px(480.))),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("Workspacer Native".into()),
                        // Windows: no system caption; the app draws its buttons
                        // and drag regions (see `chrome::render_caption`).
                        appears_transparent: ui::custom_caption(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |window, cx| {
                    let close_preference = keep_running.clone();
                    let workspace: Rc<RefCell<Option<gpui::WeakEntity<ui::Workspace>>>> =
                        Default::default();
                    let closing = workspace.clone();
                    window.on_window_should_close(cx, move |window, cx| {
                        if close_preference.get() {
                            window.minimize_window();
                            false
                        } else {
                            // Unsaved editor changes: the editor asks first,
                            // then closes the window itself.
                            let workspace = closing.borrow().as_ref().and_then(|w| w.upgrade());
                            workspace.is_none_or(|workspace| {
                                workspace.update(cx, |ws, cx| ws.confirm_window_close(window, cx))
                            })
                        }
                    });
                    window.set_window_title("Workspacer Native");
                    window.set_app_id("workspacer-native");
                    let view = cx.new(|cx| {
                        let mut view = ui::Workspace::new(controller, args.demo, window, cx);
                        view.configure_settings(settings, settings_path, project_scope, window, cx);
                        view.report_settings_problem(settings_problem, cx);
                        view.configure_local(local_requested, keep_running.clone());
                        view.configure_electron_import(electron_offer);
                        view.set_appearance(appearance, window, cx);
                        view.load_custom_themes(window, cx);
                        view.follow_system(window, cx);
                        if offer_local && !local_requested {
                            view.configure_start_local(
                                std::net::SocketAddr::from(([127, 0, 0, 1], 7895)),
                                Rc::new(start_local),
                                cx,
                            );
                        }
                        view.open_session(args.session);
                        view.start_update_checks(cx);
                        view
                    });
                    *workspace.borrow_mut() = Some(view.downgrade());
                    cx.new(|cx| Root::new(view, window, cx))
                },
            )
            .expect("open native window");
        if let Some(requests) = raise_requests {
            cx.spawn(async move |cx| {
                while requests.recv().await.is_ok() {
                    let raised = cx.update(|cx| {
                        cx.activate(true);
                        main.update(cx, |_, window, _| window.activate_window())
                    });
                    if raised.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        // A popped-out file viewer never keeps the app running on its own.
        cx.on_window_closed(move |cx| {
            if !cx
                .windows()
                .iter()
                .any(|w| w.window_id() == main.window_id())
            {
                // Quit from the event loop, not from inside the platform's
                // close callback: GPUI's X11 client is still borrowed there
                // and quitting borrows it again (a panic on every close).
                cx.spawn(async move |cx| {
                    let _ = cx.update(|cx| cx.quit());
                })
                .detach();
            }
        })
        .detach();
        cx.activate(true);
    });
    let mut backend = backend.borrow_mut();
    backend.stop();
    wks_native::shell::updates::after_quit();
    backend.stopped.take().unwrap_or(Ok(()))
}

/// Open the app again with a backend of its own, as its launcher does, then
/// quit this window: it owns nothing.
fn start_local(cx: &mut gpui::App) -> Result<()> {
    // A running AppImage's own files go when it exits.
    let program = match std::env::var_os("APPIMAGE").filter(|image| !image.is_empty()) {
        Some(image) if cfg!(target_os = "linux") => image.into(),
        _ => std::env::current_exe().context("Could not find the app")?,
    };
    std::process::Command::new(&program)
        .arg("--local")
        // It keeps to its own address and token.
        .env_remove("WKS_HUB_BUS")
        .env_remove("HUB_TOKEN")
        .spawn()
        .with_context(|| format!("Could not start {}", program.display()))?;
    cx.quit();
    Ok(())
}

/// Replace this process with `exe` (the kept version after a rollback),
/// with the same arguments, without the AppImage runtime's variables.
#[cfg(unix)]
fn restart_as(exe: &std::path::Path) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let error = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .exec();
    eprintln!(
        "Could not start the kept version {}: {error}",
        exe.display()
    );
    Ok(())
}

#[cfg(not(unix))]
fn restart_as(_: &std::path::Path) -> Result<()> {
    Ok(())
}

#[cfg(all(test, feature = "ui-tests"))]
mod lifetime_tests {
    use super::*;
    use wks_native::embedded::Status;

    #[gpui::test]
    fn app_quit_joins_backend_without_waiting_for_run_to_return(cx: &mut gpui::TestAppContext) {
        let host = EmbeddedBackend::start(Mode::Demo).unwrap();
        let status = host.status();
        let backend = Rc::new(RefCell::new(BackendLifetime {
            host: Some(host),
            stopped: None,
        }));
        cx.update(|cx| {
            stop_backend_on_quit(backend.clone(), cx);
            cx.shutdown();
        });
        assert!(backend.borrow().host.is_none());
        assert!(matches!(*status.borrow(), Status::Stopped));
        assert!(backend.borrow().stopped.as_ref().unwrap().is_ok());
        // The post-run fallback must preserve the first shutdown outcome.
        backend.borrow_mut().stop();
        assert!(backend.borrow().stopped.as_ref().unwrap().is_ok());
    }
}

#[cfg(test)]
mod log_tests {
    use super::*;

    #[test]
    fn a_demo_never_rotates_the_apps_own_logs() {
        let data = PathBuf::from("/data");
        assert_eq!(log_directory(data.clone(), false), data.join("logs"));
        assert_eq!(log_directory(data.clone(), true), data.join("demo/logs"));
    }
}
