//! Which sessions the sidebar lists, in which section and order, and how they
//! nest. Rows are indices into the caller's roster; nothing here copies one.
use super::status::left;
use super::triage::{Triage, TriageSet};
use super::{ClearMark, Delegated, Row};
use crate::turn::TurnOutcome;
use crate::SessionId;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// The sessions the sidebar may list, whatever it is filtered to: not archived,
/// not cleared, and not carried on by another provider (only the latest of a
/// switched thread is a row).
pub fn listable(
    sessions: &[impl Row],
    archived: impl Fn(usize) -> bool,
    cleared: impl Fn(usize) -> bool,
) -> Vec<usize> {
    let hidden = cleared_hidden(sessions, |ix| !archived(ix), cleared);
    let continued = continued(sessions);
    (0..sessions.len())
        .filter(|&ix| !archived(ix) && !hidden[ix] && !continued.contains(sessions[ix].id()))
        .collect()
}

/// Whether a finished child session is cleared from the sidebar: `mark` still
/// covers the work it has done.
pub fn session_cleared(session: &impl Row, mark: Option<&ClearMark>) -> bool {
    !session.parent().is_empty()
        && super::session_finished(session)
        && mark.is_some_and(|mark| mark.covers(&ClearMark::of_session(session, 0)))
}

/// Since when a session that is not busy needs you (ms): a finished turn
/// nobody opened (`finished`, when it was), or one that failed or was cut off
/// and nobody went on with. Not one that only handed work to agents: that is
/// not waiting on you yet.
pub fn unseen_since(
    session: &impl Row,
    finished: Option<i64>,
    delegated: Option<Delegated>,
) -> Option<i64> {
    if delegated == Some(Delegated::Agents) {
        return None;
    }
    finished.max(left_over(session))
}

/// When the turn ended that left the session in need of somebody.
fn left_over(session: &impl Row) -> Option<i64> {
    let turn = session.last_turn()?;
    left(session.life(), Some(turn.outcome))
        .is_some_and(TurnOutcome::needs_you)
        .then_some(turn.at)
}

/// When a session last came to need you (ms): its unseen turn end, or, while an
/// approval or question waits, its latest activity (rows carry no request
/// time). `since` is what [`unseen_since`] says.
pub fn needs_you_since(session: &impl Row, since: Option<i64>) -> Option<i64> {
    let life = session.life();
    let pending = (!life.stopped() && life.pending())
        .then(|| session_activity(session))
        .flatten();
    since.max(pending)
}

/// The ancestors of `ix`, nearest first, following `parent_session_id`
/// through `sessions`. Stops at a missing parent or a cycle.
pub fn ancestors(sessions: &[impl Row], ix: usize) -> Vec<usize> {
    let mut chain = Vec::new();
    let mut current = ix;
    while let Some(parent) = sessions.iter().position(|s| {
        !sessions[current].parent().is_empty() && s.id() == sessions[current].parent()
    }) {
        if parent == ix || chain.contains(&parent) {
            break;
        }
        chain.push(parent);
        current = parent;
    }
    chain
}

/// The sessions another listed session continues in a new provider
/// (`continuesFrom`): earlier parts of one conversation, not rows of their own.
pub fn continued(sessions: &[impl Row]) -> HashSet<SessionId> {
    sessions
        .iter()
        .filter(|s| !s.continues_from().is_empty() && s.continues_from() != s.id())
        .map(|s| SessionId::from(s.continues_from()))
        .collect()
}

/// Filters apply to whole lineages, not single rows: spawned workers run in
/// their own worktree folders, so a project or search that matches the parent
/// would otherwise drop its children (and a match on a child would show it
/// with no parent). A row is kept when `eligible` allows it and it, or one of
/// its ancestors, `matches`; the eligible ancestors of every kept row are kept
/// too, as context, so nesting survives filtering.
pub fn lineage_filter(
    sessions: &[impl Row],
    eligible: impl Fn(usize) -> bool,
    matches: impl Fn(usize) -> bool,
) -> Vec<usize> {
    let chains: Vec<_> = (0..sessions.len())
        .map(|ix| ancestors(sessions, ix))
        .collect();
    let mut keep = vec![false; sessions.len()];
    for ix in (0..sessions.len()).filter(|&ix| eligible(ix)) {
        if matches(ix) || chains[ix].iter().any(|&a| eligible(a) && matches(a)) {
            keep[ix] = true;
            for &a in chains[ix].iter().filter(|&&a| eligible(a)) {
                keep[a] = true;
            }
        }
    }
    (0..sessions.len()).filter(|&ix| keep[ix]).collect()
}

/// Which sessions a clear hides. A cleared session that still has a shown,
/// uncleared descendant stays as that descendant's context, so clearing never
/// detaches live work from its lineage.
pub fn cleared_hidden(
    sessions: &[impl Row],
    shown: impl Fn(usize) -> bool,
    cleared: impl Fn(usize) -> bool,
) -> Vec<bool> {
    let cleared: Vec<bool> = (0..sessions.len()).map(cleared).collect();
    let mut hidden = cleared.clone();
    for ix in (0..sessions.len()).filter(|&ix| shown(ix) && !cleared[ix]) {
        for ancestor in ancestors(sessions, ix) {
            hidden[ancestor] = false;
        }
    }
    hidden
}

/// Stable parent-first order; missing/filtered parents become roots. A visited
/// set also keeps malformed cycles visible without recursing indefinitely.
pub fn session_tree(sessions: &[impl Row], visible: &[usize]) -> Vec<(usize, usize)> {
    let ids: BTreeMap<_, _> = visible.iter().map(|&ix| (sessions[ix].id(), ix)).collect();
    let mut children: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut roots = Vec::new();
    for &ix in visible {
        match ids.get(sessions[ix].parent()).copied() {
            Some(parent) if parent != ix => children.entry(parent).or_default().push(ix),
            _ => roots.push(ix),
        }
    }
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for root in roots.into_iter().chain(visible.iter().copied()) {
        let mut stack = vec![(root, 0)];
        while let Some((ix, depth)) = stack.pop() {
            if !seen.insert(ix) {
                continue;
            }
            result.push((ix, depth));
            if let Some(children) = children.get(&ix) {
                stack.extend(children.iter().rev().map(|&child| (child, depth + 1)));
            }
        }
    }
    result
}

/// The sidebar's groups, top to bottom. A lineage (a session and its
/// descendants) sits in the most urgent group any member belongs to, so
/// workers never leave their manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SessionSection {
    /// Triage view: lineages the user pinned, in their order.
    Pinned,
    /// Waiting on an approval or an answer, finished a turn nobody has
    /// opened since, or failed or cut off until somebody goes on with it.
    NeedsYou,
    /// Mid-turn, launching, or running background tasks.
    Working,
    /// Idle (seen), paused, or ended.
    Inactive,
    /// Triage view: seen, not working, not Done (the Status view's Inactive).
    Idle,
    /// Triage view: set aside until a time, or until brought back.
    Later,
    /// Triage view: hidden without ending its agent.
    Done,
}

impl SessionSection {
    /// `unseen`: [`unseen_since`] says so. It needs you once it is not busy
    /// again; a background task still running does not hide a failure.
    pub fn of(session: &impl Row, unseen: bool) -> Self {
        let life = session.life();
        if !life.stopped() && life.pending() {
            Self::NeedsYou
        } else if unseen && left_over(session).is_some() {
            Self::NeedsYou
        } else if !life.stopped() && (life.working() || life.starting() || session.work().tasks) {
            Self::Working
        } else if unseen {
            Self::NeedsYou
        } else {
            Self::Inactive
        }
    }
    /// Its id on the wire.
    pub fn id(self) -> &'static str {
        match self {
            Self::NeedsYou => "needsYou",
            Self::Working => "working",
            Self::Inactive => "inactive",
            Self::Pinned => "pinned",
            Self::Idle => "idle",
            Self::Later => "later",
            Self::Done => "done",
        }
    }
    /// The user opens and closes it, and it starts closed.
    pub fn collapsible(self) -> bool {
        matches!(self, Self::Later | Self::Done)
    }
    /// Its heading.
    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "NEEDS YOU",
            Self::Working => "WORKING",
            Self::Inactive => "INACTIVE",
            Self::Pinned => "PINNED",
            Self::Idle => "IDLE",
            Self::Later => "LATER",
            Self::Done => "DONE",
        }
    }
}

/// When the session was made (epoch ms); `None` when the hub never said.
pub fn session_created(session: &impl Row) -> Option<i64> {
    session.created()
}

/// The session's last activity (epoch ms), falling back to when it finished
/// or started.
pub fn session_activity(session: &impl Row) -> Option<i64> {
    session
        .last_activity()
        .or(session.completed())
        .or(session.created())
}

/// [`session_tree`] split into [`SessionSection`]s. Lineages in Needs you and
/// Working are newest made first; Inactive lineages are most recent activity
/// (by any member) first. Children stay under their parent, newest made
/// first. Ties and missing times keep the hub's order. Empty sections are
/// left out.
pub fn session_sections(
    sessions: &[impl Row],
    visible: &[usize],
    unseen: impl Fn(usize) -> bool,
) -> Vec<(SessionSection, Vec<(usize, usize)>)> {
    let mut lineages = Vec::new();
    for (root, rows) in lineages_of(sessions, visible) {
        let section = rows
            .iter()
            .map(|&(ix, _)| SessionSection::of(&sessions[ix], unseen(ix)))
            .min()
            .unwrap_or(SessionSection::Inactive);
        let created = session_created(&sessions[root]).unwrap_or(i64::MIN);
        let activity = rows
            .iter()
            .filter_map(|&(ix, _)| session_activity(&sessions[ix]))
            .max()
            .unwrap_or(i64::MIN);
        lineages.push((section, created, activity, rows));
    }
    lineages.sort_by_key(|(section, created, activity, _)| {
        let key = if *section == SessionSection::Inactive {
            *activity
        } else {
            *created
        };
        (*section, std::cmp::Reverse(key))
    });
    let mut out: Vec<(SessionSection, Vec<(usize, usize)>)> = Vec::new();
    for (section, _, _, rows) in lineages {
        match out.last_mut() {
            Some((last, list)) if *last == section => list.extend(rows),
            _ => out.push((section, rows)),
        }
    }
    out
}

/// The visible sessions as lineages, in the hub's order of their roots:
/// each root with its rows (`(index, depth)`, parent first, children newest
/// made first). Malformed cycles have no root; they become lineages of
/// their own.
fn lineages_of(sessions: &[impl Row], visible: &[usize]) -> Vec<(usize, Vec<(usize, usize)>)> {
    let ids: BTreeMap<_, _> = visible.iter().map(|&ix| (sessions[ix].id(), ix)).collect();
    let mut children: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut roots = Vec::new();
    for &ix in visible {
        match ids.get(sessions[ix].parent()).copied() {
            Some(parent) if parent != ix => children.entry(parent).or_default().push(ix),
            _ => roots.push(ix),
        }
    }
    // Newest made first; a missing time sorts last, and the stable sort keeps
    // the hub's order among equals.
    let newest = |list: &mut Vec<usize>| {
        list.sort_by_key(|&ix| {
            std::cmp::Reverse(session_created(&sessions[ix]).unwrap_or(i64::MIN))
        })
    };
    for list in children.values_mut() {
        newest(list);
    }
    let mut seen = BTreeSet::new();
    let mut lineages = Vec::new();
    // Malformed cycles have no root; they become lineages of their own.
    for root in roots.into_iter().chain(visible.iter().copied()) {
        let mut rows = Vec::new();
        let mut stack = vec![(root, 0)];
        while let Some((ix, depth)) = stack.pop() {
            if !seen.insert(ix) {
                continue;
            }
            rows.push((ix, depth));
            if let Some(children) = children.get(&ix) {
                stack.extend(children.iter().rev().map(|&child| (child, depth + 1)));
            }
        }
        if rows.is_empty() {
            continue;
        }
        lineages.push((root, rows));
    }
    lineages
}

/// One lineage as the Triage view lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriageLineage {
    /// `(index, depth)`, root first.
    pub rows: Vec<(usize, usize)>,
    /// When it last came to the top (ms): its newest spawn, unseen finish,
    /// pending request, or return from Later/Done.
    pub resurfaced: Option<i64>,
    /// Set aside: until when (`Some(None)` until brought back by hand).
    pub later: Option<Option<i64>>,
}

/// The Triage view's sections, top to bottom, each with its lineages:
/// Pinned (in the user's order), Needs you and Idle (most recently
/// resurfaced first: the latest spawn, activity or finish of any member, an
/// unseen finish or pending request, or a return from Later/Done), Working (newest made first, as the Status view),
/// Later (soonest back first, "until I bring it back" last) and Done (most
/// recently done first). A lineage stays together: the root's triage state
/// decides first (Later, then Done, then Pinned), otherwise its most urgent
/// member, as [`session_sections`]. `surfaced(ix)` is a member's own latest
/// "needs you" time (an unseen finish, a pending request). Triage entries for
/// ids that are not a listed root are ignored. Empty sections are left out.
pub fn triage_sections(
    sessions: &[impl Row],
    visible: &[usize],
    unseen: impl Fn(usize) -> bool,
    surfaced: impl Fn(usize) -> Option<i64>,
    triage: &TriageSet,
    now: i64,
) -> Vec<(SessionSection, Vec<TriageLineage>)> {
    const ORDER: [SessionSection; 6] = [
        SessionSection::Pinned,
        SessionSection::NeedsYou,
        SessionSection::Working,
        SessionSection::Idle,
        SessionSection::Later,
        SessionSection::Done,
    ];
    // (section, sort key, lineage); keys sort ascending, so a newest-first
    // key is negated (in i128, which holds -i64::MIN).
    let newest_first = |at: Option<i64>| -i128::from(at.unwrap_or(i64::MIN));
    let mut lineages: Vec<(SessionSection, (i128, i64), TriageLineage)> = Vec::new();
    for (root, rows) in lineages_of(sessions, visible) {
        let id = sessions[root].id();
        let resurfaced = rows
            .iter()
            .flat_map(|&(ix, _)| {
                let session = &sessions[ix];
                [
                    session_created(session),
                    session_activity(session),
                    session.completed(),
                    surfaced(ix),
                ]
            })
            .chain([triage.resurfaced(id, now)])
            .flatten()
            .max();
        let (section, key, later) = match triage.state(id, now) {
            Some(Triage::Later(later)) => (
                SessionSection::Later,
                (i128::from(later.until.unwrap_or(i64::MAX)), 0),
                Some(later.until),
            ),
            Some(Triage::Done(at)) => (SessionSection::Done, (newest_first(Some(at)), 0), None),
            Some(Triage::Pinned(pin)) => (
                SessionSection::Pinned,
                (i128::from(pin.order.unwrap_or(i64::MAX)), pin.at),
                None,
            ),
            None => {
                let status = rows
                    .iter()
                    .map(|&(ix, _)| SessionSection::of(&sessions[ix], unseen(ix)))
                    .min()
                    .unwrap_or(SessionSection::Inactive);
                let section = match status {
                    SessionSection::Working | SessionSection::NeedsYou => status,
                    _ => SessionSection::Idle,
                };
                let key = if section == SessionSection::Working {
                    newest_first(session_created(&sessions[root]))
                } else {
                    newest_first(resurfaced)
                };
                (section, (key, 0), None)
            }
        };
        lineages.push((
            section,
            key,
            TriageLineage {
                rows,
                resurfaced,
                later,
            },
        ));
    }
    // Stable: ties and missing times keep the hub's order.
    lineages.sort_by_key(|(section, key, _)| (ORDER.iter().position(|s| s == section), *key));
    let mut out: Vec<(SessionSection, Vec<TriageLineage>)> = Vec::new();
    for (section, _, lineage) in lineages {
        match out.last_mut() {
            Some((last, list)) if *last == section => list.push(lineage),
            _ => out.push((section, vec![lineage])),
        }
    }
    out
}

/// Triage view: Done lists this many lineages at first.
pub const DONE_PAGE: usize = 10;
/// Each "Show more" lists this many more.
pub const DONE_MORE: usize = 25;

/// How long a lineage must have been quiet before the first tidy offers to
/// move it to Done: a week.
pub const FIRST_TIDY_IDLE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// The fewest such lineages that make the first tidy worth offering.
pub const FIRST_TIDY_MIN: usize = 5;

/// The roots the first tidy would move to Done: lineages the Triage view
/// lists under Idle (not pinned, set aside or done, no member working or
/// needing the user) whose newest activity is more than
/// [`FIRST_TIDY_IDLE_MS`] before `now`. A lineage with no known time is not
/// taken to be old. In the Triage view's order.
pub fn stale_idle_roots(sections: &[(SessionSection, Vec<TriageLineage>)], now: i64) -> Vec<usize> {
    sections
        .iter()
        .filter(|(section, _)| *section == SessionSection::Idle)
        .flat_map(|(_, lineages)| lineages)
        .filter(|lineage| {
            lineage
                .resurfaced
                .is_some_and(|at| at < now.saturating_sub(FIRST_TIDY_IDLE_MS))
        })
        .map(|lineage| lineage.rows[0].0)
        .collect()
}
