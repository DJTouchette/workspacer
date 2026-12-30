//! The title's pull request chip and button, and the Pull request page:
//! linking (suggested by branch, or a pasted URL), the review threads, and
//! reply, resolve and "Send to agent".
use super::*;
use serde_json::json;
use wks_native::workspace::{pull_requests::Target, requests::PrAction};

const URL: &str = "https://github.com/o/r/pull/12";

fn target() -> Target {
    Target {
        url: URL.into(),
        provider: "github".into(),
    }
}

/// Session "a", linked to `URL` when `linked`.
fn session_view(linked: bool) -> View {
    let mut view = state("a");
    let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
    session.cwd = "/repo".into();
    if linked {
        session.merge(&json!({"compacting": false, "pullRequest": {
            "url": URL, "provider": "github", "repo": "o/r", "number": 12,
            "title": "Link sessions to pull requests", "state": "open",
            "sourceBranch": "feature/pr", "source": "agent", "unresolved": 1}}));
    }
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn tap(visual: &mut VisualTestContext, selector: &'static str) {
    click(visual, selector);
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<ContextRequest> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(request) => Some(request),
            _ => None,
        })
        .collect()
}

fn threads() -> serde_json::Value {
    json!({"truncated": false, "unresolved": 1, "threads": [
        {"id": "conversation", "resolvable": false, "resolved": false, "outdated": false,
         "comments": [{"id": "c0", "author": "lead", "body": "Nice start"}]},
        {"id": "T1", "path": "src/lib.rs", "line": 12, "resolvable": true, "resolved": false,
         "outdated": false, "comments": [{"id": "c1", "author": "rev", "body": "Rename this"}]},
        {"id": "T2", "path": "README.md", "line": 3, "resolvable": true, "resolved": true,
         "outdated": false, "comments": [{"id": "c2", "author": "rev", "body": "Typo"}]}
    ]})
}

/// Session "a"'s pull request with `more` in its row.
fn standing_view(more: serde_json::Value) -> View {
    let mut view = session_view(true);
    let mut link = json!({"url": URL, "provider": "github", "repo": "o/r", "number": 12,
        "title": "Link sessions to pull requests", "state": "open", "author": "dj",
        "sourceBranch": "feature/pr", "targetBranch": "main", "source": "agent"});
    for (key, value) in more.as_object().unwrap() {
        link[key] = value.clone();
    }
    Arc::make_mut(&mut view.sessions.roster)[0]
        .merge(&json!({"compacting": false, "pullRequest": link}));
    view
}

fn checks(state: &str, failed: u64) -> serde_json::Value {
    json!({"commit": "abc", "state": state, "total": 3, "pending": 0, "failed": failed})
}

fn open_page(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::PullRequest, window, cx)
        })
    });
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

#[gpui::test]
fn a_linked_session_shows_its_pull_request_on_the_live_rail(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(800.)));
    show(&workspace, &mut visual, session_view(true));
    effects(&mut commands);
    assert!(visual.debug_bounds("rail-live-pr").is_some());
    tap(&mut visual, "rail-live-pr");
    assert!(matches!(
        requests(&mut commands).as_slice(),
        [ContextRequest::Workspace(WorkspaceRequest::PrDetails(a)),
            ContextRequest::Workspace(WorkspaceRequest::PrThreads(b))]
            if *a == target() && *b == target()
    ));
    assert!(visual.debug_bounds("pr-header").is_some());
    assert!(
        visual.debug_bounds("pr-linker").is_none(),
        "linked: no linker until Change"
    );
}

#[gpui::test]
fn threads_resolve_reply_and_go_to_the_agent(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1000.)));
    show(&workspace, &mut visual, session_view(true));
    open_page(&workspace, &mut visual);
    effects(&mut commands);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrThreads(target())),
        50,
        threads(),
    );
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    assert!(visual.debug_bounds("pr-thread-T1").is_some());
    assert!(visual.debug_bounds("pr-thread-conversation").is_some());
    assert!(
        visual.debug_bounds("pr-thread-T2").is_none(),
        "resolved threads start hidden"
    );
    assert!(
        visual
            .debug_bounds("pr-thread-conversation-resolve")
            .is_none(),
        "the conversation cannot be resolved"
    );
    tap(&mut visual, "pr-thread-T1-resolve");
    assert!(matches!(
        requests(&mut commands).as_slice(),
        [ContextRequest::Workspace(WorkspaceRequest::PrAction(PrAction::Resolve { pr, thread, resolved: true }))]
            if *pr == target() && thread == "T1"
    ));
    tap(&mut visual, "pr-thread-T1-reply");
    visual.simulate_input("Renamed in the next push");
    tap(&mut visual, "pr-thread-T1-reply-send");
    assert!(matches!(
        requests(&mut commands).as_slice(),
        [ContextRequest::Workspace(WorkspaceRequest::PrAction(PrAction::Reply { thread, body, .. }))]
            if thread == "T1" && body == "Renamed in the next push"
    ));
    tap(&mut visual, "pr-send-unresolved");
    let draft = workspace.read_with(&visual, |this, cx| {
        this.composer.read(cx).value().to_string()
    });
    assert!(draft.contains("GitHub #12"), "{draft}");
    assert!(draft.contains("src/lib.rs:12 (thread T1)"), "{draft}");
    assert!(
        !draft.contains("Typo"),
        "resolved threads stay out: {draft}"
    );
    assert!(
        !draft.contains("Nice start"),
        "the conversation is not unresolved: {draft}"
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Conversation)
    });
}

#[gpui::test]
fn an_unlinked_session_is_offered_its_branch_pull_request(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    show(&workspace, &mut visual, session_view(false));
    assert!(visual.debug_bounds("title-pr").is_none());
    effects(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::Session, window, cx)
        })
    });
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    tap(&mut visual, "session-pull-request");
    let sent = requests(&mut commands);
    assert!(
        matches!(sent.as_slice(), [ContextRequest::Workspace(WorkspaceRequest::PrForBranch { cwd })] if cwd == "/repo"),
        "{sent:?}"
    );
    assert!(visual.debug_bounds("pr-linker").is_some());
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrForBranch {
            cwd: "/repo".into(),
        }),
        60,
        json!({"detected": {"branch": "feature/pr"}, "pullRequest": {
            "url": URL, "provider": "github", "repo": "o/r", "number": 12,
            "title": "Link sessions", "state": "open", "sourceBranch": "feature/pr"}}),
    );
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    tap(&mut visual, "pr-link-suggested");
    let sent = requests(&mut commands);
    assert!(
        matches!(
            sent.as_slice(),
            [ContextRequest::Workspace(WorkspaceRequest::PrLink { session, pr: Some(pr) })]
                if session == "a" && *pr == target()
        ),
        "{sent:?}"
    );
    // The page reads it once the session's row says it is linked.
    show(&workspace, &mut visual, session_view(true));
    let sent = requests(&mut commands);
    assert!(
        matches!(
            sent.as_slice(),
            [
                ContextRequest::Workspace(WorkspaceRequest::PrDetails(_)),
                ContextRequest::Workspace(WorkspaceRequest::PrThreads(_))
            ]
        ),
        "{sent:?}"
    );
}

/// A pasted URL links from Enter as well as its button, and the button does
/// nothing until there is something to link.
#[gpui::test]
fn a_pasted_url_links_on_enter(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    show(&workspace, &mut visual, session_view(false));
    open_page(&workspace, &mut visual);
    effects(&mut commands);
    tap(&mut visual, "pr-link-url");
    assert!(
        !requests(&mut commands).iter().any(|r| matches!(
            r,
            ContextRequest::Workspace(WorkspaceRequest::PrLink { .. })
        )),
        "an empty field links nothing"
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.pr.url.update(cx, |input, cx| input.focus(window, cx))
        })
    });
    visual.run_until_parked();
    visual.simulate_input(URL);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let sent = requests(&mut commands);
    assert!(
        matches!(
            sent.as_slice(),
            [ContextRequest::Workspace(WorkspaceRequest::PrLink { session, pr: Some(pr) })]
                if session == "a" && pr.url == URL && pr.provider.is_empty()
        ),
        "{sent:?}"
    );
    workspace.read_with(&visual, |this, cx| {
        assert!(this.pr.url.read(cx).value().is_empty(), "the field clears")
    });
}

/// "No checks" from an earlier read is not said beside "Couldn't read its
/// reviews and checks".
#[gpui::test]
fn checks_that_cannot_be_read_are_not_called_none(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    show(
        &workspace,
        &mut visual,
        standing_view(json!({"checks": checks("none", 0)})),
    );
    open_page(&workspace, &mut visual);
    assert!(visual.debug_bounds("pr-standing").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: ContextRequest::Workspace(WorkspaceRequest::PrDetails(target())),
                number: 50,
                loading: false,
                error: Some("GitHub is down".into()),
                value: Arc::new(serde_json::Value::Null),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("pr-details-error").is_some());
    assert!(visual.debug_bounds("pr-standing").is_none());
}

/// CI, reviews, mergeability and the description come from `pr.get`; a
/// failed check opens its run, and Refresh reads the state again too.
#[gpui::test]
fn the_page_shows_reviews_checks_and_the_description(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    let row = json!({"reviewDecision": "changes-requested", "mergeable": "conflicts",
        "checks": checks("failing", 1)});
    show(&workspace, &mut visual, standing_view(row));
    open_page(&workspace, &mut visual);
    assert!(visual.debug_bounds("pr-standing").is_some());
    assert!(visual.debug_bounds("pr-reviews").is_none(), "not read yet");
    effects(&mut commands);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrDetails(target())),
        50,
        json!({"url": URL, "provider": "github", "number": 12, "state": "open",
            "body": "One line.\n".repeat(30), "reviewDecision": "changes-requested",
            "mergeable": "conflicts",
            "checks": {"commit": "abc", "state": "failing", "total": 3, "pending": 0,
                "failed": 1, "failing": [{"name": "build", "url": "https://ci.test/7"}]},
            "reviews": [
                {"id": "R1", "author": "rev", "verdict": "changes-requested", "body": "Split it"},
                {"id": "R2", "author": "sam", "verdict": "commented"},
                {"id": "R3", "author": "sam", "verdict": "approved"}]}),
    );
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    assert!(visual.debug_bounds("pr-review-1").is_some());
    assert!(
        visual.debug_bounds("pr-review-2").is_none(),
        "a review without a word or verdict is left out"
    );
    assert!(
        visual.debug_bounds("pr-description-body").is_none(),
        "a long description starts closed"
    );
    tap(&mut visual, "pr-description-toggle");
    assert!(visual.debug_bounds("pr-description-body").is_some());
    tap(&mut visual, "pr-check-0");
    assert_eq!(cx.opened_url().as_deref(), Some("https://ci.test/7"));
    effects(&mut commands);
    tap(&mut visual, "pr-refresh");
    assert!(matches!(
        requests(&mut commands).as_slice(),
        [
            ContextRequest::Workspace(WorkspaceRequest::PrDetails(_)),
            ContextRequest::Workspace(WorkspaceRequest::PrThreads(_))
        ]
    ));
}

/// The hub's watch reads the state on its own: the open page follows it.
#[gpui::test]
fn the_open_page_reads_again_when_the_row_changes(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1000.)));
    let pending = || json!({"checks": checks("pending", 0)});
    show(&workspace, &mut visual, standing_view(pending()));
    open_page(&workspace, &mut visual);
    effects(&mut commands);
    show(&workspace, &mut visual, standing_view(pending()));
    assert!(requests(&mut commands).is_empty(), "nothing changed");
    show(
        &workspace,
        &mut visual,
        standing_view(json!({"checks": checks("failing", 1)})),
    );
    assert!(matches!(
        requests(&mut commands).as_slice(),
        [ContextRequest::Workspace(WorkspaceRequest::PrDetails(_))]
    ));
}

#[gpui::test]
fn the_title_chip_names_what_the_pull_request_needs(cx: &mut TestAppContext) {
    let (workspace, visual, _commands, _updates) = fixture(cx);
    let p = workspace.read_with(&visual, |this, _| this.palette());
    let chip = |more: serde_json::Value| {
        let view = standing_view(more);
        let link = view.sessions.roster[0].pull_request.clone().unwrap();
        crate::ui::workspace::pull_request::chip_text(&link, p)
    };
    assert_eq!(chip(json!({})), ("#12 · Open".into(), p.success));
    assert_eq!(chip(json!({"unresolved": 2})).0, "#12 · 2");
    assert_eq!(
        chip(json!({"reviewDecision": "approved"})).0,
        "#12 · Approved"
    );
    let failing = json!({"checks": checks("failing", 1), "unresolved": 2,
        "reviewDecision": "changes-requested"});
    assert_eq!(chip(failing), ("#12 · CI failed · 2".into(), p.error));
    let changes = json!({"reviewDecision": "changes-requested", "mergeable": "conflicts"});
    assert_eq!(chip(changes), ("#12 · Changes requested".into(), p.warning));
    let merged = json!({"state": "merged", "checks": checks("failing", 1), "unresolved": 2});
    assert_eq!(chip(merged), ("#12 · Merged".into(), p.accent));
}

/// Settings → Integrations writes the hub's switches for pull requests and
/// ticket updates.
#[gpui::test]
fn pull_request_and_ticket_switches_write_the_hubs_settings(cx: &mut TestAppContext) {
    use wks_native::requests::{RequestState, ShellRequest};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(2900.)));
    let mut view = state("a");
    view.put_request(RequestState {
        number: 1,
        request: ShellRequest::HubSettings { set: None }.into(),
        loading: false,
        error: None,
        value: Arc::new(wks_native::shell::hub_settings::hub_settings(&json!({
            "pullRequests": {"notifyAgent": false},
            "tickets": {"notifyAgent": false}
        }))),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(view), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(
                crate::ui::shell::settings::SettingsSection::Integrations,
                cx,
            );
        })
    });
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    for (switch, pointer, value) in [
        ("pr-auto-link-switch", "/pullRequests/autoLink", false),
        ("pr-notify-agent-switch", "/pullRequests/notifyAgent", true),
        ("ticket-notify-agent-switch", "/tickets/notifyAgent", true),
        ("browser-allow-all-switch", "/browser/allowAllSites", true),
    ] {
        effects(&mut commands);
        let bounds = visual.debug_bounds(switch).unwrap();
        let at = gpui::point(bounds.left() + px(12.), bounds.center().y);
        visual.simulate_click(at, gpui::Modifiers::default());
        visual.run_until_parked();
        let sent = requests(&mut commands);
        assert!(
            matches!(
                sent.as_slice(),
                [ContextRequest::Shell(ShellRequest::HubSettings { set: Some(change) })]
                    if change.pointer == pointer && change.value == value
            ),
            "{sent:?}"
        );
    }
}

fn typed(input: &Entity<InputState>, visual: &VisualTestContext) -> String {
    input.read_with(visual, |input, _| input.value().to_string())
}

/// `pr-action` answered: with the threads, or with `error`.
fn answered(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    action: PrAction,
    number: u64,
    error: Option<&str>,
) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: ContextRequest::Workspace(WorkspaceRequest::PrAction(action)),
                number,
                loading: false,
                error: error.map(Into::into),
                value: Arc::new(if error.is_some() {
                    serde_json::Value::Null
                } else {
                    threads()
                }),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

/// A comment or reply leaves its box only once it was posted, and belongs to
/// the pull request and thread it was written on.
#[gpui::test]
fn what_was_typed_stays_until_it_is_posted(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1000.)));
    show(&workspace, &mut visual, session_view(true));
    open_page(&workspace, &mut visual);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrThreads(target())),
        50,
        threads(),
    );
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    let (comment, reply) = workspace.read_with(&visual, |this, _| {
        (this.pr.comment.clone(), this.pr.reply.clone())
    });
    tap(&mut visual, "pr-thread-T1-reply");
    visual.simulate_input("Renamed");
    effects(&mut commands);
    tap(&mut visual, "pr-thread-T1-reply-send");
    assert_eq!(typed(&reply, &visual), "Renamed", "not posted yet");
    let sent = PrAction::Reply {
        pr: target(),
        thread: "T1".into(),
        body: "Renamed".into(),
    };
    answered(&workspace, &mut visual, sent.clone(), 51, Some("offline"));
    assert_eq!(typed(&reply, &visual), "Renamed");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.pr.replying.as_deref(), Some("T1"))
    });
    answered(&workspace, &mut visual, sent, 52, None);
    assert_eq!(typed(&reply, &visual), "");
    workspace.read_with(&visual, |this, _| assert_eq!(this.pr.replying, None));

    // The comment box, over two pull requests.
    visual.update(|window, cx| {
        comment.update(cx, |input, cx| {
            input.set_value("For twelve", window, cx);
        })
    });
    let mut other = session_view(true);
    Arc::make_mut(&mut other.sessions.roster)[0].merge(
        &json!({"compacting": false, "pullRequest": {
        "url": "https://github.com/o/r/pull/13", "provider": "github", "repo": "o/r",
        "number": 13, "title": "Other", "state": "open"}}),
    );
    // The box is there once the pull request's comments were read.
    let turn_to = |visual: &mut VisualTestContext, view: &View, number: u64| {
        let url = view.sessions.roster[0].pull_request.as_ref().unwrap();
        let pr = Target {
            url: url.url.clone(),
            provider: "github".into(),
        };
        show(&workspace, visual, view.clone());
        request_state(
            &workspace,
            visual,
            ContextRequest::Workspace(WorkspaceRequest::PrThreads(pr)),
            number,
            threads(),
        );
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
    };
    let twelve = session_view(true);
    turn_to(&mut visual, &other, 60);
    assert_eq!(typed(&comment, &visual), "");
    turn_to(&mut visual, &twelve, 61);
    assert_eq!(typed(&comment, &visual), "For twelve");
    // Twelve's is posted while thirteen is shown: it does not come back.
    turn_to(&mut visual, &other, 62);
    let posted = PrAction::Comment {
        pr: target(),
        body: "For twelve".into(),
    };
    answered(&workspace, &mut visual, posted, 63, None);
    turn_to(&mut visual, &twelve, 64);
    assert_eq!(typed(&comment, &visual), "");
}

/// What a pull request needs is offered to the session's agent, naming what
/// is known about it.
#[gpui::test]
fn the_agent_is_asked_to_fix_what_the_pull_request_needs(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1000.)));
    visual.update(|_, cx| workspace.update(cx, |this, _| this.demo = false));
    show(
        &workspace,
        &mut visual,
        standing_view(json!({"checks": checks("passing", 0)})),
    );
    open_page(&workspace, &mut visual);
    assert!(visual.debug_bounds("pr-ask-checks").is_none());
    assert!(visual.debug_bounds("pr-ask-conflicts").is_none());
    show(
        &workspace,
        &mut visual,
        standing_view(json!({"checks": checks("failing", 1), "mergeable": "conflicts"})),
    );
    effects(&mut commands);
    let sent = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        effects(commands).into_iter().find_map(|c| match c {
            Command::Act {
                action: Action::Send(text),
                ..
            } => Some(text),
            _ => None,
        })
    };
    tap(&mut visual, "pr-ask-checks");
    let text = sent(&mut commands).expect("a message was sent");
    assert!(
        text.contains("Checks are failing on pull request #12"),
        "{text}"
    );
    assert!(text.contains(URL), "{text}");
    // The hub took it: the composer is empty again.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("", window, cx))
        })
    });
    open_page(&workspace, &mut visual);
    tap(&mut visual, "pr-ask-conflicts");
    let text = sent(&mut commands).expect("a message was sent");
    assert!(text.contains("conflicts with main"), "{text}");
}

/// The changed files are read when asked for; each opens its own diff, whose
/// lines can be picked, and one without a patch says why.
#[gpui::test]
fn the_page_shows_what_the_pull_request_changes(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    show(&workspace, &mut visual, session_view(true));
    open_page(&workspace, &mut visual);
    let details = |head: &str| {
        json!({"url": URL, "provider": "github", "repo": "o/r", "number": 12,
        "title": "Link sessions", "state": "open", "headCommit": head})
    };
    let get = ContextRequest::Workspace(WorkspaceRequest::PrDetails(target()));
    request_state(&workspace, &mut visual, get.clone(), 50, details("abc"));
    effects(&mut commands);
    let read = ContextRequest::Workspace(WorkspaceRequest::PrDiff(target()));
    tap(&mut visual, "pr-diff-read");
    assert!(matches!(
        requests(&mut commands).as_slice(),
        [ContextRequest::Workspace(WorkspaceRequest::PrDiff(pr))] if *pr == target()
    ));
    request_state(
        &workspace,
        &mut visual,
        read.clone(),
        51,
        json!({"head": "abc", "truncated": false, "files": [
            {"path": "src/lib.rs", "status": "M", "added": 1, "deleted": 1,
             "patch": "@@ -4,2 +4,2 @@\n ctx\n-old\n+new\n"},
            {"path": "Cargo.lock", "status": "M", "added": 900, "deleted": 1, "missing": "large"}]}),
    );
    assert!(
        visual.debug_bounds("pr-diff-rows-0").is_none(),
        "closed at first"
    );
    assert!(visual.debug_bounds("pr-diff-moved").is_none());
    tap(&mut visual, "pr-diff-file-0");
    assert!(visual.debug_bounds("pr-diff-rows-0").is_some());
    // The two name lines and the hunk's heading come before the first line.
    tap(&mut visual, "diff-line-5");
    let copy = "diff-pick-copy";
    assert!(visual.debug_bounds(copy).is_some());
    assert!(
        visual.debug_bounds("diff-pick-comment").is_none(),
        "comments here would go to the agent, not the pull request"
    );
    tap(&mut visual, copy);
    assert_eq!(
        visual
            .read_from_clipboard()
            .and_then(|c| c.text())
            .as_deref(),
        Some("new")
    );
    // The author pushed: what is shown is not what the page is about.
    request_state(&workspace, &mut visual, get, 52, details("def"));
    assert!(visual.debug_bounds("pr-diff-moved").is_some());
    // Reading again keeps the open file open.
    let same = json!({"head": "def", "files": [
        {"path": "src/lib.rs", "status": "M", "patch": "@@ -4 +4 @@\n-old\n+newer\n"},
        {"path": "b", "status": "A", "missing": "noText"}]});
    // While it is read again the old changes are drawn, and must not be taken
    // for the new ones after.
    let ContextRequest::Workspace(request) = &read else {
        unreachable!()
    };
    let loading = request.clone();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.workspace.pr_diff.number = 53;
            view.workspace.pr_diff.request = Some(loading);
            view.workspace.pr_diff.loading = true;
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    // Bounds outlive their frame.
    visual.update(|window, _| window.clear_debug_bounds());
    request_state(&workspace, &mut visual, read, 53, same);
    assert!(visual.debug_bounds("pr-diff-moved").is_none());
    assert!(visual.debug_bounds("pr-diff-rows-0").is_some());
    tap(&mut visual, "diff-line-4");
    tap(&mut visual, "diff-pick-copy");
    assert_eq!(
        visual
            .read_from_clipboard()
            .and_then(|c| c.text())
            .as_deref(),
        Some("newer")
    );
}

#[gpui::test]
fn an_older_hub_offers_no_changes_on_the_page(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    let mut view = session_view(true);
    view.shell.methods = Some(Arc::new(vec!["pr.get".into(), "pr.threads".into()]));
    show(&workspace, &mut visual, view);
    open_page(&workspace, &mut visual);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrDetails(target())),
        50,
        json!({"url": URL, "provider": "github", "repo": "o/r", "number": 12,
            "title": "Link sessions", "state": "open", "headCommit": "abc"}),
    );
    assert!(visual.debug_bounds("pr-header").is_some());
    assert!(visual.debug_bounds("pr-diff").is_none());
}
