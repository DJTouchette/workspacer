//! What became of a message a stopped session was resumed with, judged only
//! on what the hub reported since it took the resume: a message the agent
//! has is never put back as unread, and one it never read always is.
use super::kept_sessions::*;
use super::*;
use crate::ui::sessions::kept::{RESUME_STOPPED, RESUME_UNSURE};
use crate::ui::sessions::sent::SentDraft;
use std::time::{Duration, Instant};
use wks_native::sessions::state::UNCONFIRMED_AFTER;
use wks_native::wire::dto::session::{SessionPatch, merge_session_row};

/// "a" in `mode`, resumed with "carry on" and echoed by the engine, which
/// says nothing of the provider having read it. Its conversation is read.
fn echoed(mode: &str) -> View {
    let mut view = taken(&fleet(vec![session("a", mode)], "a"), 1, "a");
    read_conversation(&mut view, &[]);
    push_rows(&mut view, &[("You", "carry on")]);
    view
}

/// "a", stopped, resumed from its composer with "carry on".
fn resume(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, before: Session) {
    let mut view = fleet(vec![before], "a");
    read_conversation(&mut view, &[]);
    show(workspace, visual, view);
    send_text(workspace, visual, "carry on");
}

/// The view the receipt comes with: the controller's own Starting patch,
/// laid over the stopped row it holds.
fn starting(before: &Session) -> View {
    let mut row = before.clone();
    merge_session_row(&mut row, &SessionPatch::resume_taken("a".into()).row());
    assert!(!row.stopped() && row.starting());
    let mut view = echoed("stopped");
    view.sessions.roster = Arc::new(vec![row]);
    view
}

fn row(view: &mut View) -> &mut Session {
    &mut Arc::make_mut(&mut view.sessions.roster)[0]
}

/// The roster of `view` came from a read begun `after` from now.
fn read_begun(view: &mut View, host: &str, after: Duration) {
    let at = Instant::now() + after;
    view.sessions.roster_begun.insert(host.into(), at);
}

fn composer(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> String {
    workspace.read_with(visual, |this, cx| {
        this.composer.read(cx).value().to_string()
    })
}

fn notice(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> String {
    workspace.read_with(visual, |this, _| this.extras.notice.clone())
}

/// Still watched, its message neither put back nor called unread.
#[track_caller]
fn unsettled(workspace: &Entity<Workspace>, visual: &VisualTestContext, case: &str) {
    assert_eq!(composer(workspace, visual), "", "{case}");
    assert_eq!(notice(workspace, visual), "", "{case}");
    workspace.read_with(visual, |this, _| {
        assert!(watched(this, "a"), "{case}");
        assert!(this.extras.no_resume.is_empty(), "{case}");
    });
}

/// The app shows the session Starting itself; a roster row from before the
/// resume then says stopped again. Neither is the hub saying that the
/// session it resumed ran and stopped, however long it goes on.
#[gpui::test]
fn a_stale_stopped_row_never_calls_the_message_unread(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let before = session("a", "stopped");
    resume(&workspace, &mut visual, before.clone());
    show(&workspace, &mut visual, starting(&before));
    unsettled(&workspace, &visual, "starting");
    show(&workspace, &mut visual, echoed("stopped"));
    unsettled(&workspace, &visual, "stale");
    // Long after, and still with no newer word from the hub.
    workspace.update(&mut visual, |this, _| {
        let resume = &mut this.extras.resumes[0];
        resume.taken = Instant::now().checked_sub(UNCONFIRMED_AFTER * 2);
    });
    let mut stale = echoed("stopped");
    let then = Instant::now()
        .checked_sub(UNCONFIRMED_AFTER * 3)
        .expect("a clock past three minutes");
    stale.sessions.roster_begun.insert(String::new(), then);
    show(&workspace, &mut visual, stale);
    unsettled(&workspace, &visual, "an old read");
    // It was running all along.
    let mut up = echoed("responding");
    push_rows(&mut up, &[("Assistant", "On it.")]);
    show(&workspace, &mut visual, up);
    workspace.read_with(&visual, |this, _| assert!(!watched(this, "a")));
    assert_eq!(composer(&workspace, &visual), "");
}

/// The hub reported it running, then stopped, and nothing shows the
/// provider read the message: it comes back at once, called unread.
#[gpui::test]
fn a_message_a_stopped_session_never_read_comes_back(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let before = session("a", "stopped");
    resume(&workspace, &mut visual, before.clone());
    show(&workspace, &mut visual, starting(&before));
    show(&workspace, &mut visual, echoed("input"));
    unsettled(&workspace, &visual, "up");
    show(&workspace, &mut visual, echoed("stopped"));
    assert_eq!(composer(&workspace, &visual), "carry on");
    assert_eq!(notice(&workspace, &visual), RESUME_STOPPED);
    workspace.read_with(&visual, |this, _| assert!(!watched(this, "a")));
}

/// A life too short to be seen running: a read of the roster well after the
/// resume that says stopped gives the message back, without a claim that it
/// was not read. One read sooner may still tell of the life before.
#[gpui::test]
fn a_session_never_seen_running_gives_its_message_back_in_time(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let before = session("a", "stopped");
    resume(&workspace, &mut visual, before.clone());
    show(&workspace, &mut visual, starting(&before));
    let mut soon = echoed("stopped");
    read_begun(&mut soon, "", UNCONFIRMED_AFTER / 2);
    show(&workspace, &mut visual, soon);
    unsettled(&workspace, &visual, "read too soon");
    let mut late = echoed("stopped");
    read_begun(&mut late, "", UNCONFIRMED_AFTER);
    show(&workspace, &mut visual, late);
    assert_eq!(composer(&workspace, &visual), "carry on");
    assert_eq!(notice(&workspace, &visual), RESUME_UNSURE);
    workspace.read_with(&visual, |this, _| assert!(!watched(this, "a")));
}

/// Nothing is judged while the hub, or the linked machine the session is on,
/// is out of reach: what is shown is only the last seen.
#[gpui::test]
fn nothing_is_judged_while_disconnected(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let before = session("a", "stopped");
    resume(&workspace, &mut visual, before.clone());
    show(&workspace, &mut visual, starting(&before));
    show(&workspace, &mut visual, echoed("input"));
    let mut lost = echoed("stopped");
    row(&mut lost).status.resume_refused = true;
    lost.shell.connected = false;
    read_begun(&mut lost, "", UNCONFIRMED_AFTER);
    show(&workspace, &mut visual, lost);
    unsettled(&workspace, &visual, "disconnected");
    show(&workspace, &mut visual, echoed("stopped"));
    assert_eq!(composer(&workspace, &visual), "carry on", "back");

    let id = "hub:box/a";
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let linked = |mode: &str, connected: bool| {
        let mut view = taken(&fleet(vec![session(id, mode)], id), 1, id);
        view.sessions.set_open(Some(open_set(&[id], &[])));
        let links = &mut view.topology.peers.links;
        links.entry("box".into()).or_default().connected = connected;
        read_conversation(&mut view, &[]);
        view
    };
    let mut first = linked("stopped", true);
    first.launch.spawn_receipt = None;
    show(&workspace, &mut visual, first);
    send_text(&workspace, &mut visual, "carry on");
    show(&workspace, &mut visual, linked("input", true));
    show(&workspace, &mut visual, linked("stopped", false));
    assert_eq!(composer(&workspace, &visual), "", "link down");
    workspace.read_with(&visual, |this, _| assert!(watched(this, id)));
    show(&workspace, &mut visual, linked("stopped", true));
    assert_eq!(composer(&workspace, &visual), "carry on", "link back");
}

/// The engine's word that a resume was refused, still on the row from the
/// life before: this resume is not that one, until the hub reports the
/// session up without it.
#[gpui::test]
fn the_last_lifes_refusal_is_not_this_ones(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut before = session("a", "stopped");
    before.transport = wks_native::kernel::Transport::Stream;
    before.status.resume_refused = true;
    let mut history = fleet(vec![before.clone()], "a");
    read_conversation(&mut history, &["Done."]);
    show(&workspace, &mut visual, history);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let a = this.view.sessions.roster[0].clone();
            this.open_to_resume(&a, window, cx);
        })
    });
    send_text(&workspace, &mut visual, "carry on");
    let at = |mode: &str, refused: bool| {
        let mut view = echoed(mode);
        *row(&mut view) = before.clone();
        row(&mut view).mode = Some(mode.into());
        row(&mut view).status.resume_refused = refused;
        view
    };
    show(&workspace, &mut visual, starting(&before));
    unsettled(&workspace, &visual, "the patched row keeps the word");
    show(&workspace, &mut visual, at("stopped", true));
    unsettled(&workspace, &visual, "stale");
    show(&workspace, &mut visual, at("input", true));
    unsettled(&workspace, &visual, "up, the word never cleared");
    show(&workspace, &mut visual, at("input", false));
    unsettled(&workspace, &visual, "up, the word cleared");
    show(&workspace, &mut visual, at("input", true));
    workspace.read_with(&visual, |this, _| {
        assert!(this.extras.no_resume.contains("a"));
        assert!(no_conversation_said(this) && !watched(this, "a"));
    });
    assert_eq!(composer(&workspace, &visual), "carry on");
}

/// Whatever a turn leaves under the message says it was read, though it is
/// no reply: a provider without receipts, a compaction, a turn cut short.
/// A driver's notice does not.
#[gpui::test]
fn a_turn_that_ended_without_a_reply_read_the_message(cx: &mut TestAppContext) {
    for (role, text, read) in [
        ("Thinking", "Let me see", true),
        ("Compaction", "Conversation compacted", true),
        ("Command output", "Compacted", true),
        ("Tool result", "ok", true),
        ("Assistant", "⚠️ Error: rate limited\n", true),
        ("Notice", "A setting could not be applied", false),
    ] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        resume(&workspace, &mut visual, session("a", "stopped"));
        let ended = |mode: &str| {
            let mut view = echoed(mode);
            push_rows(&mut view, &[(role, text)]);
            view
        };
        show(&workspace, &mut visual, ended("responding"));
        workspace.read_with(&visual, |this, _| {
            assert!(watched(this, "a"), "{role}: may yet be refused");
        });
        show(&workspace, &mut visual, ended("stopped"));
        let (held, said) = if read {
            ("", "")
        } else {
            ("carry on", RESUME_STOPPED)
        };
        assert_eq!(composer(&workspace, &visual), held, "{role}");
        assert_eq!(notice(&workspace, &visual), said, "{role}");
        workspace.read_with(&visual, |this, _| assert!(!watched(this, "a")));
    }
}

/// A resume that carried only an attachment, a quote or a reference gives
/// it back like words: when its session stopped, and when the hub took the
/// resume but not its message.
#[gpui::test]
fn what_a_message_without_words_carried_comes_back(cx: &mut TestAppContext) {
    for unsent in [false, true] {
        for part in ["attachment", "quote"] {
            let (workspace, mut visual, _commands, _updates) = fixture(cx);
            let mut view = fleet(vec![session("a", "stopped")], "a");
            read_conversation(&mut view, &[]);
            show(&workspace, &mut visual, view.clone());
            workspace.update(&mut visual, |this, _| {
                if part == "quote" {
                    this.extras.quotes.insert("a".into(), vec!["this".into()]);
                } else {
                    let file = ("plan.pdf".into(), "/remote/plan.pdf".into());
                    this.extras.attachments.insert("a".into(), vec![file]);
                }
            });
            send_text(&workspace, &mut visual, "");
            let mut answered = taken(&view, 1, "a");
            row(&mut answered).mode = Some("input".into());
            if unsent {
                let receipt = answered.launch.spawn_receipt.as_mut().unwrap();
                receipt.unsent_message = Some("[File: /remote/plan.pdf]".into());
            }
            show(&workspace, &mut visual, answered.clone());
            let held = |this: &Workspace| {
                let files = this.extras.attachments.get("a").map_or(0, Vec::len);
                files + this.extras.quotes.get("a").map_or(0, Vec::len)
            };
            if !unsent {
                workspace.read_with(&visual, |this, _| assert_eq!(held(this), 0, "sent"));
                row(&mut answered).mode = Some("stopped".into());
                show(&workspace, &mut visual, answered);
                assert_eq!(notice(&workspace, &visual), RESUME_STOPPED);
            }
            workspace.read_with(&visual, |this, _| {
                assert_eq!(held(this), 1, "{part}, unsent {unsent}");
            });
            assert_eq!(composer(&workspace, &visual), "", "{part}: not as markers");
        }
    }
    let mut sent = SentDraft::default();
    let link = wks_native::workspace::references::Choice::pull_request(&Default::default());
    sent.refs.push(link);
    assert!(!sent.is_empty() && SentDraft::default().is_empty());
}

/// The transcript's times are its host's, and so is the session's last
/// activity: only those two are compared, never this machine's clock, which
/// here runs far ahead of the host's. The same words from before the resume
/// are not its message; with nothing to tell them apart, nothing is claimed.
#[gpui::test]
fn an_unread_conversation_is_placed_by_its_own_hosts_clock(cx: &mut TestAppContext) {
    for (case, last_activity, at, reply, held, said) in [
        ("read", Some(1_000), 2_000, false, "", ""),
        ("answered", Some(1_000), 2_000, true, "", ""),
        (
            "from before",
            Some(2_000),
            2_000,
            true,
            "carry on",
            RESUME_STOPPED,
        ),
        ("no telling", None, 2_000, true, "carry on", RESUME_UNSURE),
    ] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        let mut before = session("a", "stopped");
        before.telemetry.last_activity_ms = last_activity;
        let mut unread = fleet(vec![before], "a");
        unread.conversation.loading = true;
        show(&workspace, &mut visual, unread);
        send_text(&workspace, &mut visual, "carry on");
        let shown = |mode: &str| {
            let mut view = echoed(mode);
            if reply {
                push_rows(&mut view, &[("Assistant", "Done.")]);
            }
            for row in view.conversation.transcript.rows.iter_mut() {
                Arc::make_mut(row).timestamp_ms = Some(at);
            }
            view
        };
        show(&workspace, &mut visual, shown("responding"));
        show(&workspace, &mut visual, shown("stopped"));
        assert_eq!(composer(&workspace, &visual), held, "{case}");
        assert_eq!(notice(&workspace, &visual), said, "{case}");
        workspace.read_with(&visual, |this, _| assert!(!watched(this, "a"), "{case}"));
    }
}

/// The hub resumed the session that took this one's place, whose echo was
/// written before the receipt came: it is no older than the resume for that.
#[gpui::test]
fn an_echo_written_before_the_receipt_is_the_resumes(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = paused_by_closing("m");
    let successor = &mut Arc::make_mut(&mut view.sessions.roster)[3];
    successor.mode = Some("stopped".into());
    successor.telemetry.last_activity_ms = Some(1_000);
    show(&workspace, &mut visual, view.clone());
    send_text(&workspace, &mut visual, "carry on");
    let routed = wks_native::sessions::state::Delivered {
        resumed: true,
        went_to: Some("n".into()),
    };
    show(&workspace, &mut visual, delivered(&view, 1, "m", routed));
    for mode in ["responding", "stopped"] {
        let mut there = paused_by_closing("n");
        Arc::make_mut(&mut there.sessions.roster)[3].mode = Some(mode.into());
        push_rows(&mut there, &[("You", "carry on")]);
        for (ix, row) in there.conversation.transcript.rows.iter_mut().enumerate() {
            Arc::make_mut(row).timestamp_ms = Some(900 + 1_000 * ix as i64);
        }
        show(&workspace, &mut visual, there);
    }
    assert_eq!(composer(&workspace, &visual), "");
    assert_ne!(notice(&workspace, &visual), RESUME_STOPPED);
    workspace.read_with(&visual, |this, _| assert!(!watched(this, "n")));
}

/// A message the hub routed to the session that took this one's place, which
/// has ended: the notice names that one and opens it, ready to be resumed.
/// From a hub that does not say, it reads as before.
#[gpui::test]
fn a_refusal_from_a_successor_leads_to_it(cx: &mut TestAppContext) {
    for says in [true, false] {
        let (workspace, mut visual, mut commands, _updates) = fixture(cx);
        visual.simulate_resize(size(px(1200.), px(800.)));
        let mut view = paused_by_closing("m");
        Arc::make_mut(&mut view.sessions.roster)[3].mode = Some("stopped".into());
        show(&workspace, &mut visual, view.clone());
        send_text(&workspace, &mut visual, "carry on");
        let mut answer = refused(&view, 1, "m", "carry on", ENDED);
        let receipt = answer.sessions.receipt.as_mut().unwrap();
        receipt.refusal = Some(wks_native::kernel::refusal::ENDED.into());
        receipt.delivered.went_to = says.then(|| "n".into());
        show(&workspace, &mut visual, answer);
        let (_, creates) = sent(&mut commands);
        assert!(creates.is_empty(), "never resumed from here");
        assert_eq!(composer(&workspace, &visual), "carry on", "draft kept");
        if !says {
            let expected = crate::ui::sessions::kept::RESUME_FROM_HISTORY;
            assert_eq!(notice(&workspace, &visual), expected);
            assert!(visual.debug_bounds("notice-open-session").is_none());
            continue;
        }
        let said = notice(&workspace, &visual);
        assert!(said.starts_with("N took this one's place"), "{said}");
        click(&mut visual, "notice-open-session");
        let opened = std::iter::from_fn(|| commands.try_effect().ok())
            .any(|c| matches!(c, Command::Select(id) if id == "n"));
        assert!(opened);
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.extras.resume_open.as_deref(), Some("n"));
            assert_eq!(this.extras.notice, "");
        });
    }
}

/// A plain session whose message went elsewhere is not resumed in its place.
#[gpui::test]
fn a_message_refused_elsewhere_resumes_nothing_here(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = fleet(vec![session("a", "stopped")], "a");
    view.sessions.set_open(Some(open_set(&["a"], &["a"])));
    read_conversation(&mut view, &["Done."]);
    show(&workspace, &mut visual, view.clone());
    send_text(&workspace, &mut visual, "carry on");
    let mut answer = refused(&view, 1, "a", "carry on", ENDED);
    let receipt = answer.sessions.receipt.as_mut().unwrap();
    receipt.delivered.went_to = Some("gone".into());
    show(&workspace, &mut visual, answer);
    assert!(sent(&mut commands).1.is_empty());
    let said = notice(&workspace, &visual);
    assert!(said.starts_with("The session that took"), "{said}");
    assert_eq!(composer(&workspace, &visual), "carry on");
}

/// Picking a command that only begins like the one on its way replaces that
/// draft: once the hub has it, the picked command stays whole. Picking the
/// same one adds only a space, and leaves nothing to send again.
#[gpui::test]
fn a_command_picked_over_a_waiting_draft_is_not_an_addition(cx: &mut TestAppContext) {
    for (picked, left) in [("/review-all", "/review-all "), ("/review", "")] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        let view = fleet(vec![session("a", "input")], "a");
        show(&workspace, &mut visual, view.clone());
        type_on(&workspace, &mut visual, "/review");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.send(&SendMessage, window, cx))
        });
        visual.run_until_parked();
        assert_eq!(composer(&workspace, &visual), "/review", "waiting");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let command = wks_native::sessions::slash_commands::SlashCommand {
                    insert: picked.into(),
                    ..Default::default()
                };
                this.slash_insert(&command, window, cx);
            })
        });
        visual.run_until_parked();
        let mut answer = refused(&view, 1, "a", "/review", "");
        answer.sessions.receipt.as_mut().unwrap().error = None;
        show(&workspace, &mut visual, answer);
        assert_eq!(composer(&workspace, &visual), left, "{picked}");
    }
}

/// The caret left in one session's composer says nothing of what another's
/// saved draft became while it was away.
#[gpui::test]
fn a_switch_reads_no_addition_into_a_waiting_draft(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let on = |shown: &str| fleet(vec![session("a", "input"), session("b", "input")], shown);
    show(&workspace, &mut visual, on("a"));
    type_on(&workspace, &mut visual, "go");
    visual
        .update(|window, cx| workspace.update(cx, |this, cx| this.send(&SendMessage, window, cx)));
    show(&workspace, &mut visual, on("b"));
    type_on(&workspace, &mut visual, "something longer");
    workspace.update(&mut visual, |this, _| {
        this.drafts.insert("a".into(), "google it".into());
    });
    show(&workspace, &mut visual, on("a"));
    let mut answer = refused(&on("a"), 1, "a", "go", "");
    answer.sessions.receipt.as_mut().unwrap().error = None;
    show(&workspace, &mut visual, answer);
    assert_eq!(composer(&workspace, &visual), "google it");
}
