//! What every client of a hub shares about its sidebar: the rules (the
//! cases the hub's own list is held to), the view, the first tidy's answer
//! and the cleared children.
use super::*;
use serde_json::{Map, Value, json};
use wks_native::requests::{ContextRequest, SessionsRequest};
use wks_native::shell::navigation::{SessionSection, SidebarView};
use wks_native::wire::dto::session_sets;

fn sidebar_requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<String> {
    let requests: Vec<_> = archive_effects(commands)
        .into_iter()
        .filter_map(|command| match command {
            Command::Request(ContextRequest::Sessions(
                request @ (SessionsRequest::SetSidebar { .. }
                | SessionsRequest::ClearChildren { .. }),
            )) => Some(request),
            _ => None,
        })
        .collect();
    words(&requests)
}

fn words(requests: &[SessionsRequest]) -> Vec<String> {
    requests.iter().map(|r| format!("{r:?}")).collect()
}

fn shared(version: i64, view: Value) -> Option<wks_native::sessions::sets::SidebarSet> {
    let document = json!({"version":version,"view":view,"firstTidyDecided":false,"cleared":{}});
    Some(session_sets::sidebar_set(&document).unwrap())
}

fn show(workspace: &Entity<Workspace>, view: View, visual: &mut VisualTestContext) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
}

/// `contracts/sidebar-cases.json`: from the same rows and sets, this window
/// lists, words, names and offers exactly what the hub serves the phone.
#[gpui::test]
fn the_window_draws_the_hubs_own_list(cx: &mut TestAppContext) {
    let case: Value =
        serde_json::from_str(include_str!("../../../../../contracts/sidebar-cases.json")).unwrap();
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = View::default();
    view.shell.connected = true;
    view.sessions.roster = Arc::new(
        case["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let mut session = Session::default();
                wks_native::wire::dto::merge_session_row(&mut session, row);
                session
            })
            .collect(),
    );
    let mut registry =
        wks_native::workspace::projects::registry(&json!({"projects":case["projects"]}));
    registry["revision"] = json!(1);
    view.workspace
        .adopt_registry(wks_native::wire::dto::workspace::registry(&registry));
    let sets = &case["sets"];
    let sessions = &mut view.sessions;
    sessions.set_archive(session_sets::archive_set(&sets["archived"]).ok());
    sessions.set_open(session_sets::open_set(&sets["open"]).ok());
    sessions.set_unseen(session_sets::unseen_set(&sets["seen"]).ok());
    sessions.set_triage(session_sets::triage_set(&sets["triage"]).ok());
    let settings = |view: &str| json!({"version":1,"view":view,"firstTidyDecided":true,"cleared":sets["cleared"]});
    let mut got = json!({});
    for (name, choice) in [("status", "status"), ("triage", "triage")] {
        let mut view = view.clone();
        view.sessions
            .set_sidebar(session_sets::sidebar_set(&settings(choice)).ok());
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.update_view(Arc::new(view), window, cx);
                // Both start closed.
                this.demo = false;
                this.triage.open = [SessionSection::Later, SessionSection::Done].into();
            })
        });
        visual.run_until_parked();
        workspace.read_with(&visual, |this, cx| {
            got[name] = drawn(this, cx);
        });
    }
    let expected = &case["expected"];
    for name in ["status", "triage"] {
        assert_eq!(got[name]["sections"], expected[name]["sections"], "{name}");
    }
    for (id, row) in expected["status"]["rows"].as_object().unwrap() {
        assert_eq!(&got["status"]["rows"][id], row, "{id}");
    }
    for (id, menu) in expected["triage"]["menus"].as_object().unwrap() {
        // "This evening" is offered only while it is still ahead.
        let timeless = |menu: &Value| {
            let mut items = menu.as_array().unwrap().clone();
            items.retain(|item| item != "later-evening");
            items
        };
        let own = &got["triage"]["rows"][id]["menu"];
        assert_eq!(timeless(own), timeless(menu), "{id}");
    }
}

fn drawn(this: &Workspace, cx: &App) -> Value {
    let p = this.palette();
    let roster = &this.view.sessions.roster;
    let mut rows = Map::new();
    let sections: Vec<Value> = this
        .listed_sections(cx)
        .iter()
        .map(|listed| {
            let ids: Vec<String> = listed
                .rows
                .iter()
                .map(|row| {
                    let session = &roster[row.index];
                    let root = roster[row.root].id.as_str();
                    rows.insert(session.id.to_string(), row_of(this, session, root, p, cx));
                    format!("{} {}", session.id, row.depth)
                })
                .collect();
            json!({"id": listed.section.id(), "label": listed.section.label(), "rows": ids})
        })
        .collect();
    json!({"sections": sections, "rows": rows})
}

fn row_of(this: &Workspace, session: &Session, root: &str, p: super::Palette, cx: &App) -> Value {
    use wks_native::kernel::sidebar::status::Tone;
    let tone = |color: u32| {
        Tone::ALL
            .into_iter()
            .find(|tone| tone_color(*tone, p) == color)
            .map_or("", Tone::as_str)
    };
    let (status, color) = this.status_of(session, p);
    // The folder rows name does not exist here, so its opener is not
    // offered; it is never offered away from the hub's own machine either.
    let menu: Vec<_> = this
        .session_menu_items(session, root, cx)
        .into_iter()
        .map(|item| item.id())
        // Only a window can open another one.
        .filter(|item| *item != "own-window")
        .collect();
    let mut row = json!({
        "title": this.session_title(session),
        "project": this.session_project_name(session),
        "model": session.display_model(),
        "status": status,
        "tone": tone(color),
        "working": this.shows_working(session),
        "menu": menu,
    });
    if let Some(mark) = this.row_mark(session) {
        row["mark"] = mark.id().into();
    }
    if let Some(line) = this.row_line(session) {
        row["line"] = line.into();
    }
    if let Some(since) = session.quiet_since.filter(|_| session.working()) {
        row["quietSince"] = since.into();
    }
    let native = wks_native::sessions::child_agents::project(session, &[], std::iter::empty());
    let children: Vec<Value> = native
        .unanchored
        .iter()
        .filter(|child| !this.provider_cleared(session.id.as_str(), child))
        .map(|child| {
            use wks_native::launch::model_catalog::{model_display_name, model_provider};
            let word = wks_native::kernel::sidebar::status::subagent(&child.status);
            let provider = model_provider(&child.model).unwrap_or(session.provider.clone());
            json!([
                wks_native::kernel::sidebar::subagent_title(&child.description, &child.label),
                word.label,
                word.tone.as_str(),
                provider.as_str(),
                model_display_name(&child.model),
            ])
        })
        .collect();
    if !children.is_empty() {
        row["subagents"] = json!(children);
    }
    row
}

/// The view is the hub's: a choice made elsewhere is followed here, one made
/// here is sent, and the hub's older copy does not flip it back meanwhile.
#[gpui::test]
fn the_sidebar_view_is_the_hubs(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.sessions.set_sidebar(shared(1, json!("triage")));
    show(&workspace, view.clone(), &mut visual);
    let chosen = |visual: &mut VisualTestContext| {
        workspace.read_with(visual, |this, _| this.settings.sidebar_view)
    };
    assert_eq!(chosen(&mut visual), SidebarView::Triage);
    assert!(sidebar_requests(&mut commands).is_empty());
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.choose_sidebar_view(SidebarView::Status, cx)
        })
    });
    assert_eq!(
        sidebar_requests(&mut commands),
        words(&[SessionsRequest::SetSidebar {
            view: Some(SidebarView::Status),
            first_tidy_decided: None,
            hand_over: false,
        }])
    );
    show(&workspace, view.clone(), &mut visual);
    assert_eq!(chosen(&mut visual), SidebarView::Status, "not flipped back");
    // Refused: the hub's stands, and the user is told.
    view.sessions.sidebar_set = wks_native::requests::Slot {
        answered: 0,
        number: 1,
        request: None,
        loading: false,
        value: None,
        error: Some("disk full".into()),
    };
    show(&workspace, view, &mut visual);
    assert_eq!(chosen(&mut visual), SidebarView::Triage);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "Could not change the sidebar view: disk full"
        );
    });
}

/// What this device kept for itself goes to a hub that can keep it, once,
/// and never over a choice the hub already has.
#[gpui::test]
fn a_devices_own_choices_are_handed_over_once(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            this.settings.sidebar_view = SidebarView::Triage;
            this.settings.first_tidy_decided = true;
            this.settings
                .cleared_children
                .entry(this.project_scope.clone())
                .or_default()
                .insert("session:x".into(), Default::default());
        })
    });
    let mut view = state("a");
    // A hub without the shared document: nothing is sent or lost.
    show(&workspace, view.clone(), &mut visual);
    assert!(sidebar_requests(&mut commands).is_empty());
    view.sessions.set_sidebar(shared(0, Value::Null));
    show(&workspace, view.clone(), &mut visual);
    assert_eq!(
        sidebar_requests(&mut commands),
        words(&[
            SessionsRequest::SetSidebar {
                view: Some(SidebarView::Triage),
                first_tidy_decided: Some(true),
                hand_over: true,
            },
            SessionsRequest::ClearChildren {
                keys: vec!["session:x".into()],
                cleared: true,
            },
        ])
    );
    show(&workspace, view, &mut visual);
    assert!(sidebar_requests(&mut commands).is_empty(), "once");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.settings.sidebar_view, SidebarView::Triage);
        assert!(this.settings.cleared_children.is_empty());
    });
}

/// A name the hub took is the hub's: a later rename on another client shows.
#[gpui::test]
fn a_name_the_hub_has_is_no_longer_this_devices(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let name = |label: &str| {
        let mut view = state("a");
        Arc::make_mut(&mut view.sessions.roster)[0].label = label.into();
        view
    };
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            this.settings
                .names
                .entry(this.project_scope.clone())
                .or_default()
                .insert("a".into(), "Mine".into());
        })
    });
    let title = |visual: &mut VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            this.session_title(&this.view.sessions.roster[0])
        })
    };
    show(&workspace, name("Alpha"), &mut visual);
    assert_eq!(title(&mut visual), "Mine", "the hub does not have it yet");
    show(&workspace, name("Mine"), &mut visual);
    show(&workspace, name("Renamed on the phone"), &mut visual);
    assert_eq!(title(&mut visual), "Renamed on the phone");
}
