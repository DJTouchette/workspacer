//! A chat beside the window's first one: what it does itself, what it leaves
//! to the window's workspace.
use super::*;
use crate::ui::sessions::sent::SentDraft;
use std::collections::BTreeSet;
use wks_native::shell::ui_requests::{Intent, Request};

/// Draws the side chat, inside the actions of the window's workspace when
/// `around` is set, the way the window's shell will be around it.
struct Host {
    owner: Entity<Workspace>,
    chat: Entity<Workspace>,
    around: bool,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = div().size_full();
        let shell = if self.around {
            self.owner
                .update(cx, |owner, cx| owner.chat_keys(shell, cx))
        } else {
            shell
        };
        shell.child(self.chat.clone())
    }
}

struct Side {
    owner: Entity<Workspace>,
    chat: Entity<Workspace>,
    owner_commands: tokio::sync::mpsc::Receiver<Command>,
    chat_commands: tokio::sync::mpsc::Receiver<Command>,
    // Held so the controllers' channels stay open.
    _updates: [tokio::sync::watch::Sender<Arc<View>>; 2],
}

/// The window's workspace, on session "a", and a side chat on "b". `path` is
/// where the window keeps its settings.
fn side(
    cx: &mut TestAppContext,
    path: Option<std::path::PathBuf>,
    around: bool,
) -> (Side, VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        bind_keys(cx);
    });
    let mut made = None;
    let window = cx.add_window(|window, cx| {
        let (controller, owner_commands, first) = Controller::test_channels();
        let owner = cx.new(|cx| {
            let mut owner = Workspace::new(controller, false, window, cx);
            let settings = wks_native::shell::navigation::Settings {
                reduce_motion: true,
                simplified_chat: false,
                ..Default::default()
            };
            owner.configure_settings(settings, path, "hub".into(), window, cx);
            owner
        });
        let (controller, chat_commands, second) = Controller::test_channels();
        let shared = owner.read(cx).shared();
        let chat =
            cx.new(|cx| Workspace::new_side_chat(&owner, shared, controller, false, window, cx));
        owner.update(cx, |owner, cx| owner.adopt_side_chat(&chat, cx));
        for (workspace, id) in [(&owner, "a"), (&chat, "b")] {
            workspace.update(cx, |this, cx| {
                this.update_view(Arc::new(state(id)), window, cx)
            });
        }
        let host = cx.new(|_| Host {
            owner: owner.clone(),
            chat: chat.clone(),
            around,
        });
        made = Some(Side {
            owner,
            chat,
            owner_commands,
            chat_commands,
            _updates: [first, second],
        });
        Root::new(host, window, cx)
    });
    let visual = VisualTestContext::from_window(window.into(), cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    visual.run_until_parked();
    let mut side = made.unwrap();
    while side.owner_commands.try_recv().is_ok() {}
    while side.chat_commands.try_recv().is_ok() {}
    (side, visual)
}

/// Handled by every chat, for the session it shows.
const CHAT: &[&str] = &[
    "SendMessage",
    "ComposerEnter",
    "SendNow",
    "QueueMessage",
    "SlashUp",
    "SlashDown",
    "SlashAccept",
    "SlashEnter",
    "SlashClose",
    "RefUp",
    "RefDown",
    "RefAccept",
    "RefEnter",
    "RefClose",
    "AllowPending",
    "DenyPending",
    "FocusComposer",
    "QuoteSelection",
    "NormalMode",
    "ShowConversation",
    "ShowChanges",
    "ShowSessionDetails",
    "ShowModel",
    "PageUp",
    "PageDown",
    "OpenEditor",
    "SearchProject",
    "ToggleTerminal",
    "FindInChat",
    "FindOlder",
    "FindNewer",
];

/// Handled by the window's own workspace, wherever the keyboard is.
const WINDOW: &[&str] = &[
    "CreateSession",
    "NextSession",
    "PreviousSession",
    "NextWaiting",
    "Refresh",
    "ShowProjects",
    "ShowSettings",
    "ShowHistory",
    "ShowSetup",
    "ShowDesignSystem",
    "ShowJobs",
    "ShowHosts",
    "ShowTickets",
    "ShowPullRequests",
    "ShowServers",
    "Search",
    "OpenProject",
    "FirstItem",
    "LastItem",
    "CycleTheme",
    "ToggleVim",
    "CycleProvider",
    "ZoomIn",
    "ZoomOut",
    "ZoomReset",
    "ToggleBrowser",
    "SwitchSession",
    "SearchEnter",
    "OpenBeside",
    "PreviousChat",
    "NextChat",
    "CloseChat",
];

/// Handled by the card, menu or viewer that is open, or by the app itself.
const ELSEWHERE: &[&str] = &[
    "CommentSave",
    "CommentClose",
    "ModelMenuClose",
    "QueueEditSave",
    "QueueEditCancel",
    "SubmitAsyncAnswers",
    "SubmitAnswers",
    "AnswerEnter",
    "ViewerTab",
    "DialogTab",
    "DialogTabBack",
    "ViewerToggleSource",
    "ViewerFind",
    "ViewerSave",
    "PickCancel",
    "Quit",
];

fn names(of: &[&[&'static str]]) -> BTreeSet<String> {
    of.concat().into_iter().map(str::to_owned).collect()
}

/// The app's own actions a focused `workspace` would take.
fn taken(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) -> BTreeSet<String> {
    visual.update(|window, cx| window.focus(&workspace.read(cx).focus));
    visual.run_until_parked();
    visual.update(|window, cx| {
        window
            .available_actions(cx)
            .iter()
            .filter_map(|action| action.name().strip_prefix("native::").map(str::to_owned))
            .filter(|name| name != "Quit")
            .collect()
    })
}

/// A new action has to be put on one of the lists: a side chat's keys must
/// never quietly do nothing, or act on the first chat.
#[gpui::test]
fn every_action_belongs_to_a_chat_or_to_the_window(cx: &mut TestAppContext) {
    let (side, mut visual) = side(cx, None, false);
    let all: BTreeSet<String> = visual.update(|_, cx| {
        cx.all_action_names()
            .iter()
            .filter_map(|name| name.strip_prefix("native::").map(str::to_owned))
            .collect()
    });
    assert_eq!(all, names(&[CHAT, WINDOW, ELSEWHERE]));
    assert_eq!(all.len(), CHAT.len() + WINDOW.len() + ELSEWHERE.len());
    assert_eq!(taken(&side.chat, &mut visual), names(&[CHAT]));
}

#[gpui::test]
fn the_window_takes_every_chat_and_window_action(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    assert_eq!(taken(&workspace, &mut visual), names(&[CHAT, WINDOW]));
}

/// A key the side chat passes on goes to its text field, never to the first
/// chat, whose draft stays unsent.
#[gpui::test]
fn a_key_a_side_chat_passes_on_never_reaches_the_first_chat(cx: &mut TestAppContext) {
    let (mut side, mut visual) = side(cx, None, true);
    visual.update(|window, cx| {
        side.owner.update(cx, |this, cx| {
            // At work, so Tab there would queue its draft.
            let mut busy = state("a");
            Arc::make_mut(&mut busy.sessions.roster)[0].mode = Some("responding".into());
            this.update_view(Arc::new(busy), window, cx);
            this.settings.enter_sends = true;
            this.composer
                .update(cx, |input, cx| input.set_value("for a", window, cx));
            cx.notify();
        });
        side.chat.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.focus(window, cx))
        });
    });
    visual.run_until_parked();
    // Nothing to send in the side chat, nothing to queue or to complete.
    for keys in ["enter", "tab", "ctrl-enter", "up", "escape"] {
        visual.simulate_keystrokes(keys);
    }
    let sent = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        std::iter::from_fn(|| commands.try_effect().ok())
            .filter_map(|command| match command {
                Command::Act { session, .. } => Some(session.to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(sent(&mut side.owner_commands).is_empty());
    assert!(sent(&mut side.chat_commands).is_empty());
    // What is typed in the side chat goes to its own session.
    visual.update(|window, cx| {
        side.chat.update(cx, |this, cx| {
            this.composer.update(cx, |input, cx| {
                input.set_value("for b", window, cx);
                input.focus(window, cx)
            })
        })
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    assert_eq!(sent(&mut side.chat_commands), ["b"]);
    assert!(sent(&mut side.owner_commands).is_empty());
    side.owner.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value().as_ref(), "for a")
    });
}

#[gpui::test]
fn a_side_chat_names_sessions_in_its_own_draft(cx: &mut TestAppContext) {
    let (side, mut visual) = side(cx, None, true);
    visual.simulate_resize(size(px(1200.), px(800.)));
    visual.update(|window, cx| {
        side.chat.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.focus(window, cx))
        })
    });
    visual.run_until_parked();
    // Its own session is "b": "a" is another one here.
    visual.simulate_input("As in @alph");
    visual.simulate_keystrokes("down");
    visual.simulate_keystrokes("tab");
    side.chat.read_with(&visual, |this, cx| {
        let draft = this.composer.read(cx).value().to_string();
        assert_eq!(draft, "As in session \"Alpha\" ");
        assert_eq!(this.draft_refs(cx).len(), 1);
        assert!(this.attachment_text("b", &draft).contains("id a)"));
    });
    side.owner.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value().as_ref(), "");
        assert!(!this.unsent().picked.contains_key("a"));
    });
}

/// Ctrl+F in a side chat looks through that chat, and closing its bar leaves
/// the words another chat marked.
#[gpui::test]
fn a_side_chat_has_its_own_find_bar(cx: &mut TestAppContext) {
    use gpui_component::text::TextMarks;
    let (side, mut visual) = side(cx, None, true);
    visual.update(|window, cx| {
        side.chat.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.focus(window, cx))
        })
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("ctrl-f");
    visual.run_until_parked();
    assert!(visual.debug_bounds("find-bar").is_some());
    let painted: std::rc::Rc<std::cell::RefCell<_>> = Default::default();
    visual.update(|_, cx| {
        cx.set_global(TextMarks {
            find: std::rc::Rc::new(|_| Vec::new()),
            background: gpui::red(),
            painted: painted.clone(),
        })
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    visual.update(|window, _| window.clear_debug_bounds());
    side.chat.update(&mut visual, |_, cx| cx.notify());
    visual.run_until_parked();
    assert!(visual.debug_bounds("find-bar").is_none());
    visual.update(|_, cx| {
        let marks = cx.global::<TextMarks>();
        assert!(std::rc::Rc::ptr_eq(&marks.painted, &painted));
    });
}

/// Settings are the window's: a side chat follows them, and one it changes is
/// saved there, once, with everything else in the file kept.
#[gpui::test]
fn a_side_chat_follows_the_windows_settings_and_saves_none(cx: &mut TestAppContext) {
    let path = std::env::temp_dir().join(format!("native-side-chat-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let (side, mut visual) = side(cx, Some(path.clone()), false);
    visual.update(|window, cx| {
        side.owner.update(cx, |this, cx| {
            this.set_appearance(Appearance::ALL[1], window, cx);
            this.settings.text_size = 18;
            cx.notify();
        })
    });
    visual.run_until_parked();
    side.chat.read_with(&visual, |this, _| {
        assert_eq!(this.appearance, Appearance::ALL[1]);
        assert_eq!(this.settings.text_size, 18);
        assert_eq!(this.project_scope, "hub");
    });
    assert!(!path.exists());
    side.chat.update(&mut visual, |this, cx| {
        this.settings.tool_rail = !this.settings.tool_rail;
        this.save_settings(cx);
    });
    visual.run_until_parked();
    let rail = side
        .chat
        .read_with(&visual, |this, _| this.settings.tool_rail);
    side.owner.read_with(&visual, |this, _| {
        assert_eq!(this.settings.tool_rail, rail);
        assert_eq!(this.settings.text_size, 18);
    });
    assert!(path.exists());
    // Closing it writes nothing: the window may have changed them since.
    std::fs::remove_file(&path).unwrap();
    let Side { chat, owner, .. } = side;
    visual.update(|window, cx| {
        let empty = cx.new(|_| Empty);
        window.replace_root(cx, |window, cx| Root::new(empty, window, cx));
    });
    let gone = chat.downgrade();
    drop(chat);
    visual.run_until_parked();
    assert!(gone.upgrade().is_none(), "the side chat is closed");
    assert!(!path.exists());
    drop(owner);
}

struct Empty;
impl Render for Empty {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Pages about its session are its own; every other page, and New session,
/// are the window's.
#[gpui::test]
fn a_side_chat_leaves_the_windows_pages_to_the_window(cx: &mut TestAppContext) {
    let (side, mut visual) = side(cx, None, false);
    let screens = |visual: &VisualTestContext| {
        [&side.owner, &side.chat].map(|w| w.read_with(visual, |this, _| this.screen))
    };
    let mut open = |screen: Screen| {
        visual.update(|window, cx| {
            side.chat
                .update(cx, |this, cx| this.open_feature(screen, window, cx))
        });
        visual.run_until_parked();
        screens(&visual)
    };
    assert_eq!(
        open(Screen::Session),
        [Screen::Conversation, Screen::Session]
    );
    assert_eq!(open(Screen::Jobs), [Screen::Jobs, Screen::Session]);
    assert_eq!(
        open(Screen::Conversation),
        [Screen::Jobs, Screen::Conversation]
    );
    visual.update(|window, cx| {
        side.chat
            .update(cx, |this, cx| this.show_new_session(window, cx))
    });
    visual.run_until_parked();
    assert!(side.owner.read_with(&visual, |this, _| this.new_session));
    assert!(!side.chat.read_with(&visual, |this, _| this.new_session));
}

/// The hub's requests to the app and its alerts are answered once, by the
/// window.
#[gpui::test]
fn a_side_chat_answers_no_request_to_the_app(cx: &mut TestAppContext) {
    let (mut side, mut visual) = side(cx, None, false);
    let asked = |id: &str| {
        let mut view = state(id);
        view.shell.ui_requests = vec![Request {
            number: 1,
            intent: Intent::OpenGuide,
            payload: serde_json::Value::Null,
        }];
        // A session that now waits for the user, with the window behind.
        Arc::make_mut(&mut view.sessions.roster)[0].approval =
            Some(wks_native::wire::dto::session::approval(
                &serde_json::json!({"toolName": "Bash", "toolInput": {"command": "ls"}}),
            ));
        Arc::new(view)
    };
    features::POSTED_ALERTS.take();
    visual.deactivate_window();
    visual.update(|window, cx| {
        for (workspace, id) in [(&side.owner, "a"), (&side.chat, "b")] {
            workspace.update(cx, |this, cx| this.update_view(asked(id), window, cx));
        }
    });
    visual.run_until_parked();
    let consumed = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|c| matches!(c, Command::ConsumeUiRequest(_)))
            .count()
    };
    assert_eq!(consumed(&mut side.owner_commands), 1);
    assert_eq!(consumed(&mut side.chat_commands), 0);
    assert_eq!(features::POSTED_ALERTS.take().len(), 1);
    side.chat.read_with(&visual, |this, _| {
        assert!(this.extras.open_alerts.is_empty());
        assert!(this.away_timer.is_none());
    });
}

/// One of them writes down when a session's turns ended, never both: the one
/// that shows it.
#[gpui::test]
fn the_turns_of_a_session_are_kept_once(cx: &mut TestAppContext) {
    let (side, visual) = side(cx, None, false);
    let keeps = |workspace: &Entity<Workspace>, id: &str| {
        workspace.read_with(&visual, |this, cx| this.keeps_turns_of(id, &this.view, cx))
    };
    assert!(keeps(&side.owner, "a") && !keeps(&side.chat, "a"));
    assert!(keeps(&side.chat, "b") && !keeps(&side.owner, "b"));
}

/// The comments a session's next message carries go with it to another chat.
#[gpui::test]
fn attached_comments_follow_their_session(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("wks-side-attached-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (side, mut visual) = side(cx, Some(dir.join("settings.json")), false);
    let mut comments = wks_native::dev::fixture_hub::review_comments().into_values();
    let mut one = comments.next().unwrap().remove(0);
    one.sent_at = None;
    side.chat.update(&mut visual, |this, _| {
        this.change_comments("b", |all| all.push(one.clone()));
        this.comments_back("b", std::slice::from_ref(&one));
        assert_eq!(this.draft_comments("b").len(), 1);
    });
    visual.update(|window, cx| {
        side.owner.update(cx, |this, cx| {
            this.update_view(Arc::new(state("b")), window, cx);
            assert_eq!(this.draft_comments("b").len(), 1);
        })
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Comments on a diff are kept in one place for every chat of the window, so
/// what one sent the other does not offer again.
#[gpui::test]
fn a_side_chat_keeps_review_comments_where_the_window_does(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("wks-side-comments-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (side, mut visual) = side(cx, Some(dir.join("settings.json")), false);
    let one = wks_native::dev::fixture_hub::review_comments()
        .into_values()
        .flatten()
        .find(|c| c.sent_at.is_none())
        .unwrap();
    side.chat.update(&mut visual, |this, _| {
        this.change_comments("b", |all| all.push(one.clone()))
    });
    side.owner.update(&mut visual, |this, _| {
        this.sync_review_comments();
        this.change_comments("b", |all| all[0].sent_at = Some(7));
    });
    side.chat.update(&mut visual, |this, _| {
        this.sync_review_comments();
        this.change_comments("b", |all| {
            assert_eq!((all.len(), all[0].sent_at), (1, Some(7)));
        });
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `id`'s view, where `session` has `shell` and those in `ended` are over.
fn with_shell(id: &str, session: &str, shell: Option<&str>, ended: &[&str]) -> Arc<View> {
    use wks_native::sessions::terminal::{Status, Terminal};
    let mut view = state(id);
    view.sessions.terminals.insert(
        session.into(),
        Terminal {
            agent: session.into(),
            shell: shell.map(str::to_owned),
            status: match shell {
                Some(_) => Status::Live,
                None => Status::Exited,
            },
            ..Default::default()
        },
    );
    view.sessions.ended_shells = Arc::new(ended.iter().map(|id| (*id).to_owned()).collect());
    Arc::new(view)
}

/// The shells and endings last told to a connection since the last look, and
/// how often it was told.
fn tracked(
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) -> (usize, Vec<(String, String)>, Vec<String>) {
    use wks_native::sessions::terminal::Command as T;
    let mut told = (0, vec![], vec![]);
    while let Ok(command) = commands.try_recv() {
        if let Command::Terminal(T::Track { shells, ended }) = command {
            told = (
                told.0 + 1,
                shells.into_iter().collect(),
                ended.iter().cloned().collect(),
            );
        }
    }
    told
}

/// A shell started, restarted or ended in one chat is known to every other
/// connection of the window, and an old answer never undoes it.
#[gpui::test]
fn every_chat_knows_the_shells_of_the_others(cx: &mut TestAppContext) {
    let (mut side, mut visual) = side(cx, None, false);
    fn show(chat: &Entity<Workspace>, visual: &mut VisualTestContext, view: Arc<View>) {
        visual.update(|window, cx| chat.update(cx, |this, cx| this.update_view(view, window, cx)));
        visual.run_until_parked();
    }
    let list = |shells: &[(&str, &str)]| {
        shells
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect::<Vec<_>>()
    };
    let same = |visual: &VisualTestContext, side: &Side| {
        let owner = side
            .owner
            .read_with(visual, |this, _| this.known_shells().clone());
        side.chat
            .read_with(visual, |this, _| *this.known_shells() == owner)
    };
    let (owner, chat) = (side.owner.clone(), side.chat.clone());
    show(&chat, &mut visual, with_shell("b", "b", Some("s1"), &[]));
    assert_eq!(
        tracked(&mut side.owner_commands),
        (1, list(&[("b", "s1")]), vec![])
    );
    // Restarted there; what the window's connection still says of the shell
    // before is old, whether it lives or has just ended.
    show(
        &chat,
        &mut visual,
        with_shell("b", "b", Some("s2"), &["s1"]),
    );
    assert_eq!(
        tracked(&mut side.owner_commands),
        (1, list(&[("b", "s2")]), vec!["s1".to_owned()])
    );
    show(&owner, &mut visual, with_shell("a", "b", Some("s1"), &[]));
    show(&owner, &mut visual, with_shell("a", "b", None, &["s1"]));
    assert!(same(&visual, &side));
    // Nobody was told anything twice, nor its own news.
    assert_eq!(tracked(&mut side.owner_commands).0, 0);
    assert_eq!(tracked(&mut side.chat_commands).0, 0);
    // One the window started goes the other way.
    show(
        &owner,
        &mut visual,
        with_shell("a", "a", Some("t1"), &["s1"]),
    );
    assert_eq!(
        tracked(&mut side.chat_commands),
        (1, list(&[("a", "t1"), ("b", "s2")]), vec!["s1".to_owned()])
    );
    // Ended, and a late word of it does not bring it back.
    show(
        &chat,
        &mut visual,
        with_shell("b", "b", None, &["s1", "s2"]),
    );
    show(
        &owner,
        &mut visual,
        with_shell("a", "b", Some("s2"), &["s1"]),
    );
    assert_eq!(
        tracked(&mut side.owner_commands),
        (
            1,
            list(&[("a", "t1")]),
            vec!["s1".to_owned(), "s2".to_owned()]
        )
    );
    assert!(same(&visual, &side));
}

/// The folder of a session started from a side chat is recorded by the
/// window's connection, which writes the registry for the whole window.
#[gpui::test]
fn the_window_records_the_folder_a_side_chat_started_in(cx: &mut TestAppContext) {
    let (mut side, mut visual) = side(cx, None, false);
    let touches = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|c| {
                use wks_native::requests::{ContextRequest, WorkspaceRequest};
                matches!(
                    c,
                    Command::Request(ContextRequest::Workspace(
                        WorkspaceRequest::TouchProject { .. }
                    ))
                )
            })
            .count()
    };
    visual.update(|window, cx| {
        side.chat.update(cx, |this, cx| {
            this.touch_project("/work/b".into(), window, cx)
        })
    });
    visual.run_until_parked();
    assert_eq!(touches(&mut side.owner_commands), 1);
    assert_eq!(touches(&mut side.chat_commands), 0);
}

/// The unsent words, quotes and files of a session are the same in every
/// chat: one opened beside shows them, and they are there again after it.
#[gpui::test]
fn what_is_typed_follows_the_session_from_chat_to_chat(cx: &mut TestAppContext) {
    let (side, mut visual) = side(cx, None, false);
    let text = |chat: &Entity<Workspace>, visual: &VisualTestContext| {
        chat.read_with(visual, |this, cx| {
            this.composer.read(cx).value().to_string()
        })
    };
    let type_in =
        |chat: &Entity<Workspace>, visual: &mut VisualTestContext, words: &'static str| {
            visual.update(|window, cx| {
                chat.update(cx, |this, cx| {
                    this.composer
                        .update(cx, |input, cx| input.set_value(words, window, cx));
                    this.keep_drafts_soon(cx);
                })
            });
            visual.run_until_parked();
        };
    let show = |chat: &Entity<Workspace>, visual: &mut VisualTestContext, id: &str| {
        let view = Arc::new(state(id));
        visual.update(|window, cx| chat.update(cx, |this, cx| this.update_view(view, window, cx)));
        visual.run_until_parked();
    };
    type_in(&side.owner, &mut visual, "for a");
    side.owner.update(&mut visual, |this, cx| {
        this.hold_quote("a", "a passage".into(), cx)
    });
    show(&side.owner, &mut visual, "c");
    show(&side.chat, &mut visual, "a");
    assert_eq!(text(&side.chat, &visual), "for a");
    side.chat.read_with(&visual, |this, _| {
        assert_eq!(this.draft_quotes(), ["a passage"]);
    });
    type_in(&side.chat, &mut visual, "for a, more");
    // A send the first chat made of it is answered only now: the composer
    // that still holds the words lets them go, and one with others does not.
    let answer = |was: &'static str, visual: &mut VisualTestContext| {
        let sent = SentDraft::new(was.into(), was.into());
        visual.update(|window, cx| {
            side.owner.update(cx, |this, cx| {
                this.let_sent_draft_go("a", &sent, window, cx)
            })
        });
        visual.run_until_parked();
    };
    answer("something else", &mut visual);
    assert_eq!(text(&side.chat, &visual), "for a, more");
    answer("for a, more", &mut visual);
    assert_eq!(text(&side.chat, &visual), "");
    type_in(&side.chat, &mut visual, "next");
    show(&side.chat, &mut visual, "b");
    show(&side.owner, &mut visual, "a");
    assert_eq!(text(&side.owner, &visual), "next");
}

/// The window writes down what is typed in every chat, a closed one's too.
#[gpui::test]
fn the_window_keeps_what_is_typed_beside_it(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("wks-side-drafts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("native-settings.json");
    let (side, mut visual) = side(cx, Some(path.clone()), false);
    visual.update(|window, cx| {
        side.chat.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("typed beside", window, cx));
            this.keep_drafts_soon(cx);
        })
    });
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(1));
    visual.run_until_parked();
    use wks_native::sessions::kept_drafts as disk;
    let saved = || {
        disk::load(&disk::path(&path, "hub"))
            .get(&disk::draft_key("b"))
            .map(|kept| kept.text.clone())
    };
    assert_eq!(saved().as_deref(), Some("typed beside"));
    // Written at once when the window writes on its way out.
    visual.update(|window, cx| {
        side.chat.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("and more", window, cx));
        })
    });
    side.owner
        .update(&mut visual, |this, cx| this.save_kept_drafts(cx));
    assert_eq!(saved().as_deref(), Some("and more"));
    // Closed together, in whichever order they go: what was typed last is
    // written on the way out.
    visual.update(|window, cx| {
        side.chat.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("the last", window, cx));
        })
    });
    visual.update(|window, _| {
        drop(side);
        window.remove_window();
    });
    visual.run_until_parked();
    assert_eq!(saved().as_deref(), Some("the last"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A resume refused after its session went to another chat: its message comes
/// back there, ahead of what was typed since.
#[gpui::test]
fn a_refused_message_comes_back_in_the_chat_that_shows_it(cx: &mut TestAppContext) {
    let (side, mut visual) = side(cx, None, false);
    for (from, to, session) in [
        (&side.owner, &side.chat, "b"),
        (&side.chat, &side.owner, "a"),
    ] {
        visual.update(|window, cx| {
            to.update(cx, |this, cx| {
                this.composer
                    .update(cx, |input, cx| input.set_value("new", window, cx));
            })
        });
        let sent = SentDraft::new("refused".into(), "refused".into());
        visual.update(|window, cx| {
            from.update(cx, |this, cx| {
                this.restore_sent_draft(session, &sent, window, cx)
            })
        });
        visual.run_until_parked();
        to.read_with(&visual, |this, cx| {
            assert_eq!(this.composer.read(cx).value().as_ref(), "refused\nnew");
            assert_eq!(this.unsent().drafts[session], "refused\nnew");
        });
    }
}

/// The review comments of a message on its way: they are given back in the
/// chat that shows the session, and stay sent when the chat that sent them
/// is closed first.
#[gpui::test]
fn comments_on_their_way_are_every_chats(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("wks-side-sent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (side, mut visual) = side(cx, Some(dir.join("settings.json")), false);
    let mut comments = wks_native::dev::fixture_hub::review_comments().into_values();
    let mut one = comments.next().unwrap().remove(0);
    one.sent_at = None;
    let mut sent = SentDraft::new("look".into(), "look".into());
    sent.comments = vec![one.clone()];
    side.chat.update(&mut visual, |this, _| {
        this.change_comments("b", |all| all.push(one.clone()));
        this.comments_sent("b", &sent.comments);
    });
    let show = |visual: &mut VisualTestContext, id: &str| {
        visual.update(|window, cx| {
            side.owner.update(cx, |this, cx| {
                this.update_view(Arc::new(state(id)), window, cx)
            })
        });
        visual.run_until_parked();
    };
    let attached = |visual: &VisualTestContext| {
        side.owner
            .read_with(visual, |this, _| this.draft_comments("b").len())
    };
    show(&mut visual, "b");
    assert_eq!(attached(&visual), 0);
    visual.update(|window, cx| {
        side.chat.update(cx, |this, cx| {
            this.restore_sent_draft("b", &sent, window, cx)
        })
    });
    visual.run_until_parked();
    assert_eq!(attached(&visual), 1);
    // Closed with it still out.
    show(&mut visual, "a");
    side.chat.update(&mut visual, |this, _| {
        this.extras.resume_out = Some(("b".into(), sent.clone()));
    });
    let chat = side.chat.downgrade();
    let owner = side.owner.clone();
    drop(side);
    visual.update(|window, cx| {
        let empty = cx.new(|_| Empty);
        window.replace_root(cx, |window, cx| Root::new(empty, window, cx));
    });
    visual.run_until_parked();
    assert!(chat.upgrade().is_none());
    visual.update(|window, cx| {
        owner.update(cx, |this, cx| {
            this.update_view(Arc::new(state("b")), window, cx);
            assert_eq!(this.draft_comments("b").len(), 0);
        })
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A question card drawn in one chat and then in another: the answer written
/// last is the one kept, and the first chat reads it back.
#[gpui::test]
fn a_half_written_answer_is_the_same_in_every_chat(cx: &mut TestAppContext) {
    let (side, mut visual) = side(cx, None, false);
    let card = |chat: &Entity<Workspace>, visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            chat.update(cx, |this, cx| {
                this.async_input("a\0item", 0, false, window, cx)
            })
        })
    };
    let show = |chat: &Entity<Workspace>, visual: &mut VisualTestContext, id: &str| {
        let view = Arc::new(state(id));
        visual.update(|window, cx| chat.update(cx, |this, cx| this.update_view(view, window, cx)));
        visual.run_until_parked();
    };
    let write = |input: Entity<InputState>, visual: &mut VisualTestContext, text: &'static str| {
        visual.update(|window, cx| {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        });
        visual.run_until_parked();
    };
    let input = card(&side.owner, &mut visual);
    write(input, &mut visual, "first");
    show(&side.owner, &mut visual, "c");
    show(&side.chat, &mut visual, "a");
    let input = card(&side.chat, &mut visual);
    assert_eq!(
        input.read_with(&visual, |i, _| i.value().to_string()),
        "first"
    );
    write(input, &mut visual, "second");
    // The first chat saves, and changes: what it held is not put back.
    side.owner.update(&mut visual, |this, cx| {
        this.keep_drafts_soon(cx);
        this.save_kept_drafts(cx);
    });
    visual.run_until_parked();
    show(&side.chat, &mut visual, "b");
    show(&side.owner, &mut visual, "a");
    let input = card(&side.owner, &mut visual);
    assert_eq!(
        input.read_with(&visual, |i, _| i.value().to_string()),
        "second"
    );
}

/// Text typed on after a message that is refused, and then resumed with,
/// is still that session's draft once the chat shows another.
#[gpui::test]
fn what_is_typed_after_a_refused_message_is_kept(cx: &mut TestAppContext) {
    use super::kept_sessions::{ENDED, fleet, open_set, refused, session, type_on};
    let (mut side, mut visual) = side(cx, None, false);
    let mut view = fleet(vec![session("b", "stopped"), session("c", "idle")], "b");
    view.sessions.set_open(Some(open_set(&["b"], &["b"])));
    let show = |visual: &mut VisualTestContext, chat: &Entity<Workspace>, view: &View| {
        let view = Arc::new(view.clone());
        visual.update(|window, cx| chat.update(cx, |this, cx| this.update_view(view, window, cx)));
        visual.run_until_parked();
    };
    let chat = side.chat.clone();
    show(&mut visual, &chat, &view);
    super::kept_sessions::send_text(&chat, &mut visual, "hi");
    type_on(&chat, &mut visual, " and more");
    show(&mut visual, &chat, &refused(&view, 1, "b", "hi", ENDED));
    let (_, creates) = super::kept_sessions::sent(&mut side.chat_commands);
    assert_eq!(creates.len(), 1, "resumed with the message");
    let mut other = view.clone();
    other.sessions.selected = Some("c".into());
    show(&mut visual, &chat, &other);
    chat.read_with(&visual, |this, _| {
        assert_eq!(this.unsent().drafts["b"], "hi and more");
    });
}

/// The message of a launch the window let go of comes back in the chat that
/// shows its session, ahead of what is typed there.
#[gpui::test]
fn a_late_launchs_message_comes_back_beside(cx: &mut TestAppContext) {
    let (side, mut visual) = side(cx, None, false);
    visual.update(|window, cx| {
        side.chat.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("then this", window, cx));
        })
    });
    let mut view = state("a");
    view.launch
        .late
        .push(wks_native::launch::state::LateLaunch {
            number: 7,
            session: "b".into(),
            error: None,
            unsent_message: Some("first this".into()),
            cwd: "/work/project".into(),
            label: String::new(),
        });
    visual.update(|window, cx| {
        side.owner.update(cx, |this, cx| {
            this.extras.background.insert(7);
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    side.chat.read_with(&visual, |this, cx| {
        assert_eq!(
            this.composer.read(cx).value().as_ref(),
            "first this\nthen this"
        );
    });
}
