//! What a project's worktrees still hold. The list on the Projects page
//! (`worktrees.list`), the words "Delete for good" adds in History, and what
//! a stopped session whose folder is gone can do: have the worktree made
//! again from its branch, or continue in the project. A list, not a manager:
//! nothing here removes anything.
use super::*;
use wks_native::{
    kernel::methods,
    requests::WorkspaceRequest,
    topology::{federation::host_of, hosts},
    workspace::{
        git::Worktree,
        projects::{self, same_dir},
    },
};

/// The list scrolls past this.
const LIST_HEIGHT: f32 = 320.;

#[derive(Default)]
pub(in crate::ui) struct WorktreesUi {
    /// The project whose worktrees the Projects page shows.
    open: Option<String>,
    /// The stopped session whose folder was last asked about, and the launch
    /// before that: a message to it may have failed since.
    asked: Option<(String, u64)>,
    /// The last `worktree-restore` answer used.
    restored: u64,
}

/// `path` is `folder` or inside it.
fn within(path: &str, folder: &str) -> bool {
    same_dir(path, folder)
        || path
            .strip_prefix(folder.trim_end_matches(['/', '\\']))
            .is_some_and(|rest| rest.starts_with(['/', '\\']))
}

impl Workspace {
    /// The folder of `session` is a worktree of its own on this machine.
    fn has_worktree(&self, session: &Session) -> bool {
        let (cwd, project) = (session.cwd.as_str(), session.project_cwd.as_str());
        let root = self.worktree_root();
        !cwd.is_empty()
            && host_of(session.id.as_str()).is_none()
            && (!project.is_empty() && !same_dir(cwd, project)
                || projects::in_worktree_root(cwd, root)
                || projects::worktree_repo(cwd, root).is_some())
    }

    fn check_worktree(&mut self, session: &Session, deleting: bool, cx: &mut Context<Self>) {
        if !self.has_worktree(session)
            || !self.view.shell.connected
            || !self.view.may_call(methods::WORKTREES_CHECK)
        {
            return;
        }
        let request = WorkspaceRequest::WorktreeCheck {
            cwd: session.cwd.to_string(),
            project: session.project_cwd.clone(),
            deleting,
        };
        // A read behind the page: it leaves the page's notice alone.
        self.command(Command::Request(request.into()), cx);
    }

    /// Called with every view: look at the folder of a stopped session once
    /// it is open, and take what came of a worktree being made again.
    pub(in crate::ui) fn sync_worktrees(&mut self, cx: &mut Context<Self>) {
        let restore = &self.view.workspace.worktree_restore;
        if !restore.is_loading() && restore.number > self.extras.worktrees.restored {
            self.extras.worktrees.restored = restore.number;
            let said = match (&restore.request, restore.failure()) {
                (_, Some(error)) => error.to_owned(),
                (Some(WorkspaceRequest::WorktreeRestore { branch, .. }), None) => {
                    format!("The worktree of {branch} is back.")
                }
                _ => String::new(),
            };
            // Each page shows its own notice.
            match self.screen {
                Screen::Projects => self.projects.notice = said,
                _ => self.extras.notice = said,
            }
            self.extras.worktrees.asked = None;
            self.read_worktrees(cx);
        }
        let Some(session) = self.selected_session().filter(|s| s.stopped()).cloned() else {
            self.extras.worktrees.asked = None;
            return;
        };
        let launches = self.view.launch.spawn_receipt.as_ref();
        let now = (session.id.to_string(), launches.map_or(0, |r| r.number));
        if self.view.shell.connected && self.extras.worktrees.asked.as_ref() != Some(&now) {
            self.extras.worktrees.asked = Some(now);
            self.check_worktree(&session, false, cx);
        }
    }

    /// The conversation is shown again: its folder may have gone meanwhile.
    pub(in crate::ui) fn recheck_folder(&mut self, cx: &mut Context<Self>) {
        self.extras.worktrees.asked = None;
        self.sync_worktrees(cx);
    }

    /// The stopped `session` is open and its folder is gone: what the hub
    /// found of it.
    pub(in crate::ui) fn lost_folder(&self, session: &Session) -> Option<&Worktree> {
        let slot = &self.view.workspace.worktree_check;
        let about = matches!(&slot.request,
            Some(WorkspaceRequest::WorktreeCheck { cwd, .. }) if *cwd == session.cwd);
        let found = slot.value.as_deref().filter(|_| about)?;
        (session.stopped() && !found.exists && host_of(session.id.as_str()).is_none())
            .then_some(found)
    }

    /// Where a session continuing `source` starts: its folder, or the project
    /// when that is gone.
    pub(in crate::ui) fn successor_folder(&self, source: &Session) -> String {
        match self.lost_folder(source) {
            Some(lost) if lost.project && !source.project_cwd.is_empty() => {
                source.project_cwd.clone()
            }
            _ => source.cwd.to_string(),
        }
    }

    /// Over the composer of a session whose folder is gone.
    pub(in crate::ui) fn render_lost_folder(&self, cx: &mut Context<Self>) -> Option<Div> {
        let session = self.selected_session()?;
        let lost = self.lost_folder(session)?;
        let p = self.palette();
        let restoring = self.view.loading("worktree-restore");
        let ready = self.view.shell.connected && !restoring;
        let what = match (&lost.branch, lost.project) {
            (Some(branch), _) => format!("Its branch {branch} is still there."),
            (None, true) => "Its branch is gone too.".into(),
            (None, false) => "So is its project.".into(),
        };
        let recreate = lost
            .branch
            .clone()
            .filter(|_| self.view.may_call(methods::WORKTREES_RESTORE))
            .map(|branch| {
                let request = WorkspaceRequest::WorktreeRestore {
                    cwd: session.project_cwd.clone(),
                    path: session.cwd.to_string(),
                    branch: branch.clone(),
                };
                let label = match restoring {
                    true => "Recreating…".to_owned(),
                    false => format!("Recreate worktree from {branch}"),
                };
                self.button_style("worktree-recreate", label, ready, true)
                    .debug_selector(|| "worktree-recreate".into())
                    .when(ready, |d| {
                        d.on_click(
                            cx.listener(move |this, _, _, cx| this.request(request.clone(), cx)),
                        )
                    })
            });
        let project = (lost.project && self.handoff_target(session).is_some()).then(|| {
            let source = session.clone();
            self.button_style(
                "worktree-use-project",
                "Continue in the project",
                ready,
                false,
            )
            .debug_selector(|| "worktree-use-project".into())
            .tooltip(|window, cx| {
                gpui_component::tooltip::Tooltip::new(
                    "Start a new session in the project folder, briefed on this one",
                )
                .build(window, cx)
            })
            .when(ready, |d| {
                d.on_click(cx.listener(move |this, _, window, cx| {
                    this.start_summary_handoff(&source, window, cx)
                }))
            })
        });
        Some(
            div()
                .debug_selector(|| "lost-folder".into())
                .flex()
                .flex_col()
                .gap_2()
                .child(chrome::notice_line(
                    format!("The folder {} is gone. {what}", session.cwd),
                    chrome::Tone::Warning,
                    p,
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(recreate)
                        .children(project),
                ),
        )
    }

    /// History is about to delete `session`: what does its worktree hold?
    pub(in crate::ui) fn check_before_delete(&mut self, id: &str, cx: &mut Context<Self>) {
        let sessions = &self.view.sessions;
        let lists = [&sessions.recent.value, &sessions.recent_search.value];
        let rows = lists.into_iter().flatten().flat_map(|list| &list.rows);
        let mut all = sessions.roster.iter().chain(rows.map(|row| &row.session));
        let session = all.find(|s| s.id == *id).cloned();
        drop(all);
        if let Some(session) = session {
            self.check_worktree(&session, true, cx);
        }
    }

    /// Work deleting `session` leaves in its worktree and nowhere else.
    pub(in crate::ui) fn delete_warning(&self, session: &Session) -> Option<String> {
        let slot = &self.view.workspace.worktree_delete_check;
        let about = matches!(&slot.request,
            Some(WorkspaceRequest::WorktreeCheck { cwd, .. }) if *cwd == session.cwd);
        let found = slot.ready().filter(|_| about && found_work(slot.ready()))?;
        let on = found.branch.as_deref();
        Some(format!(
            "{}{} stay in {}",
            found.only_here().join(" and "),
            on.map_or(String::new(), |branch| format!(" on {branch}")),
            found.path
        ))
    }

    pub(in crate::ui) fn worktrees_open(&self, path: &str) -> bool {
        let open = self.extras.worktrees.open.as_deref();
        open.is_some_and(|open| same_dir(open, path))
    }

    pub(in crate::ui) fn can_list_worktrees(&self) -> bool {
        self.view.shell.connected && self.view.may_call(methods::WORKTREES_LIST)
    }

    /// Show the worktrees of `path`, or put them away again.
    pub(in crate::ui) fn toggle_worktrees(&mut self, path: String, cx: &mut Context<Self>) {
        self.extras.worktrees.open = (!self.worktrees_open(&path)).then_some(path);
        self.read_worktrees(cx);
        cx.notify();
    }

    fn read_worktrees(&mut self, cx: &mut Context<Self>) {
        if let Some(cwd) = self.extras.worktrees.open.clone()
            && self.can_list_worktrees()
        {
            let request = WorkspaceRequest::Worktrees { cwd };
            self.command(Command::Request(request.into()), cx);
        }
    }

    /// The open project's worktrees, above the folders.
    pub(in crate::ui) fn render_worktrees(&self, cx: &mut Context<Self>) -> Option<Div> {
        let project = self.extras.worktrees.open.clone()?;
        let p = self.palette();
        let slot = &self.view.workspace.worktrees;
        let about = matches!(&slot.request,
            Some(WorkspaceRequest::Worktrees { cwd }) if *cwd == project);
        let found = slot.value.clone().filter(|_| about);
        let line = |text: String, tone| chrome::notice_line(text, tone, p);
        let body = match (&found, slot.failure().filter(|_| about)) {
            (_, Some(error)) if hosts::unsupported(error) => vec![line(
                "This hub is too old to list worktrees.".into(),
                chrome::Tone::Info,
            )],
            (_, Some(error)) => vec![line(error.to_owned(), chrome::Tone::Error)],
            (None, None) => vec![line(
                "Looking at the worktrees…".into(),
                chrome::Tone::Loading,
            )],
            (Some(list), None) => {
                let mut rows: Vec<Div> = list
                    .worktrees
                    .iter()
                    .filter(|row| !row.main)
                    .enumerate()
                    .map(|(ix, row)| self.render_worktree(ix, &project, row, cx))
                    .collect();
                if rows.is_empty() {
                    rows.push(line(
                        "No worktrees. A session started in one of its own shows here.".into(),
                        chrome::Tone::Info,
                    ));
                }
                if list.more > 0 {
                    rows.push(line(
                        format!("{} more not shown", list.more),
                        chrome::Tone::Info,
                    ));
                }
                rows.extend(self.render_leftover_branches(&list.branches));
                rows
            }
        };
        let (again, close) = (project.clone(), project.clone());
        Some(
            chrome::card(p)
                .debug_selector(|| "project-worktrees".into())
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(chrome::scale::BODY))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Worktrees of {}", self.project_name(&project))),
                        )
                        .child(
                            self.icon_button(
                                "worktrees-refresh",
                                "Look again",
                                IconName::Redo,
                                self.can_list_worktrees() && !slot.is_loading(),
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if this.worktrees_open(&again) {
                                        this.read_worktrees(cx)
                                    }
                                },
                            )),
                        )
                        .child(
                            self.icon_button("worktrees-close", "Close", IconName::Close, true)
                                .debug_selector(|| "worktrees-close".into())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_worktrees(close.clone(), cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .id("worktrees-list")
                        .max_h(px(LIST_HEIGHT))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .children(body),
                ),
        )
    }

    /// The sessions that ran in `row`'s folder, the last one first.
    fn sessions_in(&self, row: &Worktree) -> Vec<&Session> {
        let mut found: Vec<_> = self
            .view
            .sessions
            .roster
            .iter()
            .filter(|s| host_of(s.id.as_str()).is_none() && within(s.cwd.as_str(), &row.path))
            .collect();
        found.sort_by_key(|s| s.stopped());
        found
    }

    fn render_worktree(
        &self,
        ix: usize,
        project: &str,
        row: &Worktree,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let sessions = self.sessions_in(row);
        // A squashed or rebased merge leaves other commits on the default
        // branch than the ones here; the pull request knows.
        let merged = row.merged
            || sessions.iter().any(|s| {
                s.pull_request.as_ref().is_some_and(|link| {
                    link.state == "merged" && row.branch.as_ref() == Some(&link.source_branch)
                })
            });
        let mut facts: Vec<(String, u32)> = vec![];
        if !row.exists {
            facts.push(("folder is gone".into(), p.warning));
        }
        if let Some(error) = &row.error {
            facts.push((error.clone(), p.error));
        }
        facts.extend(row.only_here().into_iter().map(|held| (held, p.warning)));
        if merged {
            facts.push(("merged".into(), p.success));
        }
        if facts.is_empty() && row.exists {
            let text = match row.ahead {
                Some(0) | None => "nothing of its own",
                Some(_) => "pushed, not merged",
            };
            facts.push((text.into(), p.muted));
        }
        let who = match sessions.as_slice() {
            [] => "No session".to_owned(),
            [one] => one.title().to_string(),
            [one, rest @ ..] => format!("{} and {} more", one.title(), rest.len()),
        };
        let open = sessions.first().map(|s| s.id.clone());
        let can_spawn = self.view.shell.connected && !self.demo;
        let path = row.path.clone();
        let mut actions = div().flex_shrink_0().flex().items_center().gap_1();
        if let Some(id) = open {
            actions = actions.child(
                self.button_style(
                    SharedString::from(format!("worktree-open-{ix}")),
                    "Open",
                    true,
                    false,
                )
                .debug_selector(move || format!("worktree-open-{ix}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_screen(Screen::Conversation, window, cx);
                    this.command(Command::Select(id.clone()), cx);
                })),
            );
        }
        if row.exists {
            actions = actions.child(
                self.button_style(
                    SharedString::from(format!("worktree-new-{ix}")),
                    "New session here",
                    can_spawn,
                    false,
                )
                .debug_selector(move || format!("worktree-new-{ix}"))
                .when(can_spawn, |d| {
                    d.on_click(cx.listener(move |this, _, window, cx| {
                        this.new_agent_in_project(path.clone(), window, cx)
                    }))
                }),
            );
        } else if let Some(branch) = row.branch.clone() {
            let ready = can_spawn
                && !self.view.loading("worktree-restore")
                && self.view.may_call(methods::WORKTREES_RESTORE);
            let request = WorkspaceRequest::WorktreeRestore {
                cwd: project.to_owned(),
                path,
                branch,
            };
            actions = actions.child(
                self.button_style(
                    SharedString::from(format!("worktree-restore-{ix}")),
                    "Recreate",
                    ready,
                    false,
                )
                .debug_selector(move || format!("worktree-restore-{ix}"))
                .when(ready, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| this.request(request.clone(), cx)))
                }),
            );
        }
        div()
            .debug_selector(move || format!("worktree-row-{ix}"))
            .when(ix > 0, |d| {
                d.pt_2().border_t_1().border_color(rgb(p.border))
            })
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .font_family(mono_font())
                            .text_size(px(chrome::scale::META))
                            .child(row.branch.clone().unwrap_or_else(|| row.path.clone())),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(who),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x_3()
                            .text_size(px(chrome::scale::CAPTION))
                            .children(
                                facts
                                    .into_iter()
                                    .map(|(text, color)| div().text_color(rgb(color)).child(text)),
                            ),
                    ),
            )
            .child(actions)
    }

    /// Branches whose worktree is gone, with work the default branch lacks.
    fn render_leftover_branches(&self, branches: &[Worktree]) -> Option<Div> {
        let p = self.palette();
        if branches.is_empty() {
            return None;
        }
        let rows = branches.iter().map(|row| {
            let held = match row.only_here().join(", ") {
                held if held.is_empty() => "pushed, not merged".to_owned(),
                held => held,
            };
            div()
                .flex()
                .gap_3()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(mono_font())
                        .child(row.branch.clone().unwrap_or_default()),
                )
                .child(div().flex_shrink_0().text_color(rgb(p.muted)).child(held))
        });
        Some(
            div()
                .debug_selector(|| "worktree-branches".into())
                .pt_2()
                .border_t_1()
                .border_color(rgb(p.border))
                .flex()
                .flex_col()
                .gap_1()
                .text_size(px(chrome::scale::CAPTION))
                .child(
                    div()
                        .text_color(rgb(p.muted))
                        .child("Branches left without a worktree"),
                )
                .children(rows),
        )
    }
}

fn found_work(found: Option<&Worktree>) -> bool {
    found.is_some_and(|found| found.exists && !found.only_here().is_empty())
}

#[cfg(test)]
mod tests {
    use super::within;

    #[test]
    fn a_session_belongs_to_the_worktree_it_ran_in() {
        assert!(within("/w/shop/fix", "/w/shop/fix"));
        assert!(within("/w/shop/fix/api", "/w/shop/fix/"));
        assert!(within("C:\\w\\fix\\api", "C:\\w\\fix"));
        assert!(!within("/w/shop/fix-2", "/w/shop/fix"));
        assert!(!within("/w/shop", "/w/shop/fix"));
    }
}
