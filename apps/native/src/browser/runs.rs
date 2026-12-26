//! Browser runs as the conversation tells them: which tool calls were one go
//! at the browser, and the recording that shows it. The chat has one card for
//! each (`ui::browser::card`).
use std::{collections::VecDeque, sync::Arc};

use super::{Recording, Recordings};
use crate::conversation::transcript::Row;

/// The hub ends a recording this long after the agent's last action
/// (`docs/architecture/browser.md`), so calls further apart are two runs.
const REST_MS: i64 = 60_000;
/// The hub stamps a step when it begins, the transcript a call when it was
/// read: they differ by a little.
const SLACK_MS: i64 = 2_000;

const TOOLS: [&str; 7] = [
    "browser_open",
    "browser_snapshot",
    "browser_act",
    "browser_screenshot",
    "browser_logs",
    "browser_evaluate",
    "browser_close",
];

/// One go at the browser: calls of one turn, with no long rest between them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    /// The row of its first call, and that row's key.
    pub first: usize,
    pub key: u64,
    pub calls: usize,
    pub started: Option<i64>,
    /// When its last call ended; `None` while that is not known.
    pub ended: Option<i64>,
    /// A call is under way.
    pub running: bool,
    /// The first address it opened.
    pub url: String,
}

/// Which of the hub's browser tools `name` is, however the provider writes an
/// MCP tool's name: `mcp__workspacer__browser_open`, `browser_open`.
pub fn browser_tool(name: &str) -> Option<&'static str> {
    TOOLS
        .into_iter()
        .find(|tool| name == *tool || (name.contains("workspacer") && name.contains(tool)))
}

/// Every run in the conversation, oldest first.
pub fn runs(rows: &VecDeque<Arc<Row>>) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut same_turn = false;
    for (ix, row) in rows.iter().enumerate() {
        if matches!(row.role.as_str(), "You" | "Command") {
            same_turn = false;
            continue;
        }
        let Some(tool) = &row.tool else { continue };
        if browser_tool(&tool.name).is_none() {
            continue;
        }
        let at = row.timestamp_ms;
        let ended = tool.completed_at_ms.or(at.filter(|_| tool.complete));
        let goes_on = same_turn
            && runs.last().is_some_and(|run| {
                let rest = at.zip(run.ended).map(|(at, ended)| at - ended);
                rest.is_none_or(|rest| rest < REST_MS)
            });
        if !goes_on {
            runs.push(Run {
                first: ix,
                key: row.key,
                started: at,
                ..Default::default()
            });
        }
        same_turn = true;
        let run = runs.last_mut().expect("just pushed");
        run.calls += 1;
        run.started = run.started.or(at);
        run.ended = run.ended.max(ended);
        run.running = !tool.complete && !tool.is_error;
        if run.url.is_empty()
            && let Some(url) = tool.value()["url"].as_str()
        {
            run.url = url.to_owned();
        }
    }
    runs
}

impl Run {
    /// The agent used the browser moments ago. Only asked where nothing is
    /// recorded, since a recording says so itself.
    pub fn recent(&self, now: i64) -> bool {
        self.ended.is_some_and(|ended| now - ended < REST_MS)
    }

    /// The recording that shows this run, and how far into it the run began:
    /// a second run soon after the first goes on in the same recording.
    pub fn recording<'a>(
        &self,
        all: &'a Recordings,
        session: &str,
    ) -> Option<(&'a Recording, u64)> {
        let started = self.started?;
        let ended = self.ended.unwrap_or(started).max(started);
        let recording = all.list.iter().find(|recording| {
            recording.session == session
                && recording.started_at as i64 <= ended + SLACK_MS
                && recording
                    .ended_at
                    .is_none_or(|end| end as i64 + SLACK_MS >= started)
        })?;
        let into = (started - recording.started_at as i64).max(0) as u64;
        Some((recording, if into as i64 > SLACK_MS { into } else { 0 }))
    }
}

/// The site of an address, as people say it: `localhost:3000`.
pub fn site_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let site = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if url.starts_with("data:") || url == "about:blank" {
        ""
    } else {
        // What stands before an `@` is a name or password, never the site.
        site.rsplit('@').next().unwrap_or(site)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::presentation::Tool;

    fn call(name: &str, input: &str, at: i64, took: Option<i64>) -> Row {
        Row {
            role: "Tool".into(),
            timestamp_ms: Some(at),
            tool: Some(Tool {
                name: name.into(),
                input: input.into(),
                complete: took.is_some(),
                completed_at_ms: took.map(|took| at + took),
                ..Default::default()
            }),
            ..Default::default()
        }
    }
    fn said(role: &str) -> Row {
        Row {
            role: role.into(),
            ..Default::default()
        }
    }
    fn chat(rows: Vec<Row>) -> VecDeque<Arc<Row>> {
        rows.into_iter()
            .enumerate()
            .map(|(key, row)| {
                Arc::new(Row {
                    key: key as u64,
                    ..row
                })
            })
            .collect()
    }

    #[test]
    fn a_run_is_a_turns_calls_without_a_long_rest() {
        let open = r#"{"url":"http://localhost:3000/x"}"#;
        let found = runs(&chat(vec![
            said("You"),
            call("mcp__workspacer__browser_open", open, 1_000, Some(500)),
            said("Assistant"),
            call("Bash", "{}", 3_000, Some(80_000)),
            call("mcp__workspacer__browser_act", "{}", 20_000, Some(100)),
            // A minute's rest, then a turn of its own.
            call("mcp__workspacer__browser_act", "{}", 81_000, Some(100)),
            said("You"),
            call("mcp__workspacer__browser_snapshot", "{}", 82_000, None),
        ]));
        let spans: Vec<_> = found.iter().map(|r| (r.first, r.calls)).collect();
        assert_eq!(spans, [(1, 2), (5, 1), (7, 1)]);
        assert_eq!(found[0].url, "http://localhost:3000/x");
        assert_eq!(
            (found[0].started, found[0].ended),
            (Some(1_000), Some(20_100))
        );
        assert!(found[2].running && !found[0].running);
    }

    #[test]
    fn only_the_hubs_browser_tools_count() {
        for name in [
            "browser_open",
            "mcp__workspacer__browser_open",
            "workspacer/browser_open",
        ] {
            assert_eq!(browser_tool(name), Some("browser_open"), "{name}");
        }
        for name in [
            "mcp__playwright__browser_open",
            "mcp__workspacer__open_browser",
            "Bash",
        ] {
            assert_eq!(browser_tool(name), None, "{name}");
        }
    }

    #[test]
    fn a_run_finds_the_recording_it_is_in() {
        let recording = |id: &str, session: &str, start, end| Recording {
            id: id.into(),
            session: session.into(),
            started_at: start,
            ended_at: end,
            ..Default::default()
        };
        let all = Recordings {
            list: vec![
                recording("live", "s", 500_000, None),
                recording("other", "t", 100_000, Some(200_000)),
                recording("mine", "s", 100_000, Some(200_000)),
            ],
            ..Default::default()
        };
        let run = |started, ended| Run {
            started: Some(started),
            ended: Some(ended),
            ..Default::default()
        };
        let found = |run: Run| {
            run.recording(&all, "s")
                .map(|(r, into)| (r.id.clone(), into))
        };
        // The call is stamped a moment before the hub's first step.
        assert_eq!(found(run(99_500, 150_000)), Some(("mine".into(), 0)));
        assert_eq!(found(run(160_000, 170_000)), Some(("mine".into(), 60_000)));
        assert_eq!(found(run(501_000, 502_000)), Some(("live".into(), 0)));
        assert_eq!(found(run(300_000, 310_000)), None);
        assert_eq!(found(Run::default()), None);
    }

    #[test]
    fn a_site_is_the_host_alone() {
        assert_eq!(site_of("http://localhost:3000/a?b#c"), "localhost:3000");
        assert_eq!(site_of("https://me:pw@example.com/"), "example.com");
        assert_eq!(site_of("about:blank"), "");
        assert_eq!(site_of("data:text/html,hi"), "");
    }
}
