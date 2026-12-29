//! Settings → Integrations → GitHub Issues, GitLab and Gitea: the site, the
//! file its token is in and the repositories whose issues are tickets
//! (`gitServers.<kind>` and `tickets.<kind>.projects`). GitHub has no token
//! file: `gh` holds its sign-in. The token itself is never typed here. Only
//! the hub's owner may save them; the hub keeps its own from anyone else.
use super::*;
use wks_native::kernel::methods;
use wks_native::requests::WorkspaceRequest;
use wks_native::shell::hub_settings::{
    GITLAB_COM, GitServer, GitServerSettings, HubChange, parse_repositories,
};
use wks_native::workspace::tickets::tracker_label;

/// One server's fields, and the hub's value last copied into them so an
/// unrelated refresh never overwrites an edit in progress.
pub(in crate::ui) struct GitServerForm {
    pub site: Entity<InputState>,
    pub token_file: Entity<InputState>,
    pub projects: Entity<InputState>,
    applied: Option<GitServerSettings>,
    /// The last test asked for when the settings changed: its answer, and
    /// any before it, is about the old ones.
    outdated: u64,
}

pub(in crate::ui) fn forms(window: &mut Window, cx: &mut Context<Workspace>) -> [GitServerForm; 3] {
    GitServer::ALL.map(|kind| {
        let (site, projects) = match kind {
            GitServer::Gitlab => (GITLAB_COM, "group/app, group/sub/lib (optional)"),
            GitServer::Gitea => ("https://git.acme.com", "owner/repo (optional)"),
            GitServer::Github => ("https://github.com", "owner/repo, owner/other"),
        };
        let mut field =
            |placeholder: String| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        GitServerForm {
            site: field(site.into()),
            token_file: field(format!("~/.config/workspacer/{}-token", kind.id())),
            projects: field(projects.into()),
            applied: None,
            outdated: 0,
        }
    })
}

impl Workspace {
    /// Follow the hub's settings, and test them when they changed: by a save
    /// here or anywhere else, whichever answer brings them.
    pub(super) fn sync_git_servers(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(servers) = self.hub_value().map(|hub| hub.git_servers.clone()) else {
            return;
        };
        let mut changed = false;
        for (form, server) in self.extras.git_servers.iter_mut().zip(servers) {
            if form.applied.as_ref() == Some(&server) {
                continue;
            }
            for (field, value) in [
                (&form.site, server.site.clone()),
                (&form.token_file, server.token_file.clone()),
                (&form.projects, server.projects.join(", ")),
            ] {
                field.update(cx, |input, cx| input.set_value(value, window, cx));
            }
            if form.applied.replace(server).is_some() {
                form.outdated = next.workspace.git_servers.number;
                changed = true;
            }
        }
        if changed && next.may_call(methods::TICKETS_PROVIDERS) {
            self.request(WorkspaceRequest::GitServers, cx);
            self.request(WorkspaceRequest::TicketProviders, cx);
        }
    }

    fn typed_git_server(&self, kind: GitServer, cx: &App) -> GitServerSettings {
        let form = &self.extras.git_servers[kind as usize];
        let text = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        let mut typed = GitServerSettings {
            site: text(&form.site),
            token_file: text(&form.token_file),
            projects: parse_repositories(&text(&form.projects)),
        };
        // The placeholder says so, and blank with the token file is cleared.
        if kind == GitServer::Gitlab
            && typed.site.is_empty()
            && typed != Default::default()
            && form.applied.as_ref() != Some(&typed)
        {
            typed.site = GITLAB_COM.into();
        }
        typed
    }

    pub(super) fn render_git_server(&self, kind: GitServer, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let id = kind.id();
        let form = &self.extras.git_servers[kind as usize];
        let writable = self.hub_writable();
        let typed = self.typed_git_server(kind, cx);
        let edited = form.applied.as_ref().is_some_and(|saved| *saved != typed);
        let set_up = form.applied.as_ref().is_some_and(|saved| match kind {
            GitServer::Github => !saved.projects.is_empty(),
            _ => *saved != Default::default(),
        });
        let field = |label: &'static str, name: &'static str, input: &Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(scale::CAPTION))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.muted))
                        .child(label),
                )
                .child(
                    div()
                        .debug_selector(move || format!("{id}-{name}-input"))
                        .flex()
                        .child(Input::new(input).flex_1().disabled(!writable)),
                )
        };
        let can_save = writable && edited;
        let tested = &self.view.workspace.git_servers;
        let may_test = self.view.may_call(methods::TICKETS_PROVIDERS);
        let can_test = writable && may_test && set_up && !edited && !tested.is_loading();
        let caption = |text: &'static str| {
            div()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(text)
        };
        let site = field("Site URL", "site", &form.site);
        let projects = field(
            match kind {
                // "Projects" are something else there.
                GitServer::Github => "Repositories whose issues are tickets",
                _ => "Projects whose issues are tickets",
            },
            "projects",
            &form.projects,
        );
        let token = match kind {
            GitServer::Github => None,
            GitServer::Gitlab => Some(
                "On the hub's machine, readable only by you: a personal access token with the `api` scope. GITLAB_TOKEN in the hub's environment goes first. To remove the server, clear the fields and save.",
            ),
            GitServer::Gitea => Some(
                "On the hub's machine, readable only by you: a token that may read and write repositories and issues, and read the user. GITEA_TOKEN in the hub's environment goes first. To remove the server, clear the fields and save.",
            ),
        };
        let lines = self.git_server_status(kind, set_up, edited);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .map(|d| match token {
                Some(text) => d
                    .child(site)
                    .child(
                        field("Token file", "token-file", &form.token_file).child(caption(text)),
                    )
                    .child(projects),
                None => d
                    .child(projects.child(caption(
                        "The hub uses the GitHub sign-in it has for pull requests: `gh auth login` on its machine. To stop, clear the field and save.",
                    )))
                    .child(site.child(caption("Only for GitHub Enterprise Server."))),
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        self.primary_button(
                            SharedString::from(format!("{id}-server-save")),
                            "Save",
                            can_save,
                        )
                        .debug_selector(move || format!("{id}-server-save"))
                        .when(can_save, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                let typed = this.typed_git_server(kind, cx);
                                this.change_hub(HubChange::git_server(kind, &typed), cx);
                            }))
                        }),
                    )
                    .child(
                        self.button(
                            SharedString::from(format!("{id}-server-test")),
                            "Test connection",
                            can_test,
                        )
                        .debug_selector(move || format!("{id}-server-test"))
                        .when(can_test, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| {
                                this.request(WorkspaceRequest::GitServers, cx);
                            }))
                        }),
                    ),
            )
            .child(
                div()
                    .debug_selector(move || format!("{id}-server-status"))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(
                        lines
                            .into_iter()
                            .map(|(text, tone)| chrome::notice_line(text, tone, p)),
                    ),
            )
    }

    /// What is known of a server: the hub's setting, then the last test.
    pub(in crate::ui) fn git_server_status(
        &self,
        kind: GitServer,
        set_up: bool,
        edited: bool,
    ) -> Vec<(String, chrome::Tone)> {
        use chrome::Tone;
        let label = tracker_label(kind.id());
        let pointer = match kind {
            GitServer::Gitlab => "/gitServers/gitlab",
            GitServer::Gitea => "/gitServers/gitea",
            GitServer::Github => "/tickets/github",
        };
        if let Some(status) = self.hub_status(&[pointer]) {
            return vec![status];
        }
        if edited {
            return vec![("Save to test these changes.".into(), Tone::Info)];
        }
        if !set_up {
            if kind == GitServer::Github {
                let text = "Not set up. List a repository to show its issues.";
                return vec![(text.into(), Tone::Info)];
            }
            return vec![("Not set up.".into(), Tone::Info)];
        }
        if !self.view.may_call(methods::TICKETS_PROVIDERS) {
            return vec![(
                "This connection's access does not include tickets.".into(),
                Tone::Info,
            )];
        }
        let tested = &self.view.workspace.git_servers;
        let outdated = tested.number <= self.extras.git_servers[kind as usize].outdated;
        if tested.request.is_none() || outdated {
            return vec![(
                "Saved. Test it to see whether it answers.".into(),
                Tone::Info,
            )];
        }
        if tested.is_loading() {
            return vec![(format!("Asking {label}…"), Tone::Loading)];
        }
        if let Some(error) = tested.failure() {
            return vec![(format!("Couldn't test {label}: {error}"), Tone::Error)];
        }
        let Some(trackers) = tested.ready() else {
            return vec![(
                "Saved. Test it to see whether it answers.".into(),
                Tone::Info,
            )];
        };
        let Some(server) = trackers.0.iter().find(|t| t.id == kind.id()) else {
            return vec![(
                format!("The hub did not report on {label}; it may need an update."),
                Tone::Warning,
            )];
        };
        let mut lines = Vec::new();
        if server.signed_in {
            let who = match server.user.as_str() {
                "" => String::new(),
                user => format!(" as {user}"),
            };
            lines.push((format!("Connected to {}{who}.", server.site), Tone::Success));
        } else if !server.error.is_empty() {
            lines.push((server.error.clone(), Tone::Error));
        }
        // The error of a server that cannot be reached is often one of them.
        lines.extend(
            server
                .problems
                .iter()
                .filter(|problem| **problem != server.error)
                .map(|problem| (problem.clone(), Tone::Warning)),
        );
        lines
    }
}
