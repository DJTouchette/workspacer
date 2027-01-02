//! Render-level characterization tests for [`super::render`].
//!
//! The helper tests in `ui.rs` cover the pure formatters. These cover the part
//! that has no return value to assert on: the draw path itself. They render
//! into a ratatui [`TestBackend`] and read the resulting cell buffer, the same
//! way `claudemon`'s watch TUI tests do (`services/claudemon/src/tui/view`).
//!
//! They deliberately pin *structure* rather than golden screenfuls: the chrome
//! geometry, which screen the view dispatch chose, and which overlay wins when
//! several are open. Those are the invariants a decomposition of this module
//! can silently break — a golden string would also break on every copy edit,
//! which would train everyone to regenerate it without reading it.

use super::*;
use crate::types::StatusLine;
use ratatui::{backend::TestBackend, Terminal};

const W: u16 = 100;
const H: u16 = 30;

/// Render `app` and return the buffer as one string per row.
fn rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| super::render(f, app)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

fn screen(app: &mut App) -> Vec<String> {
    rows(app, W, H)
}

fn joined(app: &mut App) -> String {
    screen(app).join("\n")
}

/// A default App with no live daemon: the channels are dropped receivers, so
/// anything the render path emits goes nowhere.
fn test_app() -> App {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (ptx, _prx) = tokio::sync::mpsc::unbounded_channel();
    App::new(
        crate::claudemon::Claudemon::new("http://127.0.0.1:59999".into()),
        Vec::new(),
        Vec::new(),
        crate::config::Config::default(),
        tx,
        ptx,
    )
}

fn agent(id: &str, mode: &str) -> Agent {
    serde_json::from_value(serde_json::json!({
        "session_id": id,
        "mode": mode,
        "cwd": format!("/tmp/{id}"),
        "provider": "claude",
    }))
    .expect("agent fixture")
}

/// An app with two agents listed, sitting on the dashboard row.
fn app_with_agents() -> App {
    let mut app = test_app();
    app.all_agents = vec![agent("alpha", "responding"), agent("beta", "input")];
    app
}

// ── chrome geometry ──────────────────────────────────────────────────────────

/// The frame is a 1-row header, a 1-row footer, and everything else in between.
/// `render` slices this with fixed `Length(1)` constraints; if a decomposition
/// re-splits the root the body would start or end on the wrong row.
#[test]
fn the_frame_is_a_one_row_header_and_a_one_row_footer() {
    let mut app = app_with_agents();
    let s = screen(&mut app);
    assert_eq!(s.len(), H as usize);

    // Row 0 is the header and row H-1 the footer: both non-blank, and the
    // sidebar's border must not have reached either of them.
    assert!(!s[0].trim().is_empty(), "header row blank: {:?}", s[0]);
    assert!(
        !s[(H - 1) as usize].trim().is_empty(),
        "footer row blank: {:?}",
        s[(H - 1) as usize]
    );
}

/// The sidebar is a fixed 34 columns and the content column takes the rest.
/// This constant is load-bearing for every `render_*` that receives `content`.
#[test]
fn the_sidebar_is_thirty_four_columns_wide() {
    let mut app = app_with_agents();
    let s = screen(&mut app);

    // The sidebar is a bordered block, so its right edge sits at column 33.
    let body: Vec<&String> = s[1..(H - 1) as usize].iter().collect();
    let border_col = body
        .iter()
        .filter_map(|row| row.chars().position(|c| c == '│'))
        .min()
        .expect("a vertical border somewhere in the body");
    assert_eq!(border_col, 0, "sidebar starts at column 0");

    // Its closing border is the 34th column (index 33).
    let closes_at_33 = body
        .iter()
        .any(|row| row.chars().nth(33).is_some_and(|c| c == '│'));
    assert!(closes_at_33, "sidebar should close at column 33");
}

// ── view dispatch ────────────────────────────────────────────────────────────

/// Row 0 of the sidebar is the dashboard; selecting it renders the dashboard
/// into the content column, not an agent's detail.
#[test]
fn the_list_view_shows_the_dashboard_on_row_zero_and_detail_below_it() {
    let mut app = app_with_agents();
    app.view = View::List;
    app.selected = 0;
    assert!(app.dashboard_selected());
    let dash = joined(&mut app);

    app.selected = 1;
    assert!(!app.dashboard_selected());
    let detail = joined(&mut app);

    assert_ne!(
        dash, detail,
        "dashboard and detail must not render identically"
    );
    assert!(
        detail.contains("details"),
        "the detail pane titles itself: {detail}"
    );
    assert!(
        !dash.contains("details"),
        "the dashboard is not the detail pane"
    );
}

/// The runs overlay owns the whole content column — it replaces the view
/// dispatch rather than drawing beside it.
#[test]
fn the_runs_overlay_replaces_the_view_entirely() {
    let mut app = app_with_agents();
    app.selected = 1;
    let detail = joined(&mut app);
    assert!(detail.contains("details"));

    app.runs_open = Some("alpha".into());
    let runs = joined(&mut app);
    assert!(
        !runs.contains("details"),
        "the detail pane must be gone: {runs}"
    );
}

/// A docked side pane splits the content column 55/45, and the runs overlay
/// suppresses it — `render` checks `runs_open` before it decides to split.
#[test]
fn a_docked_side_pane_splits_the_content_column_and_yields_to_runs() {
    let mut app = app_with_agents();
    app.selected = 1;
    let undocked = joined(&mut app);

    app.side = Some(crate::app::SidePane {
        kind: crate::app::SideKind::Changes,
        session_id: "alpha".into(),
        focused: false,
        scroll: 0,
    });
    let docked = joined(&mut app);
    assert_ne!(undocked, docked, "docking a pane must change the layout");

    // With the runs overlay open the split is skipped entirely.
    app.runs_open = Some("alpha".into());
    let with_runs = joined(&mut app);
    assert_ne!(docked, with_runs);
}

/// The docked changes pane of `alpha`, its chat and the engine's answer as
/// given, `width` columns wide on the inside.
fn changes_pane(chat: Value, answer: Option<Value>, width: u16) -> Vec<String> {
    let mut app = app_with_agents();
    app.seed_fold("alpha", &serde_json::json!({ "items": chat }));
    app.side = Some(crate::app::SidePane {
        kind: crate::app::SideKind::Changes,
        session_id: "alpha".into(),
        focused: true,
        scroll: 0,
    });
    if let Some(answer) = answer {
        app.changed_files.insert(
            "alpha".into(),
            crate::app::FilesAsked::answered(crate::changes::Answer::of(&answer).unwrap()),
        );
    }
    let backend = TestBackend::new(width + 2, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let draw = |f: &mut Frame| super::render_side_pane(f, f.area(), &app);
    terminal.draw(draw).unwrap();
    let buffer = terminal.backend().buffer();
    let row = |y| (1..=width).map(|x| buffer[(x, y)].symbol()).collect();
    let rows = (1..23).map(|y| -> String { row(y) });
    let mut rows: Vec<String> = rows.map(|row| row.trim_end().to_owned()).collect();
    rows.truncate(
        rows.iter()
            .rposition(|row| !row.is_empty())
            .map_or(0, |at| at + 1),
    );
    rows
}

/// A chat with every kind of change in two turns.
fn chat_with_files() -> Value {
    let file = |path: &str, change: &str, more: Value| {
        let mut item = serde_json::json!({
            "kind": "file", "id": path, "path": path, "change": change, "via": "tool",
            "link": { "open": "file", "target": path }, "by": { "who": "agent" },
        });
        let more = more.as_object().unwrap().clone();
        item.as_object_mut().unwrap().extend(more);
        item
    };
    let of_call = |call: &str| serde_json::json!({ "by": { "tool_use_id": call } });
    serde_json::json!([
        { "kind": "user_message", "text": "Go", "timestamp": "2026-01-02T03:00:00Z" },
        { "kind": "tool_use", "id": "t1", "name": "Write",
          "input": { "file_path": "/w/src/new.rs", "content": "a\nb\n" } },
        { "kind": "tool_result", "tool_use_id": "t1", "content": "File created" },
        file("/w/src/new.rs", "added", of_call("t1")),
        { "kind": "user_message", "text": "On", "timestamp": "2026-01-02T03:10:00Z" },
        { "kind": "tool_use", "id": "t2", "name": "Edit",
          "input": { "file_path": "/w/src/a.rs", "old_string": "x", "new_string": "y\nz" } },
        { "kind": "tool_result", "tool_use_id": "t2", "content": "ok" },
        file("/w/src/a.rs", "modified", of_call("t2")),
        file("/w/src/b\u{1b}[31m.rs", "renamed", serde_json::json!({
            "old_path": "/w/lib/before.rs", "by": { "tool_use_id": "t3" } })),
        file("/w/src/odd.rs", "melted", of_call("t4")),
        file("/w/gen/out.json", "deleted", serde_json::json!({
            "via": "folder", "timestamp": "2026-01-02T03:12:00Z" })),
        file("/w/gen/schema.json", "modified", serde_json::json!({
            "via": "folder", "shared": true, "more": 7, "timestamp": "2026-01-02T03:12:00Z" })),
    ])
}

#[test]
fn the_changes_pane_says_how_each_file_changed() {
    let answer = serde_json::json!({
        "files": [], "more": 9,
        "commands": { "checked": false, "reason": "this folder is not\u{1b}[2J in git" },
    });
    assert_eq!(
        changes_pane(chat_with_files(), Some(answer), 52),
        [
            "15 files  this session",
            "commands not checked: this folder is not [2J in git",
            "~ changed during this turn, no tool named it",
            "~* the same, and other agents work in its folder",
            "",
            "latest turn",
            "  M gen/schema.json ~*",
            "  D gen/out.json ~",
            "  · src/odd.rs",
            "  R lib/before.rs → src/b [31m.rs",
            "  M src/a.rs  +2 −1",
            "  … and 7 more",
            "",
            "1 turns back  +2 −0",
            "  A src/new.rs  +2 −0",
            "",
            "  … and 2 more",
        ]
    );
}

#[test]
fn a_narrow_changes_pane_keeps_the_marks_and_the_new_name() {
    let rows = changes_pane(chat_with_files(), None, 24);
    let has = |row: &str| assert!(rows.iter().any(|at| at == row), "{row}: {rows:#?}");
    has("  M gen/schema.json ~*");
    has("  R lib… → src/b [31m.rs");
    has("  M src/a.rs  +2 −1");
    let rows = changes_pane(chat_with_files(), None, 18);
    let has = |row: &str| assert!(rows.iter().any(|at| at == row), "{row}: {rows:#?}");
    has("  M gen/schema… ~*");
    has("  R src/b [31m.rs");
    has("  D gen/out.json ~");
    has("  M src/a.rs");
    has("~ during this turn");
    has("~* folder shared");
    let rows = changes_pane(chat_with_files(), None, 15);
    assert!(!rows.iter().any(|row| row.starts_with('~')), "{rows:#?}");
    for width in 15..60 {
        let rows = changes_pane(chat_with_files(), None, width);
        let of_words = rows.iter().position(|row| row == "latest turn").unwrap();
        assert!(of_words <= 5, "{width}: {rows:#?}");
    }
}

/// Once the engine has answered each file is there with its last change only:
/// the number for the whole chat would be too small.
#[test]
fn the_session_has_no_line_total() {
    let chat = serde_json::json!([
        { "kind": "user_message", "text": "Go" },
        { "kind": "tool_use", "id": "t1", "name": "Edit",
          "input": { "file_path": "/w/a.rs", "old_string": "x", "new_string": "y" } },
    ]);
    assert_eq!(
        changes_pane(chat, None, 40),
        [
            "1 file  this session",
            "",
            "latest turn  +1 −1",
            "  M w/a.rs  +1 −1"
        ]
    );
}

/// An agent that changed nothing and one whose commands nobody looked at are
/// not the same.
#[test]
fn an_empty_changes_pane_says_what_was_not_checked() {
    let reason = "the folder is not in a git repository, or git is not installed";
    let answer = |checked: Value| {
        serde_json::json!({
            "files": [], "more": 0, "commands": { "checked": checked, "reason": reason },
        })
    };
    let none = "this agent hasn't changed any files yet";
    let chat = || serde_json::json!([{ "kind": "user_message", "text": "Go" }]);
    assert_eq!(
        changes_pane(chat(), Some(answer(false.into())), 40),
        [none, "commands not checked: the folder is not…"]
    );
    assert_eq!(changes_pane(chat(), Some(answer(Value::Null)), 40), [none]);
}

// ── overlay precedence ───────────────────────────────────────────────────────

/// Help draws last, so it floats above every other overlay. This ordering is
/// the single most breakable thing in `render`: the modal block is a flat run
/// of `if`s whose *sequence* is the z-order.
#[test]
fn help_floats_above_the_other_overlays() {
    let mut app = app_with_agents();
    app.notes_view = Some(crate::app::NotesState {
        cwd: "/tmp/alpha".into(),
        text: "a note".into(),
        editing: false,
        scroll: 0,
    });
    let notes_only = joined(&mut app);
    assert!(notes_only.contains("a note"), "notes render: {notes_only}");

    app.help = true;
    let with_help = joined(&mut app);
    assert_ne!(notes_only, with_help, "help must paint over the notes");
}

/// Each overlay actually reaches the screen on its own. A decomposition that
/// drops one of these `if` arms would otherwise be invisible until someone
/// pressed the key.
#[test]
fn every_overlay_changes_what_is_drawn() {
    let base = joined(&mut app_with_agents());

    let mut spawn = app_with_agents();
    spawn.spawn_form = Some(crate::app::SpawnForm {
        cwd: "/tmp/alpha".into(),
        profile_idx: 0,
        provider_idx: 0,
        worktree: false,
        completions: Vec::new(),
        initial_prompt: None,
        relaunch_of: None,
        warning: None,
    });
    assert_ne!(base, joined(&mut spawn), "spawn modal did not render");

    let mut rename = app_with_agents();
    rename.rename = Some(crate::app::RenameForm {
        session: None,
        cwd: "/tmp/alpha".into(),
        input: "renamed".into(),
    });
    let out = joined(&mut rename);
    assert_ne!(base, out, "rename modal did not render");
    assert!(out.contains("renamed"), "rename shows its buffer: {out}");

    let mut help = app_with_agents();
    help.help = true;
    assert_ne!(base, joined(&mut help), "help did not render");

    let mut notes = app_with_agents();
    notes.notes_view = Some(crate::app::NotesState {
        cwd: "/tmp/alpha".into(),
        text: "scratch".into(),
        editing: true,
        scroll: 0,
    });
    assert_ne!(base, joined(&mut notes), "notes did not render");
}

// ── remote nodes ─────────────────────────────────────────────────────────────

/// One node of every state, plus the two notices that only ever show up on a
/// row (a crash record, and failed wakes that left money burning).
fn node_rows() -> Vec<crate::nodes::NodeView> {
    crate::nodes::nodes_from_rows(&serde_json::json!([
        { "id": "den", "label": "Fly node (den)", "state": "stopped", "wakeable": true },
        { "id": "waker", "label": "waker", "state": "waking", "wakeable": true },
        { "id": "draining", "label": "draining", "state": "stopping", "wakeable": true },
        { "id": "broken", "label": "broken", "state": "unreachable", "wakeable": true,
          "wakeFailures": 2 },
        { "id": "fine", "label": "fine", "state": "available", "wakeable": true,
          "lastExit": { "reason": "claudemon-died", "exitCode": 1 } },
    ]))
}

/// The overlay, optionally with a wake armed for `confirm`.
fn nodes_state(confirm: Option<&str>) -> crate::app::NodesState {
    crate::app::NodesState {
        selected: 0,
        confirm: confirm.map(crate::types::HostName::from),
        pending: std::collections::HashSet::new(),
        errors: std::collections::HashMap::new(),
    }
}

/// An app holding the registry above, as an operator (so the wake is on offer).
fn app_with_nodes() -> App {
    let mut app = app_with_agents();
    app.nodes = Some(crate::nodes::NodeRegistry::new(node_rows()));
    app.bus_scope = Some("operator".into());
    app
}

/// The overlay reaches the screen and names every machine — including the
/// healthy one, which the dashboard line deliberately stays quiet about. An
/// explicitly opened surface answers in full.
#[test]
fn the_nodes_overlay_lists_every_machine_the_hub_knows_about() {
    let base = joined(&mut app_with_nodes());
    let mut app = app_with_nodes();
    app.nodes_view = Some(nodes_state(None));
    let out = joined(&mut app);
    assert_ne!(base, out, "nodes overlay did not render");
    assert!(out.contains("remote nodes"), "titled: {out}");
    for id in ["Fly node (den)", "waker", "draining", "broken", "fine"] {
        assert!(out.contains(id), "{id} missing from: {out}");
    }
}

/// The whole point of the five-state model: a booting machine and a broken one
/// must not read the same. Pinned on the rendered text, not just the helpers.
#[test]
fn the_overlay_draws_waking_and_unreachable_as_different_things() {
    let mut app = app_with_nodes();
    app.nodes_view = Some(nodes_state(None));
    let out = joined(&mut app);
    assert!(
        out.contains("starting"),
        "a booting machine reads as progress: {out}"
    );
    assert!(
        out.contains("can't reach"),
        "a broken one reads as a warning: {out}"
    );
    assert!(
        out.contains("asleep"),
        "and a sleeping one as neither: {out}"
    );
}

/// The state this client learned late. A machine draining on purpose used to
/// coerce to `unreachable` here — so the row said "can't reach" and wore the
/// warning mark for a shutdown the person had just asked for.
#[test]
fn the_overlay_draws_a_machine_shutting_down_as_work_in_progress() {
    let mut app = app_with_nodes();
    app.nodes_view = Some(nodes_state(None));
    let out = joined(&mut app);
    assert!(out.contains("shutting down"), "it says so: {out}");
    assert!(
        out.contains("stops billing once it is off"),
        "and says what that means for the meter: {out}"
    );
    // It carries the progress mark `waking` wears, not the warning triangle.
    assert!(out.contains("◑ draining"), "a progress mark: {out}");
    assert!(!out.contains("▲ draining"), "not a warning one: {out}");
    // And it is counted in the title's collapsed reading rather than dropped.
    assert!(out.contains("1 shutting down"), "counted: {out}");
}

/// The bug in full, on the screen. The hub ACCEPTS a wake on a `stopping` node
/// and cancels the stop, so offering one here would let a person undo their own
/// shutdown with a single key — and be billed for it.
#[test]
fn no_wake_is_offered_on_a_machine_that_is_already_shutting_down() {
    let mut app = app_with_nodes();
    app.nodes_view = Some(nodes_state(None));
    let out = joined(&mut app);
    assert!(
        out.contains("already shutting down"),
        "the row explains itself: {out}"
    );
    // The wake IS on offer elsewhere on this screen (den is asleep), so the
    // absence has to be read per row rather than off the whole frame.
    let draining = out
        .lines()
        .skip_while(|l| !l.contains("draining"))
        .take_while(|l| !l.contains("broken"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !draining.contains("w  wake"),
        "and offers no wake: {draining}"
    );
}

/// A wake spends real money and this client cannot spend it back, so the price
/// is on the screen — a terminal has no hover to hide it behind.
#[test]
fn the_overlay_prints_what_a_wake_costs_beside_the_action() {
    let mut app = app_with_nodes();
    app.nodes_view = Some(nodes_state(None));
    let out = joined(&mut app);
    assert!(out.contains("w  wake"), "the action is offered: {out}");
    assert!(
        out.contains("bills from boot"),
        "the cost is printed: {out}"
    );
    // `nodes.sleep` exists now, so the note names who can stop the machine
    // rather than claiming — as it used to — that nobody can.
    assert!(
        out.contains("not this one"),
        "and says who can stop it: {out}"
    );
}

/// Never render a control that will be refused: a view/triage token gets the
/// STATE and the reason, never a verb that dies on press.
#[test]
fn a_scoped_token_sees_the_state_and_is_told_why_it_gets_no_wake() {
    let mut app = app_with_nodes();
    app.bus_scope = Some("triage".into());
    app.nodes_view = Some(nodes_state(None));
    let out = joined(&mut app);
    assert!(out.contains("asleep"), "the state is still shown: {out}");
    assert!(out.contains("operator token"), "with the reason: {out}");
    assert!(!out.contains("w  wake"), "and no live action: {out}");
}

/// The confirmation step names the CONSEQUENCE, and says which single key
/// commits. Nothing else on this screen leads to a bus call.
#[test]
fn the_confirmation_step_names_the_consequence_and_the_one_key_that_commits() {
    let mut app = app_with_nodes();
    app.nodes_view = Some(nodes_state(Some("den")));
    let out = joined(&mut app);
    assert!(out.contains("wake Fly node (den)?"), "it asks: {out}");
    assert!(out.contains("bills from boot"), "and prices it: {out}");
    assert!(out.contains("confirm"), "and names the confirm key: {out}");
}

/// The two notices a person only ever gets here: the node's own crash record
/// (which arrives one wake late by construction) and failed wakes, each of
/// which left a machine that started and never became usable.
#[test]
fn the_overlay_surfaces_a_crash_record_and_failed_wakes() {
    let mut app = app_with_nodes();
    app.nodes_view = Some(nodes_state(None));
    let out = joined(&mut app);
    assert!(out.contains("did not end cleanly"), "crash notice: {out}");
    assert!(out.contains("2 wakes failed"), "failed wakes: {out}");
    assert!(
        out.contains("never became usable"),
        "described honestly — the hub stopped it again: {out}"
    );
}

/// An explicitly requested overlay always answers — including with the answer
/// that is true for almost every install.
#[test]
fn the_overlay_says_so_when_this_hub_has_no_remote_nodes() {
    let mut app = app_with_agents();
    app.nodes_view = Some(nodes_state(None));
    let out = joined(&mut app);
    assert!(out.contains("no remote nodes"), "it answers: {out}");
}

/// The dashboard, by contrast, stays SILENT about a fleet that is quietly fine
/// — a permanent "all good" row is chrome nobody asked for — and speaks the
/// moment one machine is asleep, unreachable, or back from a crash.
#[test]
fn the_dashboard_line_is_silent_until_a_node_is_not_quietly_fine() {
    let healthy = crate::nodes::nodes_from_rows(&serde_json::json!([
        { "id": "fine", "label": "fine", "state": "available", "wakeable": true }
    ]));
    let mut quiet = app_with_agents();
    quiet.selected = 0;
    quiet.nodes = Some(crate::nodes::NodeRegistry::new(healthy));
    let out = joined(&mut quiet);
    assert!(
        !out.contains("nodes "),
        "nothing to report renders nothing: {out}"
    );

    let mut loud = app_with_nodes();
    loud.selected = 0;
    let out = joined(&mut loud);
    assert!(
        out.contains("asleep"),
        "a sleeping machine is on the overview: {out}"
    );
    assert!(
        out.contains("can't reach"),
        "so is an unreachable one: {out}"
    );
}

// ── resilience ───────────────────────────────────────────────────────────────

// ── small terminals ──────────────────────────────────────────────────────────

/// A named way of opening one overlay on a fresh app.
type Overlay = (&'static str, fn(&mut App));

/// Every way an overlay can be open, so the size sweep below can try each one
/// on its own rather than only in combination — a panic in one overlay would
/// otherwise be masked by whichever one drew first.
fn overlays() -> Vec<Overlay> {
    vec![
        ("none", |_a: &mut App| {}),
        ("help", |a: &mut App| a.help = true),
        ("runs", |a: &mut App| a.runs_open = Some("alpha".into())),
        ("spawn", |a: &mut App| {
            a.spawn_form = Some(crate::app::SpawnForm {
                cwd: "/tmp/alpha".into(),
                profile_idx: 0,
                provider_idx: 0,
                worktree: false,
                completions: Vec::new(),
                initial_prompt: None,
                relaunch_of: None,
                warning: None,
            })
        }),
        ("deny_note", |a: &mut App| {
            a.deny_note = Some(crate::app::DenyForm {
                session_id: "alpha".into(),
                request: serde_json::Value::Null,
                plan: true,
                input: "a longer note than the box is wide, ".repeat(9),
            })
        }),
        ("rename", |a: &mut App| {
            a.rename = Some(crate::app::RenameForm {
                session: None,
                cwd: "/tmp/alpha".into(),
                input: "x".into(),
            })
        }),
        ("notes", |a: &mut App| {
            a.notes_view = Some(crate::app::NotesState {
                cwd: "/tmp/alpha".into(),
                text: "n".into(),
                editing: false,
                scroll: 0,
            })
        }),
        ("side", |a: &mut App| {
            a.side = Some(crate::app::SidePane {
                kind: crate::app::SideKind::Changes,
                session_id: "alpha".into(),
                focused: false,
                scroll: 0,
            })
        }),
        ("whichkey", |a: &mut App| {
            a.pending_keys = vec![a.keymap.leader()]
        }),
        ("nodes", |a: &mut App| {
            a.nodes = Some(crate::nodes::NodeRegistry::new(node_rows()));
            a.bus_scope = Some("operator".into());
            a.nodes_view = Some(nodes_state(Some("den")));
        }),
    ]
}

/// The draw path must not panic on a terminal too small to hold its own
/// chrome — you get one by dragging a window shorter or splitting a tmux pane,
/// and ratatui panics on any widget whose rect leaves the buffer.
///
/// This is a regression test with history: before [`super::modal_rect`] each
/// overlay centred itself by hand, and the preferred size was clamped to the
/// frame at only some of those sites. `notes` crashed at 80×3, `spawn` and
/// `rename` at 10×4, and `whichkey` panicked inside `clamp` itself on anything
/// under 18 columns wide.
#[test]
fn no_overlay_panics_on_a_terminal_too_small_for_it() {
    let sizes = [
        (1, 1),
        (2, 3),
        (4, 2),
        (10, 4),
        (17, 5),
        (18, 6),
        (20, 5),
        (34, 2),
        (35, 3),
        (40, 6),
        (80, 1),
        (80, 3),
        (100, 2),
    ];
    for (name, open) in overlays() {
        for (w, h) in sizes {
            let mut app = app_with_agents();
            open(&mut app);
            let drawn = rows(&mut app, w, h);
            assert_eq!(drawn.len(), h as usize, "{name} at {w}x{h}");
        }
    }
}

/// All of them open at once, which is not reachable by keyboard but is the
/// cheapest way to prove the overlays don't corrupt each other's geometry.
#[test]
fn every_overlay_at_once_survives_any_size() {
    for (w, h) in [(1, 1), (10, 4), (35, 3), (80, 24), (200, 60)] {
        let mut app = app_with_agents();
        for (_, open) in overlays() {
            open(&mut app);
        }
        let drawn = rows(&mut app, w, h);
        assert_eq!(drawn.len(), h as usize, "{w}x{h}");
    }
}

// ── modal_rect ───────────────────────────────────────────────────────────────

/// The containment guarantee the overlays now depend on, asserted directly:
/// whatever it is asked for, the result never leaves `area`.
#[test]
fn modal_rect_never_escapes_its_area() {
    for aw in [0u16, 1, 5, 20, 80] {
        for ah in [0u16, 1, 3, 10, 40] {
            let area = Rect {
                x: 3,
                y: 7,
                width: aw,
                height: ah,
            };
            for want in [(0, 0), (1, 1), (24, 6), (76, 24), (500, 500)] {
                for y in [ModalY::Centered, ModalY::Top(2), ModalY::Bottom] {
                    let r = modal_rect(area, want.0, want.1, y);
                    assert!(r.width <= area.width, "{r:?} wider than {area:?}");
                    assert!(r.height <= area.height, "{r:?} taller than {area:?}");
                    assert!(r.x >= area.x && r.y >= area.y, "{r:?} before {area:?}");
                    assert!(
                        r.x + r.width <= area.x + area.width,
                        "{r:?} spills right of {area:?}"
                    );
                    assert!(
                        r.y + r.height <= area.y + area.height,
                        "{r:?} spills below {area:?}"
                    );
                }
            }
        }
    }
}

/// Placement is honoured whenever there is room for it — the clamp is a
/// backstop, not the normal path.
#[test]
fn modal_rect_places_the_box_where_it_was_asked_to() {
    let area = Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 30,
    };
    let centered = modal_rect(area, 40, 10, ModalY::Centered);
    assert_eq!((centered.x, centered.y), (30, 10), "centred both ways");
    assert_eq!((centered.width, centered.height), (40, 10));

    let top = modal_rect(area, 40, 10, ModalY::Top(2));
    assert_eq!(top.y, 2, "inset from the top");

    let bottom = modal_rect(area, 40, 10, ModalY::Bottom);
    assert_eq!(bottom.y, 20, "flush to the bottom edge");

    // Offsets respect the origin rather than assuming (0, 0).
    let offset = Rect {
        x: 10,
        y: 5,
        width: 100,
        height: 30,
    };
    assert_eq!(modal_rect(offset, 40, 10, ModalY::Top(2)).y, 7);
    assert_eq!(modal_rect(offset, 40, 10, ModalY::Centered).x, 40);
}

/// A box that cannot fit degrades to the area rather than being pushed off it:
/// the top inset collapses before the height does.
#[test]
fn modal_rect_gives_up_its_inset_before_its_size() {
    let short = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 4,
    };
    let r = modal_rect(short, 40, 4, ModalY::Top(2));
    assert_eq!(
        (r.y, r.height),
        (0, 4),
        "kept full height, dropped the inset"
    );

    let squeezed = modal_rect(short, 40, 10, ModalY::Top(2));
    assert_eq!((r.y, squeezed.height), (0, 4), "height capped to the area");
}

/// The project mark, end to end through the real draw path.
///
/// The unit tests in `projects.rs` pin the resolver against its desktop twin;
/// this pins that the sidebar actually *reaches* it — a mark that resolves
/// correctly and never gets drawn (or gets drawn uncoloured) is the failure this
/// feature exists to prevent. Two sibling repos sharing a prefix are the case
/// that matters: they must differ in both channels, glyph and colour.
#[test]
fn the_sidebar_draws_each_agent_a_coloured_project_mark() {
    let mut app = test_app();
    let listed = |cwd: &str, id: &str| -> Agent {
        serde_json::from_value(serde_json::json!({
            "session_id": id, "mode": "input", "cwd": cwd, "provider": "claude",
        }))
        .expect("agent fixture")
    };
    app.agents = vec![listed("/w/api-gateway", "a"), listed("/w/api-worker", "b")];
    app.all_agents = app.agents.clone();

    let backend = TestBackend::new(W, H);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| super::render(f, &mut app)).unwrap();
    let buffer = terminal.backend().buffer();

    // Sidebar row 0 is the Dashboard (two lines), so the agents' name lines are
    // the next two odd rows inside the border.
    let mark_at = |y: u16| -> (String, ratatui::style::Color) {
        let cells: Vec<_> = (3..5).map(|x| &buffer[(x, y)]).collect();
        (
            cells.iter().map(|c| c.symbol()).collect::<String>(),
            cells[0].style().fg.expect("the mark is coloured"),
        )
    };
    let (gateway, gateway_fg) = mark_at(4);
    let (worker, worker_fg) = mark_at(6);

    assert_eq!(gateway, "AG", "row 1 is api-gateway: {gateway:?}");
    assert_eq!(worker, "AW", "row 2 is api-worker: {worker:?}");
    assert_eq!(gateway_fg, ratatui::style::Color::Rgb(0xfb, 0x92, 0x3c));
    assert_eq!(worker_fg, ratatui::style::Color::Rgb(0xc0, 0x84, 0xfc));
    assert_ne!(
        gateway_fg, worker_fg,
        "sibling repos must differ in colour as well as in initials"
    );

    // A configured label renames the mark without recolouring it — the wiring
    // reads `config.projects`, not just the path.
    app.projects.insert(
        "/w/api-gateway".to_string(),
        crate::projects::ProjectIdentity {
            label: Some("Public Edge".into()),
            color: None,
        },
    );
    let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
    terminal.draw(|f| super::render(f, &mut app)).unwrap();
    let buffer = terminal.backend().buffer();
    let renamed: String = (3..5).map(|x| buffer[(x, 4)].symbol()).collect();
    assert_eq!(renamed, "PE", "the configured label drives the initials");
    assert_eq!(
        buffer[(3, 4)].style().fg,
        Some(gateway_fg),
        "renaming a project must not recolour it"
    );
}

/// The pure resolver test in `types.rs` is necessary but not sufficient: the
/// value must survive App state and reach the actual ratatui draw path. This is
/// the TUI half of the live 356,380-token Phase-2 specimen.
#[test]
fn context_render_rejects_disproved_200k_and_preserves_truthful_200k() {
    let mut app = test_app();
    let worker: Agent = serde_json::from_value(serde_json::json!({
        "session_id": "context-worker",
        "mode": "responding",
        "cwd": "/tmp/context-worker",
        "provider": "claude",
        "usage": { "model": "claude-opus-5", "context_tokens": 356_380,
                   "context_limit": 1_000_000, "cost_usd": 1.0 }
    }))
    .expect("agent fixture");
    app.agents = vec![worker.clone()];
    app.all_agents = vec![worker];
    app.status_lines.insert(
        "context-worker".into(),
        StatusLine {
            context_used_pct: Some(100.0),
            context_window_size: Some(200_000),
            ..Default::default()
        },
    );
    app.view = View::List;
    app.selected = 1;

    let disproved = joined(&mut app);
    assert!(
        disproved.contains("36%"),
        "resolved context is rendered: {disproved}"
    );
    assert!(
        !disproved.contains("100%"),
        "raw disproved percent is absent: {disproved}"
    );

    app.agents[0].usage.as_mut().unwrap().context_tokens = 90_000;
    app.agents[0].usage.as_mut().unwrap().context_limit = Some(200_000);
    app.all_agents = app.agents.clone();
    app.status_lines.insert(
        "context-worker".into(),
        StatusLine {
            context_used_pct: Some(45.0),
            context_window_size: Some(200_000),
            ..Default::default()
        },
    );

    let truthful = joined(&mut app);
    assert!(
        truthful.contains("45%"),
        "truthful 200K percent is rendered: {truthful}"
    );
}

/// An empty fleet still draws its chrome — the first-run screen is a real
/// state, not an error path.
#[test]
fn rendering_survives_an_empty_fleet() {
    let mut app = test_app();
    let s = screen(&mut app);
    assert!(!s[0].trim().is_empty(), "header still draws with no agents");
    assert!(!s[(H - 1) as usize].trim().is_empty(), "footer still draws");
}

/// Older history arriving above the view must not move what the user is
/// reading: the renderer keeps the distance from the bottom.
#[test]
fn older_history_arriving_keeps_the_view_on_the_same_lines() {
    let page = |from: usize, to: usize, window_first: u64| {
        let items: Vec<serde_json::Value> = (from..to)
            .map(|i| serde_json::json!({ "kind": "user_message", "text": format!("line {i}") }))
            .collect();
        serde_json::json!({
            "items": items, "seq": to as u64, "first_seq": 1,
            "window_first_seq": window_first,
        })
    };
    let mut app = test_app();
    app.all_agents = vec![serde_json::from_value(serde_json::json!({
        "session_id": "s1", "mode": "input", "transport": "stream",
    }))
    .unwrap()];
    app.agents = app.all_agents.clone();
    app.view = crate::app::View::Agent { id: "s1".into() };
    app.workspaces.insert(
        "s1".into(),
        crate::app::Workspace {
            tabs: vec![crate::app::Tab {
                title: "claude".into(),
                session_id: "s1".into(),
                kind: crate::app::TabKind::Claude,
            }],
            active: 0,
        },
    );
    app.chat_mode = crate::app::ChatMode::Transcript;
    app.seed_fold("s1", &page(60, 100, 60));
    app.chat_follow = false;
    app.chat_scroll = 0;
    let before = screen(&mut app);
    assert!(
        before.iter().any(|row| row.contains("earlier messages")),
        "a windowed transcript says there is more above: {before:#?}"
    );
    let shown = |rows: &[String]| -> Vec<String> {
        rows.iter()
            .filter(|row| row.contains("line "))
            .map(|row| row.trim().trim_matches('│').trim().to_string())
            .collect()
    };
    let first_before = shown(&before).first().cloned().expect("a line is shown");

    // What `AppMsg::Transcript` does for a scroll-up read, then the draw.
    app.chat_restore = Some(app.chat_total - app.chat_scroll);
    app.seed_fold("s1", &page(1, 100, 1));
    app.transcript_cache = None;
    let after = screen(&mut app);
    assert!(
        shown(&after).contains(&first_before),
        "the line at the top of the view is still on screen: {after:#?}"
    );
    assert!(app.chat_scroll > 0, "the view sits below the new history");
    assert!(!after.iter().any(|row| row.contains("earlier messages")));
}

/// What an agent makes has a line behind what it was saying, while it is
/// saying it, at the end of the chat, and between its tool calls.
#[test]
fn an_item_has_a_line_in_the_chat() {
    let cases = include_str!("../../../contracts/schemas/chat-item-cases.json");
    let cases: serde_json::Value = serde_json::from_str(cases).unwrap();
    let case = |name: &str| {
        let mut all = cases["cases"].as_array().unwrap().iter();
        all.find(|case| case["name"] == name).unwrap()["item"].clone()
    };
    let said = |text: &str| serde_json::json!({ "kind": "assistant_text", "text": text, "message_id": "m1" });
    let call = |id: &str| serde_json::json!({ "kind": "tool_use", "id": id, "name": "Read" });
    let go = serde_json::json!({ "kind": "user_message", "text": "Go" });
    let mut app = test_app();
    app.all_agents = vec![serde_json::from_value(serde_json::json!({
        "session_id": "s1", "mode": "responding", "transport": "stream", "provider": "claude",
    }))
    .unwrap()];
    app.agents = app.all_agents.clone();
    app.view = crate::app::View::Agent { id: "s1".into() };
    app.workspaces.insert(
        "s1".into(),
        crate::app::Workspace {
            tabs: vec![crate::app::Tab {
                title: "claude".into(),
                session_id: "s1".into(),
                kind: crate::app::TabKind::Claude,
            }],
            active: 0,
        },
    );
    app.chat_mode = crate::app::ChatMode::Transcript;
    // The transcript's rows: right of the sidebar, without its border.
    let mut chat = |items: &[serde_json::Value], w: u16| -> Vec<String> {
        app.seed_fold("s1", &serde_json::json!({ "items": items }));
        let inside = rows(&mut app, w, H).into_iter().skip(3);
        let inside = inside.map(|row| row.chars().skip(35).collect::<String>());
        let inside = inside.map(|row| row.trim_end_matches([' ', '│']).to_owned());
        inside.take_while(|row| !row.contains('─')).collect()
    };
    let shown = |rows: Vec<String>| -> Vec<String> {
        rows.into_iter().filter(|row| !row.is_empty()).collect()
    };

    let mut items = vec![go.clone(), said("Hel"), case("board"), said("lo")];
    items.extend(["pull_request", "ticket", "file", "agent"].map(case));
    let live = shown(chat(&items, 140));
    assert_eq!(
        live,
        [
            "▍ you",
            "Go",
            "▍ claude",
            "Hello",
            "◆ board v2 · Load test",
            "◆ pull request created · o/r#12 · Faster start · https://github.com/o/r/pull/12",
            "◆ ticket attached · PROJ-7 · Slow start · https://acme.atlassian.net/browse/PROJ-7",
            "◆ codex agent · Review",
        ]
    );
    // One line each in a narrow pane too.
    let narrow = shown(chat(&items, 80));
    assert_eq!(narrow.len(), live.len(), "{narrow:#?}");
    assert_eq!(narrow[5], "◆ pull request created · o/r#12 · Faster st…");

    // Closed, it looks the same.
    items.push(serde_json::json!({ "kind": "reasoning", "item_id": "r1", "text": "hm" }));
    assert_eq!(shown(chat(&items, 140)), live);

    // Runs of calls stay folded around one.
    let items = [go, call("t1"), call("t2"), case("board"), call("t3")];
    assert_eq!(
        shown(chat(&items, 140)),
        [
            "▍ you",
            "Go",
            "⚙ 2 tool calls · Read ×2",
            "◆ board v2 · Load test",
            "⚙ Read"
        ]
    );
}

/// Coming back to a chat whose fold has not changed reuses the lines wrapped
/// for it the last time it was shown.
#[test]
fn a_chat_shown_again_reuses_its_wrapped_lines() {
    let mut app = test_app();
    let stream = |id: &str| -> Agent {
        serde_json::from_value(serde_json::json!({
            "session_id": id, "mode": "input", "transport": "stream",
        }))
        .unwrap()
    };
    app.all_agents = vec![stream("s1"), stream("s2")];
    app.agents = app.all_agents.clone();
    for id in ["s1", "s2"] {
        app.workspaces.insert(
            id.into(),
            crate::app::Workspace {
                tabs: vec![crate::app::Tab {
                    title: "claude".into(),
                    session_id: id.into(),
                    kind: crate::app::TabKind::Claude,
                }],
                active: 0,
            },
        );
        app.seed_fold(
            id,
            &serde_json::json!({ "items": [{ "kind": "user_message", "text": format!("hello from {id}") }] }),
        );
    }
    app.chat_mode = crate::app::ChatMode::Transcript;
    app.view = crate::app::View::Agent { id: "s1".into() };
    assert!(joined(&mut app).contains("hello from s1"));
    // Mark s1's memo so a rebuild would be visible as the mark going away.
    app.transcript_cache
        .as_mut()
        .unwrap()
        .lines
        .push(ratatui::text::Line::from("kept render"));

    app.view = crate::app::View::Agent { id: "s2".into() };
    let second = joined(&mut app);
    assert!(second.contains("hello from s2") && !second.contains("kept render"));
    assert_eq!(app.transcript_parked.len(), 1, "s1's lines are parked");

    app.view = crate::app::View::Agent { id: "s1".into() };
    assert!(
        joined(&mut app).contains("kept render"),
        "s1 is drawn from the lines kept for it"
    );

    // A fold that changed while parked is wrapped afresh.
    app.view = crate::app::View::Agent { id: "s2".into() };
    joined(&mut app);
    app.seed_fold(
        "s1",
        &serde_json::json!({ "items": [{ "kind": "user_message", "text": "changed" }] }),
    );
    app.view = crate::app::View::Agent { id: "s1".into() };
    let fresh = joined(&mut app);
    assert!(fresh.contains("changed") && !fresh.contains("kept render"));
}

/// The spawn form takes keys ahead of every other overlay, so it must be
/// drawn over them too: the form the user's keys reach is the one they see.
#[test]
fn a_spawn_form_is_drawn_over_every_overlay_that_cannot_take_keys_from_it() {
    for (name, open) in overlays() {
        if matches!(
            name,
            "none" | "help" | "spawn" | "side" | "whichkey" | "runs"
        ) {
            continue;
        }
        let mut app = app_with_agents();
        open(&mut app);
        app.spawn_form = Some(crate::app::SpawnForm {
            cwd: "/tmp/alpha".into(),
            profile_idx: 0,
            provider_idx: 0,
            worktree: false,
            completions: Vec::new(),
            initial_prompt: Some("the prompt".into()),
            relaunch_of: Some("p".into()),
            warning: Some("may start a duplicate".into()),
        });
        let drawn = joined(&mut app);
        assert!(
            drawn.contains("may start a duplicate"),
            "the relaunch form is hidden under {name}:\n{drawn}"
        );
    }
}

#[tokio::test]
async fn the_spawn_form_says_whether_the_agent_gets_a_worktree() {
    let mut app = test_app();
    app.handle_key(crossterm::event::KeyCode::Char('c').into());
    assert!(!joined(&mut app).contains("worktree"), "no hub to make one");
    let (client, _events) = crate::bus::BusClient::connect("ws://127.0.0.1:9/bus".into(), None);
    app.set_bus(Some(client));
    assert!(joined(&mut app).contains("worktree no  ctrl-t · works in the folder itself"));
    app.spawn_form.as_mut().unwrap().worktree = true;
    assert!(joined(&mut app).contains("worktree yes  ctrl-t · a branch and a folder of its own"));
}

/// The status covers the end of the header.
#[test]
fn a_failed_setup_shows_its_reason_at_80_columns() {
    let mut app = test_app();
    app.connected = true;
    let launch = crate::bus::Launched {
        session_id: "s".into(),
        message_error: None,
        worktree: Some(crate::bus::Worktree {
            branch: "wks/fix".into(),
            setup_failed: Some(crate::bus::setup_failure(&serde_json::json!({
                "command": "npm ci --ignore-scripts", "error": "no lockfile", "exitCode": 1
            }))),
        }),
    };
    app.apply_msg(launch.told("Spawned agent".into()));
    let header = rows(&mut app, 80, H).remove(0);
    assert!(
        header.contains("Setup failed: `npm ci --ig…` exit 1: no lockfile"),
        "{header}"
    );
}

/// What is being typed is the end of the path.
#[test]
fn a_long_folder_in_the_spawn_form_shows_its_end() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = test_app();
    app.handle_key(KeyCode::Char('c').into());
    app.spawn_form.as_mut().unwrap().cwd = format!("/start/{}/the-end", "long/".repeat(30));
    let drawn = joined(&mut app);
    assert!(
        drawn.contains("/the-end▏") && drawn.contains("cwd      …"),
        "{drawn}"
    );
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    app.handle_key(KeyCode::Enter.into());
    assert!(app.spawn_form.is_some(), "no folder is not the home folder");
    assert_eq!(app.toast(), Some("working directory required"));
    app.handle_key(KeyCode::Char('~').into());
    assert!(joined(&mut app).contains("cwd      ~▏"));
}

/// A failed launch's chat says what happened to it, in which directory, and
/// (when its first message rode the request) that the message may have been
/// delivered, above the composer that holds the rest.
#[test]
fn a_failed_launchs_chat_says_why_and_where_its_first_message_stands() {
    let mut app = test_app();
    let row: Agent = serde_json::from_value(serde_json::json!({
        "session_id": "p", "cwd": "/w", "mode": "unknown", "transport": "stream", "starting": true,
    }))
    .unwrap();
    app.all_agents = vec![row];
    app.agents = app.all_agents.clone();
    app.workspaces.insert(
        "p".into(),
        crate::app::Workspace {
            tabs: vec![crate::app::Tab {
                title: "claude".into(),
                session_id: "p".into(),
                kind: crate::app::TabKind::Claude,
            }],
            active: 0,
        },
    );
    let form = crate::app::SpawnForm {
        cwd: "/w".into(),
        profile_idx: 0,
        provider_idx: 0,
        worktree: false,
        completions: Vec::new(),
        initial_prompt: None,
        relaunch_of: None,
        warning: None,
    };
    app.launches.insert(
        "p".into(),
        crate::app::Launch {
            form,
            cwd: "/w".into(),
            provider: crate::types::Provider::Codex,
            prompt_rides: true,
            failure: Some(crate::app::LaunchFailure {
                reason: "not answered within 360 s".into(),
                timed_out: true,
                at: std::time::Instant::now(),
                given_up: false,
                prompt_maybe_sent: Some("the first message".into()),
                first_may_have_arrived: true,
            }),
        },
    );
    app.input = "typed for it".into();
    app.composer_for = Some("p".into());
    app.chat_mode = crate::app::ChatMode::Transcript;
    app.view = crate::app::View::Agent { id: "p".into() };
    let drawn = joined(&mut app);
    for want in [
        "Not confirmed: it may still start in /w",
        "not answered within 360 s",
        "may have been delivered",
        "the first message",
        "S relaunches it",
        "p puts it in the composer",
        "typed for it",
    ] {
        assert!(drawn.contains(want), "missing {want:?}:\n{drawn}");
    }
    let failure = app.launches.get_mut("p").unwrap().failure.as_mut().unwrap();
    failure.reason = format!("Preparing\n{}fatal: the cause", "chatter\n".repeat(9));
    let drawn = joined(&mut app);
    assert!(drawn.contains("Preparing") && drawn.contains("…"));
    assert!(drawn.contains("fatal: the cause"), "{drawn}");
}

/// An agent that started after all keeps the first message that may have
/// gone with its launch in sight, under its composer, one key from it.
#[test]
fn an_adopted_chat_shows_the_first_message_that_may_not_have_arrived() {
    let mut app = test_app();
    app.all_agents = vec![agent("p", "input")];
    app.agents = app.all_agents.clone();
    app.workspaces.insert(
        "p".into(),
        crate::app::Workspace {
            tabs: vec![crate::app::Tab {
                title: "claude".into(),
                session_id: "p".into(),
                kind: crate::app::TabKind::Claude,
            }],
            active: 0,
        },
    );
    app.unconfirmed_first
        .insert("p".into(), "the first message\nsecond line".into());
    app.chat_mode = crate::app::ChatMode::Transcript;
    app.view = crate::app::View::Agent { id: "p".into() };
    let drawn = joined(&mut app);
    let want = "first message (may not have arrived), p to use: the first";
    assert!(drawn.contains(want), "missing {want:?}:\n{drawn}");
}

/// A plan to approve reads whole, as Markdown, where its chat scrolls; the
/// list's pane shows its start and says how much is left.
#[tokio::test]
async fn a_waiting_plan_can_be_read_to_its_last_line() {
    let steps: String = (1..60).map(|n| format!("- Step number {n}\n")).collect();
    let plan = format!("# Tidy up\n\n{steps}\nThe **last** line");
    let mut app = test_app();
    app.all_agents = vec![serde_json::from_value(serde_json::json!({
        "session_id": "s1", "mode": "approval", "cwd": "/tmp/s1", "provider": "claude",
        "transport": "stream",
        "pending": {"kind": "approval", "tool": "ExitPlanMode",
                    "raw": {"tool_name": "ExitPlanMode", "tool_input": {"plan": plan}}}
    }))
    .unwrap()];
    app.agents = app.all_agents.clone();
    app.selected = 1;
    let list = joined(&mut app);
    assert!(list.contains("plan ready"), "{list}");
    assert!(list.contains("Step number 1 "), "{list}");
    assert!(list.contains("more lines"), "{list}");
    assert!(list.contains("[y] approve"), "{list}");
    assert!(
        !list.contains("\\n") && !list.contains("\"plan\""),
        "{list}"
    );

    app.workspaces.insert(
        "s1".into(),
        crate::app::Workspace {
            tabs: vec![crate::app::Tab {
                title: "claude".into(),
                session_id: "s1".into(),
                kind: crate::app::TabKind::Claude,
            }],
            active: 0,
        },
    );
    app.chat_mode = crate::app::ChatMode::Transcript;
    app.view = crate::app::View::Agent { id: "s1".into() };
    app.chat_follow = true;
    let end = joined(&mut app);
    assert!(end.contains("The last line"), "{end}");
    assert!(end.contains("keep planning"), "{end}");
    let mut read = String::new();
    for _ in 0..80 {
        read += &joined(&mut app);
        app.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('k'),
        ));
    }
    for n in 1..60 {
        assert!(read.contains(&format!("Step number {n} ")), "step {n}");
    }
    assert!(read.contains("Tidy up"));
}

/// Read and empty, a stopped session of an agent whose chats are only in
/// Workspacer may be from before it saved them.
#[test]
fn an_empty_chat_from_before_chats_were_saved_says_so() {
    let mut app = test_app();
    app.workspaces.insert(
        "p".into(),
        crate::app::Workspace {
            tabs: vec![crate::app::Tab {
                title: "chat".into(),
                session_id: "p".into(),
                kind: crate::app::TabKind::Claude,
            }],
            active: 0,
        },
    );
    app.chat_mode = crate::app::ChatMode::Transcript;
    app.view = crate::app::View::Agent { id: "p".into() };
    let shows = |app: &mut App, mode: &str, provider: &str| {
        let mut row = agent("p", mode);
        row.provider = provider.into();
        app.all_agents = vec![row.clone()];
        app.agents = vec![row];
        let drawn = joined(app);
        (
            drawn.contains("or from before Workspacer saved chats"),
            drawn.contains("no messages yet"),
        )
    };
    assert_eq!(shows(&mut app, "stopped", "copilot"), (false, true));
    app.apply_msg(crate::app::AppMsg::Transcript {
        session_id: "p".into(),
        snapshot: Box::new(serde_json::json!({"items": [], "seq": 0, "first_seq": 0})),
        limit: 400,
    });
    assert_eq!(shows(&mut app, "stopped", "copilot"), (true, false));
    assert_eq!(shows(&mut app, "input", "copilot"), (false, true));
    assert_eq!(shows(&mut app, "stopped", "claude"), (false, true));
}

/// The box grows with the message up to a third of the pane, wraps it, shows
/// where the cursor is, and says how much is out of sight.
#[test]
fn the_composer_shows_a_message_of_many_lines_and_its_cursor() {
    let mut app = test_app();
    app.all_agents = vec![agent("p", "input")];
    app.agents = app.all_agents.clone();
    app.workspaces.insert(
        "p".into(),
        crate::app::Workspace {
            tabs: vec![crate::app::Tab {
                title: "claude".into(),
                session_id: "p".into(),
                kind: crate::app::TabKind::Claude,
            }],
            active: 0,
        },
    );
    app.chat_mode = crate::app::ChatMode::Transcript;
    app.view = crate::app::View::Agent { id: "p".into() };
    app.insert_mode = true;
    app.input = format!("first\n{} last", "wide ".repeat(20)).into();
    let drawn = joined(&mut app);
    for want in ["│first ", "│wide wide", " last "] {
        assert!(drawn.contains(want), "missing {want:?}:\n{drawn}");
    }

    let numbered: Vec<String> = (1..=30).map(|n| format!("line{n}")).collect();
    app.input = numbered.join("\n").into();
    let drawn = joined(&mut app);
    assert!(drawn.contains("line30") && !drawn.contains("line2 "));
    assert!(drawn.contains(" ↑2"), "{drawn}");
    assert!(drawn.contains("no messages yet"), "{drawn}");

    app.input = "ab".into();
    app.handle_key(crossterm::event::KeyEvent::from(
        crossterm::event::KeyCode::Left,
    ));
    let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
    terminal.draw(|f| super::render(f, &mut app)).unwrap();
    let under: Vec<&str> = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
        .map(|cell| cell.symbol())
        .collect();
    assert_eq!(under, ["b"]);

    // Too small a window for it still draws.
    for (w, h) in [(1, 1), (36, 6), (40, 8)] {
        rows(&mut app, w, h);
    }
}

// ── search in chats ──────────────────────────────────────────────────────────

/// A match in a stopped session of a linked machine, which no list has.
#[tokio::test]
async fn a_match_opens_its_chat_at_the_message() {
    use crate::app::AppMsg;
    use crossterm::event::KeyCode;
    let mut app = app_with_agents();
    app.search = Some(Default::default());
    for c in "zebra cafe".chars() {
        app.handle_key(KeyCode::Char(c).into());
    }
    let hit = serde_json::json!({
        "session_id": "past", "hub": "studio", "title": "Animals", "cwd": "/w", "seq": 40,
        "snippet": "… and then the **zebra** went into the Café to wait",
    });
    app.apply_msg(AppMsg::Searched {
        query: "zebra cafe".into(),
        reply: Box::new(Ok(serde_json::json!({ "results": [hit] }))),
        last: true,
    });
    let shown = joined(&mut app);
    assert!(shown.contains("studio: Animals"), "{shown}");
    app.handle_key(KeyCode::Enter.into());
    assert_eq!(app.chat_session_id().as_deref(), Some("past"));
    assert!(app.is_remote_session("past"), "read from its own machine");

    let page = |from: u64, limit| {
        let text = |seq: u64| match seq {
            40 => format!(
                "{} and then the **zebra** went into the Café to wait",
                "word ".repeat(60)
            ),
            _ => format!("message {seq} of a zebra"),
        };
        let items = (from..=900).map(|seq| {
            serde_json::json!({"kind": "assistant_text", "message_id": seq.to_string(), "text": text(seq)})
        });
        AppMsg::Transcript {
            session_id: "past".into(),
            snapshot: Box::new(serde_json::json!({
                "items": items.collect::<Vec<_>>(), "seq": 900, "epoch": 1, "first_seq": 1, "window_first_seq": from,
            })),
            limit,
        }
    };
    // The newest page does not reach it: as many as do are read, and a page more
    // for what is said meanwhile.
    app.apply_msg(page(501, 400));
    assert!(!joined(&mut app).contains("into the Café to wait"));
    assert_eq!(app.older_loading, Some(("past".to_string(), 1260)));
    app.apply_msg(page(1, 1260));
    let shown = joined(&mut app);
    assert!(shown.contains("into the Café to wait"), "{shown}");
    assert!(shown.contains("stopped"), "{shown}");
    assert!(!app.chat_follow);
    // Only once: the reader goes on from there.
    app.chat_follow = true;
    assert!(!joined(&mut app).contains("into the Café to wait"));
}

/// The same words are said again and again: a match is the one that was chosen,
/// also among texts that follow each other, and after the chat was left.
#[tokio::test]
async fn a_match_in_a_chat_deleted_since_says_so_and_leaves_no_chat_to_resume() {
    use crate::app::AppMsg;
    use crossterm::event::KeyCode;
    let mut app = app_with_agents();
    app.search = Some(Default::default());
    for c in "go on".chars() {
        app.handle_key(KeyCode::Char(c).into());
    }
    let hit = serde_json::json!({
        "session_id": "past", "title": "Animals", "cwd": "/w", "seq": 5, "item": 5,
        "snippet": "go on",
    });
    app.apply_msg(AppMsg::Searched {
        query: "go on".into(),
        reply: Box::new(Ok(serde_json::json!({ "results": [hit] }))),
        last: true,
    });
    app.handle_key(KeyCode::Enter.into());
    assert_eq!(app.chat_session_id().as_deref(), Some("past"));
    app.apply_msg(AppMsg::Transcript {
        session_id: "past".into(),
        snapshot: Box::new(serde_json::json!({
            "items": [], "item_ids": [], "seq": 0, "first_seq": 0, "deleted": true,
        })),
        limit: 400,
    });
    assert!(app.chat_session_id().is_none());
    assert_eq!(app.toast(), Some("This session was deleted from History"));
    assert!(!joined(&mut app).contains("Animals"));
}

#[tokio::test]
async fn a_match_opens_at_its_own_message_and_not_at_another_with_the_same_words() {
    use crate::app::AppMsg;
    use crossterm::event::KeyCode;
    let mut app = app_with_agents();
    let item = |seq: u64| {
        let said = |text: String| match seq % 4 {
            1 => serde_json::json!({"kind": "user_message", "text": text}),
            _ => {
                serde_json::json!({"kind": "assistant_text", "message_id": seq.to_string(), "text": text})
            }
        };
        match seq {
            _ if seq.is_multiple_of(10) => said(format!("yes **go on** {seq}x")),
            _ => said(format!("between {seq}x\n\n")),
        }
    };
    let page = |to: u64, from: u64, limit| AppMsg::Transcript {
        session_id: "past".into(),
        snapshot: Box::new(serde_json::json!({
            "items": (from..=to).map(item).collect::<Vec<_>>(),
            "item_ids": (from..=to).collect::<Vec<_>>(),
            "seq": to, "epoch": 1, "first_seq": 1, "window_first_seq": from,
        })),
        limit,
    };
    for seq in [60u64, 300, 70, 890, 900, 80] {
        app.search = Some(Default::default());
        for c in "go on".chars() {
            app.handle_key(KeyCode::Char(c).into());
        }
        let hit = serde_json::json!({
            "session_id": "past", "title": "Animals", "cwd": "/w", "seq": seq, "item": seq,
            "snippet": "yes **go on**",
        });
        app.apply_msg(AppMsg::Searched {
            query: "go on".into(),
            reply: Box::new(Ok(serde_json::json!({ "results": [hit] }))),
            last: true,
        });
        app.handle_key(KeyCode::Enter.into());
        joined(&mut app);
        // The chat was closed: it is read from its end again.
        app.apply_msg(page(900, 501, 400));
        joined(&mut app);
        if seq < 501 {
            let limit = 900 - seq as usize + 400;
            assert_eq!(app.older_loading, Some(("past".to_string(), limit)));
            app.apply_msg(page(900, seq.saturating_sub(399).max(1), limit));
        }
        let shown = joined(&mut app);
        let says = format!("yes go on {seq}x");
        assert!(shown.contains(&says), "{seq}: {shown}");
        assert!(!app.chat_follow);
        // Near the top, where there is enough below it.
        let above = format!("between {}x", seq - 3);
        assert!(seq > 880 || !shown.contains(&above), "{seq}: {shown}");
        // The agent goes on, and the chat is read again: the message stays.
        let limit = match seq {
            ..501 => 900 - seq as usize + 400,
            _ => 400,
        };
        for last in [905, 950, 990] {
            app.apply_msg(page(
                last,
                (last + 1).saturating_sub(limit as u64).max(1),
                limit,
            ));
            let again = joined(&mut app);
            assert!(again.contains(&says), "{seq} at {last}: {again}");
            let stays = again.find(&says) == shown.find(&says);
            assert!(seq > 880 || stays, "{seq} at {last}: {again}");
        }
        // Not for a reader who went on.
        app.chat_scroll += 40;
        app.apply_msg(page(995, 996u64.saturating_sub(limit as u64).max(1), limit));
        assert!(app.landing.is_none());
        joined(&mut app);
        app.handle_key(KeyCode::Esc.into());
        assert!(app.chat_session_id().is_none(), "left");
    }
}
