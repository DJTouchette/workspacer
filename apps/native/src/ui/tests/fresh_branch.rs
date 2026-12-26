//! Changes against the remote: what the branch is behind, its conflicts, and
//! what the agent is asked to do about them.
use super::*;
use serde_json::{Value, json};
use wks_native::{
    requests::{ContextRequest, RequestState},
    sessions::message_queue::Op,
    workspace::requests::GitAction,
};

const CWD: &str = "/repo";

struct Desk {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    number: u64,
    _updates: tokio::sync::watch::Sender<Arc<View>>,
}

impl Desk {
    fn open(cx: &mut TestAppContext, mode: &str) -> Self {
        let (workspace, mut visual, commands, _updates) = fixture(cx);
        visual.simulate_resize(size(px(1400.), px(900.)));
        let mode = mode.to_owned();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                let mut view = before_branch_review(state("a"));
                let row = &mut Arc::make_mut(&mut view.sessions.roster)[0];
                row.cwd = CWD.into();
                row.provider = "claude".into();
                row.mode = Some(mode.as_str().into());
                this.update_view(Arc::new(view), window, cx);
                this.open_feature(Screen::Changes, window, cx);
            })
        });
        visual.run_until_parked();
        Self {
            workspace,
            visual,
            commands,
            number: 10,
            _updates,
        }
    }

    fn sent(&mut self) -> Vec<WorkspaceRequest> {
        effects(&mut self.commands)
            .into_iter()
            .filter_map(|c| match c {
                Command::Request(ContextRequest::Workspace(request)) => Some(request),
                _ => None,
            })
            .collect()
    }

    fn answer(&mut self, request: WorkspaceRequest, value: Value) {
        self.settle(request, value, None);
    }

    fn settle(&mut self, request: WorkspaceRequest, value: Value, error: Option<&str>) {
        self.number += 1;
        let state = RequestState {
            request: request.into(),
            number: self.number,
            loading: false,
            error: error.map(str::to_owned),
            value: Arc::new(value),
        };
        self.visual.update(|window, cx| {
            self.workspace.update(cx, |this, cx| {
                let mut view = (*this.view).clone();
                view.put_request(state);
                this.update_view(Arc::new(view), window, cx);
            })
        });
        self.visual.run_until_parked();
    }

    fn status(&mut self, more: Value) {
        let mut status = json!({"branch": "topic", "upstream": "origin/topic", "ahead": 1,
            "behind": 0, "head": "abc", "root": CWD, "files": []});
        for (key, value) in more.as_object().unwrap() {
            status[key] = value.clone();
        }
        self.answer(WorkspaceRequest::Changes { cwd: CWD.into() }, status);
    }

    fn click(&mut self, selector: &'static str) {
        click(&mut self.visual, selector);
    }

    fn shows(&mut self, selector: &'static str) -> bool {
        self.visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh()
        });
        self.visual.run_until_parked();
        self.visual.debug_bounds(selector).is_some()
    }

    /// What the agent was sent, and whether it waits in the queue.
    fn asked(&mut self) -> Option<(String, bool)> {
        effects(&mut self.commands)
            .into_iter()
            .find_map(|c| match c {
                Command::Act { session, action } if session.as_str() == "a" => match action {
                    Action::Send(text) => Some((text, false)),
                    Action::Queue(Op::Add(text)) => Some((text, true)),
                    _ => None,
                },
                _ => None,
            })
    }
}

fn fetches(sent: &[WorkspaceRequest]) -> Vec<bool> {
    sent.iter()
        .filter_map(|r| match r {
            WorkspaceRequest::Fetch { cwd, refresh } if cwd == CWD => Some(*refresh),
            _ => None,
        })
        .collect()
}

fn rereads(sent: &[WorkspaceRequest]) -> usize {
    sent.iter()
        .filter(|r| matches!(r, WorkspaceRequest::Changes { .. }))
        .count()
}

#[gpui::test]
fn changes_asks_the_remote_when_it_opens_and_on_refresh(cx: &mut TestAppContext) {
    let mut desk = Desk::open(cx, "input");
    assert_eq!(fetches(&desk.sent()), [false]);
    desk.status(json!({}));
    assert!(!desk.shows("review-behind"));
    desk.sent();
    let fetch = |refresh| WorkspaceRequest::Fetch {
        cwd: CWD.into(),
        refresh,
    };
    // Counted again once the remote has answered.
    desk.answer(fetch(false), json!({"remote": "origin", "error": null}));
    assert_eq!(rereads(&desk.sent()), 1);
    desk.status(json!({"base": {"name": "main", "remote": "origin", "ahead": 1, "behind": 3}}));
    assert!(desk.shows("review-behind"));

    desk.click("changes-refresh");
    assert_eq!(fetches(&desk.sent()), [true]);
    // Offline: the counts stay, and are said to be old.
    desk.answer(
        fetch(true),
        json!({"remote": "origin", "error": "no answer within 45 s"}),
    );
    assert_eq!(rereads(&desk.sent()), 0);
    assert!(desk.shows("review-behind"));
    assert!(desk.shows("review-fetch-problem"));
    // A hub from before `git.fetch` leaves the page alone.
    desk.settle(fetch(true), json!(null), Some("no provider for git.fetch"));
    assert!(!desk.shows("review-fetch-problem"));
}

#[gpui::test]
fn the_agent_is_sent_the_update(cx: &mut TestAppContext) {
    let mut desk = Desk::open(cx, "input");
    desk.status(json!({"base": {"name": "main", "remote": "origin", "ahead": 1, "behind": 3}}));
    desk.sent();
    desk.click("review-ask-update");
    let (text, queued) = desk.asked().expect("a message was sent");
    assert!(text.contains("merge origin/main into it"), "{text}");
    assert!(!queued);
    desk.workspace.read_with(&desk.visual, |this, _| {
        assert!(this.screen == Screen::Conversation, "the chat shows it")
    });
}

#[gpui::test]
fn a_working_agent_reads_it_when_its_turn_ends(cx: &mut TestAppContext) {
    let mut desk = Desk::open(cx, "responding");
    desk.status(json!({"base": {"name": "main", "remote": "origin", "ahead": 1, "behind": 3}}));
    desk.click("review-ask-update");
    assert!(desk.asked().is_some_and(|(_, queued)| queued));
}

#[gpui::test]
fn a_message_the_user_has_begun_is_not_sent(cx: &mut TestAppContext) {
    let mut desk = Desk::open(cx, "input");
    desk.status(json!({"base": {"name": "main", "remote": "origin", "ahead": 1, "behind": 3}}));
    desk.visual.update(|window, cx| {
        desk.workspace.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("Half a thou", window, cx))
        })
    });
    desk.click("review-ask-update");
    assert_eq!(desk.asked(), None);
    desk.workspace.read_with(&desk.visual, |this, cx| {
        let text = this.composer.read(cx).value().to_string();
        assert!(text.starts_with("Half a thou\nUpdate this branch from main"));
    });
}

fn conflicted() -> Value {
    json!({"files": [
        {"path": "clean.rs", "staged": "M", "unstaged": " "},
        {"path": "both.rs", "staged": "U", "unstaged": "U", "conflict": "markers"},
        {"path": "done.rs", "staged": "U", "unstaged": "U", "conflict": "resolved"},
    ]})
}

#[gpui::test]
fn conflicts_come_first_and_keep_commit_off(cx: &mut TestAppContext) {
    let mut desk = Desk::open(cx, "input");
    desk.status(conflicted());
    assert!(desk.shows("review-conflicts"));
    assert!(desk.shows("review-commit-off"));
    let top = |desk: &mut Desk, id| desk.visual.debug_bounds(id).unwrap().top();
    let heading = top(&mut desk, "review-conflicts");
    let both = top(&mut desk, "review-change-both.rs");
    let clean = top(&mut desk, "review-change-clean.rs");
    assert!(heading < both && both < clean);

    desk.visual.update(|window, cx| {
        desk.workspace.update(cx, |this, cx| {
            this.extras
                .commit_message
                .update(cx, |input, cx| input.set_value("merge", window, cx))
        })
    });
    desk.sent();
    desk.click("review-commit");
    desk.click("review-commit-message");
    desk.visual.simulate_keystrokes("ctrl-enter");
    assert!(
        !desk
            .sent()
            .iter()
            .any(|r| matches!(r, WorkspaceRequest::Git(_))),
        "neither the button nor the shortcut commits"
    );

    // Stage all: the hub says what it left alone.
    desk.click("review-stage-all");
    let stage = desk
        .sent()
        .into_iter()
        .find(|r| matches!(r, WorkspaceRequest::Git(GitAction::Stage { .. })))
        .expect("stage all");
    desk.answer(stage, json!({"ok": true, "skipped": ["both.rs"]}));
    desk.workspace.read_with(&desk.visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "Staged everything but 1 file whose conflicts are not resolved."
        )
    });

    desk.click("review-ask-resolve");
    let (text, _) = desk.asked().expect("a message was sent");
    assert!(text.contains("- both.rs\n- done.rs\n"), "{text}");
}

#[gpui::test]
fn markers_that_belong_there_can_be_committed(cx: &mut TestAppContext) {
    let mut desk = Desk::open(cx, "input");
    desk.status(json!({"files": [{"path": "fixture.txt", "staged": "A", "unstaged": " "}]}));
    let commit = |allow_markers| {
        WorkspaceRequest::Git(GitAction::Commit {
            cwd: CWD.into(),
            message: "fixture".into(),
            allow_markers,
        })
    };
    assert!(!desk.shows("review-commit-anyway"));
    desk.settle(
        commit(false),
        json!(null),
        Some("Conflict markers are still in fixture.txt. Resolve and stage it again, then commit."),
    );
    assert!(desk.shows("review-commit-anyway"));
    desk.sent();
    desk.click("review-commit-anyway");
    assert!(desk.sent().iter().any(|r| matches!(
        r,
        WorkspaceRequest::Git(GitAction::Commit {
            allow_markers: true,
            ..
        })
    )));
}
