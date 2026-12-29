//! Comments on Changes' diff lines: picking the lines, writing, the list,
//! sending them, and finding their lines again.
use super::*;
use gpui::{Modifiers, MouseButton, Pixels, Point};
use wks_native::{
    requests::{ContextRequest, WorkspaceRequest},
    workspace::line_comments::{LineComment, MAX_UNSENT, Side, View as MadeOn},
};

const CWD: &str = "/repo";
const FILE: &str = "src/lib.rs";
/// Rows 4 to 10 are its lines: kept, two removed, three added, kept.
const HUNK: &str =
    "@@ -40,4 +40,5 @@\n keep\n-old one\n-old two\n+new one\n+new two\n+new three\n end\n";
const SHIFT: Modifiers = Modifiers {
    shift: true,
    control: false,
    alt: false,
    platform: false,
    function: false,
};

struct Fixture {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    number: u64,
    _updates: tokio::sync::watch::Sender<Arc<View>>,
}

impl Fixture {
    /// Changes open on session `a`, showing `hunk` of the one changed file.
    fn open(cx: &mut TestAppContext, hunk: &str) -> Self {
        Self::kept_in(cx, hunk, None)
    }

    /// The same, keeping its comments beside `settings`.
    fn kept_in(cx: &mut TestAppContext, hunk: &str, settings: Option<std::path::PathBuf>) -> Self {
        let (workspace, mut visual, commands, _updates) = fixture(cx);
        visual.simulate_resize(size(px(1400.), px(800.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.settings_path = settings;
                this.project_scope = "hub".into();
                this.load_review_comments();
                let mut view = before_branch_review(state("a"));
                Arc::make_mut(&mut view.sessions.roster)[0].cwd = CWD.into();
                this.update_view(Arc::new(view), window, cx);
                this.open_feature(Screen::Changes, window, cx);
            })
        });
        visual.run_until_parked();
        let mut this = Self {
            workspace,
            visual,
            commands,
            number: 0,
            _updates,
        };
        this.status(&[FILE]);
        this.diff(hunk);
        this
    }

    fn answer(&mut self, request: WorkspaceRequest, value: serde_json::Value) {
        self.number += 1;
        request_state(
            &self.workspace,
            &mut self.visual,
            ContextRequest::Workspace(request),
            self.number,
            value,
        );
        self.redraw();
    }

    fn redraw(&mut self) {
        self.visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        self.visual.run_until_parked();
    }

    fn status(&mut self, files: &[&str]) {
        let files: Vec<_> = files
            .iter()
            .map(|path| serde_json::json!({"path": path, "staged": " ", "unstaged": "M"}))
            .collect();
        self.answer(
            WorkspaceRequest::Changes { cwd: CWD.into() },
            serde_json::json!({"branch": "main", "root": CWD, "files": files}),
        );
    }

    fn diff(&mut self, hunk: &str) {
        self.answer(
            WorkspaceRequest::Diff {
                cwd: CWD.into(),
                path: FILE.into(),
                old_path: None,
                staged: false,
                untracked: false,
            },
            serde_json::json!({"diff": format!(
                "diff --git a/{FILE} b/{FILE}\n--- a/{FILE}\n+++ b/{FILE}\n{hunk}")}),
        );
    }

    fn shown(&mut self, selector: &'static str) -> bool {
        self.redraw();
        self.visual.debug_bounds(selector).is_some()
    }

    fn click(&mut self, selector: &str) {
        self.redraw();
        let at = bounds_of(&mut self.visual, selector).center();
        self.visual.simulate_click(at, Modifiers::default());
        self.redraw();
    }

    fn plus(&mut self, row: usize) -> Point<Pixels> {
        self.redraw();
        bounds_of(&mut self.visual, &format!("diff-comment-add-{row}")).center()
    }

    /// Press **+** on `from` and let go on `to`.
    fn drag(&mut self, from: usize, to: usize, modifiers: Modifiers) {
        let start = self.plus(from);
        let end = bounds_of(&mut self.visual, &format!("diff-line-{to}")).center();
        self.visual
            .simulate_mouse_down(start, MouseButton::Left, modifiers);
        if from != to {
            self.visual
                .simulate_mouse_move(end, Some(MouseButton::Left), modifiers);
        }
        let end = if from == to { start } else { end };
        self.visual
            .simulate_mouse_up(end, MouseButton::Left, modifiers);
        self.redraw();
    }

    fn type_in(&mut self, text: &str) {
        self.visual.simulate_input(text);
        self.redraw();
    }

    fn keys(&mut self, keys: &str) {
        self.visual.simulate_keystrokes(keys);
        self.redraw();
    }

    fn comment(&mut self, from: usize, to: usize, text: &str) {
        self.drag(from, to, Modifiers::default());
        self.type_in(text);
        self.keys("ctrl-enter");
        assert!(!self.shown("comment-form"), "saved: {text}");
    }

    fn comments(&self) -> Vec<LineComment> {
        self.workspace
            .read_with(&self.visual, |this, _| this.comments_here().to_vec())
    }

    /// `src/lib.rs:41 First` for each comment.
    fn read(&self) -> Vec<String> {
        self.comments()
            .iter()
            .map(|c| format!("{} {}", c.place(), c.body))
            .collect()
    }

    fn id(&self, body: &str) -> String {
        let all = self.comments();
        all.iter().find(|c| c.body == body).unwrap().id.clone()
    }

    fn notice(&self) -> String {
        self.workspace
            .read_with(&self.visual, |this, _| this.extras.notice.clone())
    }

    fn scrolled(&self) -> Pixels {
        self.workspace.read_with(&self.visual, |this, _| {
            this.review.scroll.0.borrow().base_handle.offset().y
        })
    }

    fn write_draft(&mut self, text: &str) {
        let text = text.to_owned();
        self.visual.update(|window, cx| {
            self.workspace.update(cx, |this, cx| {
                this.composer
                    .update(cx, |input, cx| input.set_value(text, window, cx))
            })
        });
        self.redraw();
    }

    fn sent(&mut self) -> Option<String> {
        effects(&mut self.commands)
            .into_iter()
            .find_map(|command| match command {
                Command::Act {
                    action: Action::Send(text),
                    ..
                } => Some(text),
                _ => None,
            })
    }

    fn receipt(&mut self, text: &str, error: Option<&str>) {
        self.update(|view| {
            view.sessions.receipt = Some(ActionReceipt {
                number: 1,
                session: "a".into(),
                action: Action::Send(text.into()),
                error: error.map(str::to_owned),
                refusal: None,
                delivered: Default::default(),
            })
        });
    }

    fn update(&mut self, change: impl FnOnce(&mut View)) {
        self.visual.update(|window, cx| {
            self.workspace.update(cx, |this, cx| {
                let mut view = (*this.view).clone();
                change(&mut view);
                this.update_view(Arc::new(view), window, cx);
            })
        });
        self.redraw();
    }

    fn show(&mut self, screen: Screen) {
        self.visual.update(|window, cx| {
            self.workspace
                .update(cx, |this, cx| this.open_feature(screen, window, cx))
        });
        self.redraw();
    }
}

#[gpui::test]
fn a_comment_is_written_beside_the_line_and_listed(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    assert!(!f.shown("review-comments"));
    f.drag(7, 7, Modifiers::default());
    assert!(f.shown("comment-form"));
    assert!(!f.shown("diff-pick"), "the line is not also picked");
    // Nothing written is nothing to save.
    f.keys("ctrl-enter");
    assert!(f.shown("comment-form"));
    f.type_in("First");
    f.click("comment-save");
    assert!(!f.shown("comment-form"));
    assert_eq!(f.read(), ["src/lib.rs:41 First"]);
    assert_eq!(f.comments()[0].code, ["new one"]);
    assert_eq!(f.comments()[0].view, MadeOn::Changed { staged: false });
    assert!(f.shown("review-comments"));
    assert!(f.shown("diff-comment-mark-7"));
    // The mark opens it again: changed, then deleted.
    f.click("diff-comment-mark-7");
    f.type_in(" again");
    f.keys("cmd-enter");
    assert_eq!(f.read(), ["src/lib.rs:41 First again"]);
    f.click("diff-comment-mark-7");
    f.click("comment-delete");
    assert!(f.read().is_empty());
    assert!(!f.shown("review-comments"));
}

#[gpui::test]
fn a_range_stays_on_the_side_it_began_on(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    // From an added line over everything: the new side only.
    f.comment(7, 10, "added");
    assert_eq!(f.comments()[0].side, Side::New);
    assert_eq!(f.comments()[0].lines, (41, 44));
    assert_eq!(
        f.comments()[0].code,
        ["new one", "new two", "new three", "end"]
    );
    // From a removed line down into the added ones: it ends with the removed.
    f.comment(5, 9, "removed");
    let removed = f.comments().into_iter().find(|c| c.body == "removed");
    let removed = removed.unwrap();
    assert_eq!((removed.side, removed.lines), (Side::Old, (41, 42)));
    assert_eq!(removed.code, ["old one", "old two"]);
}

#[gpui::test]
fn shift_click_extends_the_range(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    // While the editor is open, keeping what was typed.
    f.drag(7, 7, Modifiers::default());
    f.type_in("Both");
    f.drag(9, 9, SHIFT);
    f.type_in(" of these");
    f.keys("ctrl-enter");
    assert_eq!(f.read(), ["src/lib.rs:41-43 Both of these"]);
    // Or from a picked line.
    f.workspace.update(&mut f.visual, |this, cx| {
        this.change_comments_for_tests(Vec::clear);
        cx.notify();
    });
    let row = bounds_of(&mut f.visual, "diff-line-7");
    f.visual.simulate_click(
        gpui::point(row.left() + px(140.), row.center().y),
        Modifiers::default(),
    );
    assert!(f.shown("diff-pick"));
    f.drag(8, 8, SHIFT);
    f.type_in("Two");
    f.keys("ctrl-enter");
    assert_eq!(f.read(), ["src/lib.rs:41-42 Two"]);
}

#[gpui::test]
fn picked_lines_offer_a_comment_beside_a_quote(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    let row = bounds_of(&mut f.visual, "diff-line-5");
    f.visual.simulate_click(
        gpui::point(row.left() + px(140.), row.center().y),
        Modifiers::default(),
    );
    assert!(f.shown("diff-pick-quote"));
    f.click("diff-pick-comment");
    assert!(!f.shown("diff-pick"));
    f.type_in("Why?");
    f.keys("ctrl-enter");
    assert_eq!(f.read(), ["src/lib.rs:41 (removed line) Why?"]);
}

#[gpui::test]
fn closing_the_editor_asks_before_losing_words(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    f.drag(7, 7, Modifiers::default());
    f.keys("escape");
    assert!(!f.shown("comment-form"), "nothing to lose");
    f.drag(7, 7, Modifiers::default());
    f.type_in("Kept");
    f.keys("escape");
    assert!(f.shown("comment-asking"));
    f.click("comment-keep");
    assert!(!f.shown("comment-asking"));
    // The keyboard is back in it.
    f.type_in(" on");
    // A press elsewhere asks too, and does nothing else.
    let elsewhere = bounds_of(&mut f.visual, "diff-line-4").center();
    f.visual.simulate_click(elsewhere, Modifiers::default());
    assert!(f.shown("comment-asking"));
    assert!(!f.shown("diff-pick"));
    f.click("comment-discard");
    assert!(!f.shown("comment-form"));
    assert!(f.read().is_empty());
    // An unchanged saved comment just closes.
    f.comment(7, 7, "Saved");
    f.click("diff-comment-mark-7");
    f.keys("escape");
    assert!(!f.shown("comment-form"));
    assert_eq!(f.read(), ["src/lib.rs:41 Saved"]);
}

#[gpui::test]
fn comments_go_with_the_next_message_as_one_card(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    f.comment(5, 5, "Why remove it?");
    f.comment(7, 8, "Name these.");
    effects(&mut f.commands);
    f.click("review-comments-send");
    assert_eq!(f.sent(), None, "attaching sends nothing");
    f.workspace.read_with(&f.visual, |this, _| {
        assert_eq!(this.screen, Screen::Conversation);
        assert_eq!(this.draft_comments("a").len(), 2);
    });
    let composer = bounds_of(&mut f.visual, "chat-composer");
    let card = bounds_of(&mut f.visual, "draft-comments");
    assert!(composer.contains(&card.center()));
    // One card: taken off as one, or one comment at a time.
    f.click("remove-draft-comments");
    assert!(!f.shown("draft-comments"));
    f.show(Screen::Changes);
    assert_eq!(f.comments().len(), 2, "they stay in Changes");
    f.click("review-comments-send");
    f.click("draft-comments-open");
    f.click("remove-draft-comment-0");
    f.write_draft("Please fix.");
    f.keys("ctrl-enter");
    let sent = f.sent().expect("it is sent");
    assert_eq!(
        sent,
        "Review comments (1), in uncommitted changes:\n\n\
         - src/lib.rs:41-42\n  > new one\n  > new two\n\n  Name these.\n\n\
         Line numbers are from when these comments were written. \
         If the code has moved, find it by the quoted lines.\n\nPlease fix."
    );
    // Accepted: sent, dimmed, and no longer waiting.
    f.receipt(&sent, None);
    assert!(!f.shown("draft-comments"));
    f.show(Screen::Changes);
    let sent_at: Vec<bool> = f.comments().iter().map(|c| c.sent_at.is_some()).collect();
    assert_eq!(sent_at, [false, true]);
    f.click("review-comments-clear");
    assert_eq!(f.read(), ["src/lib.rs:41 (removed line) Why remove it?"]);
}

#[gpui::test]
fn a_refused_send_keeps_its_comments(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    f.comment(7, 7, "Name it.");
    f.click("review-comments-send");
    // Comments alone are a message.
    effects(&mut f.commands);
    f.keys("ctrl-enter");
    let sent = f.sent().expect("it is sent");
    f.receipt(&sent, Some("Disconnected; outcome unknown"));
    assert!(f.shown("draft-comments"));
    f.workspace.read_with(&f.visual, |this, _| {
        assert_eq!(this.draft_comments("a").len(), 1)
    });
    assert!(f.comments().iter().all(|c| c.sent_at.is_none()));
}

#[gpui::test]
fn a_comment_rewritten_after_it_was_sent_waits_again(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    f.comment(7, 7, "Name it.");
    f.click("review-comments-send");
    effects(&mut f.commands);
    f.keys("ctrl-enter");
    let sent = f.sent().unwrap();
    f.receipt(&sent, None);
    f.show(Screen::Changes);
    assert!(f.comments()[0].sent_at.is_some());
    f.click("diff-comment-mark-7");
    f.type_in(" Please.");
    f.keys("ctrl-enter");
    assert_eq!(f.comments()[0].body, "Name it. Please.");
    assert_eq!(f.comments()[0].sent_at, None);
}

#[gpui::test]
fn a_sent_message_shows_its_comments_as_a_card(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    f.comment(7, 7, "Look at [Image: /tmp/nope.png] first.");
    f.click("review-comments-send");
    effects(&mut f.commands);
    f.keys("ctrl-enter");
    let sent = f.sent().unwrap();
    f.receipt(&sent, None);
    f.update(|view| {
        view.conversation.transcript.snapshot(ConversationSnapshot {
            seq: 1,
            first_seq: 1,
            items: vec![Item {
                kind: "user_message".into(),
                text: sent.clone(),
                ..Default::default()
            }],
        })
    });
    assert!(f.shown("message-comments"));
    let open = bounds_of(&mut f.visual, "message-comments").size.height;
    f.click("message-comments-open");
    let folded = bounds_of(&mut f.visual, "message-comments").size.height;
    assert!(folded < open, "{folded:?} {open:?}");
}

#[gpui::test]
fn each_session_has_its_own_comments_and_unsaved_words(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    f.comment(7, 7, "For Alpha");
    f.drag(9, 9, Modifiers::default());
    f.type_in("half");
    let select = |f: &mut Fixture, id: &'static str| {
        f.update(|view| {
            let roster = Arc::make_mut(&mut view.sessions.roster);
            roster[1].cwd = CWD.into();
            view.sessions.selected = Some(id.into());
        });
        f.show(Screen::Changes);
    };
    select(&mut f, "b");
    assert!(f.read().is_empty());
    assert!(!f.shown("comment-form"));
    assert!(!f.shown("diff-comment-mark-7"));
    f.comment(8, 8, "For Beta");
    select(&mut f, "a");
    assert_eq!(f.read(), ["src/lib.rs:41 For Alpha"]);
    assert!(
        f.shown("comment-form"),
        "the half-written one is still open"
    );
    f.click("comment-save");
    assert_eq!(f.read(), ["src/lib.rs:41 For Alpha", "src/lib.rs:43 half"]);
    // A deleted session's comments go with it.
    f.workspace
        .update(&mut f.visual, |this, _| this.forget_review_comments("b"));
    select(&mut f, "b");
    assert!(f.read().is_empty());
}

#[gpui::test]
fn comments_survive_a_restart(cx: &mut TestAppContext) {
    let folder = std::env::temp_dir().join(format!("wks-comments-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let settings = folder.join("native.json");
    {
        let mut f = Fixture::kept_in(cx, HUNK, Some(settings.clone()));
        f.comment(7, 7, "Kept");
    }
    let mut f = Fixture::kept_in(cx, HUNK, Some(settings));
    assert_eq!(f.read(), ["src/lib.rs:41 Kept"]);
    assert!(f.shown("diff-comment-mark-7"));
    std::fs::remove_dir_all(folder).unwrap();
}

#[gpui::test]
fn a_new_diff_moves_a_comment_or_marks_it_outdated(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    f.comment(8, 8, "Second");
    // Two lines came in above.
    f.diff("@@ -40,4 +40,7 @@\n keep\n+a\n+b\n-old one\n-old two\n+new one\n+new two\n+new three\n end\n");
    assert_eq!(f.read(), ["src/lib.rs:44 Second"]);
    assert!(f.shown("diff-comment-mark-10"));
    // The line is gone.
    f.diff("@@ -40,4 +40,3 @@\n keep\n-old one\n-old two\n+new one\n end\n");
    assert!(f.comments()[0].outdated);
    assert!(f.shown("comment-outdated"));
    // Its row still opens it.
    let row = format!("comment-row-{}", f.id("Second"));
    f.click(&row);
    assert!(f.shown("comment-form"));
    f.keys("escape");
    // It came back.
    f.diff(HUNK);
    assert!(!f.comments()[0].outdated);
    assert!(f.shown("diff-comment-mark-8"));
    // The file has no changes left.
    f.status(&["other.rs"]);
    assert!(f.comments()[0].outdated);
}

/// `lines` added lines.
fn long(lines: usize) -> String {
    let body: String = (0..lines).map(|n| format!("+line {n}\n")).collect();
    format!("@@ -0,0 +1,{lines} @@\n{body}")
}

#[gpui::test]
fn the_list_goes_to_the_line_and_a_refresh_stays_there(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, &long(400));
    f.comment(5, 5, "Top");
    let at = f.visual.debug_bounds("review-diff").unwrap().center();
    f.visual.simulate_event(gpui::ScrollWheelEvent {
        position: at,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-4000.))),
        ..Default::default()
    });
    f.redraw();
    let place = f.scrolled();
    assert!(place < px(-3000.), "{place:?}");
    // The turn ends: the same file is read again.
    f.status(&[FILE]);
    f.diff(&long(410));
    assert_eq!(f.scrolled(), place);
    assert_eq!(f.read(), ["src/lib.rs:2 Top"]);
    let row = format!("comment-row-{}", f.id("Top"));
    f.click(&row);
    f.redraw();
    assert_eq!(f.scrolled(), px(0.));
    assert!(f.shown("diff-comment-mark-5"));
    // It went once: scrolling away and reading again stays put.
    f.visual.simulate_event(gpui::ScrollWheelEvent {
        position: at,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-4000.))),
        ..Default::default()
    });
    f.redraw();
    f.diff(&long(420));
    assert_eq!(f.scrolled(), place);
}

/// A file with both sides changed shows one of them; a comment on the other
/// switches to it, then goes to the line.
#[gpui::test]
fn the_list_switches_between_unstaged_and_staged(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    f.answer(
        WorkspaceRequest::Changes { cwd: CWD.into() },
        serde_json::json!({"branch": "main", "root": CWD,
            "files": [{"path": FILE, "staged": "M", "unstaged": "M"}]}),
    );
    f.diff(HUNK);
    f.comment(7, 7, "Unstaged");
    let one = f.comments()[0].clone();
    f.workspace.update(&mut f.visual, |this, _| {
        this.change_comments_for_tests(|all| {
            all.push(LineComment {
                id: "staged".into(),
                view: MadeOn::Changed { staged: true },
                lines: (300, 300),
                code: vec!["line 299".into()],
                ..one
            })
        })
    });
    f.click("comment-row-staged");
    f.redraw();
    assert_eq!(f.scrolled(), px(0.), "its diff is not here yet");
    let staged = long(400);
    f.answer(
        WorkspaceRequest::Diff {
            cwd: CWD.into(),
            path: FILE.into(),
            old_path: None,
            staged: true,
            untracked: false,
        },
        serde_json::json!({"diff": format!(
            "diff --git a/{FILE} b/{FILE}\n--- a/{FILE}\n+++ b/{FILE}\n{staged}")}),
    );
    f.redraw();
    assert!(f.scrolled() < px(-4000.), "{:?}", f.scrolled());
    assert!(f.comments().iter().all(|c| !c.outdated));
}

#[gpui::test]
fn without_a_session_to_send_to_they_are_copied(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    f.update(|view| view.sessions.selected = None);
    f.visual.update(|_, cx| {
        f.workspace.update(cx, |this, cx| {
            this.open_review(CWD, cx);
            this.screen = Screen::Changes;
        })
    });
    f.status(&[FILE]);
    f.diff(HUNK);
    f.comment(7, 7, "Copy me");
    f.click("review-comments-send");
    let text = f
        .visual
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap();
    assert!(text.contains("src/lib.rs:41"), "{text}");
    assert!(text.contains("\n  Copy me\n"), "{text}");
    assert_eq!(f.notice(), "Copied 1 review comment.");
    assert_eq!(f.sent(), None);
}

#[gpui::test]
fn fifty_may_wait_and_a_message_has_a_size(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, HUNK);
    f.comment(7, 7, "One");
    let one = f.comments()[0].clone();
    f.workspace.update(&mut f.visual, |this, _| {
        this.change_comments_for_tests(|all| {
            all.clear();
            all.extend((0..MAX_UNSENT).map(|n| LineComment {
                id: format!("c{n}"),
                body: "x".repeat(3_000),
                ..one.clone()
            }))
        })
    });
    f.drag(8, 8, Modifiers::default());
    assert!(!f.shown("comment-form"));
    assert!(f.notice().contains("50 comments"), "{}", f.notice());
    f.click("review-comments-send");
    assert!(f.shown("draft-comments-long"));
    effects(&mut f.commands);
    f.keys("ctrl-enter");
    assert_eq!(f.sent(), None);
    assert!(f.notice().starts_with("Too long to send"), "{}", f.notice());
}
