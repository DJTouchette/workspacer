//! What lies over the chat has the keyboard: no key answers, types or sends
//! behind it, and the chat has its keys back afterwards.
use super::chat_window::move_out;
use super::split::{Fixture, four};
use super::*;
use serde_json::json;

struct Covered {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    _updates: tokio::sync::watch::Sender<Arc<View>>,
}

impl Covered {
    /// A chat that asks for permission, with an unsent message and a
    /// background task, and Vim keys on.
    fn new(cx: &mut TestAppContext, width: f32) -> Self {
        let (workspace, visual, commands, _updates) = fixture(cx);
        let mut this = Self {
            workspace,
            visual,
            commands,
            _updates,
        };
        this.visual.simulate_resize(size(px(width), px(800.)));
        let mut view = state("a");
        let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
        session.provider = "claude".into();
        session.approval = Some(wks_native::wire::dto::session::approval(
            &json!({"toolName": "Bash", "toolInput": {"command": "ls"}}),
        ));
        session.pending_request_id = Some("r1".into());
        session.merge(&json!({"background_tasks": 1, "background_task_list": [
            {"id": "sh1", "taskType": "local_bash", "status": "running",
             "description": "npm run dev", "startedAt": 1, "hasOutput": true, "pid": 4242},
        ]}));
        let now = chrono::Utc::now().timestamp();
        view.usage.settle(
            Some(wks_native::wire::dto::usage::usage_report(
                &json!({"providers": [{"provider": "claude", "accounts": [
                    {"label": "default", "is_default": true, "windows": {"five_hour": {
                        "used_percent": {"state": "ok", "value": 42.0}, "resets_at": now + 3600}}}
                ]}]}),
            )),
            None,
        );
        this.show(view);
        this.update(|this, window, cx| {
            this.settings.vim_navigation = true;
            this.composer
                .update(cx, |input, cx| input.set_value("draft", window, cx));
            window.focus(&this.focus);
        });
        assert!(this.seen("decision-keys"), "they work now");
        std::thread::sleep(crate::ui::conversation::decisions::KEY_GUARD);
        this
    }

    fn update<R>(
        &mut self,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> R {
        let workspace = self.workspace.clone();
        let result = self.visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                cx.notify();
                act(this, window, cx)
            })
        });
        self.redraw();
        result
    }

    fn show(&mut self, view: View) {
        self.update(|this, window, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx)
        });
    }

    fn redraw(&mut self) {
        self.visual.run_until_parked();
        self.visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        self.visual.run_until_parked();
    }

    fn seen(&mut self, selector: &'static str) -> bool {
        self.visual.debug_bounds(selector).is_some()
    }

    fn click(&mut self, selector: &'static str) {
        click(&mut self.visual, selector);
        self.redraw();
    }

    fn press(&mut self, key: &str) {
        press(&mut self.visual, key);
        self.redraw();
    }

    /// Which keys did something to the chat behind.
    fn leaks(&mut self) -> Vec<&'static str> {
        let _ = effects(&mut self.commands);
        let mut leaks = Vec::new();
        for key in [
            "y",
            "x",
            "ctrl-enter",
            "ctrl-shift-enter",
            "j",
            "g c",
            "i",
            "ctrl-l",
        ] {
            self.visual.simulate_keystrokes(key);
            self.redraw();
            if !effects(&mut self.commands).is_empty() {
                leaks.push(key);
            }
            self.visual.simulate_input("z");
            let draft = |this: &Workspace, cx: &App| this.composer.read(cx).value().to_string();
            if self.workspace.read_with(&self.visual, draft) != "draft" {
                leaks.push(key);
                self.update(|this, window, cx| {
                    this.composer
                        .update(cx, |input, cx| input.set_value("draft", window, cx))
                });
            }
        }
        leaks
    }

    /// The keys the chat had before are its own again.
    fn has_its_keys(&mut self) {
        self.update(|this, window, _| window.focus(&this.focus));
        assert!(self.seen("decision-keys"));
        let _ = effects(&mut self.commands);
        self.visual.simulate_keystrokes("y");
        assert!(!effects(&mut self.commands).is_empty());
    }

    /// Tab goes round the controls of what is on top and nowhere else.
    fn tabs_round(&mut self, card: &'static str) {
        let mut stops = Vec::new();
        for key in ["tab", "tab", "tab", "shift-tab", "shift-tab"] {
            self.visual.simulate_keystrokes(key);
            self.redraw();
            assert!(self.seen(card));
            let workspace = self.workspace.clone();
            stops.push(self.visual.update(|window, cx| {
                assert!(workspace.read(cx).extras.cover.holds(window, cx), "{card}");
                window.focused(cx).unwrap()
            }));
        }
        assert!(stops[1] == stops[3] && stops[0] == stops[4], "{card}");
    }

    fn notice(&mut self) {
        let mut view = (*self
            .workspace
            .read_with(&self.visual, |this, _| this.view.clone()))
        .clone();
        view.shell.notice = "Couldn't send the message: the hub refused it".into();
        self.show(view);
    }
}

#[gpui::test]
fn no_key_reaches_the_chat_behind_a_diagnosis(cx: &mut TestAppContext) {
    let mut found = Vec::new();
    // Both notices, from the chat's keys and from the message box, then the
    // log of a background task.
    for (from, typing) in [
        ("diagnose-status", false),
        ("diagnose-status", true),
        ("diagnose-feature", false),
        ("diagnose-feature", true),
        ("task-log-diagnose", false),
        ("task-log-diagnose", true),
    ] {
        let mut ui = Covered::new(cx, 1400.);
        match from {
            "diagnose-status" => ui.notice(),
            "diagnose-feature" => {
                ui.update(|this, _, _| this.extras.notice = "Couldn't open it: it failed".into())
            }
            _ => {
                ui.click("rail-live-tasks");
                ui.click("task-row-sh1");
            }
        }
        if typing {
            ui.update(|this, window, cx| this.focus_editor(window, cx));
        }
        ui.click(from);
        assert!(ui.seen("diagnosis-card"), "{from}");
        found.push((from, typing, ui.leaks()));
        ui.tabs_round("diagnosis-card");
        ui.press("escape");
        assert!(!ui.seen("diagnosis-card"), "{from}");
        // A tasks panel beside the chat stays, and only what is on top went.
        assert_eq!(ui.seen("tasks-panel"), from == "task-log-diagnose");
        ui.has_its_keys();
    }
    assert!(
        found.iter().all(|(.., leaks)| leaks.is_empty()),
        "{found:?}"
    );
}

#[gpui::test]
fn no_key_reaches_the_chat_behind_usage(cx: &mut TestAppContext) {
    let mut found = Vec::new();
    for from in ["sidebar", "palette"] {
        let mut ui = Covered::new(cx, 1400.);
        if from == "sidebar" {
            ui.click("sidebar-usage");
        } else {
            ui.press("ctrl-k");
            ui.visual.simulate_input("usage");
            ui.redraw();
            ui.press("enter");
        }
        assert!(ui.seen("usage-modal"), "{from}");
        found.push((from, ui.leaks()));
        ui.tabs_round("usage-modal");
        // The palette opens over it, and gives the keyboard back to it.
        ui.press("ctrl-k");
        ui.visual.simulate_input("new");
        ui.redraw();
        let query = |this: &Workspace, cx: &App| this.omni.query.read(cx).value().to_string();
        assert_eq!(ui.workspace.read_with(&ui.visual, query), "new");
        ui.press("escape");
        assert!(ui.seen("usage-modal"));
        assert!(ui.leaks().is_empty(), "{from}: after the palette");
        ui.press("escape");
        assert!(!ui.seen("usage-modal"));
        ui.has_its_keys();
    }
    assert!(found.iter().all(|(_, leaks)| leaks.is_empty()), "{found:?}");
}

#[gpui::test]
fn no_key_reaches_the_chat_behind_the_tasks_sheet(cx: &mut TestAppContext) {
    let mut ui = Covered::new(cx, 900.);
    ui.click("title-tasks");
    assert!(ui.seen("tasks-sheet"));
    let leaks = ui.leaks();
    assert!(leaks.is_empty(), "{leaks:?}");
    ui.tabs_round("tasks-sheet");
    ui.press("escape");
    assert!(!ui.seen("tasks-sheet"));
    ui.has_its_keys();
}

/// The sidebar is beside the sheet, and its menu works as ever.
#[gpui::test]
fn a_sidebar_menu_keeps_the_keyboard_beside_the_tasks_sheet(cx: &mut TestAppContext) {
    let mut ui = Covered::new(cx, 900.);
    ui.click("title-tasks");
    assert!(ui.seen("tasks-sheet"));
    let position = gpui::point(px(100.), px(100.));
    ui.visual.update(|_, cx| {
        ui.workspace.update(cx, |this, cx| {
            this.session_menu = Some(crate::ui::sessions::session_menu::SessionMenu {
                session: "a".into(),
                root: "a".into(),
                position,
            });
            cx.notify();
        })
    });
    ui.redraw();
    ui.redraw();
    // Up from the top is the last row, Archive.
    ui.press("up");
    ui.press("enter");
    assert!(!ui.seen("session-menu"));
    let archived = |this: &Workspace, _: &App| this.archived("a");
    assert!(ui.workspace.read_with(&ui.visual, archived));
}

/// A menu opened and closed meanwhile does not lose what had the keyboard
/// before the sheet.
#[gpui::test]
fn the_message_box_has_the_keyboard_after_a_menu_beside_the_sheet(cx: &mut TestAppContext) {
    let mut ui = Covered::new(cx, 900.);
    ui.update(|this, window, cx| this.focus_editor(window, cx));
    ui.update(|this, window, cx| this.toggle_tasks(window, cx));
    assert!(ui.seen("tasks-sheet"));
    ui.update(|this, _, _| {
        this.session_menu = Some(crate::ui::sessions::session_menu::SessionMenu {
            session: "a".into(),
            root: "a".into(),
            position: gpui::point(px(100.), px(100.)),
        });
    });
    ui.redraw();
    ui.press("escape");
    assert!(!ui.seen("session-menu") && ui.seen("tasks-sheet"));
    ui.press("escape");
    assert!(!ui.seen("tasks-sheet"));
    ui.visual.simulate_input("z");
    let draft = |this: &Workspace, cx: &App| this.composer.read(cx).value().to_string();
    assert!(ui.workspace.read_with(&ui.visual, draft).contains('z'));
}

#[gpui::test]
fn no_key_reaches_the_chat_behind_the_closing_question(cx: &mut TestAppContext) {
    let mut ui = Covered::new(cx, 1400.);
    ui.press("ctrl-k");
    ui.update(|this, window, cx| {
        this.extras.closing.running = Box::new(|| vec!["npm".into()]);
        assert!(!this.confirm_window_close(window, cx));
    });
    assert!(ui.seen("closing-jobs"));
    let palette = ui.seen("omni-palette");
    let leaks = ui.leaks();
    assert!(!palette && leaks.is_empty(), "{palette} {leaks:?}");
    ui.click("closing-keep");
    assert!(!ui.seen("closing-jobs"));
    ui.has_its_keys();
}

/// The message box had the keyboard before the palette opened Usage: it has
/// it after.
#[gpui::test]
fn what_had_the_keyboard_before_usage_has_it_after(cx: &mut TestAppContext) {
    let mut ui = Covered::new(cx, 1400.);
    ui.update(|this, window, cx| this.focus_editor(window, cx));
    ui.update(|this, _, cx| this.open_usage(cx));
    assert!(ui.leaks().is_empty());
    ui.click("usage-close");
    ui.visual.simulate_input("z");
    let draft = |this: &Workspace, cx: &App| this.composer.read(cx).value().to_string();
    assert!(ui.workspace.read_with(&ui.visual, draft).contains('z'));
}

/// Too narrow for both, the browser stands where the chat is.
#[gpui::test]
fn no_key_reaches_the_chat_behind_a_browser_in_its_place(cx: &mut TestAppContext) {
    let mut ui = Covered::new(cx, 760.);
    ui.press("ctrl-shift-b");
    assert!(ui.seen("browser-slot") && !ui.seen("decision-keys"));
    // Its own fields keep the keyboard they have.
    let inside = |ui: &mut Covered| {
        let workspace = ui.workspace.clone();
        ui.visual
            .update(|window, cx| workspace.read(cx).browser_has_focus(window, cx))
    };
    let had = inside(&mut ui);
    ui.redraw();
    assert_eq!(inside(&mut ui), had);
    ui.update(|this, window, _| window.focus(&this.focus));
    // The sidebar is there still, and `j` goes to its next session.
    assert_eq!(ui.leaks(), ["j"]);
    ui.update(|this, _, _| this.navigation_selected = None);
    ui.press("ctrl-shift-b");
    assert!(!ui.seen("browser-slot"));
    ui.has_its_keys();
}

/// Beside a chat with room for both, the browser hides nothing.
#[gpui::test]
fn a_browser_beside_the_chat_leaves_it_its_keys(cx: &mut TestAppContext) {
    let mut ui = Covered::new(cx, 1400.);
    ui.press("ctrl-shift-b");
    assert!(ui.seen("browser-slot"));
    ui.has_its_keys();
}

/// The notice whose button opened the diagnosis went meanwhile: the shortcuts
/// work all the same.
#[gpui::test]
fn a_button_that_went_does_not_get_the_keyboard_back(cx: &mut TestAppContext) {
    let mut ui = Covered::new(cx, 1400.);
    ui.notice();
    ui.click("diagnose-status");
    let mut view = (*ui
        .workspace
        .read_with(&ui.visual, |this, _| this.view.clone()))
    .clone();
    view.shell.notice = "".into();
    ui.show(view);
    assert!(!ui.seen("diagnose-status"));
    ui.press("escape");
    assert!(!ui.seen("diagnosis-card"));
    ui.press("ctrl-k");
    assert!(ui.seen("omni-palette"), "no click needed first");
}

fn with_error(session: &str) -> View {
    let mut view = four(session);
    view.shell.notice = "Couldn't send the message: the hub refused it".into();
    view
}

fn typed(chat: &Entity<Workspace>, visual: &mut VisualTestContext) -> String {
    visual.update(|window, cx| chat.update(cx, |this, cx| this.focus_editor(window, cx)));
    visual.run_until_parked();
    visual.simulate_input("typed");
    chat.read_with(visual, |this, cx| {
        this.composer.read(cx).value().to_string()
    })
}

/// A chat beside the window's own has its diagnosis over the whole window.
#[gpui::test]
fn a_chat_beside_asks_the_window_for_a_diagnosis(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let b = f.chat("b");
    f.show_view(&b, with_error("b"));
    click(&mut f.visual, "diagnose-status");
    f.settle();
    assert!(f.drawn("diagnosis-card"));
    f.visual.simulate_input("z");
    assert_eq!(f.text(&b), "");
    press(&mut f.visual, "escape");
    assert!(!f.drawn("diagnosis-card"));
    assert_eq!(typed(&b, &mut f.visual), "typed");
}

/// So has one in a window of its own, which keeps its keyboard.
#[gpui::test]
fn a_chat_in_its_own_window_asks_the_main_one_for_a_diagnosis(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let (chat, mut own) = move_out(&mut f, "a");
    own.update(|window, cx| {
        chat.update(cx, |this, cx| {
            this.update_view(Arc::new(with_error("a")), window, cx)
        })
    });
    own.run_until_parked();
    click(&mut own, "diagnose-status");
    f.settle();
    assert_eq!(typed(&chat, &mut own), "typed");
    assert!(f.drawn("diagnosis-card"));
    assert!(f.visual.update(|window, _| window.is_window_active()));
    press(&mut f.visual, "escape");
    assert!(!f.drawn("diagnosis-card"));
}

/// Closing the palette for the question brings no other window forward.
#[gpui::test]
fn the_closing_question_is_in_front_of_a_chat_window(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    move_out(&mut f, "a");
    let window = f.window.clone();
    let next = f.selects();
    f.show(&next[0]);
    // The main window comes back to the one outside, and says where it is.
    window.update(&mut f.visual, |this, _| this.navigation_selected = None);
    f.show("a");
    assert!(f.drawn("chat-elsewhere"));
    f.visual.update(|window, _| window.activate_window());
    press(&mut f.visual, "ctrl-k");
    assert!(f.drawn("omni-palette"));
    f.visual.update(|win, cx| {
        window.update(cx, |this, cx| {
            this.extras.closing.running = Box::new(|| vec!["npm".into()]);
            assert!(!this.confirm_window_close(win, cx));
        })
    });
    f.settle();
    assert!(f.drawn("closing-jobs") && !f.drawn("omni-palette"));
    assert!(f.visual.update(|window, _| window.is_window_active()));
}
