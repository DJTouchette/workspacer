//! Workspace UI tests on the GPUI test platform, one file per area. Fixtures
//! and helpers shared by more than one area live here.
use super::*;
use crate::ui::workspace::file_viewer;
use gpui::{TestAppContext, VisualTestContext, size};
use gpui_component::Root;
#[allow(unused_imports)]
use wks_native::requests::{
    ContextRequest, ConversationRequest, FleetRequest, LaunchRequest, RequestState,
    SessionsRequest, ShellRequest, TopologyRequest, WorkspaceRequest,
};
use wks_native::{
    controller::ActionReceipt, conversation::transcript::ConversationSnapshot,
    conversation::transcript::Item, conversation::transcript::Transcript,
    sessions::session::Session,
};

mod acp_agents;
mod archiving;
mod attachments;
mod background_tasks;
mod boards;
mod branch_review;
mod browser;
mod bus_requests;
mod chat;
mod chat_lines;
mod chat_room;
mod chat_window;
mod child_agents;
mod cli_releases;
mod cold_cache;
mod composer;
mod connection;
mod continue_on;
mod controls;
mod covered_chat;
mod create_pr;
mod decisions;
mod earlier_chats;
mod file_mentions;
mod find;
mod finished_turns;
mod first_tidy;
mod fresh_branch;
mod git_servers;
mod heavy_chat;
mod history_screen;
mod history_store;
mod hosts_view;
mod images;
mod job_list;
mod kept_drafts;
mod kept_sessions;
mod last_chat;
mod line_comments;
mod linked_chats;
mod linked_machines;
mod list_order;
mod live_rail;
mod long_chat;
mod lookout_row;
mod made;
mod menu_keys;
mod message_queue;
mod new_agent;
mod open_assistant;
mod outside_conversations;
mod overload;
mod palette;
mod phone_notifications;
mod portrait;
mod pr_inbox;
mod pr_merge;
mod preferences;
mod prewarm;
mod project_commands;
mod project_groups;
mod project_registry;
mod project_search;
mod prompt_suggestions;
mod provider_setup;
mod pull_requests;
mod question_sets;
mod quoting;
mod reactions;
mod resumed_messages;
mod row_focus;
mod same_marks;
mod saved_chats;
mod scrolling;
mod servers;
mod session_cleanup;
mod session_controls;
mod session_list;
mod session_menu;
mod session_refs;
mod shared_sidebar;
mod side_chat;
mod side_panel;
mod sidebar_room;
mod sign_in;
mod split;
mod stage_lines;
mod switched_chat;
mod switching;
mod tables;
mod task_list;
mod text_selection;
mod tickets;
mod title;
mod triage_view;
mod turn_changes;
mod turn_files;
mod turn_rail;
mod unstuck;
mod viewer;
mod waiting;
mod window;
mod worktrees;

/// A demo workspace in a 1000×700 window, with the commands it issues and
/// the sender that feeds it views.
pub(super) fn fixture(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    VisualTestContext,
    tokio::sync::mpsc::Receiver<Command>,
    tokio::sync::watch::Sender<Arc<View>>,
) {
    let (controller, commands, updates) = Controller::test_channels();
    let (workspace, visual) = fixture_on(cx, controller);
    (workspace, visual, commands, updates)
}

/// [`fixture`]'s window over `controller`.
pub(super) fn fixture_on(
    cx: &mut TestAppContext,
    controller: Controller,
) -> (Entity<Workspace>, VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        bind_keys(cx);
    });
    let mut workspace = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| {
            let mut workspace = Workspace::new(controller, true, window, cx);
            // The test platform draws no animation frames: chrome
            // springs would rest mid-flight. Motion has its own tests.
            workspace.settings.reduce_motion = true;
            // Most tests look at the rows Simplified chat folds away.
            workspace.settings.simplified_chat = false;
            workspace
        });
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let visual = VisualTestContext::from_window(window.into(), cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    (workspace.unwrap(), visual)
}

/// Reads the launch form and project list issue on their own (including
/// whether the hub routes new agents, and Auto's route preview); none of
/// them launches, selects or writes anything.
fn project_read(command: &Command) -> bool {
    use wks_native::requests::ContextRequest;
    use wks_native::requests::WorkspaceRequest;
    matches!(
        command,
        Command::LoadModels { .. }
            | Command::PrefetchModels(_)
            | Command::Request(
                ContextRequest::Workspace(WorkspaceRequest::Projects)
                    | ContextRequest::Workspace(WorkspaceRequest::ProjectGroups)
                    | ContextRequest::Workspace(WorkspaceRequest::InspectProject { .. })
                    | ContextRequest::Workspace(WorkspaceRequest::BrowseFolders { .. })
                    | ContextRequest::Shell(ShellRequest::HubSettings { set: None })
                    | ContextRequest::Shell(ShellRequest::ClaudeProfiles { change: None })
            )
    )
}

/// What a selected session's chat asks on its own: its turn checkpoint list
/// (when it is selected, the connection comes up, or its turn ends), which
/// changes nothing, and how far it has been read. `chat_lines` tests that.
fn passive(command: &Command) -> bool {
    use wks_native::requests::{ContextRequest, SessionsRequest};
    matches!(
        command,
        Command::Request(ContextRequest::Sessions(
            SessionsRequest::Checkpoints { .. }
                | SessionsRequest::Servers
                | SessionsRequest::Read { .. }
                | SessionsRequest::MarkRead { .. }
        ))
    )
}

/// `try_recv` on the command channel, past what an open chat asks on its own
/// ([`passive`]).
trait TryEffect {
    fn try_effect(&mut self) -> Result<Command, tokio::sync::mpsc::error::TryRecvError>;
}

impl TryEffect for tokio::sync::mpsc::Receiver<Command> {
    fn try_effect(&mut self) -> Result<Command, tokio::sync::mpsc::error::TryRecvError> {
        loop {
            let command = self.try_recv()?;
            if !passive(&command) {
                return Ok(command);
            }
        }
    }
}

/// The next command that is not one of those reads.
fn next_effect(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Option<Command> {
    std::iter::from_fn(|| commands.try_effect().ok()).find(|c| !project_read(c))
}

fn state(id: &str) -> View {
    let mut view = View::default();
    view.shell.connected = true;
    view.sessions.selected = Some(id.into());
    view.sessions.roster = Arc::new(vec![
        Session {
            id: "a".into(),
            label: "Alpha".into(),
            mode: Some("input".into()),
            ..Default::default()
        },
        Session {
            id: "b".into(),
            label: "Beta".into(),
            mode: Some("input".into()),
            ..Default::default()
        },
    ]);
    view
}

/// The viewer slides in over ~240ms of real time; wait it out before
/// clicking its controls so hit targets are where their bounds say.
fn settle(visual: &mut VisualTestContext) {
    std::thread::sleep(std::time::Duration::from_millis(260));
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

/// Put a `file-preview` request state into the view, as the controller
/// does when a read starts or finishes.
#[allow(clippy::too_many_arguments)]
fn preview_state(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    session: &str,
    target: wks_native::conversation::links::FileTarget,
    number: u64,
    loading: bool,
    error: Option<&str>,
    value: serde_json::Value,
) {
    let (session, error) = (session.to_owned(), error.map(str::to_owned));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: wks_native::requests::WorkspaceRequest::FilePreview { session, target }
                    .into(),
                number,
                loading,
                error,
                value: Arc::new(value),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
}

fn file_target(raw: &str) -> wks_native::conversation::links::FileTarget {
    match wks_native::conversation::links::classify("/", raw) {
        wks_native::conversation::links::Link::File(target) => target,
        other => panic!("{raw} is not a file: {other:?}"),
    }
}

fn pane_of(
    workspace: &Entity<Workspace>,
    visual: &VisualTestContext,
) -> Entity<file_viewer::PreviewPane> {
    workspace.read_with(visual, |this, _| {
        this.file_viewer().cloned().expect("viewer open")
    })
}

struct CaptionPreview;

impl CaptionPreview {
    fn new() -> Self {
        chrome::FORCE_CAPTION.set(true);
        Self
    }
}

impl Drop for CaptionPreview {
    fn drop(&mut self) {
        chrome::FORCE_CAPTION.set(false);
    }
}

/// Whether the last frame painted an accent border around `bounds`.
fn accent_border(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    bounds: gpui::Bounds<gpui::Pixels>,
) -> bool {
    let accent: gpui::Hsla =
        rgb(workspace.read_with(visual, |this, _| this.palette().accent)).into();
    let near = |a: gpui::Pixels, b: gpui::Pixels| (a - b).abs() < px(0.5);
    visual.update(|window, _| {
        window.rendered_borders().into_iter().any(|(quad, color)| {
            color == accent
                && near(quad.left(), bounds.left())
                && near(quad.top(), bounds.top())
                && near(quad.size.width, bounds.size.width)
                && near(quad.size.height, bounds.size.height)
        })
    })
}

/// Bounds of `selector`, or a panic naming it.
fn bounds_of(visual: &mut VisualTestContext, selector: &str) -> gpui::Bounds<gpui::Pixels> {
    // `debug_bounds` wants a `'static` selector; tests leak a few.
    let key: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    visual
        .debug_bounds(key)
        .unwrap_or_else(|| panic!("{selector} is not rendered"))
}

/// Every effect that is not a passive read, for "archive sent only an
/// archive" checks.
fn archive_effects(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<Command> {
    std::iter::from_fn(|| commands.try_effect().ok())
        .filter(|c| {
            !project_read(c)
                && !matches!(
                    c,
                    Command::Terminal(wks_native::sessions::terminal::Command::Resize { .. })
                )
        })
        .collect()
}

/// Session "a" waiting on a mixed set: single choice with descriptions,
/// multiple choice, and free text.
fn question_state() -> View {
    let mut next = state("a");
    let session = &mut Arc::make_mut(&mut next.sessions.roster)[0];
    session.mode = Some("question".into());
    session.questions = Some(wks_native::wire::dto::session::question_set(
        &serde_json::json!([
            {"header":"Approach","question":"Which migration strategy?","multiSelect":false,"options":[
                {"label":"Online backfill","description":"Copy rows in batches while the hub keeps serving."},
                {"label":"Stop-the-world","description":"Pause writers and migrate in one transaction."},
                {"label":"Skip for now"}]},
            {"header":"Checks","question":"Which checks should run?","multiSelect":true,"options":[
                {"label":"cargo test"},{"label":"Clippy, strict"},{"label":"rustfmt --check"}]},
            {"header":"Reviewer","question":"Anything the reviewer should know?","options":[]}
        ]),
    ));
    next
}

/// A full key press: test keystrokes are key-down only, and GPUI
/// activates a focused control on key-up.
fn press(visual: &mut VisualTestContext, key: &str) {
    visual.simulate_keystrokes(key);
    visual.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse(key).unwrap(),
    });
    visual.run_until_parked();
}

/// Put any request state into the view, as the controller does.
fn request_state(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    request: wks_native::requests::ContextRequest,
    number: u64,
    value: serde_json::Value,
) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request,
                number,
                loading: false,
                error: None,
                value: Arc::new(value),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
}

/// The view of a hub from before `git.branchChanges`: asked once, it had no
/// provider. Changes has no Branch view there and opens on Changed.
fn before_branch_review(mut view: View) -> View {
    view.put_request(wks_native::requests::RequestState {
        request: wks_native::requests::ContextRequest::Workspace(
            wks_native::requests::WorkspaceRequest::BranchChanges {
                cwd: "/repo".into(),
                base: None,
            },
        ),
        number: 1,
        loading: false,
        error: Some("no provider for git.branchChanges".into()),
        value: Arc::default(),
    });
    view
}

/// Rests the pointer on the title capsule and lets its secondary
/// actions finish showing (the test platform draws no animation frames).
fn reveal_title(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    let bar = visual.debug_bounds("title-bar").unwrap();
    visual.simulate_mouse_move(bar.center(), None, gpui::Modifiers::default());
    visual.run_until_parked();
    settle_title(workspace, visual);
}

/// Finishes the capsule's reveal wherever it is headed.
fn settle_title(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.settle_title_reveal();
            cx.notify();
        })
    });
    visual.run_until_parked();
}

fn click(visual: &mut VisualTestContext, selector: &'static str) {
    let mut bounds = visual.debug_bounds(selector);
    if bounds.is_none() {
        // A frame that only drew a part again (a cursor blinked) does not say
        // where the rest is: draw everything once.
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        bounds = visual.debug_bounds(selector);
    }
    let bounds = bounds.unwrap_or_else(|| panic!("{selector} is not on screen"));
    visual.simulate_click(bounds.center(), gpui::Modifiers::default());
    visual.run_until_parked();
}

/// The commands sent, without the terminal resizes painting produces and
/// what the chat asks on its own ([`passive`]).
fn effects(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<Command> {
    std::iter::from_fn(|| commands.try_effect().ok())
        .filter(|c| {
            !matches!(
                c,
                Command::Terminal(wks_native::sessions::terminal::Command::Resize { .. })
            )
        })
        .collect()
}

/// The 2026-10-04 fleet: a Codex manager in the repo checkout and Claude
/// workers in their own worktrees, as `sessions.snapshots` reports them.
fn fleet_sessions() -> Vec<Session> {
    let worker = |id: &str, label: &str, tree: &str| Session {
        id: id.into(),
        label: label.into(),
        provider: "claude".into(),
        model: "claude-opus-4-5".into(),
        parent_session_id: "manager".into(),
        cwd: format!("/home/u/.workspacer/worktrees/workspacer/{tree}").into(),
        mode: Some("responding".into()),
        ..Default::default()
    };
    vec![
        worker(
            "worker-3",
            "Native themes · visuals · usage",
            "native-themes-visuals-usage",
        ),
        worker(
            "worker-2",
            "Native controls · projects · Codex",
            "native-controls-projects-codex",
        ),
        worker(
            "worker-1",
            "Native editor · terminal · Git",
            "native-editor-terminal-git",
        ),
        Session {
            id: "unrelated".into(),
            label: "Other project".into(),
            cwd: "/home/u/Work/other".into(),
            mode: Some("input".into()),
            ..Default::default()
        },
        Session {
            id: "manager".into(),
            label: "Fleet manager".into(),
            provider: "codex".into(),
            cwd: "/home/u/Work/worky/workspacer".into(),
            mode: Some("input".into()),
            ..Default::default()
        },
    ]
}
