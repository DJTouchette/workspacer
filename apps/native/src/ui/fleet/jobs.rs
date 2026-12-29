//! The Jobs page: the hub's scheduled jobs and their runs, for reading and
//! approving. There is deliberately no form: agents write jobs (the
//! `scheduled-jobs` skill and `propose_job`), and here the user approves a
//! proposal, pauses, resumes, runs or removes one. The model and the writes
//! live in `wks_native::fleet::jobs`.
//!
//! A Runs tab shows every job's runs together, newest first and grouped by
//! day, each opening to its full output; each job row carries a strip of its
//! last runs so a failing job stands out without opening it.
use super::*;
use gpui_component::{Disableable, switch::Switch};
use wks_native::conversation::timing::now_ms;
use wks_native::fleet::jobs::{self, Job, Run};
use wks_native::fleet::requests::JobAction;
use wks_native::requests::FleetRequest;

const REMOTE_DESCRIPTION: &str =
    "Work the hub runs on a schedule, even while this window is closed.";
// This app is the hub: what closing the window does decides what jobs do.
const KEPT_DESCRIPTION: &str = "Work Workspacer runs on a schedule. Closing this window minimizes it and jobs keep running, until you quit.";
const SERVICE_DESCRIPTION: &str = "Work Workspacer runs on a schedule. Its hub is a service, so jobs run while you are logged in, with this app open or closed.";
const CLOSES_DESCRIPTION: &str = "Work Workspacer runs on a schedule while it is open. Closing this window stops jobs; one that came due meanwhile runs once when you open it again.";
const JOBS_FOOTER: &str = "To add or change a job, ask any agent. What it proposes waits here, switched off, until you approve it.";
const NO_JOBS_TITLE: &str = "No jobs yet";
const NO_JOBS: &str = "Ask any agent for one, for example “every weekday at 7, run the tests and wake an agent if anything fails.” What it proposes waits here until you approve it.";
const UNAVAILABLE_TITLE: &str = "Couldn’t load jobs";
const UNAVAILABLE: &str =
    "The hub didn’t list its jobs. It may be a version without jobs, or the request failed.";
const PROPOSAL_NOTE: &str =
    "An agent proposed this. It does nothing until you approve it, so read it first.";
const CHANGE_NOTE: &str = "An agent proposed this change. The job keeps running as it is until you approve; approving keeps its history and whether it is paused.";
const WORKTREE_TIP: &str = "The agent gets its own copy of the repository, on a branch of its own, instead of editing the folder you work in. The folder must be in a git repository.";
const RUNS_UNSUPPORTED: &str =
    "This hub can’t list every job’s runs together. Open a job to see its own.";
/// Runs a job row's strip shows, oldest to newest.
const STRIP_RUNS: usize = 10;

impl Workspace {
    /// The newest list the hub returned, from a read or from a write (which
    /// answers with the refreshed list).
    pub(in crate::ui) fn jobs_description(&self) -> &'static str {
        if self.extras.hub_service {
            return SERVICE_DESCRIPTION;
        }
        match (self.extras.local_paths, self.settings.keep_running) {
            (false, _) => REMOTE_DESCRIPTION,
            (true, true) => KEPT_DESCRIPTION,
            (true, false) => CLOSES_DESCRIPTION,
        }
    }

    /// Whether closing the window minimizes it instead of quitting.
    pub(in crate::ui) fn set_keep_running(&mut self, keep: bool, cx: &mut Context<Self>) {
        self.settings.keep_running = keep;
        self.extras.keep_running.set(keep);
        self.save_settings(cx);
    }

    /// The switch that decides whether jobs outlive this window.
    fn keep_jobs_running(&self, cx: &mut Context<Self>) -> Option<Div> {
        self.keep_running_switch("jobs-keep-running", cx)
    }

    /// "Keep running when closed", where this app is the hub that others
    /// depend on. `id` names the one place it is shown.
    pub(in crate::ui) fn keep_running_switch(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.extras.local_paths || self.extras.hub_service {
            return None;
        }
        let p = self.palette();
        Some(
            div()
                .debug_selector(move || id.into())
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(chrome::scale::META))
                .text_color(rgb(p.muted))
                .child(
                    Switch::new((id, 0usize))
                        .checked(self.settings.keep_running)
                        .tooltip("Keep running when closed")
                        .on_click(
                            cx.listener(|this, checked, _, cx| this.set_keep_running(*checked, cx)),
                        ),
                )
                .child("Keep running when closed"),
        )
    }

    /// Jobs agents proposed that wait for the user.
    pub(in crate::ui) fn jobs_waiting(&self) -> usize {
        let rows = self.view.fleet.job_rows().unwrap_or_default();
        rows.iter().filter(|job| job.proposal()).count()
    }

    pub(in crate::ui) fn job_rows(&self) -> Option<Vec<Job>> {
        self.view.fleet.job_rows().map(<[Job]>::to_vec)
    }

    fn job_busy(&self) -> bool {
        self.view.fleet.job_action.is_loading()
    }

    fn job_action(&mut self, action: JobAction, cx: &mut Context<Self>) {
        self.extras.job_confirm_remove = None;
        self.request(FleetRequest::JobAction(action), cx);
    }

    fn toggle_job(&mut self, id: &str, cx: &mut Context<Self>) {
        self.extras.job_confirm_remove = None;
        if self.extras.job_expanded.as_deref() == Some(id) {
            self.extras.job_expanded = None;
        } else {
            self.extras.job_expanded = Some(id.to_owned());
            self.request(FleetRequest::JobHistory { id: id.to_owned() }, cx);
        }
        cx.notify();
    }

    /// Every job's runs, newest first, once the hub has answered them. The
    /// ones still at work come from the jobs themselves.
    pub(in crate::ui) fn job_runs(&self) -> Option<Vec<Run>> {
        let ended = &self.view.fleet.runs.ready()?.0;
        let mut runs: Vec<Run> = self
            .view
            .fleet
            .job_rows()
            .into_iter()
            .flatten()
            .filter_map(|job| job.run.clone())
            .collect();
        runs.extend(ended.iter().cloned());
        runs.sort_by_key(|run| std::cmp::Reverse(run.started_at));
        Some(runs)
    }

    /// Open the session a run started, archived ones too: the sidebar no
    /// longer lists those, and their transcript is read as from History.
    fn open_run_session(
        &mut self,
        id: &str,
        job_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view.sessions.roster.iter().any(|s| s.id == id) {
            return self.open_alerted_session(id.to_owned(), window, cx);
        }
        let job = self
            .job_rows()
            .and_then(|jobs| jobs.into_iter().find(|job| job.id == job_id));
        self.open_recent(
            job.map_or_else(|| jobs::ended_session(id), |job| job.session(id)),
            window,
            cx,
        );
    }

    pub(in crate::ui) fn render_jobs(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let rows = self.job_rows();
        let list = rows.clone().unwrap_or_default();
        let runs = self.job_runs();
        // A failed read matters on its own only while there is nothing to
        // show; over a listed page it is a line above the (older) rows.
        let read_error = self.view.fleet.jobs.failure().map(str::to_owned);
        let page = div()
            .flex()
            .flex_col()
            .gap_3()
            .children(self.keep_jobs_running(cx))
            .child(self.job_tabs(&list, runs.as_deref(), cx))
            .when(rows.is_some(), |d| {
                d.children(
                    read_error
                        .clone()
                        .map(|e| chrome::notice_line(e, chrome::Tone::Error, p)),
                )
            })
            .child(self.feature_message("job-action"));
        if self.extras.job_runs_tab {
            return page.child(self.render_run_history(&list, runs, cx));
        }
        let Some(rows) = rows else {
            return page.child(match read_error {
                Some(error) => self.jobs_unavailable(error, cx),
                None => div().py_2().child(chrome::notice_line(
                    "Loading jobs…",
                    chrome::Tone::Loading,
                    p,
                )),
            });
        };
        if rows.is_empty() {
            return page.child(jobs_state(
                IconName::Calendar,
                NO_JOBS_TITLE,
                NO_JOBS,
                p.muted,
                p,
            ));
        }
        // Proposals sort first; they are what the page needs from the user.
        let waiting = rows.iter().filter(|j| j.proposal()).count();
        let mut page = page;
        for (ix, job) in rows.iter().enumerate() {
            if waiting > 0 && ix == 0 {
                page = page.child(group_label("Needs your approval", p.warning));
            } else if waiting > 0 && ix == waiting {
                page = page.child(group_label("Scheduled", p.muted).pt_2());
            }
            page = page.child(self.render_job(ix, job, &rows, runs.as_deref(), cx));
        }
        page.child(
            div()
                .pt_1()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(JOBS_FOOTER),
        )
    }

    /// The hub did not answer `jobs.list`: say so plainly, with its reason
    /// and a way to ask again, instead of opening on a bare error.
    fn jobs_unavailable(&self, error: String, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let connected = self.view.shell.connected;
        jobs_state(
            IconName::TriangleAlert,
            UNAVAILABLE_TITLE,
            UNAVAILABLE,
            p.warning,
            p,
        )
        .debug_selector(|| "jobs-unavailable".into())
        .child(
            div()
                .max_w(px(420.))
                .text_center()
                .font_family(mono_font())
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(error),
        )
        .child(
            div().pt_1().child(
                self.button("jobs-retry", "Try again", connected)
                    .debug_selector(|| "jobs-retry".into())
                    .when(connected, |d| {
                        d.on_click(cx.listener(|this, _, _, cx| {
                            this.request(FleetRequest::Jobs, cx);
                            this.request(FleetRequest::JobRuns, cx);
                        }))
                    }),
            ),
        )
    }

    /// Jobs / Runs, a segmented control; Runs counts today's failures.
    fn job_tabs(&self, list: &[Job], runs: Option<&[Run]>, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let now = now_ms();
        let failed_today = runs.map_or(0, |runs| {
            runs.iter()
                .filter(|r| r.status == "error" && timing::day_label(r.started_at, now) == "Today")
                .count()
        });
        let waiting = list.iter().filter(|j| j.proposal()).count();
        let segment =
            |id: &'static str, label: String, runs_tab: bool, alert: Option<(String, u32)>| {
                let active = self.extras.job_runs_tab == runs_tab;
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .px_3()
                    .py(px(4.))
                    .rounded(px(p.control_radius))
                    .text_size(px(chrome::scale::META))
                    .font_weight(FontWeight::MEDIUM)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(active, |d| {
                        d.bg(rgb(p.surface))
                            .text_color(rgb(p.text))
                            .shadow(chrome::floating_shadow(p))
                    })
                    .when(!active, |d| {
                        d.text_color(rgb(p.muted))
                            .cursor_pointer()
                            .hover(|s| s.text_color(rgb(p.text)))
                    })
                    .child(label)
                    .when_some(alert, |d, (text, color)| {
                        d.child(
                            div()
                                .px(px(6.))
                                .rounded_full()
                                .bg(tint(color, 0.14))
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(color))
                                .child(text),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.extras.job_runs_tab != runs_tab {
                            this.extras.job_runs_tab = runs_tab;
                            if runs_tab {
                                this.request(FleetRequest::JobRuns, cx);
                            }
                            cx.notify();
                        }
                    }))
            };
        let scheduled = list.len() - waiting;
        let jobs_label = if scheduled == 0 {
            "Jobs".to_owned()
        } else {
            format!("Jobs {scheduled}")
        };
        div().flex().child(
            div()
                .p(px(2.))
                .flex()
                .gap(px(2.))
                .rounded(px(p.control_radius + 2.))
                .bg(rgb(p.selected))
                .child(segment(
                    "jobs-tab-jobs",
                    jobs_label,
                    false,
                    (waiting > 0).then(|| (format!("{waiting} to approve"), p.warning)),
                ))
                .child(segment(
                    "jobs-tab-runs",
                    "Runs".to_owned(),
                    true,
                    (failed_today > 0).then(|| (format!("{failed_today} failed today"), p.error)),
                )),
        )
    }

    /// Every job's runs, grouped by day; a run opens to its full output.
    fn render_run_history(
        &self,
        list: &[Job],
        runs: Option<Vec<Run>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let caption = |text: String, color: u32| {
            div()
                .py_6()
                .text_center()
                .text_size(px(chrome::scale::META))
                .text_color(rgb(color))
                .child(text)
        };
        let Some(runs) = runs else {
            return div().py_2().child(if self.view.fleet.runs.error.is_some() {
                chrome::notice_line(RUNS_UNSUPPORTED, chrome::Tone::Info, p)
            } else {
                chrome::notice_line("Loading runs…", chrome::Tone::Loading, p)
            });
        };
        let failed_only = self.extras.job_failed_only;
        let failed = runs.iter().filter(|r| r.status == "error").count();
        let filter = |id: &'static str, label: String, value: bool| {
            let active = failed_only == value;
            div()
                .id(id)
                .debug_selector(move || id.into())
                .px_2()
                .py(px(3.))
                .rounded(px(p.control_radius))
                .text_size(px(chrome::scale::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .when(active, |d| d.bg(rgb(p.selected)).text_color(rgb(p.text)))
                .when(!active, |d| {
                    d.text_color(rgb(p.muted))
                        .cursor_pointer()
                        .hover(|s| s.text_color(rgb(p.text)))
                })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.extras.job_failed_only = value;
                    cx.notify();
                }))
        };
        let shown: Vec<Run> = runs
            .into_iter()
            .filter(|r| !failed_only || r.status == "error")
            .collect();
        let now = now_ms();
        let mut page = div().flex().flex_col().gap_3().child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(filter("job-runs-all", "All".into(), false))
                .child(filter(
                    "job-runs-failed",
                    format!("Failed ({failed})"),
                    true,
                )),
        );
        if shown.is_empty() {
            return page.child(caption(
                if failed_only {
                    "No failed runs."
                } else {
                    "No runs yet. Runs show here as jobs fire."
                }
                .into(),
                p.muted,
            ));
        }
        // Runs are newest first, so a day's runs are adjacent: label each
        // run once and start a group where the label changes.
        let days: Vec<String> = shown
            .iter()
            .map(|run| timing::day_label(run.started_at, now))
            .collect();
        let mut ix = 0;
        while ix < shown.len() {
            let day = days[ix].clone();
            let mut card = chrome::card(p).flex().flex_col().overflow_hidden();
            let start = ix;
            while ix < shown.len() && days[ix] == day {
                card = card.child(self.run_row(ix, ix > start, &shown[ix], list, cx));
                ix += 1;
            }
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .px_1()
                            .text_size(px(chrome::scale::CAPTION))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.muted))
                            .child(day),
                    )
                    .child(card),
            );
        }
        page
    }

    /// One run in the history: how it went, which job, when and how long,
    /// then its first line of output; open, its whole output and where to
    /// go next.
    fn run_row(
        &self,
        ix: usize,
        divided: bool,
        run: &Run,
        list: &[Job],
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let key = (run.job_id.clone(), run.started_at);
        let open = self.extras.job_run_open.as_ref() == Some(&key);
        let job = list.iter().find(|j| j.id == run.job_id);
        let color = run_color(run, p);
        let toggle = key.clone();
        // A spawn run names the session it started, by its title, with a way
        // straight to it; the bare id stays in the opened detail.
        let session = run.spawned().map(str::to_owned);
        let listed = session
            .as_ref()
            .and_then(|id| self.view.sessions.roster.iter().find(|s| s.id == *id));
        let summary = match listed {
            // What it said is worth more than its name.
            _ if !run.session.is_empty() && !run.detail.is_empty() => run.summary().to_owned(),
            Some(session) => format!("→ {}", self.session_title(session)),
            None => run.summary().to_owned(),
        };
        let job_id = run.job_id.clone();
        let meta = [run_word(run).to_owned(), run.duration()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let header = div()
            .id(("job-run", ix))
            .debug_selector(move || format!("job-run-{ix}"))
            .px_4()
            .py(px(10.))
            .flex()
            .items_center()
            .gap_3()
            .min_w_0()
            .cursor_pointer()
            .hover(|s| s.bg(chrome::tonal(p, alpha::FAINT)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.extras.job_run_open = if this.extras.job_run_open.as_ref() == Some(&toggle) {
                    None
                } else {
                    Some(toggle.clone())
                };
                cx.notify();
            }))
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px(12.))
                .flex_shrink_0()
                .text_color(rgb(p.muted)),
            )
            .child(status_dot(color, 8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(chrome::scale::META))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if job.is_some() { p.text } else { p.muted }))
                                    .child(
                                        job.map_or("Removed job".to_owned(), |j| j.name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(chrome::scale::CAPTION))
                                    // Failures carry the colour; the rest
                                    // leave it to the dot.
                                    .text_color(rgb(if run.status == "error" {
                                        color
                                    } else {
                                        p.muted
                                    }))
                                    .child(meta),
                            ),
                    )
                    .when(!summary.is_empty(), |d| {
                        d.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(mono_font())
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(summary),
                        )
                    }),
            )
            .when_some(session, |d, id| {
                d.child(
                    self.quiet_button(
                        SharedString::from(format!("job-run-row-session-{ix}")),
                        "Open",
                        IconName::ArrowRight,
                        true,
                    )
                    .debug_selector(move || format!("job-run-row-session-{ix}"))
                    .py_1()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.open_run_session(&id, &job_id, window, cx)
                    })),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(mono_font())
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(jobs::clock(run.started_at, self.settings.twelve_hour_clock)),
            );
        div()
            .flex()
            .flex_col()
            .when(divided, |d| d.border_t_1().border_color(rgb(p.border)))
            .child(header)
            .when(open, |d| d.child(self.run_detail(ix, run, job, cx)))
    }

    fn run_detail(&self, ix: usize, run: &Run, job: Option<&Job>, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let now = now_ms();
        let mut when = format!(
            "Started {} ({})",
            timing::timestamp_label(Some(run.started_at), now, self.settings.twelve_hour_clock),
            jobs::since(run.started_at, now)
        );
        if !run.duration().is_empty() {
            when = format!("{when} · took {}", run.duration());
        }
        let session = run.spawned().map(str::to_owned);
        let run_job = run.job_id.clone();
        let job_id = job.map(|j| j.id.clone());
        div()
            .debug_selector(move || format!("job-run-detail-{ix}"))
            .px_4()
            .pb_3()
            .pl(px(44.))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(when),
            )
            .child(
                div()
                    .p_3()
                    .rounded(px(p.control_radius))
                    .bg(rgb(p.code_block))
                    .font_family(mono_font())
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(if run.status == "error" {
                        p.error
                    } else {
                        p.prose
                    }))
                    .child(if run.waiting() {
                        "The agent waits for your answer. Open the session to give it.".to_owned()
                    } else if run.open() {
                        "The agent is still working.".to_owned()
                    } else if run.detail.trim().is_empty() {
                        "No output.".to_owned()
                    } else {
                        run.detail.trim_end().to_owned()
                    }),
            )
            .when(session.is_some() || job_id.is_some(), |d| {
                d.child(
                    div()
                        .flex()
                        .gap_1()
                        .when_some(session, |d, id| {
                            d.child(
                                self.button(
                                    SharedString::from(format!("job-run-session-{ix}")),
                                    "Open session",
                                    true,
                                )
                                .debug_selector(move || format!("job-run-session-{ix}"))
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.open_run_session(&id, &run_job, window, cx)
                                    },
                                )),
                            )
                        })
                        .when_some(job_id, |d, id| {
                            d.child(
                                self.button(
                                    SharedString::from(format!("job-run-job-{ix}")),
                                    "Show job",
                                    true,
                                )
                                .debug_selector(move || format!("job-run-job-{ix}"))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.extras.job_runs_tab = false;
                                        this.extras.job_expanded = None;
                                        this.toggle_job(&id, cx);
                                    },
                                )),
                            )
                        }),
                )
            })
    }

    /// A job's last runs as small bars, oldest to newest.
    fn run_strip(&self, id: &str, runs: Option<&[Run]>) -> Option<Div> {
        let p = self.palette();
        let mut last: Vec<&Run> = runs?
            .iter()
            .filter(|r| r.job_id == id)
            .take(STRIP_RUNS)
            .collect();
        if last.is_empty() {
            return None;
        }
        last.reverse();
        Some(
            div()
                .flex_shrink_0()
                .flex()
                .items_end()
                .gap(px(2.))
                .children(last.into_iter().map(|run| {
                    div()
                        .w(px(4.))
                        .h(px(if run.status == "error" { 12. } else { 8. }))
                        .rounded(px(radius::HAIRLINE))
                        .bg(rgb(run_color(run, p)))
                })),
        )
    }

    fn render_job(
        &self,
        ix: usize,
        job: &Job,
        all: &[Job],
        runs: Option<&[Run]>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        // What the card shows and Approve sends: what the user picked.
        let mut picked = job.clone();
        // What the job itself allows, not what was picked for it.
        let choices = job.access_choices(&self.view.launch.codex_access);
        if let Some(access) = self.extras.job_access_picks.get(&job.id)
            && choices.contains(access)
        {
            picked = picked.with_access(*access);
        }
        if let Some(worktree) = self.extras.job_worktree_picks.get(&job.id)
            && job.proposal()
        {
            picked = picked.with_worktree(*worktree);
        }
        let job = &picked;
        let expanded = self.extras.job_expanded.as_deref() == Some(job.id.as_str());
        let target = job
            .change()
            .then(|| all.iter().find(|j| j.id == job.replaces))
            .flatten();
        let now = now_ms();
        let proposal = job.proposal();
        let paused = !job.enabled && !proposal;
        let mut when = wks_native::fleet::jobs::schedule_label(
            &job.spec["trigger"],
            self.settings.twelve_hour_clock,
        )
        .unwrap_or_else(|| job.trigger_summary());
        if job.enabled
            && let Some(at) = job.next_run_at
        {
            when = format!("{when} · next {}", jobs::until(at, now));
        }
        if job.change() {
            let name = target.map_or("a removed job", |t| t.name.as_str());
            when = format!("{when} · changes {name}, proposed by {}", job.proposed_by);
        } else if proposal {
            when = format!("{when} · proposed by {}", job.proposed_by);
        }
        let toggle = job.id.clone();
        let header = div()
            .id(("job-row", ix))
            .min_w_0()
            .px_4()
            .py_3()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_job(&toggle, cx)))
            .child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px(12.))
                .flex_shrink_0()
                .text_color(rgb(p.muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(220.))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(chrome::scale::BODY))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if paused { p.muted } else { p.text }))
                                    .child(job.name.clone()),
                            )
                            .children(self.job_chip(job, p))
                            .child(div().flex_1())
                            .child(self.job_status(job, now))
                            .children((!proposal).then(|| self.run_strip(&job.id, runs)).flatten()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(chrome::scale::META))
                            .text_color(rgb(if paused { p.muted } else { p.prose }))
                            .child(when),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font())
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .debug_selector(move || format!("job-action-{ix}"))
                            .child(if job.host().is_empty() {
                                job.action_summary()
                            } else {
                                // Queued work says where; inline is the default
                                // and stays unsaid (Details shows it).
                                format!("{} · {}", job.action_summary(), job.host_label())
                            }),
                    )
                    .children(job.problems.iter().map(|problem| {
                        chrome::notice_line(problem.clone(), chrome::Tone::Error, p)
                            .debug_selector(move || format!("job-problem-{ix}"))
                    })),
            )
            .child(self.job_actions(ix, job, target, cx));
        let card = chrome::card(p)
            .debug_selector(move || format!("job-row-{ix}"))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(header)
            .child(self.job_access_line(ix, job))
            .children(self.job_access_picker(ix, job, choices, cx))
            .children(
                (proposal || expanded)
                    .then(|| self.job_worktree_switch(ix, job, cx))
                    .flatten(),
            )
            .when(expanded, |d| d.child(self.job_detail(job, target)));
        if !proposal {
            return card;
        }
        // What waits on the user: a warning rule down its edge and a faint
        // warning wash, so it reads as "needs you" before it is read.
        card.border_color(tint(p.warning, 0.4))
            .bg(tint(p.warning, 0.05))
            .relative()
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(3.))
                    .bg(rgb(p.warning)),
            )
    }

    /// What the job may do without the user, on every card: a job that asks
    /// stops until somebody answers, and full access is never a surprise.
    fn job_access_line(&self, ix: usize, job: &Job) -> Div {
        let p = self.palette();
        let full = job.access.full();
        div()
            .debug_selector(move || format!("job-access-{ix}"))
            .px_4()
            .pl(px(44.))
            .pb_3()
            .text_size(px(chrome::scale::CAPTION))
            .text_color(rgb(if full { p.warning } else { p.muted }))
            .when(full, |d| d.font_weight(FontWeight::MEDIUM))
            .child(format!("Access: {}", job.access.words()))
    }

    /// The user's own choice of access before approving a proposal.
    fn job_access_picker(
        &self,
        ix: usize,
        job: &Job,
        choices: Vec<Permission>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if choices.is_empty() {
            return None;
        }
        let p = self.palette();
        let enabled = self.view.shell.connected && !self.demo && !self.job_busy();
        let selected = match job.access {
            jobs::Access::Session(permission) => Some(permission),
            _ => None,
        };
        let id = job.id.clone();
        Some(
            div()
                .px_4()
                .pb_3()
                .pl(px(44.))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child("Approve with"),
                )
                .child(
                    div().id(("job-access-picker", ix)).flex().child(
                        self.segmented_enabled(
                            "job-access-choice",
                            choices
                                .into_iter()
                                .map(|choice| (Some(choice), choice.label().to_owned()))
                                .collect(),
                            selected,
                            enabled,
                            move |this, choice, _, cx| {
                                if let Some(choice) = choice {
                                    this.extras.job_access_picks.insert(id.clone(), choice);
                                }
                                cx.notify();
                            },
                            cx,
                        ),
                    ),
                ),
        )
    }

    /// Whether the job's session works in a worktree of its own or in the
    /// folder the user has open. On a proposal it is part of approving it.
    fn job_worktree_switch(&self, ix: usize, job: &Job, cx: &mut Context<Self>) -> Option<Div> {
        if !job.starts_session() {
            return None;
        }
        let p = self.palette();
        let enabled = self.view.shell.connected && !self.demo && !self.job_busy();
        let (id, proposal, before) = (job.id.clone(), job.proposal(), job.clone());
        Some(
            div()
                .debug_selector(move || format!("job-worktree-{ix}"))
                .px_4()
                .pb_3()
                .pl(px(44.))
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(chrome::scale::META))
                .text_color(rgb(p.muted))
                .child(
                    div()
                        .debug_selector(move || format!("job-worktree-switch-{ix}"))
                        .child(
                            Switch::new(("job-worktree", ix))
                                .checked(job.worktree())
                                .disabled(!enabled)
                                .tooltip(WORKTREE_TIP)
                                .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                    if proposal {
                                        this.extras.job_worktree_picks.insert(id.clone(), *checked);
                                        cx.notify();
                                    } else {
                                        let spec = before.with_worktree(*checked).spec;
                                        this.job_action(JobAction::Save(spec), cx);
                                    }
                                })),
                        ),
                )
                .child("Work in a worktree of its own"),
        )
    }

    /// The state beside a job's name: waiting for approval, running, or
    /// switched off.
    fn job_chip(&self, job: &Job, p: Palette) -> Option<Div> {
        let (text, color) = if job.change() {
            ("Proposed change", p.warning)
        } else if job.proposal() {
            // Its group, rule and wash already say it waits on the user.
            return None;
        } else if job.run.as_ref().is_some_and(Run::waiting) {
            ("Needs approval", p.warning)
        } else if job.running {
            ("Running", p.busy)
        } else if !job.enabled {
            ("Paused", p.muted)
        } else {
            return None;
        };
        Some(chip(text, color, p))
    }

    /// Right of a job's name: how its last run went.
    fn job_status(&self, job: &Job, now: i64) -> Div {
        let p = self.palette();
        let caption = |text: String, color: u32| {
            div()
                .flex_shrink_0()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(color))
                .child(text)
        };
        // An open run is the chip's to tell.
        if job.proposal() || (job.last_run.is_none() && job.running) {
            return div();
        }
        let Some(run) = &job.last_run else {
            return caption("Not run yet".into(), p.muted);
        };
        let at = run.finished_at.unwrap_or(run.started_at);
        let color = run_color(run, p);
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(status_dot(color, 6.))
            .child(caption(
                format!("{} {}", run_word(run), jobs::since(at, now)),
                if run.status == "ok" { p.muted } else { color },
            ))
    }

    fn job_actions(
        &self,
        ix: usize,
        job: &Job,
        target: Option<&Job>,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled = self.view.shell.connected && !self.demo && !self.job_busy();
        let id = job.id.clone();
        let proposal = job.proposal();
        let confirming = self.extras.job_confirm_remove.as_deref() == Some(id.as_str());
        let remove_id = id.clone();
        // Removing is quiet until it is asked for; the second click, which
        // deletes the history too, is the one that looks destructive.
        let remove = if confirming {
            self.danger_button(job_control("remove", ix), "Remove job and history", enabled)
        } else {
            self.job_quiet(
                job_control("remove", ix),
                if proposal { "Reject" } else { "Remove" },
                enabled,
            )
        }
        .debug_selector(move || format!("job-remove-{ix}"))
        .when(enabled, |d| {
            d.on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.remove_job(&remove_id, proposal, cx);
            }))
        });
        let row = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_1()
            .child(remove);
        if proposal {
            // A change whose job is gone has nothing left to change.
            let can_approve = enabled && (!job.change() || target.is_some());
            let approval = job.approval();
            // Proposals sort first: the first is the page's one primary
            // action, the rest stay tonal.
            let approve = self
                .button_style(job_control("approve", ix), "Approve", can_approve, ix == 0)
                .debug_selector(move || format!("job-approve-{ix}"))
                .when(can_approve, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.job_action(JobAction::Save(approval.clone()), cx);
                    }))
                });
            return row.child(approve);
        }
        let paused = job.with_enabled(!job.enabled);
        let pause_label = if job.enabled { "Pause" } else { "Resume" };
        let pause = self
            .button(job_control("pause", ix), pause_label, enabled)
            .debug_selector(move || format!("job-pause-{ix}"))
            .when(enabled, |d| {
                d.on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.job_action(JobAction::Save(paused.clone()), cx);
                }))
            });
        let can_run = enabled && !job.running;
        let run = self
            .button(job_control("run", ix), "Run now", can_run)
            .debug_selector(move || format!("job-run-{ix}"))
            .when(can_run, |d| {
                d.on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.job_action(JobAction::Run(id.clone()), cx);
                }))
            });
        row.child(pause).child(run)
    }

    /// A text-only, low-emphasis row action.
    fn job_quiet(&self, id: SharedString, label: &'static str, enabled: bool) -> Stateful<Div> {
        let p = self.palette();
        chrome::interactive_control(div().id(id), p, enabled)
            .px_3()
            .py_2()
            .rounded(px(p.control_radius))
            .font_weight(FontWeight::MEDIUM)
            .text_size(px(chrome::scale::META))
            .text_color(rgb(if enabled { p.muted } else { p.disabled }))
            .when(enabled, |d| {
                d.cursor_pointer().hover_text_style(|s| {
                    s.bg(chrome::tonal(p, alpha::REST)).text_color(rgb(p.text))
                })
            })
            .child(label)
    }

    /// A proposal goes on one click; a job carries history, so removing it
    /// takes a second.
    fn remove_job(&mut self, id: &str, proposal: bool, cx: &mut Context<Self>) {
        if proposal || self.extras.job_confirm_remove.as_deref() == Some(id) {
            self.job_action(JobAction::Remove(id.to_owned()), cx);
        } else {
            self.extras.job_confirm_remove = Some(id.to_owned());
            cx.notify();
        }
    }

    /// The whole spec (beside the job a change would replace) and, for an
    /// approved job, its recent runs.
    fn job_detail(&self, job: &Job, target: Option<&Job>) -> Div {
        let p = self.palette();
        let note = if job.change() {
            Some(CHANGE_NOTE)
        } else if job.proposal() {
            Some(PROPOSAL_NOTE)
        } else {
            None
        };
        div()
            .debug_selector(|| "job-detail".into())
            .border_t_1()
            .border_color(rgb(p.border))
            .pr_4()
            .pt_3()
            .pb_4()
            .pl(px(44.))
            .flex()
            .flex_col()
            .gap_3()
            .children(note.map(|note| chrome::notice_line(note, chrome::Tone::Warning, p)))
            .map(|d| match target {
                Some(current) => d
                    .child(self.spec_block(Some("Now"), current, None))
                    .child(self.spec_block(Some("Proposed"), job, Some(current))),
                None => d.child(self.spec_block(None, job, None)),
            })
            .when(!job.proposal(), |d| d.child(self.job_history(&job.id)))
    }

    /// The spec field by field, its schedule in the same plain words as
    /// the row.
    fn job_details(&self, job: &Job) -> Vec<(String, String)> {
        let plain = wks_native::fleet::jobs::schedule_label(
            &job.spec["trigger"],
            self.settings.twelve_hour_clock,
        );
        job.details()
            .into_iter()
            .map(|(label, value)| match (&plain, label.as_str()) {
                (Some(plain), "When") => (label, plain.clone()),
                _ => (label, value),
            })
            .collect()
    }

    fn spec_block(&self, title: Option<&'static str>, job: &Job, base: Option<&Job>) -> Div {
        let p = self.palette();
        let before = base.map(|base| self.job_details(base));
        div()
            .flex()
            .flex_col()
            .gap_1()
            .children(title.map(|title| {
                div()
                    .text_size(px(chrome::scale::CAPTION))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.muted))
                    .child(title)
            }))
            .children(self.job_details(job).into_iter().map(|(label, value)| {
                let changed = before
                    .as_ref()
                    .is_some_and(|rows| !rows.iter().any(|row| row.0 == label && row.1 == value));
                div()
                    .flex()
                    .gap_3()
                    .min_w_0()
                    .child(
                        div()
                            .w(px(72.))
                            .flex_shrink_0()
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(if changed { p.warning } else { p.muted }))
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(mono_font())
                            .text_size(px(chrome::scale::CAPTION))
                            .when(label == "Access" && job.access.full(), |d| {
                                d.text_color(rgb(p.warning))
                            })
                            .child(value),
                    )
            }))
    }

    fn job_history(&self, id: &str) -> Div {
        let p = self.palette();
        let state = Some(&self.view.fleet.history).filter(
            |s| matches!(&s.request, Some(FleetRequest::JobHistory { id: asked }) if asked == id),
        );
        let caption = |text: &'static str| {
            div()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(text)
        };
        // A run's end reads them again; the ones shown stay meanwhile.
        let Some(state) = state.filter(|s| !s.loading || s.value.is_some()) else {
            return caption("Loading runs…");
        };
        if let Some(error) = &state.error {
            return div()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.error))
                .child(error.clone());
        }
        let runs = state.value.as_deref().map_or(&[][..], |runs| &runs.0);
        if runs.is_empty() {
            return caption("No runs yet.");
        }
        let now = now_ms();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(px(chrome::scale::CAPTION))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.muted))
                    .child("Recent runs"),
            )
            .children(runs.iter().take(8).map(|run| {
                let color = run_color(run, p);
                let at = run.finished_at.unwrap_or(run.started_at);
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .min_w_0()
                    .text_size(px(chrome::scale::CAPTION))
                    .child(
                        div()
                            .size(px(6.))
                            .mt_1p5()
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(rgb(color)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(p.muted))
                            .child(format!("{} {}", run_word(run), jobs::since(at, now))),
                    )
                    .when(!run.duration().is_empty(), |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .text_color(rgb(p.muted))
                                .child(run.duration()),
                        )
                    })
                    .when(!run.detail.is_empty(), |d| {
                        d.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(mono_font())
                                .text_color(rgb(if run.status == "error" {
                                    p.error
                                } else {
                                    p.muted
                                }))
                                .child(run.detail.clone()),
                        )
                    })
            }))
    }
}

fn run_color(run: &Run, p: Palette) -> u32 {
    match run.status.as_str() {
        "ok" => p.success,
        "error" => p.error,
        "running" => p.busy,
        "waiting" => p.warning,
        _ => p.muted,
    }
}

fn job_control(action: &str, ix: usize) -> SharedString {
    format!("job-{action}-{ix}").into()
}

/// How a run went, as a word a row can lead with.
fn run_word(run: &Run) -> &'static str {
    match run.status.as_str() {
        "ok" => "Finished",
        "skipped" => "Skipped",
        "running" => "Running",
        "waiting" => "Needs approval",
        _ => "Failed",
    }
}

fn tint(color: u32, alpha: f32) -> gpui::Hsla {
    gpui::Hsla::from(rgb(color)).opacity(alpha)
}

fn status_dot(color: u32, size: f32) -> Div {
    div()
        .size(px(size))
        .rounded_full()
        .flex_shrink_0()
        .bg(rgb(color))
}

/// A small state pill: its tone's text on a faint wash of the same tone.
fn chip(text: &'static str, color: u32, p: Palette) -> Div {
    div()
        .flex_shrink_0()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(p.control_radius))
        .bg(if color == p.muted {
            chrome::tonal(p, alpha::REST)
        } else {
            tint(color, 0.14)
        })
        .text_size(px(chrome::scale::CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(color))
        .child(text)
}

/// The overline above a group of job rows.
pub(in crate::ui) fn group_label(text: &'static str, color: u32) -> Div {
    div()
        .px_1()
        .text_size(px(chrome::scale::OVERLINE))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .child(text.to_uppercase())
}

/// A centred page state (nothing yet, or not available): an icon on a
/// tonal disc, a heading and one short paragraph.
pub(in crate::ui) fn jobs_state(
    icon: IconName,
    title: &'static str,
    body: &'static str,
    tone: u32,
    p: Palette,
) -> Div {
    div()
        .py_8()
        .px_4()
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .child(
            div()
                .size(px(40.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(if tone == p.muted {
                    chrome::tonal(p, alpha::REST)
                } else {
                    tint(tone, 0.14)
                })
                .child(
                    Icon::new(icon)
                        .size(px(icon_size::HERO))
                        .text_color(rgb(tone)),
                ),
        )
        .child(
            div()
                .pt_1()
                .text_size(px(chrome::scale::HEADING))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .max_w(px(420.))
                .text_center()
                .text_size(px(chrome::scale::META))
                .line_height(gpui::relative(1.45))
                .text_color(rgb(p.muted))
                .child(body),
        )
}
