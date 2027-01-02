//! Simplified chat: what a turn did on the way to its reply, folded behind one
//! line that says how long it worked. A plain reply has the line too, with
//! nothing behind it. The phone page folds by the same rules
//! (`services/hub-rs/assets/web/m-next/js/views/transcript.js`); change both
//! together.
use crate::conversation::{
    presentation,
    reactions::hub_tool,
    transcript::{Row, Transcript},
};
use std::{collections::VecDeque, ops::Range, sync::Arc};

type Rows = VecDeque<Arc<Row>>;

/// A silence this long after a reply, with no call running, was not work: the
/// agent was at rest until something woke it (a background task ending leaves
/// no message in the transcript).
const REST_MS: i64 = 10 * 60_000;

/// One turn's line: how long it worked, and the work folded behind it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnWork {
    /// The turn's rows, without the message that began it.
    pub rows: Range<usize>,
    /// The row the line stands on: the first folded one, or a plain reply's
    /// first.
    pub first: usize,
    /// There is work behind the line. A plain reply has none.
    pub opens: bool,
    /// The turn is still going, so its last remark may not be its reply.
    pub live: bool,
    /// The turn's last words, by row key.
    pub reply: Option<u64>,
    /// When its message was sent; `None` when that is not in view or untimed.
    began: Option<i64>,
    /// Work up to the last thing recorded, and when that was.
    worked: i64,
    last: Option<i64>,
    /// Whether a call was still running then.
    running: bool,
    /// When the next message came.
    next: Option<i64>,
}

/// Every turn that has a line, in order, and which one each folded row belongs to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Folds {
    pub turns: Vec<TurnWork>,
    of: Vec<Option<usize>>,
    hidden: Vec<bool>,
}

impl Folds {
    /// Row `ix` never shows: the call that left a reaction, which shows on
    /// the message, and what a turn that only reacted did besides.
    pub fn hides(&self, ix: usize) -> bool {
        self.hidden.get(ix).copied().unwrap_or(false)
    }

    /// The turn row `ix` folds into; `None` for a row that always shows.
    pub fn of(&self, ix: usize) -> Option<usize> {
        self.of.get(ix).copied().flatten()
    }

    /// The turn whose line stands on row `ix`.
    pub fn line(&self, ix: usize) -> Option<usize> {
        self.turns.binary_search_by_key(&ix, |turn| turn.first).ok()
    }
}

/// `live`: the transcript's last turn has not ended (working, or waiting on
/// an answer).
pub fn fold_turns(transcript: &Transcript, live: bool) -> Folds {
    let rows = &transcript.rows;
    let mut folds = Folds {
        turns: Vec::new(),
        of: vec![None; rows.len()],
        hidden: rows.iter().map(|row| is_reaction(row)).collect(),
    };
    let mut start = 0;
    for ix in 0..=rows.len() {
        if rows.get(ix).is_some_and(|row| !begins_turn(row)) {
            continue;
        }
        let whole = start > 0 || !(transcript.has_older || transcript.omitted);
        if only_reacted(rows, start..ix) {
            folds.hidden[start..ix].fill(true);
        } else if let Some((turn, folded)) =
            fold_turn(rows, start..ix, whole, live && ix == rows.len())
        {
            for row in folded {
                folds.of[row] = Some(folds.turns.len());
            }
            folds.turns.push(turn);
        }
        start = ix + 1;
    }
    folds
}

/// What you sent: a message, or a command.
fn begins_turn(row: &Row) -> bool {
    matches!(row.role.as_str(), "You" | "Command")
}

/// The call that left a reaction. One that failed shows as any call does.
fn is_reaction(row: &Row) -> bool {
    row.tool
        .as_ref()
        .is_some_and(|tool| !tool.is_error && hub_tool(&tool.name) == Some("react"))
}

/// The turn's whole answer was a reaction: no words, and no work anyone would
/// look for. It leaves nothing but the reaction.
fn only_reacted(rows: &Rows, span: Range<usize>) -> bool {
    let quiet = |row: &Row| match &row.tool {
        Some(tool) => {
            is_reaction(row)
                || !tool.is_error
                    && matches!(hub_tool(&tool.name), Some("ToolSearch" | "lookout_note"))
        }
        None => row.role == "Thinking",
    };
    let mut turn = rows.range(span);
    turn.clone().any(|row| is_reaction(row)) && turn.all(|row| quiet(row))
}

fn is_work(row: &Row) -> bool {
    match &row.tool {
        Some(_) if is_reaction(row) => false,
        // A question's or a plan's receipt says what you decided.
        Some(_) => !row.decision.as_ref().is_some_and(|d| d.is_receipt()),
        None => matches!(row.role.as_str(), "Thinking" | "Plan"),
    }
}

fn is_prose(row: &Row) -> bool {
    row.tool.is_none() && row.role == "Assistant"
}

fn fold_turn(
    rows: &Rows,
    span: Range<usize>,
    whole: bool,
    live: bool,
) -> Option<(TurnWork, Vec<usize>)> {
    let last_work = span.clone().rev().find(|ix| is_work(&rows[*ix]));
    let reply = span.clone().rev().find(|ix| is_prose(&rows[*ix]));
    let folded: Vec<usize> = span
        .clone()
        .filter(|ix| {
            let row = &rows[*ix];
            is_work(row)
                || (is_prose(row)
                    && last_work.is_some_and(|last| *ix < last)
                    && is_aside(&row.text)
                    // Work after it does not make an ended turn's last words
                    // a remark on the way.
                    && (live || reply != Some(*ix)))
        })
        .collect();
    let sent = span.start.checked_sub(1).and_then(|ix| rows.get(ix));
    let opens = last_work.is_some();
    // A plain reply has only its time to tell, so none without one: not
    // before a greeting nobody asked for, nor where the question is not in view.
    let timed = |row: &Arc<Row>| row.timestamp_ms.is_some();
    if !opens
        && (reply.is_none()
            || !sent.is_some_and(timed)
            || !(live || rows.range(span.clone()).any(timed)))
    {
        return None;
    }
    let mut turn = TurnWork {
        first: folded
            .first()
            .copied()
            .or_else(|| {
                let own = |ix: &usize| !is_reaction(&rows[*ix]) && rows[*ix].made.is_none();
                span.clone().find(own)
            })
            .unwrap_or(span.start),
        opens,
        live,
        reply: reply.map(|ix| rows[ix].key),
        began: match sent {
            Some(row) => row.timestamp_ms,
            None if whole => rows.range(span.clone()).find_map(|row| row.timestamp_ms),
            None => None,
        },
        next: rows.get(span.end).and_then(|row| row.timestamp_ms),
        rows: span.clone(),
        ..Default::default()
    };
    turn.measure(rows.range(span).map(AsRef::as_ref));
    Some((turn, folded))
}

impl TurnWork {
    fn measure<'a>(&mut self, rows: impl Iterator<Item = &'a Row>) {
        let Some(mut at) = self.began else { return };
        // The first answer may be slow to come: that wait is work too.
        self.running = true;
        // A card says what there is now, and may come long after the turn: a
        // ticket you attached.
        let rows = rows.filter(|row| row.made.is_none());
        for (n, row) in rows.enumerate() {
            // You changed the model; the agent did nothing.
            if let Some(time) = row.timestamp_ms
                && time > at
                && row.role != "Switch"
            {
                if self.running || time - at <= REST_MS {
                    self.worked += time - at;
                }
                at = time;
            }
            if n == 0 {
                self.running = false;
            }
            let Some(tool) = &row.tool else { continue };
            match tool.completed_at_ms {
                Some(done) if done > at => {
                    self.worked += done - at;
                    at = done;
                }
                Some(_) => {}
                None => self.running |= !tool.complete,
            }
        }
        self.last = Some(at);
    }

    /// How long the turn worked. `now` while it works; `since`, when known, is
    /// when the session last began to. `ends` are the ends of the turns this
    /// client saw finish: a streamed reply is stamped when it starts, so its
    /// own time falls short of them.
    pub fn worked_ms(
        &self,
        now: Option<i64>,
        since: Option<i64>,
        ends: impl IntoIterator<Item = (i64, i64)>,
    ) -> Option<i64> {
        let last = self.last?;
        let tail = match now {
            Some(now) if self.running => now - last,
            Some(now) => now - since.map_or(last, |since| since.max(last)),
            None if self.live => 0,
            None => ends
                .into_iter()
                .find(|(started, ended)| {
                    *started <= last
                        && *ended >= last
                        && self.next.is_none_or(|next| next >= *ended)
                })
                .map_or(0, |(_, ended)| ended - last),
        };
        Some(self.worked + tail.max(0))
    }
}

/// The line's words: "Worked for 4 min", also while the time still grows.
pub fn worked_label(worked_ms: Option<i64>) -> String {
    let Some(ms) = worked_ms else {
        return "Worked".into();
    };
    let seconds = (ms / 1000).max(1);
    match (seconds / 3600, seconds / 60 % 60) {
        (0, 0) => format!("Worked for {seconds} sec"),
        (0, minutes) => format!("Worked for {minutes} min"),
        (hours, 0) => format!("Worked for {hours} hr"),
        (hours, minutes) => format!("Worked for {hours} hr {minutes} min"),
    }
}

/// A passing remark ("Now the tests."), which may be folded away. An answer,
/// an error or a usage limit stays in view wherever it comes.
fn is_aside(text: &str) -> bool {
    let text = text.trim();
    text.len() <= 280
        && text.lines().count() <= 3
        && !text.starts_with("⚠️")
        && !text.contains("```")
        && !text.ends_with('?')
        && presentation::usage_limit(text).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{decision::Decision, presentation::Tool};

    fn text(role: &str, text: &str) -> Row {
        Row {
            role: role.into(),
            text: text.into(),
            ..Default::default()
        }
    }
    fn tool(name: &str) -> Row {
        Row {
            role: "Tool".into(),
            tool: Some(Tool {
                name: name.into(),
                complete: true,
                ..Default::default()
            }),
            ..Default::default()
        }
    }
    fn at(mut row: Row, minute: i64) -> Row {
        row.timestamp_ms = Some(minute * 60_000);
        if let Some(tool) = &mut row.tool {
            tool.completed_at_ms = row.timestamp_ms;
        }
        row
    }
    fn chat(rows: Vec<Row>) -> Transcript {
        let mut transcript = Transcript::default();
        for (key, row) in rows.into_iter().enumerate() {
            let key = key as u64;
            transcript.rows.push_back(Arc::new(Row { key, ..row }));
        }
        transcript
    }
    fn shown(folds: &Folds, count: usize) -> Vec<usize> {
        (0..count).filter(|ix| folds.of(*ix).is_none()).collect()
    }

    #[test]
    fn a_page_made_for_you_stays_in_view() {
        let card = || {
            let item = serde_json::json!({"kind": "board", "id": "b", "title": "Shots",
                "link": {"open": "board", "target": "b"}});
            let item = serde_json::from_value(item).unwrap();
            Row {
                made: crate::conversation::made::Made::from_item(&item).map(Box::new),
                ..text("Board", "Shots")
            }
        };
        let rows = chat(vec![
            text("You", "Show me"),
            tool("Read"),
            tool("mcp__workspacer__publish_board"),
            card(),
            tool("Read"),
            text("Assistant", "Here."),
        ]);
        let folds = fold_turns(&rows, false);
        assert_eq!(shown(&folds, 6), [0, 3, 5]);
        // The line stands over the reply, not over what you attached, and a
        // card that came later is no work.
        let rows = chat(vec![
            at(text("You", "Hi"), 0),
            at(card(), 0),
            at(text("Assistant", "Hello."), 1),
            at(card(), 5),
        ]);
        let folds = fold_turns(&rows, false);
        assert_eq!(folds.turns[0].first, 2);
        assert_eq!(folds.turns[0].worked_ms(None, None, []), Some(60_000));
        // Nor is a card all a turn did: it shows, without a line.
        let rows = chat(vec![text("You", "Hi"), card()]);
        let folds = fold_turns(&rows, false);
        assert!(folds.turns.is_empty() && !folds.hides(1));
    }

    #[test]
    fn a_model_switch_after_the_reply_is_not_work() {
        let rows = chat(vec![
            at(text("You", "Fix it"), 1),
            at(text("Assistant", "Fixed."), 2),
            at(text("Switch", "Sonnet"), 4),
        ]);
        let folds = fold_turns(&rows, false);
        assert_eq!(folds.turns[0].worked_ms(None, None, []), Some(60_000));
    }

    #[test]
    fn a_turn_folds_to_one_line_around_what_must_stay() {
        let long = "x".repeat(281);
        let mut receipt = tool("AskUserQuestion");
        receipt.decision = Some(Box::new(Decision {
            subject: "plan".into(),
            outcome: "allowed".into(),
            ..Default::default()
        }));
        let rows = chat(vec![
            text("You", "Fix it"),
            text("Assistant", "I will look first."),
            text("Thinking", "Where is it?"),
            tool("Read"),
            text("Assistant", &long),
            tool("Task"),
            receipt,
            text("Notice", "The model was busy."),
            text("Plan", "1. Fix"),
            tool("Skill"),
            text("Assistant", "Fixed."),
        ]);
        let folds = fold_turns(&rows, false);
        assert_eq!(shown(&folds, 11), [0, 4, 6, 7, 10]);
        assert_eq!(folds.turns.len(), 1, "one line, whatever splits the work");
        assert_eq!((folds.turns[0].first, folds.turns[0].reply), (1, Some(10)));
        assert_eq!((folds.line(1), folds.line(2)), (Some(0), None));
        assert!(folds.turns[0].opens);
        for kept in [
            "a\nb\nc\nd",
            "Use this:\n```sh\nls\n```",
            "⚠️ Error: overloaded",
            "Should I drop the table?",
        ] {
            let rows = chat(vec![tool("Read"), text("Assistant", kept), tool("Bash")]);
            assert_eq!(shown(&fold_turns(&rows, true), 3), [1], "{kept}");
        }
    }

    #[test]
    fn a_turn_that_only_reacted_leaves_nothing_but_the_reaction() {
        let react = || tool("mcp__workspacer__react");
        let hidden = |folds: &Folds, count| {
            let hides = (0..count).filter(|ix| folds.hides(*ix));
            hides.collect::<Vec<_>>()
        };
        let quiet = chat(vec![
            at(text("You", "Thanks!"), 1),
            at(text("Thinking", "Nothing to add."), 2),
            at(tool("ToolSearch"), 2),
            at(react(), 3),
            at(text("You", "And now?"), 4),
            at(tool("react"), 5),
        ]);
        for live in [false, true] {
            let folds = fold_turns(&quiet, live);
            assert_eq!(folds.turns, [], "live: {live}");
            assert_eq!(hidden(&folds, 6), [1, 2, 3, 5]);
        }
        // Words, or work, bring the line back; the call itself is neither.
        let nudged = chat(vec![
            at(text("You", "Is it on?"), 1),
            at(react(), 2),
            at(text("Assistant", "Yes."), 3),
            at(text("You", "FYI, main moved"), 4),
            at(react(), 5),
            at(tool("Bash"), 6),
        ]);
        let folds = fold_turns(&nudged, true);
        assert_eq!(hidden(&folds, 6), [1, 4]);
        assert_eq!(shown(&folds, 6), [0, 1, 2, 3, 4]);
        let lines: Vec<_> = folds.turns.iter().map(|t| (t.first, t.opens)).collect();
        assert_eq!(lines, [(2, false), (5, true)]);
        // One that failed left no reaction, and another server's is its own.
        let mut failed = react();
        failed.tool.as_mut().unwrap().is_error = true;
        for row in [failed, tool("mcp__other__react")] {
            let folds = fold_turns(&chat(vec![text("You", "Thanks"), row]), false);
            assert_eq!((hidden(&folds, 2).len(), folds.turns.len()), (0, 1));
        }
    }

    #[test]
    fn a_plain_reply_has_a_line_with_nothing_behind_it() {
        let rows = vec![
            at(text("Assistant", "Hello."), 0),
            at(text("You", "Is it on?"), 1),
            at(text("Assistant", "Let me think."), 2),
            at(text("Assistant", "Yes."), 4),
            at(text("You", "Then fix it"), 5),
            at(tool("Edit"), 6),
            at(text("Assistant", "Fixed."), 7),
            at(text("Command", "/model"), 8),
            at(text("Notice", "Model changed."), 8),
            text("You", "No time on this one"),
            at(text("Assistant", "Right."), 9),
            at(text("You", "Nor on its reply"), 10),
            text("Assistant", "Right."),
        ];
        let folds = fold_turns(&chat(rows.clone()), false);
        let lines: Vec<_> = folds.turns.iter().map(|t| (t.first, t.opens)).collect();
        assert_eq!(lines, [(2, false), (5, true)]);
        assert_eq!((folds.line(2), folds.line(5)), (Some(0), Some(1)));
        assert_eq!(
            shown(&folds, rows.len()),
            [0, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12]
        );
        let plain = &folds.turns[0];
        assert_eq!(plain.reply, Some(3));
        assert_eq!(plain.worked_ms(None, None, []), Some(3 * 60_000));
        // Still answering: it counts, and has the line from its first words.
        let live = fold_turns(&chat(rows[1..3].to_vec()), true).turns.remove(0);
        assert!(live.live && !live.opens);
        let now = Some(9 * 60_000);
        assert_eq!(live.worked_ms(now, None, []), Some(8 * 60_000));
        // The question is further up than what is loaded.
        let mut cut = chat(rows[2..4].to_vec());
        cut.has_older = true;
        assert!(fold_turns(&cut, false).turns.is_empty());
    }

    #[test]
    fn an_ended_turns_last_words_show_whatever_ran_after_them() {
        let rows = chat(vec![
            text("You", "Fix it"),
            tool("Edit"),
            text("Assistant", "Fixed."),
            tool("TodoWrite"),
        ]);
        assert_eq!(shown(&fold_turns(&rows, true), 4), [0]);
        assert_eq!(shown(&fold_turns(&rows, false), 4), [0, 2]);
    }

    #[test]
    fn a_turn_counts_its_work_and_not_its_rests() {
        let minutes = |turn: &TurnWork, now, since, ends: &[(i64, i64)]| {
            turn.worked_ms(now, since, ends.iter().copied())
                .map(|ms| ms / 60_000)
        };
        let m = |n: i64| n * 60_000;
        let mut rows = vec![
            at(text("You", "Go"), 0),
            at(tool("Bash"), 12),
            at(text("Assistant", "Started it."), 14),
        ];
        let done = fold_turns(&chat(rows.clone()), false).turns.remove(0);
        assert_eq!(minutes(&done, None, None, &[]), Some(14));
        assert_eq!(minutes(&done, None, None, &[(0, m(15))]), Some(15));
        // Another turn's end is not this one's.
        assert_eq!(minutes(&done, None, None, &[(m(20), m(30))]), Some(14));
        // Woken an hour later by a background task: the hour was no work.
        rows.push(at(tool("Read"), 75));
        rows.push(at(text("Assistant", "It passed."), 76));
        let woken = fold_turns(&chat(rows.clone()), false).turns.remove(0);
        assert_eq!(minutes(&woken, None, None, &[]), Some(15));
        let live = fold_turns(&chat(rows.clone()), true).turns.remove(0);
        assert_eq!(minutes(&live, Some(m(78)), Some(0), &[]), Some(17));
        assert_eq!(minutes(&live, Some(m(200)), Some(m(198)), &[]), Some(17));
        // Waiting on you: neither counting nor ended.
        assert_eq!(minutes(&live, None, None, &[(0, m(90))]), Some(15));
        // A call that is still running counts for as long as it does.
        let mut running = at(tool("Bash"), 77);
        let call = running.tool.as_mut().unwrap();
        (call.complete, call.completed_at_ms) = (false, None);
        rows.push(running);
        let live = fold_turns(&chat(rows.clone()), true).turns.remove(0);
        assert_eq!(minutes(&live, Some(m(117)), None, &[]), Some(56));
        // Its message is further up than what is loaded: no time to give.
        let mut cut = chat(rows.split_off(1));
        cut.has_older = true;
        assert_eq!(
            minutes(&fold_turns(&cut, true).turns[0], Some(m(99)), None, &[]),
            None
        );
    }

    #[test]
    fn the_line_says_how_long() {
        for (ms, label) in [
            (Some(0), "Worked for 1 sec"),
            (Some(59_900), "Worked for 59 sec"),
            (Some(4 * 60_000 + 59_000), "Worked for 4 min"),
            (Some(3_600_000), "Worked for 1 hr"),
            (Some(3_600_000 + 5 * 60_000), "Worked for 1 hr 5 min"),
            (None, "Worked"),
        ] {
            assert_eq!(worked_label(ms), label);
        }
    }
}
