//! The Usage window's History tab: what sessions cost and used by day,
//! project, model and provider, from what the hub recorded. Costs are
//! list-price estimates, and tokens without a known price are always named
//! beside the total that leaves them out.
use super::*;
use chrono::NaiveDate;
use gpui_component::tooltip::Tooltip;
use wks_native::kernel::methods;
use wks_native::requests::UsageRequest;
use wks_native::usage::history::{History, RANGES, Slice, Spend};

/// Rows each breakdown shows before "Everything else".
const ROWS: usize = 6;
const CHART: f32 = 64.;

/// What the Usage window shows, kept while it is closed.
pub(in crate::ui) struct UsagePane {
    pub(in crate::ui) history: bool,
    pub(in crate::ui) days: u16,
}

impl Default for UsagePane {
    fn default() -> Self {
        Self {
            history: false,
            days: RANGES[1],
        }
    }
}

/// "2 sessions · 1.2M tokens".
fn volume(spend: &Spend) -> String {
    let tokens = format!("{} tokens", gauge::token_label(spend.tokens));
    match spend.sessions {
        0 => tokens,
        1 => format!("1 session · {tokens}"),
        n => format!("{n} sessions · {tokens}"),
    }
}

/// Why the cost is less than what was used, if it is.
pub(in crate::ui) fn unpriced_note(spend: &Spend) -> Option<String> {
    (spend.unpriced_tokens > 0).then(|| {
        format!(
            "{} of {} tokens are on models without a known price, so the real cost is higher.",
            gauge::token_label(spend.unpriced_tokens),
            gauge::token_label(spend.tokens),
        )
    })
}

fn overline(text: &'static str, p: Palette) -> Div {
    div()
        .text_size(px(scale::CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(p.muted))
        .child(text)
}

/// One bar per day, today last, scaled to the costliest. A day whose tokens
/// have no price shows a stub in the warning tone: it is not a free day.
fn chart(daily: Vec<(NaiveDate, Spend)>, p: Palette) -> Div {
    let most = daily.iter().map(|(_, s)| s.cost_usd).fold(0., f64::max);
    let (first, last) = (daily.first().map(|d| d.0), daily.last().map(|d| d.0));
    let label = |day: Option<NaiveDate>| {
        day.map(|day| day.format("%b %-d").to_string())
            .unwrap_or_default()
    };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .debug_selector(|| "usage-history-days".into())
                .h(px(CHART))
                .w_full()
                .flex()
                .items_end()
                .gap(px(1.))
                .border_b_1()
                .border_color(rgb(p.border))
                .children(daily.into_iter().enumerate().map(|(ix, (day, spend))| {
                    let share = if most > 0. {
                        (spend.cost_usd / most) as f32
                    } else {
                        0.
                    };
                    let used = spend.tokens > 0;
                    let height = if used { (share * CHART).max(2.) } else { 0. };
                    let tone = if spend.unpriced_tokens > 0 {
                        p.warning
                    } else {
                        p.accent
                    };
                    let tooltip = if used {
                        format!(
                            "{} · {}\n{}",
                            day.format("%a %b %-d"),
                            spend.cost_label(),
                            volume(&spend)
                        )
                    } else {
                        format!("{} · no usage", day.format("%a %b %-d"))
                    };
                    div()
                        .id(("usage-day", ix))
                        .flex_1()
                        .h_full()
                        .flex()
                        .flex_col()
                        .justify_end()
                        .hover(move |s| s.bg(chrome::tonal(p, alpha::HOVER)))
                        .child(
                            div()
                                .w_full()
                                .h(px(height))
                                .rounded_t(px(radius::HAIRLINE))
                                .bg(rgb(tone)),
                        )
                        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                })),
        )
        .child(
            div()
                .flex()
                .justify_between()
                .text_size(px(scale::OVERLINE))
                .text_color(rgb(p.disabled))
                .child(label(first))
                .child(label(last)),
        )
}

fn row(name: String, spend: &Spend, p: Palette) -> Div {
    div()
        .flex()
        .items_baseline()
        .gap_2()
        .text_size(px(scale::META))
        .child(div().flex_1().min_w_0().truncate().child(name))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(format!("{} tokens", gauge::token_label(spend.tokens))),
        )
        .child(
            div()
                .flex_shrink_0()
                .min_w(px(64.))
                .flex()
                .justify_end()
                .text_color(rgb(if spend.unpriced_tokens > 0 {
                    p.warning
                } else {
                    p.text
                }))
                .child(spend.cost_label()),
        )
}

fn breakdown(
    title: &'static str,
    id: &'static str,
    history: &History,
    slices: &[Slice],
    name: impl Fn(&str) -> String,
    p: Palette,
) -> Div {
    let (rows, rest) = history.top(slices, ROWS);
    div()
        .debug_selector(move || format!("usage-history-{id}"))
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(overline(title, p))
        .children(rows.iter().map(|s| row(name(&s.key), &s.spend, p)))
        .when_some(rest, |d, rest| {
            d.child(row("Everything else".into(), &rest, p).text_color(rgb(p.muted)))
        })
}

/// A project as its folder's name, with the one above it where two share it.
fn project_name(key: &str, all: &[Slice]) -> String {
    let parts = |path: &str| {
        path.split(['/', '\\'])
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let own = parts(key);
    let Some(name) = own.last() else {
        return "No folder".into();
    };
    let shared = all
        .iter()
        .filter(|s| parts(&s.key).last() == Some(name))
        .count()
        > 1;
    match own.len() {
        n if shared && n > 1 => format!("{}/{name}", own[n - 2]),
        _ => name.clone(),
    }
}

impl Workspace {
    pub(super) fn show_usage_tab(&mut self, history: bool, cx: &mut Context<Self>) {
        self.usage_pane.history = history;
        self.refresh_usage_window(cx);
        cx.notify();
    }

    /// Ask for what the open tab shows.
    pub(in crate::ui) fn refresh_usage_window(&mut self, cx: &mut Context<Self>) {
        if self.usage_pane.history {
            let days = self.usage_pane.days;
            self.request(UsageRequest::History { days }, cx);
        } else {
            self.command(Command::RefreshUsage, cx);
        }
    }

    pub(super) fn render_usage_history(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let slot = &self.view.usage.history;
        let days = self.usage_pane.days;
        // Another range's answer is not this one's.
        let asked = slot.request.as_ref() == Some(&UsageRequest::History { days });
        let history = slot.value.as_deref().filter(|_| asked);
        let notice = if !self.view.shell.connected && history.is_none() {
            Some(("Not connected to a hub.".into(), chrome::Tone::Info))
        } else if !self.view.may_call(methods::ANALYTICS_SUMMARY) {
            Some((
                "This hub does not share its usage history with this connection.".into(),
                chrome::Tone::Info,
            ))
        } else if let Some(error) = slot.failure().filter(|_| asked) {
            Some((
                format!("Could not read the usage history: {error}"),
                chrome::Tone::Warning,
            ))
        } else if history.is_none() && asked && !slot.loading {
            Some((
                "The hub's usage history could not be read. Refresh to try again.".into(),
                chrome::Tone::Warning,
            ))
        } else if history.is_none() {
            Some(("Reading the usage history…".into(), chrome::Tone::Loading))
        } else {
            None
        };
        let session = self
            .selected_session()
            .and_then(|s| Some((s.title().to_owned(), s.cost_short()?)));
        div()
            .debug_selector(|| "usage-history".into())
            .px_5()
            .py_4()
            .border_t_1()
            .border_color(rgb(p.border))
            .flex()
            .flex_col()
            .gap_4()
            .when_some(session, |d, (title, cost)| {
                d.child(
                    div()
                        .debug_selector(|| "usage-history-session".into())
                        .flex()
                        .gap_2()
                        .text_size(px(scale::META))
                        .child(div().text_color(rgb(p.muted)).child("Open session"))
                        .child(div().flex_1().min_w_0().truncate().child(title))
                        .child(div().flex_shrink_0().child(cost)),
                )
            })
            .child(
                div().flex().child(
                    self.segmented(
                        "usage-range",
                        RANGES
                            .into_iter()
                            .map(|days| (days, format!("{days} days")))
                            .collect(),
                        days,
                        |this, days, _, cx| {
                            this.usage_pane.days = days;
                            this.refresh_usage_window(cx);
                            cx.notify();
                        },
                        cx,
                    ),
                ),
            )
            .when_some(notice, |d, (text, tone): (String, _)| {
                d.child(chrome::notice_line(text, tone, p))
            })
            .when_some(history, |d, history| {
                d.children(self.render_usage_totals(history, p))
            })
    }

    fn render_usage_totals(&self, history: &History, p: Palette) -> Vec<Div> {
        let total = &history.total;
        if total.sessions == 0 {
            return vec![chrome::notice_line(
                "No session started in this range.",
                chrome::Tone::Info,
                p,
            )];
        }
        let today = chrono::Utc::now().date_naive();
        let head = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .debug_selector(|| "usage-history-total".into())
                    .text_size(px(scale::TITLE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(total.cost_label()),
            )
            .child(
                div()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child(volume(total)),
            )
            .when_some(unpriced_note(total), |d, note| {
                d.child(
                    chrome::notice_line(note, chrome::Tone::Warning, p)
                        .debug_selector(|| "usage-history-unpriced".into()),
                )
            })
            .when(history.unrecorded > 0, |d| {
                d.child(
                    div()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(match history.unrecorded {
                            1 => "1 session recorded no usage.".to_owned(),
                            n => format!("{n} sessions recorded no usage."),
                        }),
                )
            });
        vec![
            head,
            chart(history.daily(self.usage_pane.days, today), p),
            breakdown(
                "By project",
                "projects",
                history,
                &history.projects,
                |key| project_name(key, &history.projects),
                p,
            ),
            breakdown(
                "By model",
                "models",
                history,
                &history.models,
                |key| match key {
                    "(unknown)" => "Unknown model".into(),
                    key => key.to_owned(),
                },
                p,
            ),
            breakdown(
                "By provider",
                "providers",
                history,
                &history.providers,
                |key| Provider::from(key).label().to_owned(),
                p,
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_with_the_same_folder_name_are_told_apart() {
        let all: Vec<Slice> = ["/work/app", "/old/app", "/work/site", ""]
            .map(|key| Slice {
                key: key.into(),
                ..Default::default()
            })
            .into();
        let names: Vec<String> = all.iter().map(|s| project_name(&s.key, &all)).collect();
        assert_eq!(names, ["work/app", "old/app", "site", "No folder"]);
    }
}
