//! The part of a long finished transcript that a replay does not hold: an
//! index of it, and the pages read back out of it.
//!
//! A stopped session's view holds the transcript's last few megabytes. What
//! comes before them is walked once, to number its items and to note where in
//! the file every so many of them start; a page of older items then parses
//! only the rows around it.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::sync::Arc;

use time::OffsetDateTime;

use super::decisions::time_of;
use super::replay::{items_of_line, ReplayKey};
use super::rows::RowReader;
use super::{ConversationItem, Decision};

/// How far apart in the file the noted starts are: what a page may parse
/// beyond its own rows.
const MARK_EVERY: u64 = 512 * 1024;

/// An index of a transcript's rows up to its held tail.
pub struct Head {
    /// The file as it was when indexed; a page is read only while it still is.
    file: ReplayKey,
    /// How many items the indexed rows hold.
    len: usize,
    /// (byte offset of a row, how many items precede it), ascending.
    marks: Vec<(u64, usize)>,
    /// Where the rows start that repeat an earlier message (see
    /// [`RowReader`]), which a page read from a mark may not have seen.
    repeats: HashSet<u64>,
    /// Where the indexed rows end.
    end: u64,
    /// The item that made each tool call, for the decisions placed by it.
    calls: HashMap<Box<str>, usize>,
    /// Each item later than every one before it, for the decisions placed by
    /// their time: the first item later than some moment is one of these.
    later: Vec<(OffsetDateTime, usize)>,
}

impl Head {
    /// Index the rows of `file` that start before byte `tail` or run across
    /// it: a tail read from there drops the line it starts in. Blocking.
    pub(super) fn index(file: ReplayKey, tail: u64) -> std::io::Result<Self> {
        let source = std::fs::File::open(&file.0)?.take(file.1);
        let mut reader = std::io::BufReader::with_capacity(1 << 20, source);
        let mut head = Self {
            file,
            len: 0,
            marks: vec![(0, 0)],
            repeats: HashSet::new(),
            end: 0,
            calls: HashMap::new(),
            later: Vec::new(),
        };
        let mut line = Vec::new();
        let mut rows = RowReader::default();
        while head.end <= tail {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)? as u64;
            if read == 0 {
                break;
            }
            if head
                .marks
                .last()
                .is_some_and(|(at, _)| head.end >= at + MARK_EVERY)
            {
                head.marks.push((head.end, head.len));
            }
            let text = String::from_utf8_lossy(&line);
            let items = items_of_line(&mut rows, &text);
            if rows.repeated {
                head.repeats.insert(head.end);
            }
            head.end += read;
            for item in items {
                if let ConversationItem::ToolUse { id, .. } = &item {
                    head.calls.entry(id.as_str().into()).or_insert(head.len);
                }
                if let Some(time) = time_of(&item) {
                    if head.later.last().is_none_or(|(last, _)| time > *last) {
                        head.later.push((time, head.len));
                    }
                }
                head.len += 1;
            }
        }
        Ok(head)
    }

    /// Items `from..to` of the indexed rows. Blocking.
    fn read(&self, from: usize, to: usize) -> std::io::Result<Vec<ConversationItem>> {
        let changed = || std::io::Error::other("the transcript changed since it was indexed");
        if super::replay_stamp(std::path::Path::new(&self.file.0)).as_ref() != Some(&self.file) {
            return Err(changed());
        }
        let mark = self.marks.partition_point(|(_, items)| *items <= from) - 1;
        let (offset, mut at) = self.marks[mark];
        let mut file = std::fs::File::open(&self.file.0)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut reader =
            std::io::BufReader::with_capacity(256 * 1024, file.take(self.end - offset));
        let mut items = Vec::with_capacity(to.saturating_sub(from));
        let mut line = Vec::new();
        let mut row = offset;
        while at < to {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)? as u64;
            if read == 0 {
                return Err(changed());
            }
            let repeats = self.repeats.contains(&row);
            row += read;
            for item in items_of_line(&mut RowReader::default(), &String::from_utf8_lossy(&line)) {
                if repeats && matches!(item, ConversationItem::UserMessage { .. }) {
                    continue;
                }
                if (from..to).contains(&at) {
                    items.push(item);
                }
                at += 1;
            }
        }
        Ok(items)
    }
}

/// A [`Head`] with what was decided in it put back among its items.
#[derive(Clone)]
pub(super) struct PlacedHead {
    head: Arc<Head>,
    /// Each with the position it takes, ascending.
    decisions: Vec<(usize, Decision)>,
}

impl From<Arc<Head>> for PlacedHead {
    fn from(head: Arc<Head>) -> Self {
        Self {
            head,
            decisions: Vec::new(),
        }
    }
}

impl PlacedHead {
    pub(super) fn len(&self) -> usize {
        self.head.len + self.decisions.len()
    }

    /// Put `known` back where [`super::decisions::place`] would, were all the
    /// transcript's items at hand (`held` is what follows these). Returns the
    /// ones whose place is not here.
    pub(super) fn place(&mut self, known: &[Decision], held: &[ConversationItem]) -> Vec<Decision> {
        let head = &self.head;
        let mut rest = Vec::new();
        // (how many items precede it, its order among those with as many).
        let mut placed: Vec<(usize, isize, Decision)> = Vec::new();
        for (order, decision) in known.iter().enumerate() {
            if placed.iter().any(|(_, _, d)| d.same_as(decision)) {
                continue;
            }
            // Right after its call, so ahead of one placed there earlier;
            // or right before the item later than it, so behind.
            let spot = match decision.tool_use_id.as_deref() {
                Some(call) => head
                    .calls
                    .get(call)
                    .map(|at| (at + 1, -(order as isize) - 1)),
                None => {
                    let Some(when) = decision.at() else { continue };
                    let ix = head.later.partition_point(|(time, _)| *time <= when);
                    match head.later.get(ix) {
                        // Older than everything: no place to put it.
                        Some((_, 0)) => continue,
                        Some((_, at)) => Some((*at, order as isize)),
                        // Between these items and the held ones.
                        None => held
                            .first()
                            .and_then(time_of)
                            .is_some_and(|time| time > when)
                            .then_some((head.len, order as isize)),
                    }
                }
            };
            match spot {
                Some((spot, order)) if spot > 0 => placed.push((spot, order, decision.clone())),
                _ => rest.push(decision.clone()),
            }
        }
        placed.sort_by_key(|(spot, order, _)| (*spot, *order));
        self.decisions = placed
            .into_iter()
            .enumerate()
            .map(|(before, (spot, _, decision))| (spot + before, decision))
            .collect();
        rest
    }

    /// Items `from..to`, decisions among them. Blocking.
    pub(super) fn read(&self, from: usize, to: usize) -> std::io::Result<Vec<ConversationItem>> {
        let placed_before = |at: usize| self.decisions.partition_point(|(ix, _)| *ix < at);
        let (first, last) = (placed_before(from), placed_before(to));
        let mut items = self.head.read(from - first, to - last)?;
        for (at, decision) in &self.decisions[first..last] {
            items.insert(at - from, ConversationItem::Decision(decision.clone()));
        }
        Ok(items)
    }
}
