//! Session navigation, with a compact rail that preserves window-local state.
use super::servers;
use super::split_rows::OnScreen;
use super::*;
use crate::ui::sessions::sent::SentDraft;
use crate::ui::shell::portrait;
use crate::ui::shell::settings;
use crate::ui::usage::cache;
use gpui_component::tooltip::Tooltip;
use std::collections::BTreeMap;
use wks_native::kernel::sidebar::mark::Mark;
use wks_native::kernel::turn::TurnOutcome;
use wks_native::kernel::{Provider, methods};
use wks_native::requests::SessionsRequest;
use wks_native::sessions::child_agents::{
    ChildAgent, ClearMark, clear_key_provider, clear_key_session, clear_mark,
};

const CLEAR_CHILD: &str = "Clear · hide this finished child from every sidebar on this hub · not archived or stopped · still in Session history";
const CLEAR_SUBAGENT: &str = "Clear · hide this finished subagent from every sidebar on this hub · nothing is stopped · the parent chat keeps its record";
const CLEAR_FINISHED: &str = "Clear finished children · hide them from every sidebar on this hub · running children stay · nothing is archived or stopped";

fn child_limit_note(session: &Session) -> &'static str {
    if session.subagents.len() == wks_native::sessions::child_agents::MAX_PROVIDER_CHILDREN {
        "\nChild list capped at 32. Open the parent conversation for full child activity."
    } else {
        ""
    }
}

fn provider_clear(parent: &str, child: &ChildAgent) -> (String, ClearMark) {
    (
        clear_key_provider(parent, &child.id),
        clear_mark(child, super::timing::now_ms()),
    )
}

fn session_clear(session: &Session) -> (String, ClearMark) {
    (
        clear_key_session(session.id.as_str()),
        ClearMark::of_session(session, super::timing::now_ms()),
    )
}

/// A session or child in the docked list, and one with a line of its own.
const ROW_HEIGHT: f32 = 64.;
const TALL_ROW_HEIGHT: f32 = 82.;

/// Rail rows share one height (it is a uniform_list); sessions take the
/// larger mark and nested children the smaller.
const RAIL_ROW: f32 = 44.;
const RAIL_SESSION: f32 = 30.;
const RAIL_CHILD: f32 = 22.;

/// What a rail mark shows inside its ring.
enum AvatarGlyph {
    /// A session's initials, which tell sessions of one provider apart.
    Initials(String),
    Icon(IconName),
}

/// One rail row: centred, nudged right and threaded to its parent when
/// nested, with an accent bar at the rail's edge when it is open.
fn rail_row(depth: usize, active: bool, p: Palette) -> Div {
    div()
        .relative()
        .h(px(RAIL_ROW))
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .when(depth > 0, |d| {
            d.pl(px(14.)).child(
                div()
                    .absolute()
                    .left(px(18.))
                    .top_0()
                    .bottom_0()
                    .w(px(1.))
                    .bg(rgb(p.border)),
            )
        })
        .when(active, |d| {
            d.child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(RAIL_ROW / 2. - 9.))
                    .w(px(3.))
                    .h(px(18.))
                    .rounded_r(px(2.))
                    .bg(rgb(p.accent)),
            )
        })
}

/// A provider mark in a ring whose color carries the session's state.
///
/// Badges added to the returned div sit beside the ring rather than inside
/// it: GPUI paints a div's border over its children, which would cut the
/// ring across the loader and provider marks.
fn rail_avatar(
    glyph: AvatarGlyph,
    size: f32,
    ring: u32,
    active: bool,
    dim: bool,
    p: Palette,
) -> Div {
    div().relative().size(px(size)).flex_shrink_0().child(
        div()
            .size_full()
            .rounded_full()
            .border_2()
            .border_color(rgb(ring))
            .bg(rgb(if active { p.selected } else { p.base }))
            .hover(move |s| s.bg(rgb(p.selected)))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .flex()
                    .when(dim, |d| d.opacity(0.5))
                    .child(match glyph {
                        AvatarGlyph::Initials(initials) => div()
                            .text_size(px((size * 0.38).round()))
                            .line_height(px((size * 0.5).round()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if active { p.text } else { p.muted }))
                            .child(initials)
                            .into_any_element(),
                        AvatarGlyph::Icon(icon) => Icon::new(icon)
                            .size(px((size * 0.5).round()))
                            .text_color(rgb(p.accent))
                            .into_any_element(),
                    }),
            ),
    )
}

/// What a row of the list stands on at rest: what its small text must be
/// readable on ([`Palette::legible`]).
fn row_fill(shown: OnScreen, p: Palette) -> u32 {
    match shown {
        OnScreen::InUse => p.selected,
        OnScreen::Beside => {
            wks_native::shell::appearance::blend(p.text, p.base, alpha::TONE as f64)
        }
        OnScreen::No => p.base,
    }
}

/// What a session is marked with, on its rail mark's upper right.
pub(super) fn rail_mark(mark: Mark, p: Palette) -> Div {
    div()
        .absolute()
        .top(px(-2.))
        .right(px(-2.))
        .size(px(9.))
        .rounded_full()
        .border_2()
        .border_color(rgb(p.base))
        .bg(rgb(tone_color(mark.tone(), p)))
}

/// The working loader, tucked under a rail mark's lower edge.
pub(super) fn rail_spinner(p: Palette) -> Div {
    div()
        .absolute()
        .bottom(px(-6.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            div()
                .px(px(2.))
                .rounded(px(radius::MARK))
                .bg(rgb(p.base))
                .child(brand_spinner(8., p)),
        )
}

/// The session's provider, a small mark on the ring's lower right.
fn rail_provider(provider: &Provider, p: Palette) -> Div {
    div()
        .absolute()
        .bottom(px(-3.))
        .right(px(-3.))
        .size(px(13.))
        .rounded_full()
        .bg(rgb(p.base))
        .flex()
        .items_center()
        .justify_center()
        .child(chrome::provider_glyph(provider, 9., p))
}

/// Up to two initials from a session's title.
fn initials(title: &str) -> String {
    title
        .split_whitespace()
        .take(2)
        .filter_map(|word| word.chars().find(|c| c.is_alphanumeric()))
        .flat_map(char::to_uppercase)
        .collect()
}

pub(in crate::ui) use wks_native::kernel::sidebar::list::{DONE_MORE, DONE_PAGE};

/// The time a Triage row shows on its first line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum RowTime {
    None,
    /// How long since it resurfaced (ms).
    Age(i64),
    /// Set aside until then (ms), or until brought back.
    Until(Option<i64>),
}

/// One listed session row: where it sits and the lineage it belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct ListedRow {
    pub index: usize,
    pub depth: usize,
    /// The lineage root's index (itself for a root): triage acts on it.
    pub root: usize,
    /// Triage view, roots only: line 1's time.
    pub time: Option<RowTime>,
}

/// One sidebar section as drawn.
#[derive(Clone, Debug)]
pub(in crate::ui) struct ListedSection {
    pub section: wks_native::shell::navigation::SessionSection,
    /// Every row it holds, shown or not.
    pub count: usize,
    /// The rows shown.
    pub rows: Vec<ListedRow>,
    /// Lineages past the page ("Show more").
    pub more: usize,
    /// `Some(collapsed)` for a section the user opens and closes.
    pub collapsed: Option<bool>,
}

/// How tall a row of the docked list is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum RowHeight {
    Heading,
    Row,
    /// A session with a line of its own under the other two.
    Tall,
}

impl RowHeight {
    /// Its height; of a heading, which has several, about the most.
    fn most(self) -> f32 {
        match self {
            Self::Heading => 36.,
            Self::Row => ROW_HEIGHT,
            Self::Tall => TALL_ROW_HEIGHT,
        }
    }
}

#[derive(Clone)]
pub(in crate::ui) enum SidebarRow {
    /// A group's heading, with how many sessions it holds; `collapsed` is
    /// set for one the user opens and closes (Triage's Later and Done).
    Header {
        section: wks_native::shell::navigation::SessionSection,
        count: usize,
        collapsed: Option<bool>,
    },
    Session {
        index: usize,
        depth: usize,
        /// The lineage root's index.
        root: usize,
        time: Option<RowTime>,
    },
    /// "Show more" under a paged section, with how many lineages remain.
    More { remaining: usize },
    Provider {
        parent: String,
        child: Box<wks_native::sessions::child_agents::ChildAgent>,
        depth: usize,
    },
}

impl SidebarRow {
    /// A heading or a "Show more": not a session, so it takes no session
    /// selector and no place in the rail.
    pub(in crate::ui) fn heading(&self) -> bool {
        matches!(self, Self::Header { .. } | Self::More { .. })
    }
}

impl Workspace {
    pub(in crate::ui) fn sidebar_rows(&self, cx: &App) -> Vec<SidebarRow> {
        let mut rows = Vec::new();
        for listed in self.listed_sections(cx) {
            rows.push(SidebarRow::Header {
                section: listed.section,
                count: listed.count,
                collapsed: listed.collapsed,
            });
            for ListedRow {
                index,
                depth,
                root,
                time,
            } in listed.rows
            {
                rows.push(SidebarRow::Session {
                    index,
                    depth,
                    root,
                    time,
                });
                let parent = &self.view.sessions.roster[index];
                let native = self.native_children(parent);
                // Provider-native subagents stay under their parent through every
                // turn and focus change, finished or not, until the user clears
                // them. The one being viewed stays put so its highlight has a home.
                for child in native.iter().filter(|child| {
                    !self.provider_cleared(parent.id.as_str(), child)
                        || self
                            .view
                            .sessions
                            .child
                            .as_ref()
                            .is_some_and(|t| t.parent == parent.id && t.agent == child.id)
                }) {
                    rows.push(SidebarRow::Provider {
                        parent: parent.id.to_string(),
                        child: Box::new(child.clone()),
                        depth: depth + 1,
                    });
                }
            }
            if listed.more > 0 {
                rows.push(SidebarRow::More {
                    remaining: listed.more,
                });
            }
        }
        rows
    }

    /// Whether the count beside SESSIONS takes a section in: Later and Done
    /// have counts of their own, but a search opens both.
    fn counted(&self, section: wks_native::shell::navigation::SessionSection, cx: &App) -> bool {
        !section.collapsible() || !self.search.read(cx).value().trim().is_empty()
    }

    /// How many sessions the list has, filtered as it is.
    pub(in crate::ui) fn listed_count(&self, cx: &App) -> usize {
        self.listed_sections(cx)
            .iter()
            .filter(|listed| self.counted(listed.section, cx))
            .map(|listed| listed.count)
            .sum()
    }

    /// The same without a filter.
    fn session_total(&self, cx: &App) -> usize {
        self.all_sections()
            .iter()
            .filter(|(section, _)| self.counted(*section, cx))
            .flat_map(|(_, lineages)| lineages)
            .map(|lineage| lineage.rows.len())
            .sum()
    }

    /// The lineage root of a listed session (itself when it is a root, or
    /// when it is not listed).
    pub(in crate::ui) fn lineage_root(&self, session: &str, cx: &App) -> String {
        self.sidebar_rows(cx)
            .iter()
            .find_map(|row| match row {
                SidebarRow::Session { index, root, .. }
                    if self.view.sessions.roster[*index].id == session =>
                {
                    Some(self.view.sessions.roster[*root].id.to_string())
                }
                _ => None,
            })
            .unwrap_or_else(|| session.to_owned())
    }

    /// A session's provider-native children, read from its subagents
    /// inventory once per change rather than on every frame.
    fn native_children(&self, parent: &Session) -> std::rc::Rc<Vec<ChildAgent>> {
        let mut held = self.sidebar_children.borrow_mut();
        if let Some((inventory, children)) = held.get(parent.id.as_str())
            && Arc::ptr_eq(inventory, &parent.subagents)
        {
            return children.clone();
        }
        if held.len() >= 1024 {
            held.clear();
        }
        let children = std::rc::Rc::new(
            wks_native::sessions::child_agents::project(parent, &[], std::iter::empty()).unanchored,
        );
        held.insert(
            parent.id.to_string(),
            (parent.subagents.clone(), children.clone()),
        );
        children
    }

    /// Where the `index`th visible session sits in `rows`.
    fn sidebar_session_position(&self, rows: &[SidebarRow], index: usize, cx: &App) -> usize {
        let sessions = self.visible_sessions(cx);
        rows.iter()
            .position(|row| {
                matches!(row,
            SidebarRow::Session { index: ix, .. } if Some(ix) == sessions.get(index))
            })
            .unwrap_or(index)
    }

    /// Scroll the `index`th visible session into view, in the rail or the
    /// docked list (whose rows include group headings).
    pub(in crate::ui) fn reveal_sidebar_session(&self, index: usize, cx: &App) {
        let rows = self.sidebar_rows(cx);
        let panel = self.sidebar_session_position(&rows, index, cx);
        self.sync_sidebar_list(&rows);
        self.reveal_sidebar_row(panel);
        let rail: Vec<_> = rows.into_iter().filter(|row| !row.heading()).collect();
        self.sidebar_scroll.scroll_to_item(
            self.sidebar_session_position(&rail, index, cx),
            gpui::ScrollStrategy::Center,
        );
    }

    /// The same for session `id`, where it is listed.
    pub(in crate::ui) fn reveal_listed(&self, id: &str, cx: &App) {
        let roster = &self.view.sessions.roster;
        let listed = self.visible_sessions(cx);
        if let Some(index) = listed.iter().position(|&ix| roster[ix].id == id) {
            self.reveal_sidebar_session(index, cx);
        }
    }

    /// Scroll the docked list no further than it takes to show row `ix`. The
    /// list itself counts a row never drawn as having no height, so a far one
    /// is found by how tall its kind is.
    fn reveal_sidebar_row(&self, ix: usize) {
        let shape = self.sidebar_shape.borrow();
        let top = self.sidebar_list.logical_scroll_top();
        let room = self.sidebar_list.viewport_bounds().size.height;
        let mut to = ListOffset {
            item_ix: ix,
            offset_in_item: px(0.),
        };
        if ix > top.item_ix && room > px(0.) {
            // Up from it, until the rows fill the list: its lower edge ends
            // at the list's, unless it is in view already.
            let mut tall = px(0.);
            for (at, row) in shape.iter().enumerate().take(ix + 1).rev() {
                tall += px(row.most());
                if at == top.item_ix && tall - top.offset_in_item <= room {
                    return;
                }
                if tall >= room {
                    to.item_ix = at;
                    to.offset_in_item = tall - room;
                    break;
                }
            }
        }
        self.sidebar_list.scroll_to(to);
    }

    /// Keep the docked list's measurements in step with `rows`: headings and
    /// sessions differ in height, so a change in where headings (or rows with a line
    /// of their own) fall re-measures every row, keeping the scroll position.
    fn sync_sidebar_list(&self, rows: &[SidebarRow]) {
        let shape: Vec<RowHeight> = rows
            .iter()
            .map(|row| match row {
                SidebarRow::Session { index, .. }
                    if self.row_line(&self.view.sessions.roster[*index]).is_some() =>
                {
                    RowHeight::Tall
                }
                row if row.heading() => RowHeight::Heading,
                _ => RowHeight::Row,
            })
            .collect();
        let mut held = self.sidebar_shape.borrow_mut();
        if *held == shape && self.sidebar_list.item_count() == rows.len() {
            return;
        }
        let top = self.sidebar_list.logical_scroll_top();
        self.sidebar_list
            .splice(0..self.sidebar_list.item_count(), rows.len());
        if !rows.is_empty() {
            self.sidebar_list.scroll_to(ListOffset {
                item_ix: top.item_ix.min(rows.len() - 1),
                offset_in_item: top.offset_in_item,
            });
        }
        *held = shape;
    }

    /// What a row that needs somebody says under its title: the command or
    /// question, why its turn failed, or the first words of its reply.
    pub(in crate::ui) fn row_line(&self, session: &Session) -> Option<String> {
        use wks_native::kernel::sidebar::{list, status};
        if !self.view.shell.connected || self.unreachable(session) {
            return None;
        }
        let needs = list::unseen_since(
            session,
            self.finished_unseen(session),
            self.delegated(session),
        );
        let asks = wks_native::sessions::session::wanted(session);
        status::line(
            session.life(),
            needs.is_some(),
            session.last_turn.as_ref(),
            asks.as_deref(),
        )
        .map(str::to_owned)
    }

    /// A linked machine's ended session, which Continue resumes by name as
    /// its composer does: that machine's hub takes a message from here as a
    /// linked hub's, which brings back no session it paused.
    fn resumes_by_name(&self, id: &wks_native::kernel::SessionId) -> Option<&Session> {
        wks_native::topology::federation::host_of(id.as_str())?;
        self.view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == *id)
            .filter(|s| self.resumable(s) || self.resumes_after_refusal(s))
    }

    /// Go on with the turn that was cut off, and open its session.
    fn row_continue(
        &self,
        id: wks_native::kernel::SessionId,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let can = self.view.may_call(methods::SESSIONS_SEND_MESSAGE)
            && self.resumes_by_name(&id).is_none_or(|session| {
                self.no_work_there(session).is_none()
                    && self.resuming.is_none()
                    && !self.view.launch.creating
            });
        self.quiet_button(
            SharedString::from(format!("continue-{id}")),
            "Continue",
            IconName::ArrowRight,
            can,
        )
        .px(px(6.))
        .py_0()
        .gap_1()
        .text_size(px(scale::CAPTION))
        .debug_selector(move || format!("sidebar-continue-{ix}"))
        .when(can, |d| {
            d.on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.pick_session(id.clone(), false, window, cx);
                if let Some(session) = this.resumes_by_name(&id).cloned() {
                    let sent = SentDraft::new(String::new(), "continue".into()).cleared();
                    // Its own chat resumes it: this window would open it.
                    let chat = this
                        .chat_in_window(id.as_str())
                        .or_else(|| this.side_showing(id.as_str()));
                    match chat.cloned() {
                        Some(chat) => chat.update(cx, |chat, cx| {
                            if chat.resuming.is_none() {
                                chat.resume_with(&session, sent, cx);
                            }
                        }),
                        None => this.resume_with(&session, sent, cx),
                    }
                    return;
                }
                let action = Action::Continue;
                this.command(
                    Command::Act {
                        session: id.clone(),
                        action,
                    },
                    cx,
                );
            }))
        })
    }

    /// A group's heading in the docked list: short, so the full-height
    /// session rows around it read as one group.
    fn render_sidebar_header(
        &self,
        section: wks_native::shell::navigation::SessionSection,
        count: usize,
        collapsed: Option<bool>,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        // The open list has no heading: only a gap under the pins.
        if section.label().is_empty() {
            return div()
                .debug_selector(move || format!("sidebar-section-{ix}"))
                .h(px(if ix > 0 { 12. } else { 0. }));
        }
        let heading = div()
            .debug_selector(move || format!("sidebar-section-{ix}"))
            .px_4()
            .when(ix > 0, |d| d.pt_3())
            .pb_1()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(chrome::scale::OVERLINE))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(p.muted));
        let Some(collapsed) = collapsed else {
            return heading.child(section.label()).child(
                div()
                    .text_color(rgb(p.legible(p.disabled, p.base)))
                    .child(count.to_string()),
            );
        };
        // Later and Done open and close from their heading.
        heading.child(
            self.section_toggle(section.label(), count, collapsed)
                .debug_selector(move || {
                    format!("sidebar-section-toggle-{}", section.label().to_lowercase())
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.triage.open.remove(&section) {
                        this.triage.open.insert(section);
                    }
                    cx.notify();
                })),
        )
    }

    /// A section's name and count, which open and close it.
    pub(in crate::ui) fn section_toggle(
        &self,
        label: &'static str,
        count: usize,
        collapsed: bool,
    ) -> Stateful<Div> {
        let p = self.palette();
        let id = SharedString::from(format!("sidebar-toggle-{label}"));
        chrome::interactive_control(div().id(id), p, true)
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .hover(move |d| d.text_color(rgb(p.text)))
            .child(
                Icon::new(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .size(px(icon_size::XS)),
            )
            .child(label)
            .child(
                div()
                    .text_color(rgb(p.legible(p.disabled, p.base)))
                    .child(count.to_string()),
            )
    }

    /// How many sessions show each mark, beside "SESSIONS": with no state
    /// headings, this is what needs you and what works, at a glance. A click
    /// lists only those; another lists all again.
    fn render_mark_counts(&self, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let p = self.palette();
        let only = self.mark_filter();
        self.mark_counts(cx)
            .into_iter()
            .filter(|&(mark, count)| count > 0 || only == Some(mark))
            .map(|(mark, count)| {
                let on = only == Some(mark);
                let tip = if on {
                    "Show every session".to_owned()
                } else {
                    format!("{} · show only these", mark.count(count))
                };
                chrome::interactive_control(
                    div().id(SharedString::from(format!("sidebar-count-{}", mark.id()))),
                    p,
                    true,
                )
                .debug_selector(move || format!("sidebar-count-{}", mark.id()))
                .h(px(20.))
                .px(px(7.))
                .flex()
                .items_center()
                .gap(px(5.))
                .rounded_full()
                .border_1()
                .border_color(rgb(if on { p.accent } else { p.border }))
                .bg(rgb(if on { p.selected } else { p.surface }))
                .text_size(px(scale::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if on { p.text } else { p.muted }))
                .cursor_pointer()
                .hover(move |d| d.text_color(rgb(p.text)))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(session_mark(mark, p))
                .child(count.to_string())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.pick_mark((!on).then_some(mark), cx);
                }))
            })
            .collect()
    }

    /// "Show more" under a paged section (Done): lists [`DONE_MORE`] more.
    fn render_sidebar_more(&self, remaining: usize, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        div().px_4().pb_1().child(
            chrome::interactive_control(div().id("sidebar-show-more"), p, true)
                .debug_selector(|| "sidebar-show-more".into())
                .cursor_pointer()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .hover(move |d| d.text_color(rgb(p.text)))
                .child(format!("Show more · {remaining}"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.triage.done_shown += DONE_MORE;
                    cx.notify();
                })),
        )
    }

    fn render_sidebar_provider(
        &self,
        parent: &str,
        child: &wks_native::sessions::child_agents::ChildAgent,
        depth: usize,
        ix: usize,
        rail: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        // Children inherit the parent's provider unless their model says otherwise.
        let provider = self
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == parent)
            .map_or_else(|| Provider::from(""), |s| s.provider.clone());
        let shown = self.on_screen_as(parent, Some(child.id.as_str()), cx);
        let viewing = shown == OnScreen::InUse;
        let parent = parent.to_owned();
        let agent = child.id.clone();
        let title = wks_native::kernel::sidebar::subagent_title(&child.description, &child.label)
            .to_owned();
        let word = wks_native::kernel::sidebar::status::subagent(&child.status);
        let state = if self.view.shell.connected {
            word.label
        } else {
            "Offline"
        };
        if rail {
            let ring = if !self.view.shell.connected {
                p.border
            } else if child.failed() {
                p.error
            } else if child.running() {
                p.busy
            } else {
                p.border
            };
            let running = child.running() && self.view.shell.connected;
            return rail_row(depth, viewing, p).child(
                chrome::interactive_control(
                    div().id(SharedString::from(format!(
                        "sidebar-native-{parent}-{agent}"
                    ))),
                    p,
                    self.view.shell.connected,
                )
                .debug_selector(move || format!("sidebar-provider-{ix}"))
                .relative()
                .rounded_full()
                .child(
                    rail_avatar(
                        AvatarGlyph::Icon(IconName::SquareTerminal),
                        RAIL_CHILD,
                        ring,
                        viewing,
                        child.settled(),
                        p,
                    )
                    .when(running, |d| d.child(rail_spinner(p))),
                )
                .when(self.view.shell.connected, |d| {
                    d.on_click(cx.listener(move |this, _, window, cx| {
                        this.open_sidebar_child(&parent, &agent, window, cx);
                    }))
                }),
            );
        }
        let fill = row_fill(shown, p);
        // As tall as a session's row, so child rows must fit two lines like
        // session cards do.
        div()
            .h(px(ROW_HEIGHT))
            .px_2()
            .pl(px(8. + depth.min(6) as f32 * 16.))
            .pb_1()
            .child(
                chrome::interactive_control(
                    div().id(SharedString::from(format!(
                        "sidebar-native-{parent}-{agent}"
                    ))),
                    p,
                    self.view.shell.connected,
                )
                .debug_selector(move || format!("sidebar-provider-{ix}"))
                .h_full()
                .w_full()
                .when(viewing, |d| d.bg(rgb(p.selected)))
                .when(shown == OnScreen::Beside, |d| {
                    d.bg(chrome::tonal(p, alpha::TONE))
                })
                .px_3()
                .py_2()
                .rounded(px(p.control_radius))
                .flex()
                .flex_col()
                .justify_center()
                .gap_1()
                .overflow_hidden()
                .tooltip(|window, cx| {
                    Tooltip::new("Provider-native subagent · open conversation preview")
                        .build(window, cx)
                })
                // Same type and badge as session cards: title on top, brand
                // model badge and status below.
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(scale::LABEL))
                                .font_weight(FontWeight::MEDIUM)
                                .child(title),
                        )
                        .when(child.running() && self.view.shell.connected, |d| {
                            d.child(brand_spinner(12., p))
                        })
                        .when(child.settled(), |d| {
                            let (parent, child) = (parent.clone(), child.clone());
                            d.child(
                                self.icon_button(
                                    SharedString::from(format!(
                                        "clear-native-{parent}-{}",
                                        child.id
                                    )),
                                    CLEAR_SUBAGENT,
                                    IconName::EyeOff,
                                    true,
                                )
                                .debug_selector(move || format!("sidebar-clear-provider-{ix}"))
                                .size(px(20.))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.clear_children(
                                            vec![provider_clear(&parent, &child)],
                                            cx,
                                        );
                                    },
                                )),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.legible(p.muted, fill)))
                        .child(
                            div()
                                .debug_selector(move || format!("sidebar-child-model-{ix}"))
                                .flex_1()
                                .min_w_0()
                                .child(chrome::row_badge(
                                    &wks_native::launch::model_catalog::model_provider(
                                        &child.model,
                                    )
                                    .unwrap_or_else(|| provider.clone()),
                                    wks_native::launch::model_catalog::model_display_name(
                                        &child.model,
                                    ),
                                    p,
                                    11.,
                                    fill,
                                    false,
                                )),
                        )
                        .when(!(child.running() && self.view.shell.connected), |d| {
                            d.child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(rgb(p.legible(
                                        if !self.view.shell.connected {
                                            p.muted
                                        } else {
                                            tone_color(word.tone, p)
                                        },
                                        fill,
                                    )))
                                    .child(state),
                            )
                        }),
                )
                .when(self.view.shell.connected, |d| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(rgb(p.surface)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_sidebar_child(&parent, &agent, window, cx);
                        }))
                }),
            )
    }

    fn child_clears(&self) -> Option<&BTreeMap<String, ClearMark>> {
        if let Some(shared) = self.view.sessions.sidebar_settings() {
            return Some(&shared.cleared);
        }
        self.settings.cleared_children.get(&self.project_scope)
    }

    /// A finished provider-native child the user cleared, still on the run
    /// it was cleared after.
    pub(in crate::ui) fn provider_cleared(&self, parent: &str, child: &ChildAgent) -> bool {
        child.settled()
            && self
                .child_clears()
                .and_then(|marks| marks.get(&clear_key_provider(parent, &child.id)))
                .is_some_and(|mark| mark.covers(&clear_mark(child, 0)))
    }

    /// A finished Workspacer child session the user cleared.
    pub(in crate::ui) fn session_cleared(&self, session: &Session) -> bool {
        let mark = self
            .child_clears()
            .and_then(|marks| marks.get(&clear_key_session(session.id.as_str())));
        wks_native::kernel::sidebar::list::session_cleared(session, mark)
    }

    /// Cleared by the user (whether or not it has worked since).
    pub(in crate::ui) fn clear_marked(&self, id: &str) -> bool {
        self.child_clears()
            .is_some_and(|marks| marks.contains_key(&clear_key_session(id)))
    }

    /// The sessions that `session` started, and those started by them.
    fn children_under<'a>(&'a self, session: &'a Session) -> Vec<&'a Session> {
        let roster = &self.view.sessions.roster;
        let mut found = vec![session];
        let mut at = 0;
        while let Some(parent) = found.get(at).copied() {
            at += 1;
            for child in roster.iter().filter(|s| s.parent_session_id == parent.id) {
                // A list that loops ends.
                if !found.iter().any(|s| s.id == child.id) {
                    found.push(child);
                }
            }
        }
        found.remove(0);
        found.retain(|s| !self.archived(s.id.as_str()));
        found
    }

    /// Finished, and so is every agent under it: one at work keeps the row
    /// that it is nested in, so clearing that would show nothing.
    pub(in crate::ui) fn clearable_child(&self, session: &Session) -> bool {
        use wks_native::sessions::child_agents::session_finished;
        session_finished(session) && { self.children_under(session).into_iter() }
            .all(session_finished)
    }

    /// The marks that clear a finished child and what is nested in it, which
    /// would keep it.
    fn clear_with_children(&self, session: &Session) -> Vec<(String, ClearMark)> {
        let under = self.children_under(session).into_iter();
        std::iter::once(session)
            .chain(under.filter(|s| !self.session_cleared(s)))
            .map(session_clear)
            .collect()
    }

    /// Clear a finished child, and what is nested in it.
    pub(in crate::ui) fn clear_child(&mut self, session: &Session, cx: &mut Context<Self>) {
        let marks = self.clear_with_children(session);
        self.clear_children(marks, cx);
    }

    /// The parent's finished, shown children: Workspacer sessions nested
    /// beneath it, with what is nested in them, and its provider-native
    /// agents. Running ones never count.
    pub(in crate::ui) fn clearable_children(&self, parent: &Session) -> Vec<(String, ClearMark)> {
        let sessions = self.view.sessions.roster.iter().filter(|s| {
            s.parent_session_id == parent.id
                && s.id != parent.id
                && !self.archived(s.id.as_str())
                && !self.session_cleared(s)
                && self.clearable_child(s)
        });
        let native = wks_native::sessions::child_agents::project(parent, &[], std::iter::empty());
        sessions
            .flat_map(|s| self.clear_with_children(s))
            .chain(
                native
                    .unanchored
                    .iter()
                    .filter(|c| c.settled() && !self.provider_cleared(parent.id.as_str(), c))
                    .map(|c| provider_clear(parent.id.as_str(), c)),
            )
            .collect()
    }

    /// Hide finished children from every sidebar on this hub (from this
    /// device's, where the hub cannot keep the marks). A visibility mark only: no stop, close, archive, forget or selection change is sent, and
    /// the session, transcript and history stay available.
    pub(in crate::ui) fn clear_children(
        &mut self,
        marks: Vec<(String, ClearMark)>,
        cx: &mut Context<Self>,
    ) {
        // Click handlers can outlive the snapshot they were painted from.
        // Recheck terminal state and work identity before recording a clear.
        let eligible: BTreeMap<_, _> = self
            .view
            .sessions
            .roster
            .iter()
            .flat_map(|parent| self.clearable_children(parent))
            .collect();
        let marks: Vec<_> = marks
            .into_iter()
            .filter_map(|(key, painted)| {
                eligible
                    .get(&key)
                    .filter(|current| painted.covers(current))
                    .map(|current| (key, current.clone()))
            })
            .collect();
        if marks.is_empty() {
            return;
        }
        if self.view.sessions.sidebar_settings().is_some() {
            let keys = marks.into_iter().map(|(key, _)| key).collect();
            return self.request(
                SessionsRequest::ClearChildren {
                    keys,
                    cleared: true,
                },
                cx,
            );
        }
        let scope = self
            .settings
            .cleared_children
            .entry(self.project_scope.clone())
            .or_default();
        for (key, mark) in marks {
            wks_native::sessions::child_agents::remember_clear(scope, key, mark);
        }
        self.save_settings(cx);
    }

    /// Show a cleared child session in the sidebar again.
    pub(in crate::ui) fn unclear_session(&mut self, id: &str, cx: &mut Context<Self>) {
        let key = clear_key_session(id);
        if self.view.sessions.sidebar_settings().is_some() {
            return self.request(
                SessionsRequest::ClearChildren {
                    keys: vec![key],
                    cleared: false,
                },
                cx,
            );
        }
        if let Some(marks) = self.settings.cleared_children.get_mut(&self.project_scope)
            && marks.remove(&key).is_some()
        {
            self.settings
                .cleared_children
                .retain(|_, marks| !marks.is_empty());
            self.save_settings(cx);
        }
    }

    /// A cleared child that is seen working again comes back and stays back
    /// once it finishes; the clear was for the work it had done.
    pub(in crate::ui) fn lift_child_clears(&mut self, cx: &mut Context<Self>) {
        // The hub lifts the marks it keeps.
        if !self.view.shell.connected || self.view.sessions.sidebar_settings().is_some() {
            return;
        }
        let Some(marks) = self.settings.cleared_children.get(&self.project_scope) else {
            return;
        };
        let mut working = std::collections::BTreeSet::new();
        for s in self.view.sessions.roster.iter() {
            let key = clear_key_session(s.id.as_str());
            if s.working()
                || s.subagents.iter().any(|child| {
                    wks_native::sessions::child_agents::provider_active(child.status())
                })
                || s.approval.is_some()
                || s.questions.is_some()
                || matches!(
                    s.display_state(Overlays::NONE),
                    DisplayState::Approval
                        | DisplayState::Question
                        | DisplayState::Site
                        | DisplayState::Background
                )
                || marks
                    .get(&key)
                    .is_some_and(|mark| !mark.covers(&ClearMark::of_session(s, 0)))
            {
                working.insert(key);
            }
            for child in
                wks_native::sessions::child_agents::project(s, &[], std::iter::empty()).unanchored
            {
                let key = clear_key_provider(s.id.as_str(), &child.id);
                if child.running()
                    || matches!(
                        child.status.as_str(),
                        "approval" | "question" | "waiting_approval" | "waiting_input"
                    )
                    || marks
                        .get(&key)
                        .is_some_and(|mark| !mark.covers(&clear_mark(&child, 0)))
                {
                    working.insert(key);
                }
            }
        }
        let active: Vec<String> = marks
            .keys()
            .filter(|key| working.contains(*key))
            .cloned()
            .collect();
        if active.is_empty() {
            return;
        }
        if let Some(marks) = self.settings.cleared_children.get_mut(&self.project_scope) {
            for key in &active {
                marks.remove(key);
            }
        }
        self.settings
            .cleared_children
            .retain(|_, marks| !marks.is_empty());
        self.save_settings(cx);
    }

    /// The footer's connection note. A healthy connection is the norm and
    /// gets none; only the fixture or a lost/paused connection is named.
    pub(in crate::ui) fn footer_connection_label(&self) -> Option<&'static str> {
        if self.demo {
            Some("Demo")
        } else if !self.view.shell.connected {
            Some(self.connection_copy().label)
        } else {
            None
        }
    }

    /// The middle button on `session`'s row opens it beside the chat in use.
    fn opens_beside(
        &self,
        row: Stateful<Div>,
        session: &wks_native::kernel::SessionId,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if !self.splits_on() {
            return row;
        }
        let session = session.clone();
        row.on_mouse_down(
            gpui::MouseButton::Middle,
            cx.listener(move |this, _, window, cx| {
                this.pick_session(session.clone(), true, window, cx);
                // The window behind the row would take the keyboard.
                cx.stop_propagation();
            }),
        )
    }

    /// Open a subagent from the list: in its session's chat when that is on
    /// screen.
    fn open_sidebar_child(
        &mut self,
        parent: &str,
        agent: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (session, child) = (parent.to_owned(), agent.to_owned());
        if self.send_to_window(parent, cx, move |chat, _, cx| {
            chat.view_child(&session, &child, cx)
        }) {
            return;
        }
        if self.in_open_split(parent) {
            self.go_to_session(parent.into(), window, cx);
            let (parent, agent) = (parent.to_owned(), agent.to_owned());
            self.with_chat_in_use(window, cx, |chat, _, cx| {
                chat.view_child(&parent, &agent, cx)
            });
        } else {
            self.leave_split_for_one(cx);
            self.view_child(parent, agent, cx);
        }
    }

    /// Open a provider-native subagent as its own (read-only) chat.
    pub(in crate::ui) fn view_child(&mut self, parent: &str, agent: &str, cx: &mut Context<Self>) {
        if !self.view.shell.connected {
            return;
        }
        // A window pinned to another session never navigates away from it.
        if self
            .requested_session
            .as_ref()
            .is_some_and(|id| id != parent)
        {
            self.command(Command::Select(parent.into()), cx);
            return;
        }
        self.new_session = false;
        self.screen = Screen::Conversation;
        self.command(
            Command::ViewChild(Some(wks_native::controller::ChildTarget {
                parent: parent.into(),
                agent: agent.into(),
            })),
            cx,
        );
        cx.notify();
    }

    fn sidebar_toggle(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.icon_button(
            "toggle-sidebar",
            if self.sidebar_collapsed {
                "Expand sidebar"
            } else {
                "Collapse sidebar"
            },
            if self.sidebar_collapsed {
                IconName::PanelLeftOpen
            } else {
                IconName::PanelLeftClose
            },
            true,
        )
        .debug_selector(|| "sidebar-toggle".into())
        .on_click(cx.listener(|this, _, _, cx| {
            this.sidebar_collapsed = !this.sidebar_collapsed;
            cx.notify();
        }))
    }

    fn render_sidebar_rail(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = self.palette();
        // The rail's avatars run on without group headings.
        let rows: Vec<_> = self
            .sidebar_rows(cx)
            .into_iter()
            .filter(|row| !row.heading())
            .collect();
        div()
            // The same id as the full sidebar, so a control focused in one
            // (the collapse toggle) is still focused in the other.
            .id("sidebar")
            .debug_selector(|| "session-sidebar".into())
            // Resting on the rail opens the full list beside it.
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.rail_hover(*hovered, cx)))
            .w(px(portrait::RAIL_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(p.base))
            .rounded(px(p.panel_radius))
            .border_1()
            .border_color(rgb(p.border))
            .overflow_hidden()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .py_3()
            .when(chrome::custom_caption(), |d| {
                d.child(
                    chrome::drag_region(div())
                        .debug_selector(|| "sidebar-drag-region".into())
                        .w(px(40.))
                        .h(px(32.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(brand_mark(18., p)),
                )
            })
            .child(self.sidebar_toggle(cx))
            .child(
                self.new_agent_button("new-session-rail")
                    .debug_selector(|| "new-session-button".into())
                    .when(!self.demo, |d| {
                        d.on_click(
                            cx.listener(|this, _, window, cx| this.show_new_session(window, cx)),
                        )
                    }),
            )
            // A search left on hides sessions here too: its icon is then ringed
            // like the other filters below, and opens the list to clear it.
            .child({
                let on = !self.search.read(cx).value().trim().is_empty();
                let tip = match on {
                    true => "Showing search results only · click to change or clear the search",
                    false => "Search sessions · Ctrl K",
                };
                let button = self
                    .icon_button("search-rail", tip, IconName::Search, true)
                    .debug_selector(|| "sidebar-search".into())
                    .on_click(cx.listener(|this, _, window, cx| this.open_switcher(window, cx)));
                div()
                    .rounded_full()
                    .when(on, |d| {
                        d.debug_selector(|| "rail-search-on".into())
                            .border_1()
                            .border_color(rgb(p.accent))
                            .bg(rgb(p.selected))
                    })
                    .child(button)
            })
            // The rail hides the filter header, so the filtered project is
            // shown here and clicking it shows every session again.
            .when_some(self.rail_filter(), |d, mark| {
                d.child(mark.on_click(cx.listener(|this, _, _, cx| {
                    this.project_filter = None;
                    cx.notify();
                })))
            })
            // So are the counts, and the one picked.
            .when_some(self.mark_filter(), |d, mark| {
                let tip = format!("Showing {} only · click to show every session", mark.id());
                d.child(
                    chrome::interactive_control(div().id("rail-mark-filter"), p, true)
                        .debug_selector(|| "rail-mark-filter".into())
                        .size(px(control::HEIGHT_SM))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_1()
                        .border_color(rgb(p.accent))
                        .bg(rgb(p.selected))
                        .cursor_pointer()
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .child(session_mark(mark, p))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.triage.mark = None;
                            cx.notify();
                        })),
                )
            })
            .when(!self.ui_bus.notice.is_empty(), |d| {
                d.child(
                    self.icon_button(
                        "notice-rail",
                        "Workspace notice — show it",
                        IconName::Info,
                        true,
                    )
                    .text_color(rgb(p.warning))
                    .on_click(
                        cx.listener(|this, _, _, cx| this.open_peek(portrait::Peek::Pinned, cx)),
                    ),
                )
            })
            .children(self.render_overload_rail(cx))
            .children(self.render_lookout_rail(cx))
            .children(self.render_split_rail(cx))
            .child(
                uniform_list(
                    "session-rail",
                    rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let first = range.start;
                        range
                            .map(|ix| {
                                let (index, depth) = match &rows[ix] {
                                    SidebarRow::Session { index, depth, .. } => (*index, *depth),
                                    // Filtered out above; the rail has no headings.
                                    SidebarRow::Header { .. } | SidebarRow::More { .. } => {
                                        return div();
                                    }
                                    SidebarRow::Provider {
                                        parent,
                                        child,
                                        depth,
                                    } => {
                                        return this.render_sidebar_provider(
                                            parent, child, *depth, ix, true, cx,
                                        );
                                    }
                                };
                                let session = &this.view.sessions.roster[index];
                                let id = session.id.clone();
                                let shown = this.on_screen_as(id.as_str(), None, cx);
                                let active = shown == OnScreen::InUse;
                                let connected = this.view.shell.connected;
                                // The ring carries what needs noticing: work
                                // under way, or a question or approval waiting.
                                // Ready and ended sessions stay quiet.
                                let ring = if !connected {
                                    p.border
                                } else {
                                    match this.status_of(session, p).1 {
                                        c if c == p.success || c == p.muted => p.border,
                                        c => c,
                                    }
                                };
                                // The loader says it works.
                                let mark = this.row_mark(session).filter(|m| *m != Mark::Working);
                                let working = this.shows_working(session);
                                rail_row(depth, active, p).child(
                                    chrome::interactive_control(
                                        div().id(SharedString::from(format!(
                                            "session-{}",
                                            session.id
                                        ))),
                                        p,
                                        true,
                                    )
                                    .debug_selector(move || format!("sidebar-session-{ix}"))
                                    .relative()
                                    .rounded_full()
                                    .child(
                                        rail_avatar(
                                            AvatarGlyph::Initials({
                                                // A nested child's smaller mark fits one.
                                                let mut mark =
                                                    initials(&this.session_title(session));
                                                if depth > 0 {
                                                    mark.truncate(
                                                        mark.chars()
                                                            .next()
                                                            .map_or(0, char::len_utf8),
                                                    );
                                                }
                                                mark
                                            }),
                                            if depth == 0 { RAIL_SESSION } else { RAIL_CHILD },
                                            ring,
                                            active,
                                            session.stopped() || !connected,
                                            p,
                                        )
                                        .when_some(mark, |d, mark| d.child(rail_mark(mark, p)))
                                        .map(|d| {
                                            // Working shows the loader; otherwise
                                            // the provider rides the corner.
                                            if working {
                                                d.child(rail_spinner(p))
                                            } else {
                                                d.child(rail_provider(&session.provider, p))
                                            }
                                        }),
                                    )
                                    .on_mouse_down(
                                        gpui::MouseButton::Right,
                                        cx.listener({
                                            let id = id.clone();
                                            move |this, event: &gpui::MouseDownEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.open_session_menu(
                                                    id.clone(),
                                                    event.position,
                                                    cx,
                                                );
                                            }
                                        }),
                                    )
                                    .map(|d| this.opens_beside(d, &id, cx))
                                    .on_click(cx.listener(
                                        move |this, event: &gpui::ClickEvent, window, cx| {
                                            let beside = event.modifiers().secondary();
                                            this.pick_session(id.clone(), beside, window, cx)
                                        },
                                    )),
                                )
                            })
                            .collect::<Vec<_>>()
                            .into_iter()
                            .enumerate()
                            .map(|(at, row)| this.focusable_row(first + at, true, row, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .w_full()
                .flex_1()
                .min_h_0()
                .track_scroll(self.sidebar_scroll.clone()),
            )
            .when(self.view.shell.power_paused, |d| {
                d.child(
                    self.icon_button(
                        "resume-rail",
                        "Reconnect and wake",
                        IconName::Redo,
                        self.view.shell.can_resume_power_pause,
                    )
                    .text_color(rgb(p.warning))
                    .when(self.view.shell.can_resume_power_pause, |d| {
                        d.on_click(cx.listener(|this, _, _, cx| this.command(Command::Refresh, cx)))
                    }),
                )
            })
            .children(self.render_archive_undo_rail(cx))
            .children(self.render_separate_undo_rail(cx))
            .children(self.render_proposals_chip(true, cx))
            .child(
                self.icon_button("nav-menu-rail", "Workspace", IconName::Menu, true)
                    .relative()
                    .debug_selector(|| "nav-menu".into())
                    .when(self.on_menu_screen(), |d| {
                        d.bg(rgb(p.selected)).text_color(rgb(p.text))
                    })
                    .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                        this.open_nav_menu(event, cx)
                    })),
            )
            .child(
                self.icon_button("settings-rail", "Settings", IconName::Settings, true)
                    .when(!self.new_session && self.screen == Screen::Settings, |d| {
                        d.bg(rgb(p.selected)).text_color(rgb(p.text))
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.show_screen(Screen::Settings, window, cx)
                    })),
            )
            .when(!self.view.shell.connected, |d| {
                d.child(div().py_1().child(status_dot(p.warning)))
            })
            .into_any_element()
    }

    pub(in crate::ui) fn render_sidebar(
        &mut self,
        _narrow: bool,
        _compact: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        self.note_opened();
        // A Lookout menu outlives no row: a view switch, filter or search
        // that hides the row closes it.
        if self.lookout.menu.is_some() && !self.lookout_shown(cx) {
            self.lookout.menu = None;
        }
        if self.sidebar_collapsed {
            return self.render_sidebar_rail(window, cx);
        }
        self.render_sidebar_panel(window, cx)
    }

    /// The full sidebar: docked, or in the rail's flyout.
    pub(in crate::ui) fn render_sidebar_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = self.palette();
        let editing = [
            &self.composer,
            &self.search,
            &self.project_path,
            &self.project_query,
            &self.label,
            &self.model,
            &self.prompt,
            &self.extras.name,
        ]
        .into_iter()
        .chain(self.extras.answers.iter())
        .any(|input| input.read(cx).focus_handle(cx).is_focused(window))
            || self.naming_split(window, cx);
        let control_focused = !self.focus.is_focused(window) && !editing;
        let visible_sessions = self.sidebar_rows(cx);
        let filtered = !self.search.read(cx).value().is_empty()
            || self.project_filter.is_some()
            || self.host_filtered()
            || self.mark_filter().is_some();
        let counts = self.render_mark_counts(cx);
        // A search that finds the assistant's row has found something.
        let found_lookout =
            !self.search.read(cx).value().trim().is_empty() && self.lookout_shown(cx);
        let no_visible_sessions = visible_sessions.is_empty() && !found_lookout;
        div()
            .id("sidebar")
            .relative()
            .w(px(wks_native::shell::navigation::sidebar_width(
                self.settings.sidebar_width,
                unzoom(window.viewport_size().width),
            )))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(p.base))
            .rounded(px(p.panel_radius))
            .border_1()
            .border_color(rgb(p.border))
            .overflow_hidden()
            .flex()
            .flex_col()
            .debug_selector(|| "session-sidebar".into())
            .child(
                // Padding and the logo remain a useful drag target even at
                // minimum sidebar width. The occluding action group excludes
                // this native hitbox from GPUI's reverse-order hit test.
                chrome::drag_region(div())
                    .debug_selector(|| "sidebar-drag-region".into())
                    .px_3()
                    .py_3()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(brand_mark(18., p))
                    .child(div().flex_1())
                    .child(div().flex().items_center().gap_2().flex_shrink_0().occlude()
                    .child(self.sidebar_toggle(cx))),
            )
            .child(
                div().px_3().pb_2().child(
                    div()
                        .key_context("SessionSearch")
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .child(
                            Icon::new(IconName::Search)
                                .size(px(icon_size::LG))
                                .text_color(rgb(p.muted)),
                        )
                        .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false)))
                        .when(!self.search.read(cx).value().is_empty(), |d| {
                            d.child(
                                self.icon_button(
                                    "clear-search",
                                    "Clear search",
                                    IconName::Close,
                                    true,
                                )
                                .debug_selector(|| "clear-search".into())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_search(window, cx)
                                })),
                            )
                        })
                        // The sidebar's one action, apart from the header's
                        // destinations so it is not one icon among four.
                        .child(
                            self.new_agent_button("new-session")
                                .debug_selector(|| "new-session-button".into())
                                .when(!self.demo, |d| {
                                    d.on_click(cx.listener(|this, _, window, cx| {
                                        this.show_new_session(window, cx)
                                    }))
                                }),
                        ),
                ),
            )
            .children(self.render_overload_banner(window, cx))
            .children(self.render_chats_problem(cx))
            .children(self.render_cleanup_banner(cx))
            .when(self.view.shell.power_paused, |d| {
                d.child(
                    div()
                        .px_3()
                        .pb_3()
                        .text_size(px(chrome::scale::META))
                        .text_color(rgb(p.warning))
                        .child(self.view.shell.notice.clone())
                        .when(self.view.shell.can_resume_power_pause, |d| {
                            d.child(
                                self.button("resume-power-pause", "Reconnect and wake", true)
                                    .mt_2()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.command(Command::Refresh, cx)
                                    })),
                            )
                        }),
                )
            })
            .when(!self.ui_bus.notice.is_empty(), |d| {
                d.child(self.render_ui_notice(cx))
            })
            .children(self.render_split_rows(window, cx))
            .child(
                // In a narrow sidebar the counts take a line of their own.
                div()
                    .debug_selector(|| "sidebar-sessions-heading".into())
                    .px_4()
                    .pb_2()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(chrome::scale::OVERLINE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.muted))
                    .child(div().flex_1().child("SESSIONS"))
                    // The counts stand in for the total, except where a
                    // filter hides some of it.
                    .when(filtered || counts.is_empty(), |d| d.child(if filtered {
                        format!("{} / {}", self.listed_count(cx), self.session_total(cx))
                    } else {
                        self.listed_count(cx).to_string()
                    }))
                    .children(counts),
            )
            .children(self.render_host_filter(cx))
            .when_some(self.project_filter.clone(), |d, filter| {
                // The filtered project, as the Projects page draws it: mark
                // and name.
                let group = self.filter_group();
                let folders = self.filter_folders();
                let (mark, mark_path, title) = match &group {
                    Some(group) => (Some(group.as_mark()), group.hue_key(), group.name.clone()),
                    None => {
                        let known = self.known_projects().into_iter().find(|k| {
                            wks_native::workspace::projects::same_dir(k.path.as_str(), &filter)
                        });
                        (
                            known.as_ref().map(|k| k.as_mark()),
                            known.map_or(filter.clone(), |k| k.path.to_string()),
                            self.project_name(&filter),
                        )
                    }
                };
                let spawn_in = folders.first().cloned();
                let can_spawn = self.view.shell.connected && !self.demo && spawn_in.is_some();
                d.child(
                    div()
                        .px_3()
                        .pb_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .debug_selector(|| "sidebar-project-filter".into())
                        .child(self.project_mark(mark.as_ref(), &mark_path, 18.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(chrome::scale::META))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.text))
                                .child(title),
                        )
                        .child(
                            self.icon_button(
                                "new-agent-in-filter",
                                "New session in this project",
                                IconName::Plus,
                                can_spawn,
                            )
                            .debug_selector(|| "new-agent-in-filter".into())
                            .when_some(spawn_in.filter(|_| can_spawn), |d, path| {
                                d.on_click(cx.listener(move |this, _, window, cx| {
                                    let filter = this.project_filter.clone();
                                    this.new_agent_in_project(path.clone(), window, cx);
                                    this.project_filter = filter;
                                }))
                            }),
                        )
                        .child(
                            self.button("all-projects", "All", true)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.project_filter = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .children(self.render_lookout_row(cx))
            .children(self.render_first_tidy(cx))
            .when(no_visible_sessions, |d| {
                d.child(
                    div()
                        .debug_selector(|| "sidebar-empty".into())
                        .px_4()
                        .py_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .text_size(px(chrome::scale::META))
                        .child(if !self.view.shell.connected {
                            self.connection_copy().label
                        } else if self.view.sessions.loading || self.archive_loading() {
                            "Loading sessions…"
                        } else if filtered {
                            "No matching sessions"
                        } else {
                            "No sessions yet"
                        })
                        .child(div().text_color(rgb(p.muted)).text_size(px(chrome::scale::CAPTION)).child(
                            if !self.view.shell.connected {
                                self.connection_copy().description
                            } else if self.view.sessions.loading || self.archive_loading() {
                                "Checking your workspace for sessions."
                            } else if filtered {
                                "Try another search or clear the filters."
                            } else {
                                "Start a new session to begin."
                            },
                        ))
                        .when(filtered, |d| {
                            d.child(
                                self.button("clear-session-filters", "Clear filters", true)
                                    .debug_selector(|| "clear-session-filters".into())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.project_filter = None;
                                        this.triage.mark = None;
                                        this.linked.host_filter = Default::default();
                                        this.clear_search(window, cx);
                                    })),
                            )
                        }),
                )
            })
            .child({
                self.sync_sidebar_list(&visible_sessions);
                let entity = cx.entity().downgrade();
                let visible_sessions = std::rc::Rc::new(visible_sessions.clone());
                let rows = list(self.sidebar_list.clone(), move |at, _, cx| {
                    let visible_sessions = visible_sessions.clone();
                    entity
                        .update(cx, |this, cx| {
                            let row = (|| -> Div {
                                let ix = at;
                                let row = &visible_sessions[ix];
                                match row {
                                    SidebarRow::Header { section, count, collapsed } => {
                                        return this.render_sidebar_header(*section, *count, *collapsed, ix, cx);
                                    }
                                    SidebarRow::More { remaining, .. } => {
                                        return this.render_sidebar_more(*remaining, cx);
                                    }
                                    _ => {}
                                }
                                // Selectors count sessions and children only,
                                // as the rail does, so headings never shift them.
                                let ix = ix
                                    - visible_sessions[..ix]
                                        .iter()
                                        .filter(|row| row.heading())
                                        .count();
                                let (index, depth, root, time) = match row {
                                    SidebarRow::Header { .. } | SidebarRow::More { .. } => return div(),
                                    SidebarRow::Session { index, depth, root, time } => (*index, *depth, *root, *time),
                                    SidebarRow::Provider {
                                        parent,
                                        child,
                                        depth,
                                    } => {
                                        return this.render_sidebar_provider(
                                            parent, child, *depth, ix, false, cx,
                                        );
                                    }
                                };
                                let session = &this.view.sessions.roster[index];
                                let id = session.id.clone();
                                let shown = this.on_screen_as(id.as_str(), None, cx);
                                let active = shown == OnScreen::InUse;
                                let title = this.session_title(session);
                                // A linked machine's session: labelled with
                                // it, and greyed while it cannot be reached.
                                let host = wks_native::topology::federation::host_of(session.id.as_str())
                                    .map(str::to_owned);
                                let unreachable = host
                                    .as_deref()
                                    .is_some_and(|host| !this.host_reachable(host));
                                // Silent for minutes: said in place of the
                                // loader, which would claim the opposite.
                                let quiet = session
                                    .quiet_since
                                    .filter(|_| session.working() && this.view.shell.connected && !unreachable);
                                let (status, color) = if !this.view.shell.connected {
                                    ("Offline".to_owned(), p.muted)
                                } else if unreachable {
                                    ("Unreachable".to_owned(), p.disabled)
                                } else if let Some(since) = quiet {
                                    (
                                        wks_native::kernel::sidebar::status::quiet(since, cache::now()),
                                        p.warning,
                                    )
                                } else {
                                    let (status, color) = this.status_of(session, p);
                                    (status.to_owned(), color)
                                };
                                let provider = match session.provider_name() {
                                    "" => "Agent",
                                    label => label,
                                };
                                let model = session.display_model();
                                let model = if model.is_empty() {
                                    "Provider default".to_owned()
                                } else {
                                    model
                                };
                                let line = this.row_line(session);
                                let cut_off = line.is_some()
                                    && session.last_turn.as_ref().is_some_and(|turn| {
                                        turn.outcome == TurnOutcome::Interrupted
                                    })
                                    && !session.life().pending();
                                let model_info = format!("{provider} · {model}");
                                let mark = this.row_mark(session);
                                // Nothing to do here: it steps back, so the
                                // rows that ask for something stand out.
                                let recedes = mark.is_none() && color == p.muted && !active;
                                // Its mark says it works; the word matches it.
                                let color = if mark == Some(Mark::Working) && color == p.busy {
                                    p.accent
                                } else {
                                    color
                                };
                                // Nested, finished children offer Clear (this
                                // device's child view) in place of Archive.
                                // With an agent still at work under it, it
                                // offers neither.
                                let finished_child = depth > 0
                                    && wks_native::sessions::child_agents::session_finished(session);
                                let clears = finished_child && this.clearable_child(session);
                                let clearable = this.clearable_children(session);
                                // Its small text is read on what it stands on.
                                let fill = row_fill(shown, p);
                                let small = move |color: u32| rgb(p.legible(color, fill));
                                let badge = chrome::row_badge(
                                    &session.provider,
                                    session.display_model(),
                                    p,
                                    11.,
                                    fill,
                                    recedes,
                                );
                                let context = session
                                    .context_window
                                    .map(|tokens| {
                                        format!(" · {} context", super::launch::context_label(tokens))
                                    })
                                    .unwrap_or_default();
                                let details = format!(
                                    "{title}\n{}\n{model_info}{context} · {status}",
                                    session.cwd
                                );
                                let details = match &host {
                                    Some(host) if unreachable => format!(
                                        "{details}\nOn {host}, which can't be reached now; its last known state is shown"
                                    ),
                                    Some(host) => format!("{details}\nOn {host}"),
                                    None => details,
                                };
                                let details = format!("{details}{}", child_limit_note(session));
                                let details = if session.job_id.is_none() {
                                    details
                                } else {
                                    format!("{details}\nStarted by a job · its runs are under Jobs → Runs")
                                };
                                let job = session.job_id.is_some();
                                // Triage: line 1's time on a root, the Mark
                                // done button, and who placed it.
                                let root_id = this.view.sessions.roster[root].id.to_string();
                                let (time_label, triage_tag, can_done) =
                                    this.row_triage(&root_id, depth, time);
                                let now = cache::now();
                                let cold = cache::cold(session, now)
                                    .map(|cold| cache::marker_tooltip(cold, now));
                                let details = match &cold {
                                    Some(cold) => format!("{details}\n{cold}"),
                                    None => details,
                                };
                                // Why this lineage was moved here.
                                let details = match this.moved_note(&root_id).filter(|_| depth == 0) {
                                    Some(note) => format!("{details}\n{note}"),
                                    None => details,
                                };
                                div()
                                    .h(px(if line.is_some() { TALL_ROW_HEIGHT } else { ROW_HEIGHT }))
                                    .px_2()
                                    .pl(px(8. + depth.min(6) as f32 * 16.))
                                    .pb_1()
                                    .child(
                                        chrome::interactive_control(
                                            div().id(SharedString::from(format!(
                                                "session-{}",
                                                session.id
                                            ))),
                                            p,
                                            true,
                                        )
                                        .debug_selector(move || format!("sidebar-session-{ix}"))
                                        .h_full()
                                        .px_3()
                                        .py_2()
                                        .rounded(px(p.control_radius))
                                        .cursor_pointer()
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .justify_center()
                                        .gap_1()
                                        .when(active, |d| d.bg(rgb(p.selected)))
                                        .when(shown == OnScreen::Beside, |d| {
                                            d.bg(chrome::tonal(p, alpha::TONE))
                                        })
                                        .when(unreachable, |d| d.text_color(rgb(p.disabled)))
                                        .hover(move |style| {
                                            style.bg(rgb(if active {
                                                p.selected
                                            } else {
                                                p.surface
                                            }))
                                        })
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(details.clone()).build(window, cx)
                                        })
                                        .child(
                                            div()
                                                .relative()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                // In the row's own margin, so a
                                                // glance down one line reads them.
                                                .when_some(mark, |d, mark| {
                                                    d.child(
                                                        div()
                                                            .debug_selector(move || {
                                                                format!("sidebar-mark-{}-{ix}", mark.id())
                                                            })
                                                            .absolute()
                                                            .left(px(-10.))
                                                            .top_0()
                                                            .bottom_0()
                                                            .w(px(6.))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .child(if quiet.is_some() {
                                                                // Its fade would claim that it gets on.
                                                                still_mark(p.muted).into_any_element()
                                                            } else {
                                                                session_mark(mark, p).into_any_element()
                                                            }),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(scale::LABEL))
                                                        .when(recedes, |d| d.text_color(rgb(p.muted)))
                                                        .font_weight(if active {
                                                            FontWeight::SEMIBOLD
                                                        } else if recedes {
                                                            FontWeight::NORMAL
                                                        } else {
                                                            FontWeight::MEDIUM
                                                        })
                                                        .child(title),
                                                )
                                                .when_some(time_label, |d, label| {
                                                    d.child(
                                                        div()
                                                            .debug_selector(move || format!("sidebar-time-{ix}"))
                                                            .flex_shrink_0()
                                                            .text_size(px(chrome::scale::CAPTION))
                                                            .text_color(small(p.disabled))
                                                            .child(label),
                                                    )
                                                })
                                                .when(!clearable.is_empty(), |d| {
                                                    d.child(
                                                        this.icon_button(
                                                            SharedString::from(format!("clear-finished-{}", session.id)),
                                                            CLEAR_FINISHED,
                                                            IconName::EyeOff,
                                                            true,
                                                        )
                                                        .debug_selector(move || format!("sidebar-clear-finished-{ix}"))
                                                        .size(px(20.))
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.clear_children(clearable.clone(), cx);
                                                        })),
                                                    )
                                                })
                                                .when(can_done, |d| {
                                                    d.child(
                                                        this.icon_button(
                                                            SharedString::from(format!("done-sidebar-{}", session.id)),
                                                            "Mark done · hides it without ending its agent · it comes back when it needs you",
                                                            IconName::CircleCheck,
                                                            true,
                                                        )
                                                        .debug_selector(move || format!("sidebar-done-{ix}"))
                                                        .size(px(20.))
                                                        .on_click(cx.listener({
                                                            let root_id = root_id.clone();
                                                            move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.change_triage(
                                                                    wks_native::sessions::requests::TriageChange::Done {
                                                                        session: root_id.clone(),
                                                                    },
                                                                    cx,
                                                                );
                                                            }
                                                        })),
                                                    )
                                                })
                                                .children(if clears {
                                                    Some(this.icon_button(
                                                        SharedString::from(format!("clear-child-{}", session.id)),
                                                        CLEAR_CHILD,
                                                        IconName::EyeOff,
                                                        true,
                                                    )
                                                    .debug_selector(move || format!("sidebar-clear-{ix}"))
                                                    .size(px(20.))
                                                    .on_click(cx.listener({
                                                        let painted = session.clone();
                                                        move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.clear_child(&painted, cx);
                                                        }
                                                    })))
                                                } else if finished_child {
                                                    None
                                                } else {
                                                    Some(this.icon_button(
                                                        SharedString::from(format!("archive-sidebar-{}", session.id)),
                                                        if host.is_some() {
                                                            crate::ui::topology::federation::REMOTE_ARCHIVE
                                                        } else {
                                                            "Archive · ends its agent and hides it in every client · restore from Session history → Hidden"
                                                        },
                                                        IconName::Inbox,
                                                        host.is_none(),
                                                    )
                                                    .debug_selector(move || format!("sidebar-archive-{ix}"))
                                                    .size(px(20.))
                                                    .when(host.is_none(), |d| d.on_click(cx.listener({
                                                        let id = id.clone();
                                                        move |this, _, window, cx| {
                                                            cx.stop_propagation();
                                                            this.archive_from_ui(id.as_str(), window, cx);
                                                        }
                                                    }))))
                                                }),
                                        )
                                        // Model, folder and state share one line.
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.))
                                                .text_size(px(chrome::scale::CAPTION))
                                                .text_color(small(p.muted))
                                                .child(
                                                    div()
                                                        .debug_selector(move || {
                                                            format!("sidebar-model-{ix}")
                                                        })
                                                        // Gives way to the state, down
                                                        // to its provider's mark.
                                                        .min_w(px(icon_size::XS))
                                                        .max_w(gpui::relative(0.55))
                                                        .child(badge),
                                                )
                                                .when_some(host.as_deref(), |d, host| {
                                                    d.child(this.host_chip(host, ix))
                                                })
                                                .when(job, |d| {
                                                    d.child(
                                                        div()
                                                            .debug_selector(move || format!("sidebar-job-{ix}"))
                                                            .flex_shrink_0()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(3.))
                                                            .text_color(small(p.accent))
                                                            .child(Icon::new(IconName::Calendar).size(px(icon_size::XS)))
                                                            .child("Job"),
                                                    )
                                                })
                                                .children(this.sidebar_browser_mark(session, ix))
                                                // The first to go when the line is
                                                // crowded, but never for a long
                                                // name beside it alone: they
                                                // shrink with it.
                                                .child(
                                                    div()
                                                        .flex_auto()
                                                        .min_w_0()
                                                        .overflow_hidden()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.))
                                                        .child(div().text_color(rgb(p.disabled)).child("·"))
                                                        .child(
                                                            Icon::new(IconName::Folder)
                                                                .size(px(icon_size::XS))
                                                                .flex_shrink_0(),
                                                        )
                                                        .child(
                                                            div()
                                                                .debug_selector(move || format!("sidebar-folder-{ix}"))
                                                                .flex_1()
                                                                .min_w_0()
                                                                .truncate()
                                                                .child(this.session_project_name(session)),
                                                        ),
                                                )
                                                .when(cold.is_some(), |d| {
                                                    d.child(
                                                        cache::marker(p, 11., false)
                                                            .debug_selector(move || format!("sidebar-cold-{ix}")),
                                                    )
                                                })
                                                .when_some(triage_tag, |d, tag| {
                                                    d.child(
                                                        div()
                                                            .debug_selector(move || format!("sidebar-triage-tag-{ix}"))
                                                            .min_w_0()
                                                            .max_w(gpui::relative(0.4))
                                                            .truncate()
                                                            .text_color(small(p.disabled))
                                                            .child(tag),
                                                    )
                                                })
                                                // An idle row has nothing to say.
                                                .when(status != "Idle", |d| {
                                                    d.child(
                                                        div()
                                                            .debug_selector(move || format!("sidebar-status-{ix}"))
                                                            .flex_shrink_0()
                                                            .text_color(small(color))
                                                            .child(if !child_limit_note(session).is_empty() { format!("{status} · {}", wks_native::kernel::sidebar::CHILDREN_CAPPED) } else { status }),
                                                    )
                                                }),
                                        )
                                        .when_some(line, |d, line| {
                                            d.child(
                                                div()
                                                    .debug_selector(move || format!("sidebar-line-{ix}"))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.))
                                                    .text_size(px(scale::CAPTION))
                                                    .child(div().flex_1().min_w_0().truncate().child(line))
                                                    .when(cut_off, |d| {
                                                        d.child(this.row_continue(id.clone(), ix, cx))
                                                    }),
                                            )
                                        })
                                        .on_mouse_down(gpui::MouseButton::Right, cx.listener({
                                            let id = id.clone();
                                            move |this, event: &gpui::MouseDownEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.open_session_menu(id.clone(), event.position, cx);
                                            }
                                        }))
                                        .map(|d| this.opens_beside(d, &id, cx))
                                        .on_click(
                                            cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                                                let beside = event.modifiers().secondary();
                                                this.pick_session(id.clone(), beside, window, cx)
                                            }),
                                        ),
                                    )
                            })();
                            this.focusable_row(at, false, row, cx).into_any_element()
                        })
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .flex_1()
                .min_h_0();
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.list_pointer(cx))
                    .child(rows)
            })
            // Below the list: above it, it would push the rows down under
            // the pointer that archived.
            .children(self.render_archive_undo(cx))
            .children(self.render_separate_undo(cx))
            .children(self.render_usage_strip(cx))
            .child(
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(keycap(
                        if control_focused {
                            "CONTROLS"
                        } else if !self.settings.vim_navigation {
                            "SHORTCUTS"
                        } else if self.focus.is_focused(window) {
                            "NORMAL"
                        } else {
                            "INSERT"
                        },
                        p,
                    ))
                    .child(div().text_size(px(chrome::scale::OVERLINE)).text_color(rgb(p.muted)).child(
                        if control_focused {
                            "Tab next · Enter act"
                        } else if !self.settings.vim_navigation {
                            "Ctrl P · Ctrl ,"
                        } else if self.focus.is_focused(window) {
                            "i edit · g p projects"
                        } else {
                            "Esc to navigate"
                        },
                    )),
            )
            // Said only when there is something to say: an update, the
            // fixture, or a lost/paused connection. A healthy connection is
            // the norm and takes no room, so the destinations below never move.
            .when(
                self.update_available()
                    || self.cli_release_behind().is_some()
                    || self.footer_connection_label().is_some(),
                |d| {
                    d.child(
                        div()
                            .px_3()
                            .pt_2()
                            .border_t_1()
                            .border_color(rgb(p.border))
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(self.footer_connection_label(), |d, label| {
                                d.child(
                                    div()
                                        .debug_selector(|| "sidebar-connection-status".into())
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .text_size(px(chrome::scale::CAPTION))
                                        .text_color(rgb(p.muted))
                                        .when(!self.view.shell.connected, |d| {
                                            d.child(status_dot(p.warning))
                                        })
                                        .child(div().min_w_0().truncate().child(label)),
                                )
                            })
                            .child(div().flex_1())
                            .when_some(self.cli_release_pill(), |d, (provider, label, tip)| {
                                d.child(
                                    chrome::interactive_control(div().id("cli-update-pill"), p, true)
                                        .debug_selector(|| "cli-update-pill".into())
                                        .flex_shrink_0()
                                        .px(px(6.))
                                        .rounded_full()
                                        .bg(gpui::Hsla::from(rgb(p.accent)).opacity(0.15))
                                        .text_size(px(chrome::scale::CAPTION))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.accent))
                                        .cursor_pointer()
                                        .hover(move |s| {
                                            s.bg(gpui::Hsla::from(rgb(p.accent)).opacity(0.25))
                                        })
                                        .child(label)
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tip.clone()).build(window, cx)
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.show_cli_update(&provider, window, cx)
                                        })),
                                )
                            })
                            .when(self.update_available(), |d| {
                                d.child(
                                    chrome::interactive_control(div().id("update-pill"), p, true)
                                        .debug_selector(|| "update-pill".into())
                                        .flex_shrink_0()
                                        .px(px(6.))
                                        .rounded_full()
                                        .bg(gpui::Hsla::from(rgb(p.accent)).opacity(0.15))
                                        .text_size(px(chrome::scale::CAPTION))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.accent))
                                        .cursor_pointer()
                                        .hover(move |s| {
                                            s.bg(gpui::Hsla::from(rgb(p.accent)).opacity(0.25))
                                        })
                                        .child("Update")
                                        .tooltip(|window, cx| {
                                            Tooltip::new(
                                                "A newer build is available on your channel",
                                            )
                                            .build(window, cx)
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.settings_section =
                                                settings::SettingsSection::About;
                                            this.show_screen(Screen::Settings, window, cx)
                                        })),
                                )
                            }),
                    )
                },
            )
            // Two controls: the Workspace menu, which names every destination,
            // and Settings. Places visited now and then read better as words
            // in a menu than as a row of icons to memorise.
            .child(
                div()
                    .px_3()
                    .py_2()
                    // One rule above the footer: the status line's when it shows.
                    .when(
                        !(self.update_available()
                            || self.cli_release_behind().is_some()
                            || self.footer_connection_label().is_some()),
                        |d| d.border_t_1(),
                    )
                    .border_color(rgb(p.border))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        self.quiet_button("nav-menu", "Workspace", IconName::Menu, true)
                            .relative()
                                    .debug_selector(|| "nav-menu".into())
                            .when(self.on_menu_screen(), |d| {
                                d.bg(rgb(p.selected)).text_color(rgb(p.text))
                            })
                            .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                                this.open_nav_menu(event, cx)
                            })),
                    )
                    .child(div().flex_1())
                    .children(self.render_proposals_chip(false, cx))
                    .child(
                        self.icon_button("nav-settings", "Settings", IconName::Settings, true)
                            .debug_selector(|| "nav-settings".into())
                            .when(!self.new_session && self.screen == Screen::Settings, |d| {
                                d.bg(rgb(p.selected)).text_color(rgb(p.text))
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show_screen(Screen::Settings, window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .id("sidebar-resize")
                    .debug_selector(|| "sidebar-resize".into())
                    .absolute()
                    .right_0()
                    .top_0()
                    .bottom_0()
                    .w(px(6.))
                    .cursor(gpui::CursorStyle::ResizeLeftRight)
                    .hover(move |s| s.bg(rgb(p.border)))
                    .tooltip(|window, cx| {
                        Tooltip::new("Drag to resize · double-click to reset").build(window, cx)
                    })
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                            if event.click_count == 2 {
                                this.settings.sidebar_width = 304.;
                                this.sidebar_drag = None;
                                this.save_settings(cx);
                            } else {
                                let width = wks_native::shell::navigation::sidebar_width(
                                    this.settings.sidebar_width,
                                    unzoom(window.viewport_size().width),
                                );
                                this.sidebar_drag = Some((event.position.x, width));
                                cx.notify();
                            }
                            cx.stop_propagation();
                        }),
                    ),
            )
            .child({
                let entity = cx.entity().downgrade();
                let dragging = self.sidebar_drag.is_some();
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        if !dragging {
                            return;
                        }
                        let moving = entity.clone();
                        window.on_mouse_event(
                            move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                                if phase.capture() {
                                    let _ = moving.update(cx, |this, cx| {
                                        if let Some((start, width)) = this.sidebar_drag {
                                            this.settings.sidebar_width =
                                                wks_native::shell::navigation::sidebar_width(
                                                    width + unzoom(event.position.x - start),
                                                    unzoom(window.viewport_size().width),
                                                );
                                            cx.stop_propagation();
                                            cx.notify();
                                        }
                                    });
                                }
                            },
                        );
                        let releasing = entity.clone();
                        window.on_mouse_event(move |_: &gpui::MouseUpEvent, phase, _, cx| {
                            if phase.capture() {
                                let _ = releasing.update(cx, |this, cx| {
                                    if this.sidebar_drag.take().is_some() {
                                        this.save_settings(cx);
                                        cx.stop_propagation();
                                    }
                                });
                            }
                        });
                    },
                )
                .absolute()
                .size(px(0.))
            })
            .into_any_element()
    }
}

/// Sidebar destinations the bundled icon set has no distinct mark for:
/// Session history is not the title bar's conversation history (a book),
/// and Hosts is neither a dashboard nor another folder.
const HISTORY_ICON: &str = "lucide/history.svg";
const HOSTS_ICON: &str = "lucide/server.svg";

fn nav_icon(path: &'static str) -> Icon {
    Icon::empty().path(path)
}

/// The Workspace menu's destinations, in the order it lists them: where the
/// row goes, its selector, label, icon and Normal-mode chord.
fn nav_destinations() -> [(Screen, &'static str, &'static str, Icon, &'static str); 7] {
    [
        (
            Screen::Projects,
            "nav-projects",
            "All projects",
            IconName::Folder.into(),
            "g p",
        ),
        (
            Screen::Recent,
            "nav-history",
            "Session history",
            nav_icon(HISTORY_ICON),
            "g h",
        ),
        (
            Screen::Jobs,
            "nav-jobs",
            "Jobs",
            IconName::Calendar.into(),
            "g j",
        ),
        (
            Screen::Hosts,
            "nav-hosts",
            "Hosts",
            nav_icon(HOSTS_ICON),
            "g o",
        ),
        (
            Screen::Servers,
            "nav-servers",
            "Running servers",
            servers::icon(),
            "g v",
        ),
        (
            Screen::PullRequests,
            "nav-pull-requests",
            "Pull requests",
            crate::ui::workspace::pull_request::icon(),
            "g r",
        ),
        (
            Screen::Tickets,
            "nav-tickets",
            "Tickets",
            crate::ui::workspace::tickets::icon(),
            "g i",
        ),
    ]
}

impl Workspace {
    /// Whether the page showing is one the Workspace menu leads to, so its
    /// button reads as the current place.
    fn on_menu_screen(&self) -> bool {
        !self.new_session
            && nav_destinations()
                .iter()
                .any(|(screen, ..)| *screen == self.screen)
    }

    fn open_nav_menu(&mut self, event: &gpui::ClickEvent, cx: &mut Context<Self>) {
        self.nav_menu = Some(event.position());
        cx.notify();
    }

    /// The open Workspace menu over everything, growing up from where its
    /// button was pressed, with a backdrop that closes it.
    pub(in crate::ui) fn render_nav_menu(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let at = self.nav_menu?;
        let p = self.palette();
        let tickets = self.proposals_waiting();
        let jobs = self.jobs_waiting();
        let hints = self.settings.vim_navigation;
        let workspace = cx.entity().downgrade();
        let close = move |_: &gpui::MouseDownEvent, _: &mut Window, cx: &mut App| {
            let _ = workspace.update(cx, |this, cx| {
                this.nav_menu = None;
                cx.notify();
            });
        };
        let menu = div()
            .id("nav-menu-list")
            .debug_selector(|| "nav-menu-list".into())
            .min_w(px(208.))
            .p_1()
            .flex()
            .flex_col()
            .gap(px(2.))
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .shadow(chrome::floating_shadow(p))
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(
                nav_destinations()
                    .into_iter()
                    // These only where this connection may read them.
                    .filter(|(screen, ..)| match screen {
                        Screen::Tickets => self
                            .view
                            .may_call(wks_native::kernel::methods::TICKETS_PROVIDERS),
                        Screen::Servers => self
                            .view
                            .may_call(wks_native::kernel::methods::SESSIONS_SERVERS),
                        Screen::PullRequests => {
                            self.view.may_call(wks_native::kernel::methods::PR_INBOX)
                        }
                        _ => true,
                    })
                    .map(|(screen, id, label, icon, chord)| {
                        let current = !self.new_session && self.screen == screen;
                        let waiting = match screen {
                            Screen::Tickets => tickets,
                            Screen::Jobs => jobs,
                            _ => 0,
                        };
                        chrome::interactive_control(div().id(id), p, true)
                            .debug_selector(move || id.into())
                            .px_2()
                            .py_2()
                            .rounded(px(p.control_radius))
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .text_size(px(chrome::scale::BODY))
                            .text_color(rgb(p.text))
                            .when(current, |d| d.bg(rgb(p.selected)))
                            .hover(|d| d.bg(rgb(p.selected)))
                            .child(
                                Icon::new(icon)
                                    .size(px(icon_size::LG))
                                    .text_color(rgb(p.muted)),
                            )
                            .child(div().flex_1().child(label))
                            .when(waiting > 0, |d| {
                                d.child(
                                    div()
                                        .debug_selector(move || format!("{id}-waiting"))
                                        .text_size(px(chrome::scale::CAPTION))
                                        .text_color(rgb(p.warning))
                                        .child(format!("{waiting} to approve")),
                                )
                            })
                            .when(hints, |d| {
                                d.child(
                                    div()
                                        .text_size(px(chrome::scale::CAPTION))
                                        .text_color(rgb(p.disabled))
                                        .child(chord),
                                )
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.nav_menu = None;
                                if screen == Screen::Projects {
                                    this.show_screen(screen, window, cx)
                                } else {
                                    this.open_feature(screen, window, cx)
                                }
                            }))
                    }),
            );
        let layer = div()
            .id("nav-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, close.clone())
            .on_mouse_down(gpui::MouseButton::Right, close)
            .child(
                gpui::anchored()
                    .anchor(gpui::Corner::BottomLeft)
                    .position(gpui::point(at.x - px(16.), at.y - px(20.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(menu),
            );
        Some(gpui::deferred(layer).with_priority(2).into_any_element())
    }

    /// New agent, the sidebar's one action: an icon button with a tonal
    /// fill at rest, so it stands apart from the destinations around it
    /// without competing with the composer's primary Send.
    fn new_agent_button(&self, id: &'static str) -> Stateful<Div> {
        let p = self.palette();
        let enabled = !self.demo;
        self.icon_button(id, "New session", IconName::Plus, enabled)
            .bg(chrome::tonal(p, alpha::REST))
            .when(enabled, |d| d.text_color(rgb(p.text)))
    }

    /// The collapsed rail's view of the sidebar's project filter: the
    /// project's mark, ringed, with a tooltip saying how to clear it.
    fn rail_filter(&self) -> Option<Stateful<Div>> {
        let filter = self.project_filter.clone()?;
        let p = self.palette();
        let (mark, path, title) = match self.filter_group() {
            Some(group) => (Some(group.as_mark()), group.hue_key(), group.name),
            None => {
                let known = self
                    .known_projects()
                    .into_iter()
                    .find(|k| wks_native::workspace::projects::same_dir(k.path.as_str(), &filter));
                let title = self.project_name(&filter);
                (
                    known.as_ref().map(|k| k.as_mark()),
                    known.map_or(filter, |k| k.path.to_string()),
                    title,
                )
            }
        };
        let tip: SharedString =
            format!("Showing {title} only · click to show every session").into();
        Some(
            chrome::interactive_control(div().id("rail-project-filter"), p, true)
                .debug_selector(|| "rail-project-filter".into())
                .p(px(2.))
                .rounded(px(p.control_radius))
                .border_color(rgb(p.accent))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(self.project_mark(mark.as_ref(), &path, 24.)),
        )
    }
}
