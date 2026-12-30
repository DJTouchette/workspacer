//! Settings → Integrations: the GitHub, GitLab and Gitea forms.
use super::*;
use crate::ui::shell::settings::SettingsSection;
use serde_json::json;
use wks_native::requests::{ShellRequest, WorkspaceRequest};
use wks_native::shell::hub_settings::{GitServer, hub_settings};

fn refresh(visual: &mut VisualTestContext) {
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn tap(visual: &mut VisualTestContext, selector: &'static str) {
    click(visual, selector);
    refresh(visual);
}

fn saved(gitlab: serde_json::Value, projects: serde_json::Value) -> serde_json::Value {
    hub_settings(&json!({
        "gitServers": {"gitlab": gitlab},
        "tickets": {"gitlab": {"projects": projects}},
    }))
}

fn open(cx: &mut TestAppContext) -> Opened {
    let (workspace, mut visual, commands, updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(2400.)));
    let view = state("a");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx);
            this.enter_settings_section(SettingsSection::Integrations, cx);
            this.show_screen(Screen::Settings, window, cx);
        })
    });
    visual.run_until_parked();
    Opened {
        workspace,
        visual,
        commands,
        _updates: Box::new(updates),
    }
}

struct Opened {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    _updates: Box<dyn std::any::Any>,
}

impl Opened {
    fn answer(&mut self, request: ShellRequest, number: u64, reply: serde_json::Value) {
        request_state(
            &self.workspace,
            &mut self.visual,
            ContextRequest::Shell(request),
            number,
            reply,
        );
        refresh(&mut self.visual);
    }

    fn typed(&mut self, field: fn(&Workspace) -> Entity<InputState>, text: &str) {
        let text = text.to_owned();
        self.visual.update(|window, cx| {
            let field = field(self.workspace.read(cx));
            field.update(cx, |input, cx| input.set_value(text, window, cx));
        });
        refresh(&mut self.visual);
    }

    fn status(&self) -> Vec<String> {
        self.workspace.read_with(&self.visual, |this, _| {
            this.git_server_status(GitServer::Gitlab, true, false)
                .into_iter()
                .map(|(text, _)| text)
                .collect()
        })
    }

    fn tests_asked(&mut self) -> usize {
        effects(&mut self.commands)
            .into_iter()
            .filter(|c| {
                matches!(
                    c,
                    Command::Request(ContextRequest::Workspace(WorkspaceRequest::GitServers))
                )
            })
            .count()
    }
}

/// Its cursor is not shown, and each blink would draw the whole window again,
/// for as long as the app runs.
#[gpui::test]
fn text_set_in_a_field_without_the_focus_does_not_blink(cx: &mut TestAppContext) {
    let mut page = open(cx);
    let field = |this: &Workspace| this.extras.git_servers[2].projects.clone();
    page.typed(field, "acme/web");
    let changed = std::rc::Rc::new(std::cell::Cell::new(0));
    let (input, count) = (
        page.workspace
            .read_with(&page.visual, |this, _| field(this)),
        changed.clone(),
    );
    let _watched = page
        .visual
        .update(|_, cx| cx.observe(&input, move |_, _| count.set(count.get() + 1)));
    // The blink keeps real time: 300 ms after an edit, then every 500 ms.
    std::thread::sleep(std::time::Duration::from_millis(900));
    page.visual.run_until_parked();
    assert_eq!(changed.get(), 0);
    // With the focus it does.
    page.visual.update(|window, cx| {
        input.update(cx, |input, cx| input.focus(window, cx));
    });
    page.visual.run_until_parked();
    assert!(changed.get() > 0);
}

#[gpui::test]
fn a_git_server_is_filled_in_saved_and_tested(cx: &mut TestAppContext) {
    let mut page = open(cx);
    page.answer(
        ShellRequest::HubSettings { set: None },
        15,
        saved(json!(null), json!([])),
    );
    assert!(page.visual.debug_bounds("setting-gitlab-server").is_some());
    assert!(page.visual.debug_bounds("setting-gitea-server").is_some());
    // Nothing is set up: nothing to test.
    effects(&mut page.commands);
    tap(&mut page.visual, "gitlab-server-test");
    assert_eq!(page.tests_asked(), 0);

    page.typed(
        |this| this.extras.git_servers[0].site.clone(),
        " https://gitlab.acme.com ",
    );
    page.typed(
        |this| this.extras.git_servers[0].token_file.clone(),
        "~/gitlab-token",
    );
    page.typed(
        |this| this.extras.git_servers[0].projects.clone(),
        "team/app, team/lib team/app",
    );
    tap(&mut page.visual, "gitlab-server-save");
    let change = effects(&mut page.commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Shell(ShellRequest::HubSettings {
                set: Some(change),
            })) => Some(change),
            _ => None,
        })
        .expect("a save");
    // Its own keys and nothing of the other server or of Jira.
    assert_eq!(
        change.value,
        json!({
            "gitServers": {"gitlab": {
                "site": "https://gitlab.acme.com", "tokenFile": "~/gitlab-token"}},
            "tickets": {"gitlab": {"projects": ["team/app", "team/lib"]}},
        })
    );

    // Saved: tested without another click.
    page.answer(
        ShellRequest::HubSettings { set: Some(change) },
        16,
        saved(
            json!({"site": "https://gitlab.acme.com", "tokenFile": "~/gitlab-token"}),
            json!(["team/app", "team/lib"]),
        ),
    );
    assert_eq!(page.tests_asked(), 1);
    request_state(
        &page.workspace,
        &mut page.visual,
        ContextRequest::Workspace(WorkspaceRequest::GitServers),
        17,
        json!([{"id": "gitlab", "label": "GitLab", "site": "https://gitlab.acme.com",
            "available": true, "signedIn": true, "user": "dana", "transport": "token",
            "projects": ["team/app", "team/lib"],
            "problems": ["GitLab has no repository team/lib, or you cannot see it"]}]),
    );
    refresh(&mut page.visual);
    assert_eq!(
        page.status(),
        [
            "Connected to https://gitlab.acme.com as dana.",
            "GitLab has no repository team/lib, or you cannot see it",
        ]
    );
    tap(&mut page.visual, "gitlab-server-test");
    assert_eq!(page.tests_asked(), 1);

    // An edit is saved before it is tested, and a refresh keeps it.
    page.typed(
        |this| this.extras.git_servers[0].projects.clone(),
        "team/app",
    );
    tap(&mut page.visual, "gitlab-server-test");
    assert_eq!(page.tests_asked(), 0);
    page.answer(
        ShellRequest::HubSettings { set: None },
        18,
        saved(
            json!({"site": "https://gitlab.acme.com", "tokenFile": "~/gitlab-token"}),
            json!(["team/app", "team/lib"]),
        ),
    );
    let kept = page.workspace.read_with(&page.visual, |this, cx| {
        this.extras.git_servers[0]
            .projects
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(kept, "team/app");

    // Changed by another client, or a save seen only as the read after it:
    // the last answer is about the old settings, so it is asked again.
    page.answer(
        ShellRequest::HubSettings { set: None },
        19,
        saved(
            json!({"site": "https://gitlab.acme.com", "tokenFile": "~/other"}),
            json!([]),
        ),
    );
    assert_eq!(page.tests_asked(), 1);
    assert_eq!(page.status(), ["Saved. Test it to see whether it answers."]);

    // Repositories without a server: as the hub has it, not an edit.
    page.answer(
        ShellRequest::HubSettings { set: None },
        20,
        saved(json!(null), json!(["team/app"])),
    );
    effects(&mut page.commands);
    tap(&mut page.visual, "gitlab-server-save");
    assert_eq!(effects(&mut page.commands).len(), 0);
    page.answer(
        ShellRequest::HubSettings { set: None },
        21,
        saved(json!({"tokenFile": "~/other"}), json!([])),
    );

    // Without a site it is gitlab.com, whose token may be in the environment.
    page.typed(|this| this.extras.git_servers[0].site.clone(), "");
    page.typed(|this| this.extras.git_servers[0].token_file.clone(), "");
    page.typed(
        |this| this.extras.git_servers[0].projects.clone(),
        "team/app",
    );
    tap(&mut page.visual, "gitlab-server-save");
    let sent = effects(&mut page.commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Shell(ShellRequest::HubSettings { set })) => set,
            _ => None,
        });
    assert_eq!(
        sent.unwrap().value["gitServers"]["gitlab"]["site"],
        "https://gitlab.com"
    );
}

/// GitHub has no token file: the repositories are all it needs.
#[gpui::test]
fn github_needs_only_its_repositories(cx: &mut TestAppContext) {
    let mut page = open(cx);
    let hub = |github: serde_json::Value| hub_settings(&json!({"tickets": {"github": github}}));
    page.answer(
        ShellRequest::HubSettings { set: None },
        15,
        hub(json!(null)),
    );
    // An Enterprise site alone has no issues to show or to test.
    page.answer(
        ShellRequest::HubSettings { set: None },
        16,
        hub(json!({"site": "https://github.acme.com"})),
    );
    effects(&mut page.commands);
    tap(&mut page.visual, "github-server-test");
    assert_eq!(page.tests_asked(), 0);
    page.answer(
        ShellRequest::HubSettings { set: None },
        17,
        hub(json!(null)),
    );
    let bounds = |page: &mut Opened, id| page.visual.debug_bounds(id).is_some();
    assert!(bounds(&mut page, "setting-github-issues"));
    assert!(bounds(&mut page, "github-projects-input"));
    assert!(bounds(&mut page, "github-site-input"));
    assert!(!bounds(&mut page, "github-token-file-input"));
    page.typed(
        |this| this.extras.git_servers[2].projects.clone(),
        "acme/web acme/api",
    );
    effects(&mut page.commands);
    tap(&mut page.visual, "github-server-save");
    let change = effects(&mut page.commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Shell(ShellRequest::HubSettings { set })) => set,
            _ => None,
        })
        .expect("a save");
    let kept = json!({"site": "", "projects": ["acme/web", "acme/api"]});
    assert_eq!(change.value, json!({"tickets": {"github": kept.clone()}}));
    // Saved: tested without another click.
    page.answer(
        ShellRequest::HubSettings { set: Some(change) },
        18,
        hub(kept),
    );
    assert_eq!(page.tests_asked(), 1);
    request_state(
        &page.workspace,
        &mut page.visual,
        ContextRequest::Workspace(WorkspaceRequest::GitServers),
        19,
        json!([{"id": "github", "label": "GitHub", "site": "https://github.com",
            "available": true, "signedIn": true, "user": "dana", "transport": "gh",
            "projects": ["acme/web", "acme/api"], "problems": []}]),
    );
    let status = page.workspace.read_with(&page.visual, |this, _| {
        this.git_server_status(GitServer::Github, true, false)
    });
    assert_eq!(status[0].0, "Connected to https://github.com as dana.");
}

/// The hub's idle pause: a time set in the config is offered beside the
/// usual ones, and Never is saved as 0.
#[gpui::test]
fn quiet_sessions_are_paused_after_the_chosen_minutes(cx: &mut TestAppContext) {
    let mut page = open(cx);
    page.workspace.update_in(&mut page.visual, |this, _, cx| {
        this.enter_settings_section(SettingsSection::Background, cx)
    });
    let hub = |minutes: u64| hub_settings(&json!({"sessions": {"idleShutdownMinutes": minutes}}));
    page.answer(ShellRequest::HubSettings { set: None }, 15, hub(45));
    // Never, 5, 15, 30, 45, 1 h, 4 h.
    assert!(page.visual.debug_bounds("idle-pause-6").is_some());
    effects(&mut page.commands);
    tap(&mut page.visual, "idle-pause-0");
    let change = effects(&mut page.commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Shell(ShellRequest::HubSettings { set })) => set,
            _ => None,
        })
        .expect("a save");
    assert_eq!(change.pointer, "/sessions/idleShutdownMinutes");
    assert_eq!(change.value, json!(0));
    page.visual.update(|window, _| window.clear_debug_bounds());
    page.answer(ShellRequest::HubSettings { set: Some(change) }, 16, hub(0));
    assert!(page.visual.debug_bounds("idle-pause-5").is_some());
    assert!(page.visual.debug_bounds("idle-pause-6").is_none());
}
