//! `search.project`: text search in a folder, with ripgrep's own library
//! (its walker, matcher and searcher) running in this process. Nothing has to
//! be installed for it. A search whose caller cancels, disconnects or gives
//! up stops at the next file, read or match (the broker drops its future;
//! see `STOPS_WITH_ITS_CALL`). A pattern working through one line cannot be
//! stopped, so lines and patterns are bounded, and the answer never waits
//! for one past the deadline.
use crate::Registrar;
use crate::services::platform::paths;
use anyhow::{Result, anyhow, bail};
use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::{WalkBuilder, WalkState};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, SemaphorePermit};
use workspacer_kernel::methods;

/// Matches kept when the caller names no `maxResults`.
const DEFAULT_RESULTS: usize = 500;
/// A search answers with what it has found by then.
const SEARCH_WITHIN: Duration = Duration::from_secs(15);
/// How long after the deadline the search is waited for before what it has
/// found is taken: a thread may be deep in one line.
const SETTLE_WITHIN: Duration = Duration::from_millis(250);
/// Searches running at once; more wait their turn. A search holds its place
/// until its last thread has ended, whoever still waits for it.
/// A slow pattern in one long line cannot be stopped, so at worst it keeps
/// its place for minutes after its answer.
static RUNNING: Semaphore = Semaphore::const_new(PLACES);
const PLACES: usize = 4;
/// Threads one search reads files on.
const MAX_THREADS: usize = 6;
/// A line longer than this ends the search of its file, which the reply then
/// counts as `skipped`. Ordinary minified files are well below it; what a
/// slow pattern costs on one line, which nothing can interrupt, grows with it.
const LONGEST_LINE: usize = 2 * 1024 * 1024;
/// Memory a compiled pattern may take, which bounds its cost per character.
/// `\w{50}`, any letter of any language fifty times, takes nearly 3 MiB.
const PATTERN_SIZE: usize = 4 * 1024 * 1024;
/// Characters of the line in `text`.
const TEXT_CHARS: usize = 300;
/// Characters of the line in a `preview`, and how many come before the match
/// when the line is cut.
const PREVIEW_CHARS: usize = 240;
const PREVIEW_BEFORE: usize = 48;
/// What `text` and `preview` leave off both ends of a line.
const BLANK: [char; 6] = [' ', '\t', '\n', '\r', '\x0b', '\x0c'];

pub(crate) fn install(registrar: &mut Registrar) {
    registrar.handler(methods::SEARCH_PROJECT, |_, params| async move {
        search(params).await
    });
}

/// One search, as the caller asked for it.
#[derive(Clone, Default)]
struct Query {
    text: String,
    regex: bool,
    whole_word: bool,
    case_sensitive: bool,
    /// Capitals in the query never make it case-sensitive.
    ignore_case: bool,
    include_hidden: bool,
    include_ignored: bool,
    preview: bool,
    limit: usize,
}

/// Search `cwd` for `query`. Answers `{results: [{file, path, matches}],
/// truncated}`, files in path order; `timedOut` says the time ran out first,
/// and `skipped` how many files or folders could not be read to their end (no
/// access, or a line over [`LONGEST_LINE`]), so may hold more.
/// A match is `{line, column, text}`: `column` counts bytes from 1 in the
/// line as it is in the file, `text` is the start of the trimmed line. With
/// `preview` it also has `character` (`column` in characters), and `preview`,
/// a cut of the line that always holds the match, which is its characters
/// `start..end`.
pub async fn search(params: Value) -> Result<Value> {
    if !params.is_object() && !params.is_null() {
        bail!("search parameters must be an object");
    }
    let text = |key: &str| match &params[key] {
        Value::Null => Ok(String::new()),
        Value::String(text) => Ok(text.clone()),
        _ => Err(anyhow!("{key} must be text")),
    };
    let flag = |key: &str| match &params[key] {
        Value::Null => Ok(false),
        Value::Bool(set) => Ok(*set),
        _ => Err(anyhow!("{key} must be a boolean")),
    };
    let cwd = text("cwd")?;
    let query = Query {
        text: text("query")?,
        regex: flag("regex")?,
        whole_word: flag("wholeWord")?,
        case_sensitive: flag("caseSensitive")?,
        ignore_case: flag("ignoreCase")?,
        include_hidden: flag("includeHidden")?,
        include_ignored: flag("includeIgnored")?,
        preview: flag("preview")?,
        limit: match &params["maxResults"] {
            Value::Null => DEFAULT_RESULTS,
            value => match value
                .as_i64()
                .ok_or_else(|| anyhow!("maxResults must be an integer"))?
            {
                ..=0 => DEFAULT_RESULTS,
                limit => usize::try_from(limit).unwrap_or(usize::MAX),
            },
        },
    };
    let deadline = Instant::now() + SEARCH_WITHIN;
    let cwd = tokio::task::spawn_blocking(move || {
        let cwd = paths::canonicalize(Path::new(&cwd))?;
        if !cwd.is_dir() {
            bail!("{} is not a folder", cwd.display());
        }
        Ok(cwd)
    })
    .await??;
    if query.text.is_empty() {
        return Ok(json!({"results":[],"truncated":false}));
    }
    let matcher = matcher(&query)?;
    let slot = tokio::time::timeout_at(deadline.into(), RUNNING.acquire())
        .await
        .map_err(|_| anyhow!("Other searches are still running. Try again in a moment."))??;
    let stop = Stop::at(deadline);
    let root = cwd.clone();
    let found = finish(slot, stop.clone(), move |stop, found| {
        run(&root, &query, &matcher, stop, found)
    })
    .await?;
    Ok(reply(&cwd, found, stop.late.load(Ordering::Relaxed)))
}

/// Do `work` and take what it found: all of it, or what there is soon after
/// the deadline. `slot` is held until the work itself ends, and dropping this
/// future (the caller cancelled or disconnected) tells the work to stop.
async fn finish(
    slot: SemaphorePermit<'static>,
    stop: Arc<Stop>,
    work: impl FnOnce(&Stop, &Mutex<Found>) + Send + 'static,
) -> Result<Found> {
    let _cancel = StopOnDrop(stop.clone());
    let found = Arc::new(Mutex::new(Found::default()));
    let (done, finished) = tokio::sync::oneshot::channel();
    let (results, stopping) = (found.clone(), stop.clone());
    // A thread of its own: the runtime waits for its blocking ones when it
    // shuts down, and this may outlast the answer.
    std::thread::Builder::new()
        .name("project-search".into())
        .spawn(move || {
            let _slot = slot;
            work(&stopping, &results);
            let _ = done.send(());
        })?;
    match tokio::time::timeout_at((stop.deadline + SETTLE_WITHIN).into(), finished).await {
        Ok(ended) => ended.map_err(|_| anyhow!("The search failed."))?,
        Err(_) => stop.late.store(true, Ordering::Relaxed),
    }
    let found = std::mem::take(&mut *found.lock().unwrap_or_else(|e| e.into_inner()));
    Ok(found)
}

/// Why a search ends early.
struct Stop {
    /// Nobody waits for the answer.
    dropped: AtomicBool,
    /// The deadline passed before the search was done.
    late: AtomicBool,
    deadline: Instant,
}

impl Stop {
    fn at(deadline: Instant) -> Arc<Self> {
        Arc::new(Self {
            dropped: AtomicBool::new(false),
            late: AtomicBool::new(false),
            deadline,
        })
    }

    fn now(&self) -> bool {
        if self.dropped.load(Ordering::Relaxed) {
            return true;
        }
        let late = Instant::now() >= self.deadline;
        if late {
            self.late.store(true, Ordering::Relaxed);
        }
        late
    }
}

struct StopOnDrop(Arc<Stop>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.dropped.store(true, Ordering::Relaxed);
    }
}

/// A file that stops reading when its search does, however large it is.
struct Stoppable<'a>(File, &'a Stop);

impl Read for Stoppable<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.1.now() {
            return Err(io::Error::other("the search stopped"));
        }
        self.0.read(buffer)
    }
}

fn matcher(query: &Query) -> Result<RegexMatcher> {
    RegexMatcherBuilder::new()
        .multi_line(true)
        .fixed_strings(!query.regex)
        .word(query.whole_word)
        .case_insensitive(query.ignore_case && !query.case_sensitive)
        .case_smart(!query.ignore_case && !query.case_sensitive)
        .line_terminator(Some(b'\n'))
        .ban_byte(Some(0))
        // The library's defaults suit a program of its own, not this one:
        // the second is a cache per thread, of which there may be two dozen.
        .size_limit(PATTERN_SIZE)
        .dfa_size_limit(4 * 1024 * 1024)
        .build(&query.text)
        .map_err(|error| anyhow!(refusal(error.kind())))
}

/// What is wrong with a pattern, in one sentence.
fn refusal(kind: &grep_regex::ErrorKind) -> String {
    use grep_regex::ErrorKind;
    match kind {
        ErrorKind::NotAllowed(_) => {
            "A search looks at one line at a time, so it can’t contain a line break.".into()
        }
        ErrorKind::Regex(error) if error.contains("size limit") => {
            "That regular expression is too large.".into()
        }
        // The parser shows the pattern with a marker under it, then says why.
        ErrorKind::Regex(error) => format!(
            "Not a valid regular expression: {}",
            error.rsplit("error: ").next().unwrap_or(error).trim()
        ),
        _ => "That text can’t be searched for.".into(),
    }
}

#[derive(Default)]
struct Found {
    files: Vec<(PathBuf, Vec<Value>)>,
    total: usize,
    truncated: bool,
    /// Files and folders that could not be read to their end.
    skipped: usize,
}

fn run(cwd: &Path, query: &Query, matcher: &RegexMatcher, stop: &Stop, found: &Mutex<Found>) {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_THREADS));
    let mut walk = WalkBuilder::new(cwd);
    // The person's own ignore file counts from the project, not from
    // wherever this program was started.
    walk.current_dir(cwd)
        .threads(threads)
        .hidden(!query.include_hidden)
        // Git's own folder is never searched, whatever an ignore file in
        // the project says about it.
        .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".git");
    if query.include_ignored {
        walk.ignore(false)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false)
            .parents(false);
    } else {
        walk.add_custom_ignore_filename(".rgignore");
    }
    let skip = || found.lock().unwrap_or_else(|e| e.into_inner()).skipped += 1;
    walk.build_parallel().run(|| {
        let mut searcher = SearcherBuilder::new()
            .line_number(true)
            .binary_detection(BinaryDetection::quit(0))
            .heap_limit(Some(LONGEST_LINE))
            .build();
        let skip = &skip;
        Box::new(move |entry| {
            if stop.now() {
                return WalkState::Quit;
            }
            let Ok(entry) = entry else {
                skip();
                return WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                return WalkState::Continue;
            }
            let Ok(relative) = entry.path().strip_prefix(cwd) else {
                return WalkState::Continue;
            };
            let Ok(file) = File::open(entry.path()) else {
                skip();
                return WalkState::Continue;
            };
            let mut lines = Lines {
                matcher,
                preview: query.preview,
                limit: query.limit,
                stop,
                matches: Vec::new(),
            };
            let read = searcher.search_reader(matcher, Stoppable(file, stop), &mut lines);
            // It keeps what it matched up to there.
            if read.is_err() && !stop.now() {
                skip();
            }
            // A path that is not text could not be opened by name.
            if lines.matches.is_empty() || relative.to_str().is_none() {
                return WalkState::Continue;
            }
            let mut found = found.lock().unwrap_or_else(|e| e.into_inner());
            let room = query.limit - found.total;
            if lines.matches.len() > room {
                lines.matches.truncate(room);
                found.truncated = true;
            }
            found.total += lines.matches.len();
            if !lines.matches.is_empty() {
                found.files.push((relative.to_owned(), lines.matches));
            }
            if found.truncated {
                WalkState::Quit
            } else {
                WalkState::Continue
            }
        })
    });
}

fn reply(cwd: &Path, mut found: Found, late: bool) -> Value {
    found.files.sort_by(|a, b| a.0.cmp(&b.0));
    let files: Vec<Value> = found
        .files
        .into_iter()
        .map(|(path, matches)| json!({"file":cwd.join(&path),"path":path,"matches":matches}))
        .collect();
    let mut reply = json!({"results":files,"truncated":found.truncated || late});
    if late {
        reply["timedOut"] = json!(true);
    }
    if found.skipped > 0 {
        reply["skipped"] = json!(found.skipped);
    }
    reply
}

/// Collects one file's matches: one per match, not per line.
struct Lines<'a> {
    matcher: &'a RegexMatcher,
    preview: bool,
    limit: usize,
    stop: &'a Stop,
    matches: Vec<Value>,
}

impl Sink for Lines<'_> {
    type Error = io::Error;

    fn matched(&mut self, _: &Searcher, found: &SinkMatch<'_>) -> io::Result<bool> {
        let bytes = found.bytes();
        let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        let mut spans = Vec::new();
        // One more than is kept says that there were more.
        let room = (self.limit - self.matches.len()).saturating_add(1);
        self.matcher.find_iter(bytes, |span| {
            spans.push((span.start(), span.end()));
            spans.len() < room && !self.stop.now()
        })?;
        if spans.is_empty() {
            spans.push((0, 0));
        }
        let line = found.line_number().unwrap_or(1);
        let (text, marks) = decode(bytes, &spans);
        let clipped: String = text.trim_matches(BLANK).chars().take(TEXT_CHARS).collect();
        let mut previews = Previews::new(&text);
        for ((start, _), mark) in spans.into_iter().zip(marks) {
            let mut row = json!({"line":line,"column":start + 1,"text":clipped});
            if self.preview {
                previews.show(&mut row, mark);
            }
            self.matches.push(row);
        }
        Ok(self.matches.len() <= self.limit)
    }
}

/// `bytes` as text, and where each of `spans` (byte ranges in order) is in
/// that text: a line that is not UTF-8 reads with replacement characters,
/// which take more bytes than what they stand for.
fn decode(bytes: &[u8], spans: &[(usize, usize)]) -> (String, Vec<(usize, usize)>) {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return (text.to_owned(), spans.to_vec());
    }
    let mut text = String::with_capacity(bytes.len());
    let mut at = 0;
    let mut upto = |end: usize| {
        text.push_str(&String::from_utf8_lossy(&bytes[at..end]));
        at = end;
        text.len()
    };
    let marks = spans.iter().map(|&(a, b)| (upto(a), upto(b))).collect();
    upto(bytes.len());
    (text, marks)
}

/// Cuts a line into previews that hold its matches: all of a short line, and
/// a stretch around the match of a long one (a minified file is one line).
struct Previews<'a> {
    line: &'a str,
    /// The line without the blanks around it.
    trimmed: (usize, usize),
    /// The last cut made; the next match may be in it too.
    cut: Option<(usize, usize, String)>,
    /// A place in the line and the characters before it: matches come in
    /// order, so a long line is counted through once.
    counted: (usize, usize),
}

impl<'a> Previews<'a> {
    fn new(line: &'a str) -> Self {
        let start = line.len() - line.trim_start_matches(BLANK).len();
        let end = line.trim_end_matches(BLANK).len().max(start);
        Self {
            line,
            trimmed: (start, end),
            cut: None,
            counted: (0, 0),
        }
    }

    fn show(&mut self, row: &mut Value, (start, end): (usize, usize)) {
        let (at, before) = self.counted;
        let before = before + self.line[at..start].chars().count();
        self.counted = (start, before);
        if !self
            .cut
            .as_ref()
            .is_some_and(|(from, to, _)| *from <= start && end <= *to)
        {
            self.cut = Some(self.cut(start, end));
        }
        let Some((from, to, preview)) = &self.cut else {
            return;
        };
        let lead = usize::from(*from > self.trimmed.0);
        let first = lead + self.line[*from..start].chars().count();
        let last = first + self.line[start..end.min(*to)].chars().count();
        row["character"] = json!(before + 1);
        row["preview"] = json!(preview);
        row["start"] = json!(first);
        row["end"] = json!(last);
    }

    fn cut(&self, start: usize, end: usize) -> (usize, usize, String) {
        // A match in the indentation, or after the text, is still shown.
        let (first, last) = (self.trimmed.0.min(start), self.trimmed.1.max(end));
        let ahead = |from: usize, chars: usize| {
            self.line[from..last]
                .char_indices()
                .nth(chars)
                .map_or(last, |(ix, _)| from + ix)
        };
        let mut from = first;
        if ahead(first, PREVIEW_CHARS) < last {
            from = self.line[first..start]
                .char_indices()
                .rev()
                .take(PREVIEW_BEFORE)
                .last()
                .map_or(start, |(ix, _)| first + ix);
        }
        let to = ahead(from, PREVIEW_CHARS);
        let lead = if from > self.trimmed.0 { "…" } else { "" };
        let rest = if to < self.trimmed.1 { "…" } else { "" };
        (from, to, format!("{lead}{}{rest}", &self.line[from..to]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Far longer than anything here takes, on however busy a machine.
    const PATIENCE: Duration = Duration::from_secs(30);

    fn stop(within: Duration) -> Arc<Stop> {
        Stop::at(Instant::now() + within)
    }

    fn query(text: &str) -> Query {
        Query {
            text: text.into(),
            limit: DEFAULT_RESULTS,
            ..Default::default()
        }
    }

    #[test]
    fn a_search_that_runs_out_of_time_says_so_and_a_dropped_one_stops() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();
        let query = query("needle");
        let matcher = matcher(&query).unwrap();
        let run = |stop: &Stop| {
            let found = Mutex::new(Found::default());
            run(dir.path(), &query, &matcher, stop, &found);
            let late = stop.late.load(Ordering::Relaxed);
            reply(dir.path(), found.into_inner().unwrap(), late)
        };
        let late = run(&stop(Duration::ZERO));
        assert_eq!(late["timedOut"], true);
        assert_eq!(late["truncated"], true);
        let dropped = stop(Duration::from_secs(60));
        drop(StopOnDrop(dropped.clone()));
        let mut read = Stoppable(File::open(dir.path().join("a.txt")).unwrap(), &dropped);
        assert!(read.read(&mut [0; 8]).is_err(), "even inside a file");
        let nothing = run(&dropped);
        assert_eq!(nothing, json!({"results":[],"truncated":false}));
    }

    #[tokio::test]
    async fn work_that_outlasts_the_deadline_keeps_its_place_but_not_the_answer() {
        static PLACE: Semaphore = Semaphore::const_new(1);
        let (release, released) = std::sync::mpsc::channel::<()>();
        let (began, begun) = std::sync::mpsc::channel();
        let slot = PLACE.acquire().await.unwrap();
        let stop = stop(Duration::from_secs(1));
        let answer = finish(slot, stop.clone(), move |_, found| {
            found.lock().unwrap().total = 7;
            began.send(()).unwrap();
            // Deep in one line, where nothing asks whether to stop.
            let _ = released.recv();
        });
        // Started first and waited for, so the deadline finds it at work.
        let mut answer = std::pin::pin!(answer);
        std::future::poll_fn(|cx| {
            assert!(answer.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        begun.recv_timeout(PATIENCE).unwrap();
        let found = tokio::time::timeout(PATIENCE, answer)
            .await
            .unwrap()
            .unwrap();
        assert!(stop.late.load(Ordering::Relaxed));
        assert_eq!(found.total, 7, "what it had found is not lost");
        assert_eq!(PLACE.available_permits(), 0, "its thread still runs");
        release.send(()).unwrap();
        let place = tokio::time::timeout(PATIENCE, PLACE.acquire()).await;
        assert!(place.is_ok(), "and then it makes room");
    }

    #[tokio::test]
    async fn dropping_the_call_stops_the_work_and_frees_its_place() {
        static PLACE: Semaphore = Semaphore::const_new(1);
        let (began, mut begun) = tokio::sync::mpsc::unbounded_channel();
        let slot = PLACE.acquire().await.unwrap();
        let call = tokio::spawn(finish(slot, stop(PATIENCE * 2), move |stop, _| {
            began.send(()).unwrap();
            while !stop.now() {
                std::thread::yield_now();
            }
        }));
        tokio::time::timeout(PATIENCE, begun.recv()).await.unwrap();
        assert_eq!(PLACE.available_permits(), 0);
        call.abort();
        let place = tokio::time::timeout(PATIENCE, PLACE.acquire()).await;
        assert!(place.is_ok());
    }

    #[tokio::test]
    async fn a_search_gives_its_place_back_whether_it_succeeds_or_fails() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "needle").unwrap();
        let ask = |query: &str| search(json!({"cwd":dir.path(),"query":query,"regex":true}));
        for _ in 0..PLACES + 1 {
            assert!(ask("needle").await.is_ok());
            assert!(ask("(").await.is_err());
        }
        // Every place at once: other tests here may be using some, briefly.
        let all = RUNNING.acquire_many(PLACES as u32);
        assert!(tokio::time::timeout(PATIENCE, all).await.is_ok());
    }

    #[test]
    fn ordinary_patterns_fit_the_size_a_pattern_may_have() {
        let words: Vec<String> = (0..500).map(|n| format!("identifier_{n}")).collect();
        for pattern in [
            r"\w{50}",
            r"\p{L}{50}",
            r"\b\w+\s*\([^)]{0,200}\)",
            r"(?:\d{1,3}\.){3}\d{1,3}",
            r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}",
            &words.join("|"),
        ] {
            let query = Query {
                regex: true,
                ignore_case: true,
                whole_word: true,
                ..query(pattern)
            };
            assert!(matcher(&query).is_ok(), "{pattern:.60}");
        }
        assert!(matcher(&query(&"long literal ".repeat(300))).is_ok());
    }
}
