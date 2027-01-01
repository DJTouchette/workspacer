//! Settings → Background → "Saved chats": keeping more goes to the hub at
//! once, keeping less only after the user read how many chats would go.
use super::*;
use crate::ui::shell::settings::SettingsSection;
use serde_json::{Value, json};
use std::time::Duration;
use wks_native::shell::chat_retention::{Ask, Due, Wish};

type Commands = tokio::sync::mpsc::Receiver<Command>;

fn status(keep: u32, tool_output: u32, folder: &str) -> Value {
    json!({"keepDays": keep, "toolOutputDays": tool_output, "backupFolder": folder,
        "unconfirmed": false, "held": null, "going": false,
        "summary": [{"text": "340 chats are saved.", "tone": "success"}]})
}

fn wish(keep: u32, tool_output: u32, folder: &str) -> Wish {
    Wish {
        keep_days: keep,
        tool_output_days: tool_output,
        backup_folder: folder.into(),
    }
}

fn read() -> ContextRequest {
    ShellRequest::ChatRetention(Ask::Read).into()
}

/// Settings → Background of a hub that answered `now`.
fn opened(cx: &mut TestAppContext, now: Value) -> (Entity<Workspace>, VisualTestContext, Commands) {
    let (workspace, mut visual, mut commands) = unanswered(cx);
    assert_eq!(asked(&mut commands), [Ask::Read]);
    request_state(&workspace, &mut visual, read(), 1, now);
    redraw(&mut visual);
    (workspace, visual, commands)
}

fn unanswered(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext, Commands) {
    let (workspace, mut visual, commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(3000.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            let mut view = View::default();
            view.shell.connected = true;
            this.update_view(Arc::new(view), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(SettingsSection::Background, cx);
        })
    });
    redraw(&mut visual);
    (workspace, visual, commands)
}

/// What the hub was asked about how long it keeps chats.
fn asked(commands: &mut Commands) -> Vec<Ask> {
    sent(commands).0
}

/// The same, and the periods it was to count chats for.
fn sent(commands: &mut Commands) -> (Vec<Ask>, Vec<Wish>) {
    let (mut asks, mut previews) = (Vec::new(), Vec::new());
    for command in effects(commands) {
        match command {
            Command::Request(ContextRequest::Shell(ShellRequest::ChatRetention(ask))) => {
                asks.push(ask)
            }
            Command::Request(ContextRequest::Shell(ShellRequest::ChatRetentionPreview(wish))) => {
                previews.push(wish)
            }
            _ => {}
        }
    }
    (asks, previews)
}

fn counted(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    wish: Wish,
    chats: u64,
    tool_outputs: u64,
) {
    let counts = json!({"chats": chats, "toolOutputs": tool_outputs, "saved": 340});
    let preview = ShellRequest::ChatRetentionPreview(wish).into();
    request_state(workspace, visual, preview, number, counts);
    redraw(visual);
}

fn refuse(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    ask: Ask,
    number: u64,
    why: &str,
) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(RequestState {
                number,
                request: ShellRequest::ChatRetention(ask).into(),
                loading: false,
                error: Some(why.into()),
                value: Arc::new(Value::Null),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    redraw(visual);
}

/// Drawn again from nothing: what is gone has no bounds left.
fn redraw(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
}

fn wait(visual: &mut VisualTestContext) {
    visual.executor().advance_clock(Duration::from_secs(3));
    visual.run_until_parked();
}

fn press(visual: &mut VisualTestContext, selector: &'static str) {
    redraw(visual);
    click(visual, selector);
}

fn shown(visual: &mut VisualTestContext, selector: &'static str) -> bool {
    redraw(visual);
    visual.debug_bounds(selector).is_some()
}

#[gpui::test]
fn keeping_more_is_asked_of_the_hub_at_once(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, status(30, 90, ""));
    workspace.update(&mut visual, |this, cx| {
        assert_eq!(this.ungrouped_settings(cx), Vec::<&str>::new());
    });
    // Forever, 30, 90, 180, 365, Other.
    press(&mut visual, "keep-chats-days-3");
    let set = |wish| Ask::Set {
        wish,
        shown: Due::default(),
    };
    assert_eq!(
        sent(&mut commands),
        (vec![set(wish(180, 90, ""))], Vec::new())
    );
    // The period in use again is no change.
    press(&mut visual, "keep-chats-days-1");
    assert_eq!(sent(&mut commands), (Vec::new(), Vec::new()));
    press(&mut visual, "keep-tool-output-days-0");
    assert_eq!(asked(&mut commands), [set(wish(30, 0, ""))]);
}

#[gpui::test]
fn keeping_less_asks_with_the_counts_first(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, status(0, 90, ""));
    press(&mut visual, "keep-chats-days-1");
    let less = wish(30, 90, "");
    assert_eq!(sent(&mut commands), (Vec::new(), vec![less.clone()]));
    // Not before the counts are there.
    assert!(shown(&mut visual, "saved-chats-question"));
    assert!(!shown(&mut visual, "saved-chats-agree"));
    counted(&workspace, &mut visual, 2, less.clone(), 12, 3);
    assert!(asked(&mut commands).is_empty());
    press(&mut visual, "saved-chats-agree");
    assert_eq!(
        asked(&mut commands),
        [Ask::Set {
            wish: less,
            shown: Due {
                chats: 12,
                tool_outputs: 3
            }
        }]
    );
    assert!(!shown(&mut visual, "saved-chats-question"));
}

#[gpui::test]
fn cancel_another_value_and_leaving_send_nothing(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, status(0, 90, ""));
    let less = wish(30, 90, "");
    press(&mut visual, "keep-chats-days-1");
    counted(&workspace, &mut visual, 2, less.clone(), 0, 0);
    // Asked although nothing is that old yet.
    assert!(shown(&mut visual, "saved-chats-agree"));
    press(&mut visual, "saved-chats-cancel");
    assert!(!shown(&mut visual, "saved-chats-question"));

    press(&mut visual, "keep-chats-days-1");
    // The counts of the question before are not this one's.
    assert!(!shown(&mut visual, "saved-chats-agree"));
    counted(&workspace, &mut visual, 3, less, 12, 0);
    press(&mut visual, "keep-tool-output-days-1");
    counted(&workspace, &mut visual, 4, wish(0, 30, ""), 0, 85);
    assert!(shown(&mut visual, "saved-chats-agree"));
    workspace.update(&mut visual, |this, cx| {
        this.enter_settings_section(SettingsSection::About, cx);
        this.enter_settings_section(SettingsSection::Background, cx);
        cx.notify();
    });
    assert!(!shown(&mut visual, "saved-chats-question"));
    assert!(asked(&mut commands).is_empty());
}

#[gpui::test]
fn days_of_ones_own_are_typed(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, status(30, 90, ""));
    press(&mut visual, "keep-chats-days-5");
    let mut save = |typed: &str| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.set_typed_chat_days(typed, window, cx);
            })
        });
        press(&mut visual, "keep-chats-save");
        (sent(&mut commands), shown(&mut visual, "saved-chats-error"))
    };
    assert_eq!(save("soon"), ((Vec::new(), Vec::new()), true));
    assert_eq!(save("7"), ((Vec::new(), vec![wish(7, 90, "")]), false));
    let set = Ask::Set {
        wish: wish(45, 90, ""),
        shown: Due::default(),
    };
    assert_eq!(save("45"), ((vec![set], Vec::new()), false));
}

#[gpui::test]
fn chats_held_back_go_only_after_the_same_question(cx: &mut TestAppContext) {
    let mut now = status(30, 90, "");
    now["held"] = json!({"chats": 300, "toolOutputs": 0});
    let (workspace, mut visual, mut commands) = opened(cx, now);
    assert!(shown(&mut visual, "saved-chats-held"));
    assert!(!shown(&mut visual, "saved-chats-unconfirmed"));
    press(&mut visual, "saved-chats-review");
    let same = wish(30, 90, "");
    assert_eq!(sent(&mut commands), (Vec::new(), vec![same.clone()]));
    counted(&workspace, &mut visual, 2, same.clone(), 300, 0);
    press(&mut visual, "saved-chats-agree");
    let shown = Due {
        chats: 300,
        tool_outputs: 0,
    };
    assert_eq!(asked(&mut commands), [Ask::Set { wish: same, shown }]);
}

#[gpui::test]
fn a_config_that_keeps_less_waits_for_the_users_word(cx: &mut TestAppContext) {
    let mut now = status(30, 90, "");
    now["unconfirmed"] = json!(true);
    let (_workspace, mut visual, mut commands) = opened(cx, now);
    assert!(shown(&mut visual, "saved-chats-unconfirmed"));
    press(&mut visual, "saved-chats-review");
    assert_eq!(sent(&mut commands), (Vec::new(), vec![wish(30, 90, "")]));
    press(&mut visual, "saved-chats-cancel");
    // Keeping more than the file asks for may still be less than was agreed.
    press(&mut visual, "keep-chats-days-2");
    assert_eq!(sent(&mut commands), (Vec::new(), vec![wish(90, 90, "")]));
}

#[gpui::test]
fn a_hub_without_these_settings_shows_none(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = unanswered(cx);
    assert!(!shown(&mut visual, "setting-keep-chats"));
    assert_eq!(asked(&mut commands), [Ask::Read]);
    let why = "no provider for chats.retention";
    refuse(&workspace, &mut visual, Ask::Read, 1, why);
    assert!(!shown(&mut visual, "setting-keep-chats"));

    // One that may not ask does not.
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = View::default();
            view.shell.connected = true;
            view.shell.methods = Some(Arc::new(vec!["config.get".into()]));
            this.update_view(Arc::new(view), window, cx);
            this.show_screen(Screen::Settings, window, cx);
        })
    });
    assert!(asked(&mut commands).is_empty());
}

#[gpui::test]
fn backing_up_and_importing_send_the_path(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, status(30, 90, "/srv/backups"));
    // The folder of the backups before a deletion is offered.
    press(&mut visual, "back-up-chats-go");
    let folder = "/srv/backups".to_owned();
    assert_eq!(asked(&mut commands), [Ask::Backup { folder }]);
    press(&mut visual, "import-chats-go");
    assert!(asked(&mut commands).is_empty());
    assert!(shown(&mut visual, "saved-chats-error"));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.set_chat_import_path(" /srv/chats.db ", window, cx);
        })
    });
    press(&mut visual, "import-chats-go");
    let path = "/srv/chats.db".to_owned();
    assert_eq!(asked(&mut commands), [Ask::Import { path }]);
    // Deleting without the backup keeps less.
    press(&mut visual, "chat-expiry-choice-0");
    assert_eq!(sent(&mut commands), (Vec::new(), vec![wish(30, 90, "")]));
}

#[gpui::test]
fn a_backup_first_is_saved_with_its_folder(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, status(30, 90, ""));
    assert!(!shown(&mut visual, "chat-expiry-path"));
    press(&mut visual, "chat-expiry-choice-1");
    assert!(shown(&mut visual, "chat-expiry-path"));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.set_chat_backup_folder("/srv/backups", window, cx);
        })
    });
    assert!(asked(&mut commands).is_empty());
    press(&mut visual, "chat-expiry-save");
    let set = Ask::Set {
        wish: wish(30, 90, "/srv/backups"),
        shown: Due::default(),
    };
    assert_eq!(asked(&mut commands), [set]);
}

#[gpui::test]
fn why_a_change_failed_stays_until_the_next(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, status(30, 90, ""));
    press(&mut visual, "keep-chats-days-4");
    let more = wish(365, 90, "");
    let set = Ask::Set {
        wish: more.clone(),
        shown: Due::default(),
    };
    assert_eq!(asked(&mut commands), std::slice::from_ref(&set));
    refuse(&workspace, &mut visual, set, 2, "2 chats would go now.");
    assert!(shown(&mut visual, "saved-chats-error"));
    // It is read again what is in force, and the reason stays.
    assert_eq!(asked(&mut commands), [Ask::Read]);
    request_state(&workspace, &mut visual, read(), 3, status(30, 90, ""));
    assert!(shown(&mut visual, "saved-chats-error"));
    // The same again shows what would go, so that it can go through.
    press(&mut visual, "keep-chats-days-4");
    assert_eq!(sent(&mut commands), (Vec::new(), vec![more]));
    assert!(!shown(&mut visual, "saved-chats-error"));
}

#[gpui::test]
fn the_hub_is_asked_again_while_it_works_and_settings_is_shown(cx: &mut TestAppContext) {
    let mut now = status(30, 90, "");
    now["going"] = json!(true);
    let (workspace, mut visual, mut commands) = opened(cx, now);
    wait(&mut visual);
    assert_eq!(asked(&mut commands), [Ask::Read]);
    request_state(&workspace, &mut visual, read(), 2, status(30, 90, ""));
    wait(&mut visual);
    assert!(asked(&mut commands).is_empty());
}

#[gpui::test]
fn a_failed_confirmation_stays_told_when_read_again(cx: &mut TestAppContext) {
    let mut now = status(30, 90, "");
    now["held"] = json!({"chats": 300, "toolOutputs": 0});
    let (workspace, mut visual, mut commands) = opened(cx, now.clone());
    press(&mut visual, "saved-chats-review");
    let same = wish(30, 90, "");
    counted(&workspace, &mut visual, 2, same.clone(), 300, 0);
    press(&mut visual, "saved-chats-agree");
    let set = asked(&mut commands).remove(0);
    refuse(&workspace, &mut visual, set, 3, "The config is busy.");
    assert_eq!(asked(&mut commands), [Ask::Read]);
    request_state(&workspace, &mut visual, read(), 4, now);
    assert!(shown(&mut visual, "saved-chats-error"));
}

#[gpui::test]
fn with_nothing_to_go_and_more_kept_nothing_is_asked(cx: &mut TestAppContext) {
    let mut now = status(30, 90, "");
    now["held"] = json!({"chats": 300, "toolOutputs": 0});
    let (workspace, mut visual, mut commands) = opened(cx, now);
    press(&mut visual, "keep-chats-days-0");
    let more = wish(0, 90, "");
    assert_eq!(sent(&mut commands), (Vec::new(), vec![more.clone()]));
    counted(&workspace, &mut visual, 2, more.clone(), 0, 0);
    let shown_none = Due::default();
    let set = Ask::Set {
        wish: more,
        shown: shown_none,
    };
    assert_eq!(asked(&mut commands), [set]);
    assert!(!shown(&mut visual, "saved-chats-question"));
}

#[gpui::test]
fn a_backup_first_without_its_folder_is_told_unsaved(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands) = opened(cx, status(30, 90, ""));
    press(&mut visual, "chat-expiry-choice-1");
    assert!(shown(&mut visual, "chat-expiry-unsaved"));
    press(&mut visual, "keep-chats-days-5");
    // Another connection starts over.
    change_view(&workspace, &mut visual, |view| view.shell.connection += 1);
    request_state(&workspace, &mut visual, read(), 2, status(30, 90, ""));
    assert!(shown(&mut visual, "setting-chat-expiry"));
    assert!(!shown(&mut visual, "chat-expiry-path"));
    assert!(!shown(&mut visual, "keep-chats-typed"));
}

fn change_view(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    change: impl FnOnce(&mut View),
) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            change(&mut view);
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
}

#[gpui::test]
fn a_config_change_during_a_reading_is_read_after_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, status(30, 90, ""));
    change_view(&workspace, &mut visual, |view| {
        view.shell.chat_retention.number = 2;
        view.shell.chat_retention.loading = true;
    });
    change_view(&workspace, &mut visual, |view| {
        view.shell.config_changes += 1
    });
    assert!(asked(&mut commands).is_empty());
    request_state(&workspace, &mut visual, read(), 2, status(30, 90, ""));
    assert_eq!(asked(&mut commands), [Ask::Read]);
    request_state(&workspace, &mut visual, read(), 3, status(60, 90, ""));
    assert!(asked(&mut commands).is_empty());
}

#[gpui::test]
fn a_first_reading_that_failed_is_told_and_tried_again(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = unanswered(cx);
    assert_eq!(asked(&mut commands), [Ask::Read]);
    refuse(&workspace, &mut visual, Ask::Read, 1, "timed out");
    assert!(shown(&mut visual, "saved-chats-unread"));
    assert!(!shown(&mut visual, "setting-keep-chats"));
    wait(&mut visual);
    assert_eq!(asked(&mut commands), [Ask::Read]);
    request_state(&workspace, &mut visual, read(), 2, status(30, 90, ""));
    assert!(shown(&mut visual, "setting-keep-chats"));
    assert!(!shown(&mut visual, "saved-chats-unread"));
}

#[gpui::test]
fn after_a_change_it_is_read_a_few_times_more(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, status(30, 90, "/b"));
    press(&mut visual, "back-up-chats-go");
    let ask = asked(&mut commands).remove(0);
    let done = ShellRequest::ChatRetention(ask).into();
    request_state(&workspace, &mut visual, done, 2, status(30, 90, "/b"));
    for number in 3..6 {
        wait(&mut visual);
        assert_eq!(asked(&mut commands), [Ask::Read], "{number}");
        request_state(
            &workspace,
            &mut visual,
            read(),
            number,
            status(30, 90, "/b"),
        );
    }
    wait(&mut visual);
    assert!(asked(&mut commands).is_empty());
}
