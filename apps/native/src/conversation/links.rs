//! Where a chat link goes. Pure classification shared by Markdown links, HTML
//! cards, image thumbnails and tool file targets, so every surface agrees.
//!
//! Files always name a path on the machine that runs the session. They are
//! read through the connected hub (which owns those sessions), never from the
//! client's own disk, and only `http`/`https` ever reach the system browser.
//! A file on a linked machine keeps that machine in its path
//! (`topology::federation::place`): what is written relative to it, or as a
//! full path beside it, is on that machine too.
use crate::topology::federation::{place_on, split_place, there};
use anyhow::{Result, ensure};

/// Text previews: the hub reads up to 5 MiB; the viewer keeps 1 MiB of text
/// and the code editor's comfortable line budget.
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;
pub const MAX_TEXT_LINES: usize = 50_000;
/// Largest file the editor writes back (the hub reads files up to 5 MiB).
pub const MAX_EDITABLE_BYTES: usize = 4 * 1024 * 1024;
/// `fs.readImage` refuses larger sources; matched here for the message.
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
/// Displayed images are re-encoded no larger than this on either side.
pub const MAX_IMAGE_SIDE: u32 = 2560;
/// Markdown renders up to this size; larger documents open as source, since
/// the first parse runs on the UI thread.
pub const MAX_RENDERED_MARKDOWN_BYTES: usize = 256 * 1024;

/// Detected commit hashes link as `wks-commit:<hash>` (see `path_detect`).
pub const COMMIT_SCHEME: &str = "wks-commit";
/// Detected `#123` references link as `wks-ref:123`.
pub const REFERENCE_SCHEME: &str = "wks-ref";
/// Detected ticket keys link as `wks-ticket:PROJ-123`.
pub const TICKET_SCHEME: &str = "wks-ticket";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// An `http`/`https` URL for the system browser.
    Web(String),
    /// A file on the session's machine.
    File(FileTarget),
    /// A commit of the session's repository, shown in the review view.
    Commit(String),
    /// An issue or pull request number of the session's repository.
    Reference(u64),
    /// A ticket key (`PROJ-123`), shown on the Tickets page.
    Ticket(String),
    /// A same-document anchor (`#heading`); nothing to open.
    Anchor,
    /// Recognised but not opened; the message says why.
    Refused(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileKind {
    Image,
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileTarget {
    /// Absolute path on the session's machine, keyed to it when that is a
    /// linked one.
    pub path: String,
    /// 1-based line and column, when the link carried them.
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub kind: FileKind,
}

impl FileTarget {
    pub fn name(&self) -> &str {
        self.path
            .rsplit(['/', '\\'])
            .find(|s| !s.is_empty())
            .unwrap_or(&self.path)
    }
    /// Highlighter language for the viewer.
    pub fn language(&self) -> &'static str {
        language(&self.path)
    }
    /// Text the viewer renders as a Markdown document before its source.
    pub fn markdown(&self) -> bool {
        self.kind == FileKind::Text && markdown(&self.path)
    }
}

impl FileTarget {
    /// `path`, `path:12` or `path:12:4`: what a copied location or an
    /// editor's command line expects.
    pub fn location(&self) -> String {
        match (self.line, self.column) {
            (Some(line), Some(column)) => format!("{}:{line}:{column}", there(&self.path)),
            (Some(line), None) => format!("{}:{line}", there(&self.path)),
            _ => there(&self.path).to_owned(),
        }
    }
}

/// One line saying where a link goes, for a hover status: the resolved file
/// location, the web address, or why it will not open.
pub fn describe(link: &Link) -> Option<String> {
    match link {
        Link::File(target) => Some(target.location()),
        Link::Web(url) => Some(url.clone()),
        Link::Refused(message) => Some(message.clone()),
        Link::Commit(hash) => Some(format!("Commit {hash}: show its changes")),
        Link::Reference(number) => Some(format!("#{number} in this session's repository")),
        Link::Ticket(key) => Some(format!("Ticket {key}: show it in Tickets")),
        Link::Anchor => None,
    }
}

/// `PROJ-123` or `owner/repo#12`: the shape of a ticket key, as the hub
/// accepts it.
fn ticket_key(key: &str) -> bool {
    if let Some((repository, number)) = key.split_once('#') {
        let part = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        return key.len() <= 300
            && repository.contains('/')
            && repository.split('/').all(part)
            && (1..=10).contains(&number.len())
            && number.bytes().all(|b| b.is_ascii_digit())
            && !number.starts_with('0');
    }
    key.rsplit_once('-').is_some_and(|(project, number)| {
        (1..=50).contains(&project.len())
            && project.starts_with(|c: char| c.is_ascii_uppercase())
            && project
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && (1..=10).contains(&number.len())
            && number.bytes().all(|b| b.is_ascii_digit())
            && !number.starts_with('0')
    })
}

/// Markdown documents open rendered: `.md` and `.markdown`, any case.
pub fn markdown(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty() && (ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"))
    })
}

/// The folder holding `path` on the session's machine: what a previewed
/// document's own relative links and images are written against.
pub fn parent(path: &str) -> String {
    if let (Some(host), path) = split_place(path) {
        return place_on(host, &parent(path));
    }
    let path = normalize(path);
    match path.rfind(['/', '\\']) {
        // `/a.md` → `/`, `C:\a.md` → `C:\`, `\\server\share\a.md` keeps its share.
        Some(i) if path[..i].is_empty() || path[..i].ends_with(':') => path[..=i].into(),
        Some(i) => path[..i].into(),
        None => path,
    }
}

/// Where a link inside a previewed Markdown document goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentLink {
    /// A heading of the same document by GitHub slug; empty is the top.
    Heading(String),
    /// A line (and column) of the same document's source.
    Line(u32, Option<u32>),
    /// Anything else, resolved against the document's folder.
    Other(Link),
}

/// Classify a link clicked in the document at `document` (absolute, on the
/// session's machine). Relative paths resolve against the document's folder,
/// never the session cwd; links back into the same file stay in the viewer
/// instead of re-reading it.
pub fn classify_in_document(document: &str, raw: &str) -> DocumentLink {
    let trimmed = raw.trim().trim_matches(['<', '>']).trim();
    if let Some(fragment) = trimmed.strip_prefix('#') {
        return same_document(fragment);
    }
    match classify(&parent(document), raw) {
        Link::File(target) if target.path == normalize(document) => match target.line {
            Some(line) => DocumentLink::Line(line, target.column),
            None => same_document(trimmed.split_once('#').map_or("", |(_, f)| f)),
        },
        link => DocumentLink::Other(link),
    }
}

/// The heading a link to another document asks for (`guide.md#setup`), as
/// the slug the viewer scrolls to; `None` for no fragment or a line fragment.
pub fn heading_fragment(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches(['<', '>']).trim();
    let (_, fragment) = trimmed.split_once('#')?;
    match same_document(fragment) {
        DocumentLink::Heading(slug) if !slug.is_empty() => Some(slug),
        _ => None,
    }
}

fn same_document(fragment: &str) -> DocumentLink {
    match fragment_location(fragment) {
        Some((line, column)) => DocumentLink::Line(line, column),
        None => DocumentLink::Heading(percent_decode(fragment).to_lowercase()),
    }
}

/// GitHub's heading anchors (github-slugger): lowercase, everything but
/// letters, marks, numbers, connector punctuation, hyphens and spaces
/// dropped, spaces become hyphens. Repeats get `-1`, `-2`… in document order,
/// and every emitted id is reserved, so a literal "Foo 1" heading and a
/// generated `foo-1` never share an anchor.
pub fn heading_slugs<'a>(headings: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    use unicode_general_category::{GeneralCategory as G, get_general_category};
    let mut used = std::collections::HashMap::<String, usize>::new();
    headings
        .into_iter()
        .map(|text| {
            let base: String = text
                .trim()
                .to_lowercase()
                .chars()
                .filter_map(|c| match c {
                    ' ' => Some('-'),
                    '-' => Some(c),
                    c => match get_general_category(c) {
                        G::UppercaseLetter
                        | G::LowercaseLetter
                        | G::TitlecaseLetter
                        | G::ModifierLetter
                        | G::OtherLetter
                        | G::NonspacingMark
                        | G::SpacingMark
                        | G::EnclosingMark
                        | G::DecimalNumber
                        | G::LetterNumber
                        | G::OtherNumber
                        | G::ConnectorPunctuation => Some(c),
                        _ => None,
                    },
                })
                .collect();
            let mut slug = base.clone();
            while used.contains_key(&slug) {
                let count = used.entry(base.clone()).or_insert(0);
                *count += 1;
                slug = format!("{base}-{count}");
            }
            used.insert(slug.clone(), 0);
            slug
        })
        .collect()
}

/// Classify a Markdown/HTML link target written by an agent in `cwd`.
pub fn classify(cwd: &str, raw: &str) -> Link {
    let raw = raw.trim().trim_matches(['<', '>']).trim();
    if raw.is_empty() || raw.starts_with('#') {
        return Link::Anchor;
    }
    if raw.contains(['\0', '\n', '\r']) || raw.len() > 4096 {
        return Link::Refused("This link is malformed and was not opened.".into());
    }
    // Detected hashes and numbers often start with a digit, which `scheme`
    // reads as a `file:line` location, so these are matched first.
    if let Some(hash) = raw
        .strip_prefix(COMMIT_SCHEME)
        .and_then(|r| r.strip_prefix(':'))
    {
        return if (4..=40).contains(&hash.len()) && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            Link::Commit(hash.to_ascii_lowercase())
        } else {
            Link::Refused("This commit link is malformed and was not opened.".into())
        };
    }
    if let Some(number) = raw
        .strip_prefix(REFERENCE_SCHEME)
        .and_then(|r| r.strip_prefix(':'))
    {
        return match number.parse::<u64>() {
            Ok(number) if number > 0 => Link::Reference(number),
            _ => Link::Refused("This reference is malformed and was not opened.".into()),
        };
    }
    if let Some(key) = raw
        .strip_prefix(TICKET_SCHEME)
        .and_then(|r| r.strip_prefix(':'))
    {
        return if ticket_key(key) {
            Link::Ticket(key.to_owned())
        } else {
            Link::Refused("This ticket link is malformed and was not opened.".into())
        };
    }
    if let Some(scheme) = scheme(raw) {
        return match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" => web(raw),
            "file" => file_url(cwd, raw),
            other => Link::Refused(format!(
                "{other}: links are not opened here. Only web links (http, https) and files open."
            )),
        };
    }
    let (path, fragment) = match raw.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (raw, None),
    };
    let path = percent_decode(path);
    // A key spelled to pass for a path: no document says which machine.
    if let (Some(on), _) = split_place(&path)
        && split_place(cwd).0 != Some(on)
    {
        return Link::Refused("This file is on another machine and was not opened.".into());
    }
    let (path, mut line, mut column) = strip_location(&path);
    if let Some((l, c)) = fragment.and_then(fragment_location) {
        line = Some(l);
        column = c;
    }
    local(cwd, path, line, column)
}

/// A tool's own file argument (`file_path`, `path`): a plain path, never a URL,
/// with an optional 1-based line (e.g. a Read tool's `offset`).
pub fn tool_file(cwd: &str, path: &str, line: Option<u32>) -> Link {
    let path = path.trim();
    if path.is_empty() || path.contains(['\0', '\n', '\r']) || path.len() > 4096 {
        return Link::Refused("This tool did not name a usable file path.".into());
    }
    local(cwd, path, line.filter(|l| *l > 0), None)
}

fn local(cwd: &str, path: &str, line: Option<u32>, column: Option<u32>) -> Link {
    if path.is_empty() {
        return Link::Anchor;
    }
    if path == "~" || path.starts_with("~/") || path.starts_with("~\\") {
        return Link::Refused(format!(
            "“{path}” is relative to a home folder, which the viewer cannot resolve. Ask for an absolute path."
        ));
    }
    let cwd = cwd.trim();
    if !crate::conversation::presentation::absolute(there(path))
        && !crate::conversation::presentation::absolute(there(cwd))
    {
        return Link::Refused(format!(
            "“{path}” is relative and this session has no working directory to resolve it against."
        ));
    }
    let path = normalize(&crate::conversation::presentation::resolve_path(cwd, path));
    let kind = if image(&path) {
        FileKind::Image
    } else {
        FileKind::Text
    };
    Link::File(FileTarget {
        path,
        line,
        column: column.filter(|_| line.is_some()),
        kind,
    })
}

/// `scheme:` per RFC 3986, at least two characters so `C:\` stays a path, and
/// never followed by a digit so `README.md:12` stays a file location.
fn scheme(raw: &str) -> Option<&str> {
    let (scheme, rest) = raw.split_once(':')?;
    let mut chars = scheme.chars();
    (scheme.len() > 1
        && !rest.starts_with(|c: char| c.is_ascii_digit())
        && chars.next()?.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    .then_some(scheme)
}

fn web(raw: &str) -> Link {
    match url::Url::parse(raw) {
        Ok(url)
            if matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some_and(|h| !h.is_empty()) =>
        {
            Link::Web(url.into())
        }
        _ => Link::Refused("This web link is malformed and was not opened.".into()),
    }
}

/// `file:///abs`, `file://localhost/abs` and `file:///C:/abs` name the
/// session's machine like any other path; another host is never guessed at.
fn file_url(cwd: &str, raw: &str) -> Link {
    let rest = &raw[5..];
    let Some(rest) = rest.strip_prefix("//") else {
        return Link::Refused("This file link is malformed and was not opened.".into());
    };
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return Link::Refused(format!(
            "file:// links on another machine ({host}) are not opened."
        ));
    }
    let (path, fragment) = match path.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (path, None),
    };
    let path = path.split('?').next().unwrap_or(path);
    let mut path = percent_decode(path);
    // `/C:/repo` → `C:/repo`
    let bytes = path.as_bytes();
    if bytes.len() > 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        path.remove(0);
    }
    if !crate::conversation::presentation::absolute(&path) {
        return Link::Refused("This file link has no absolute path and was not opened.".into());
    }
    let (line, column) = fragment.and_then(fragment_location).unzip();
    local(cwd, &path, line, column.flatten())
}

/// `path:12`, `path:12:4` and `path:12-20` (ranges open at their first line),
/// and the `path(12)` / `path(12,4)` that tsc, MSBuild and csc print.
fn strip_location(path: &str) -> (&str, Option<u32>, Option<u32>) {
    let number = |s: &str| {
        (!s.is_empty() && s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    if let Some((file, inner)) = path.strip_suffix(')').and_then(|p| p.rsplit_once('('))
        && !file.is_empty()
    {
        let (line, column) = inner.split_once(',').unwrap_or((inner, ""));
        if let Some(line) = number(line)
            && (column.is_empty() || number(column).is_some())
        {
            return (
                file,
                Some(line).filter(|l| *l > 0),
                number(column).filter(|c| *c > 0),
            );
        }
    }
    let range = |s: &str| match s.split_once('-') {
        Some((a, b)) if number(b).is_some() => number(a),
        _ => number(s),
    };
    if let Some((head, last)) = path.rsplit_once(':') {
        if let Some((file, line)) = head.rsplit_once(':')
            && let (Some(line), Some(column)) = (number(line), number(last))
            && !file.is_empty()
            && !drive_only(file)
        {
            return (
                file,
                Some(line).filter(|l| *l > 0),
                Some(column).filter(|c| *c > 0),
            );
        }
        if let Some(line) = range(last)
            && !head.is_empty()
            && !drive_only(head)
        {
            return (head, Some(line).filter(|l| *l > 0), None);
        }
    }
    (path, None, None)
}

fn drive_only(s: &str) -> bool {
    s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic()
}

/// GitHub-style `#L12`, `#L12C4`, `#L12-L20`; a bare heading slug is no line.
fn fragment_location(fragment: &str) -> Option<(u32, Option<u32>)> {
    let rest = fragment.strip_prefix(['L', 'l'])?;
    let rest = rest.split('-').next().unwrap_or(rest);
    let (line, column) = match rest.split_once(['C', 'c']) {
        Some((line, column)) => (line, column.parse::<u32>().ok()),
        None => (rest, None),
    };
    let line = line.parse::<u32>().ok().filter(|l| *l > 0)?;
    Some((line, column.filter(|c| *c > 0)))
}

/// `%XX` sequences only; anything that does not decode to UTF-8 stays literal.
fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.into();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out)
        .ok()
        .filter(|d| !d.contains('\0'))
        .unwrap_or_else(|| s.into())
}

/// Collapse `.` and `name/..` lexically for a readable title. The hub still
/// canonicalizes before reading, so this never widens what can be opened.
pub fn normalize(path: &str) -> String {
    if let (Some(host), path) = split_place(path) {
        return place_on(host, &normalize(path));
    }
    let windows = path.contains('\\') || path.as_bytes().get(1) == Some(&b':');
    let sep = if windows { '\\' } else { '/' };
    let (prefix, rest) = if let Some(rest) = path.strip_prefix("\\\\") {
        ("\\\\".to_owned(), rest)
    } else if path.as_bytes().get(1) == Some(&b':') {
        (format!("{}{sep}", &path[..2]), &path[2..])
    } else if let Some(rest) = path.strip_prefix(['/', '\\']) {
        (sep.to_string(), rest)
    } else {
        (String::new(), path)
    };
    let mut parts: Vec<&str> = vec![];
    for part in rest.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            ".." if !prefix.is_empty() => {}
            _ => parts.push(part),
        }
    }
    format!("{prefix}{}", parts.join(&sep.to_string()))
}

/// `relative` (a repository- or explorer-relative path) joined under `root`,
/// or `None` when it would leave `root` lexically (`..`, an absolute path).
/// The hub still canonicalizes and contains every read and diff; this keeps
/// the client from even asking for a path outside the tree it shows.
pub fn join_within(root: &str, relative: &str) -> Option<String> {
    let relative = relative.trim();
    if root.trim().is_empty()
        || relative.is_empty()
        || crate::conversation::presentation::absolute(there(relative))
        || relative.contains(['\0', '\n', '\r'])
        || relative.split(['/', '\\']).any(|part| part == "..")
    {
        return None;
    }
    let root = normalize(root);
    let joined = normalize(&crate::conversation::presentation::resolve_path(
        &root, relative,
    ));
    within(&root, &joined).then_some(joined)
}

/// `folder` without separators at its end; a root (`/`, `C:\`) keeps its own.
pub fn trimmed(folder: &str) -> &str {
    let there = split_place(folder).1;
    let kept = there.trim_end_matches(['/', '\\']);
    match kept.is_empty() || kept.ends_with(':') {
        true => folder,
        false => &folder[..folder.len() - (there.len() - kept.len())],
    }
}

/// `path` is `root` or lies beneath it (both already normalized).
pub fn within(root: &str, path: &str) -> bool {
    let ((on, root), (other, path)) = (split_place(root), split_place(path));
    if on != other {
        return false;
    }
    let root = root.trim_end_matches(['/', '\\']);
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with(['/', '\\']))
        || (root.is_empty() && path.starts_with(['/', '\\']))
}

/// Raster formats both the hub and the native decoder accept. SVG is source.
pub fn image(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
        )
    })
}

/// Highlighter language by file name, wider than tool cards need.
pub fn language(path: &str) -> &'static str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.to_ascii_lowercase().as_str() {
        "makefile" | "gnumakefile" => return "make",
        "cmakelists.txt" => return "cmake",
        "cargo.lock" => return "toml",
        _ => {}
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "scss" => "css",
        "mdx" | "markdown" => "markdown",
        "graphql" | "gql" => "graphql",
        "proto" => "proto",
        "zig" => "zig",
        "scala" | "sc" => "scala",
        "mk" => "make",
        "cmake" => "cmake",
        "svg" | "xml" => "html",
        "cc" | "cxx" | "hh" => "cpp",
        "erb" => "erb",
        "ejs" => "ejs",
        "mts" | "cts" => "typescript",
        _ => crate::conversation::tool_preview::language(name),
    }
}

/// Bound a text preview before it reaches the editor.
pub fn check_text(contents: &str) -> Result<()> {
    ensure!(
        contents.len() <= MAX_TEXT_BYTES,
        "This file is {} — previews show text files up to 1 MiB.",
        size(contents.len() as u64)
    );
    let lines = contents.lines().count();
    ensure!(
        lines <= MAX_TEXT_LINES,
        "This file has {lines} lines — previews show up to {MAX_TEXT_LINES}."
    );
    Ok(())
}

/// Turn a hub/OS read failure into something a person can act on.
pub fn read_error(target: &FileTarget, error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    let what = match target.kind {
        FileKind::Image => "image",
        FileKind::Text => "file",
    };
    if lower.contains("unknown method") || lower.contains("not offered") {
        return "The connected hub can't read files for previews.".into();
    }
    if lower.contains("no such file")
        || lower.contains("os error 2)")
        || lower.contains("os error 3)")
        || lower.contains("cannot find the")
        || lower.contains("not found")
    {
        format!("No {what} at this path on the session's machine.")
    } else if lower.contains("permission denied")
        || lower.contains("os error 13)")
        || lower.contains("access is denied")
        || lower.contains("os error 5)")
    {
        format!("The session's machine denied access to this {what}.")
    } else if lower.contains("not a regular file") || lower.contains("choose a regular file") {
        "This is a folder or special file, not something that can be previewed.".into()
    } else if lower.contains("binary") || lower.contains("not valid utf-8") {
        "This file is not UTF-8 text, so it can't be shown as source.".into()
    } else if lower.contains("not a previewable browser image") {
        "This image format can't be previewed.".into()
    } else if lower.contains("source pixels")
        || lower.contains("dimensions")
        || lower.contains("limit")
    {
        "This image is too large to preview.".into()
    } else if lower.contains("(max ") || lower.contains("up to ") {
        match target.kind {
            FileKind::Image => "This image is larger than the 2 MiB preview limit.".into(),
            FileKind::Text => "This file is larger than the 1 MiB preview limit.".into(),
        }
    } else {
        format!("Couldn't open this {what}: {error}")
    }
}

pub fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1024 * 1024 => format!("{:.1} MiB", b as f64 / (1024. * 1024.)),
        b if b >= 1024 => format!("{:.0} KiB", b as f64 / 1024.),
        b => format!("{b} bytes"),
    }
}

/// The first line a file-reading tool read: a Read tool's `offset`
/// (Claude) or `StartLine` (Antigravity), from its input.
pub fn tool_line(input: &serde_json::Value) -> Option<u32> {
    input["offset"]
        .as_u64()
        .or_else(|| input["StartLine"].as_u64())
        .and_then(|l| u32::try_from(l).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_paths_stay_inside_their_root() {
        assert_eq!(
            join_within("/repo", "src/lib.rs").as_deref(),
            Some("/repo/src/lib.rs")
        );
        assert_eq!(join_within("/repo/", "a/./b").as_deref(), Some("/repo/a/b"));
        assert_eq!(join_within("/", "etc/hosts").as_deref(), Some("/etc/hosts"));
        for escape in ["../etc/passwd", "a/../../x", "/etc/passwd", "", "a\0b"] {
            assert_eq!(join_within("/repo", escape), None, "{escape}");
        }
        assert!(within("/repo", "/repo/x"));
        assert!(within("/repo", "/repo"));
        assert!(!within("/repo", "/repository/x"));
        assert_eq!(
            join_within(r"C:\repo", r"src\main.rs").as_deref(),
            Some(r"C:\repo\src\main.rs")
        );
    }

    #[test]
    fn a_folder_keeps_the_separator_that_makes_it_a_root() {
        for root in ["/", r"C:\", "hub:studio//", r"hub:pc/C:\"] {
            assert_eq!(trimmed(root), root);
        }
        assert_eq!(trimmed("/w/shop/"), "/w/shop");
        assert_eq!(trimmed("hub:studio//w/"), "hub:studio//w");
        assert_eq!(trimmed(r"hub:pc/C:\w\"), r"hub:pc/C:\w");
    }

    #[test]
    fn everything_beside_a_linked_machines_file_is_on_that_machine() {
        let path = |link: Link| match link {
            Link::File(target) => target.path,
            other => panic!("{other:?}"),
        };
        let root = "hub:studio//w/shop";
        assert_eq!(
            path(classify(root, "src/a.rs:3")),
            "hub:studio//w/shop/src/a.rs"
        );
        assert_eq!(path(classify(root, "/etc/hosts")), "hub:studio//etc/hosts");
        assert_eq!(path(classify(root, "file:///w/b.rs")), "hub:studio//w/b.rs");
        assert_eq!(
            path(classify(r"hub:pc/C:\w", r"src\..\a.rs")),
            r"hub:pc/C:\w\a.rs"
        );
        assert_eq!(
            path(tool_file("", "hub:studio//w/a.rs", None)),
            "hub:studio//w/a.rs"
        );
        let DocumentLink::Other(link) = classify_in_document("hub:studio//w/docs/a.md", "../b.md")
        else {
            panic!("another document");
        };
        assert_eq!(path(link), "hub:studio//w/b.md");
        assert_eq!(parent("hub:studio//a.md"), "hub:studio//");
        assert_eq!(parent("hub:studio//w/a.md"), "hub:studio//w");
        assert_eq!(
            join_within(root, "a").as_deref(),
            Some("hub:studio//w/shop/a")
        );
        assert_eq!(join_within(root, "hub:studio//etc/hosts"), None);
        assert!(within(root, "hub:studio//w/shop/a"));
        assert!(!within(root, "/w/shop/a") && !within("/w/shop", "hub:studio//w/shop/a"));
        assert!(!within("/", "hub:studio//w") && !within(root, "hub:other//w/shop/a"));
        assert_eq!(
            describe(&classify(root, "src/a.rs:3")).as_deref(),
            Some("/w/shop/src/a.rs:3")
        );
        // A chat cannot name another machine's file by writing its key.
        assert!(matches!(
            classify("/w", "hub:studio//etc/hosts"),
            Link::Refused(_)
        ));
        assert!(matches!(
            classify(root, "hub:pc//etc/hosts"),
            Link::Refused(_)
        ));
        for key in ["hub%3Apc//etc/hosts", r"hub%3Apc/C:\w\a.png"] {
            for cwd in ["/w", root] {
                assert!(matches!(classify(cwd, key), Link::Refused(_)), "{key}");
                let image = classify_in_document(&format!("{cwd}/a.md"), key);
                assert!(matches!(image, DocumentLink::Other(Link::Refused(_))));
            }
        }
    }

    fn file(path: &str, line: Option<u32>, column: Option<u32>, kind: FileKind) -> Link {
        Link::File(FileTarget {
            path: path.into(),
            line,
            column,
            kind,
        })
    }

    #[test]
    fn hover_text_names_the_resolved_location() {
        assert_eq!(
            describe(&classify("/repo", "src/a.rs:3:5")).as_deref(),
            Some("/repo/src/a.rs:3:5")
        );
        assert_eq!(
            describe(&classify("/repo", "Program.cs(7)")).as_deref(),
            Some("/repo/Program.cs:7")
        );
        assert_eq!(
            describe(&classify("/repo", "https://example.com/x")).as_deref(),
            Some("https://example.com/x")
        );
        assert_eq!(describe(&classify("/repo", "#top")), None);
    }

    #[test]
    fn detected_commits_and_references_classify() {
        assert_eq!(
            classify("/repo", "wks-commit:9A1B2C3"),
            Link::Commit("9a1b2c3".into())
        );
        assert_eq!(classify("/repo", "wks-ref:42"), Link::Reference(42));
        assert_eq!(
            classify("/repo", "wks-ticket:PROJ-7"),
            Link::Ticket("PROJ-7".into())
        );
        assert!(matches!(
            classify("/repo", "wks-ticket:../x"),
            Link::Refused(_)
        ));
        assert!(matches!(classify("/repo", "wks-ref:0"), Link::Refused(_)));
        assert!(matches!(
            classify("/repo", "wks-commit:zz"),
            Link::Refused(_)
        ));
    }

    #[test]
    fn compiler_parenthesized_locations_open_at_their_line() {
        let Link::File(target) = classify("/repo", "src/a.ts(12,5)") else {
            panic!("a tsc location is a file");
        };
        assert_eq!(
            (target.path.as_str(), target.line, target.column),
            ("/repo/src/a.ts", Some(12), Some(5))
        );
        let Link::File(target) = classify("/repo", "Program.cs(7)") else {
            panic!("a csc location is a file");
        };
        assert_eq!(
            (target.path.as_str(), target.line),
            ("/repo/Program.cs", Some(7))
        );
        let Link::File(target) = classify("/repo", "src/(app)/page.tsx") else {
            panic!("a route group is a folder, not a location");
        };
        assert_eq!(
            (target.path.as_str(), target.line),
            ("/repo/src/(app)/page.tsx", None)
        );
    }

    #[test]
    fn web_links_are_only_http_and_https() {
        assert_eq!(
            classify("/repo", "https://example.com/a?b=1#c"),
            Link::Web("https://example.com/a?b=1#c".into())
        );
        assert_eq!(
            classify("/repo", "<HTTP://Example.com>"),
            Link::Web("http://example.com/".into())
        );
        for refused in [
            "mailto:user@example.com",
            "javascript:alert(1)",
            "vscode://file/a.rs",
            "ssh://host",
            "data:text/html,hi",
            "https://",
        ] {
            assert!(
                matches!(classify("/repo", refused), Link::Refused(_)),
                "{refused} must not open"
            );
        }
        assert_eq!(classify("/repo", "#section"), Link::Anchor);
        assert_eq!(classify("/repo", "  "), Link::Anchor);
    }

    #[test]
    fn relative_files_resolve_against_the_session_cwd_with_line_anchors() {
        assert_eq!(
            classify("/remote/repo", "docs/README.md:12:3"),
            file(
                "/remote/repo/docs/README.md",
                Some(12),
                Some(3),
                FileKind::Text
            )
        );
        assert_eq!(
            classify("/remote/repo/", "./src/../src/lib.rs:40-52"),
            file("/remote/repo/src/lib.rs", Some(40), None, FileKind::Text)
        );
        assert_eq!(
            classify("/remote/repo", "src/main.rs#L7"),
            file("/remote/repo/src/main.rs", Some(7), None, FileKind::Text)
        );
        assert_eq!(
            classify("/remote/repo", "src/main.rs#L7C2-L9"),
            file("/remote/repo/src/main.rs", Some(7), Some(2), FileKind::Text)
        );
        assert_eq!(
            classify("/remote/repo", "/absolute/README.md#usage"),
            file("/absolute/README.md", None, None, FileKind::Text)
        );
        assert_eq!(
            classify("/remote/repo", "my%20notes.md"),
            file("/remote/repo/my notes.md", None, None, FileKind::Text)
        );
        assert_eq!(
            classify("/repo", "a.rs:0"),
            file("/repo/a.rs", None, None, FileKind::Text)
        );
        assert_eq!(
            classify("/repo", "README.md:12"),
            file("/repo/README.md", Some(12), None, FileKind::Text)
        );
    }

    #[test]
    fn windows_paths_keep_drive_letters_and_separators() {
        assert_eq!(
            classify("C:\\repo", "src\\main.rs:42"),
            file("C:\\repo\\src\\main.rs", Some(42), None, FileKind::Text)
        );
        assert_eq!(
            classify("/repo", "<C:\\repo\\a.rs:7:1>"),
            file("C:\\repo\\a.rs", Some(7), Some(1), FileKind::Text)
        );
        assert_eq!(
            classify("/repo", "file:///C:/repo/shot.PNG"),
            file("C:\\repo\\shot.PNG", None, None, FileKind::Image)
        );
        assert_eq!(
            normalize("\\\\server\\share\\.\\a\\..\\b"),
            "\\\\server\\share\\b"
        );
    }

    #[test]
    fn images_route_to_the_image_viewer_and_svg_stays_source() {
        assert_eq!(
            classify("/repo", "out/screen.png"),
            file("/repo/out/screen.png", None, None, FileKind::Image)
        );
        assert_eq!(
            classify("/repo", "file:///tmp/a%20b.jpeg"),
            file("/tmp/a b.jpeg", None, None, FileKind::Image)
        );
        assert!(matches!(
            classify("/repo", "logo.svg"),
            Link::File(FileTarget {
                kind: FileKind::Text,
                ..
            })
        ));
    }

    #[test]
    fn unresolvable_or_foreign_paths_are_refused_with_a_reason() {
        let refused = |link| matches!(link, Link::Refused(message) if !message.is_empty());
        assert!(refused(classify("", "README.md")));
        assert!(refused(classify("/repo", "~/notes.md")));
        assert!(refused(classify("/repo", "file://build-box/srv/a.rs")));
        assert!(refused(classify("/repo", "file:relative.rs")));
        assert!(refused(classify("/repo", "a\0b")));
        assert!(refused(classify("/repo", &"a".repeat(5000))));
        // Absolute paths need no cwd.
        assert!(matches!(classify("", "/etc/hosts"), Link::File(_)));
    }

    #[test]
    fn tool_targets_share_resolution_without_url_parsing() {
        assert_eq!(
            tool_file("/repo", "src/a:b.rs", Some(30)),
            file("/repo/src/a:b.rs", Some(30), None, FileKind::Text)
        );
        assert_eq!(
            tool_file("/repo", "/tmp/shot.png", Some(0)),
            file("/tmp/shot.png", None, None, FileKind::Image)
        );
        assert!(matches!(tool_file("", "rel.rs", None), Link::Refused(_)));
    }

    #[test]
    fn text_previews_are_bounded_by_size_and_lines() {
        assert!(check_text("fn main() {}\n").is_ok());
        let wide = "x".repeat(MAX_TEXT_BYTES + 1);
        assert!(check_text(&wide).unwrap_err().to_string().contains("1 MiB"));
        let tall = "\n".repeat(MAX_TEXT_LINES + 1);
        assert!(check_text(&tall).unwrap_err().to_string().contains("lines"));
    }

    #[test]
    fn read_errors_are_actionable() {
        let text = FileTarget {
            path: "/repo/a.rs".into(),
            line: None,
            column: None,
            kind: FileKind::Text,
        };
        let image = FileTarget {
            kind: FileKind::Image,
            ..text.clone()
        };
        assert!(read_error(&text, "No such file or directory (os error 2)").starts_with("No file"));
        assert!(read_error(&text, "Permission denied (os error 13)").contains("denied"));
        assert!(read_error(&text, "file appears to be binary").contains("UTF-8"));
        assert!(read_error(&text, "file is 6000000 bytes (max 5242880)").contains("1 MiB"));
        assert!(
            read_error(
                &image,
                "choose an unchanged regular file up to 2097152 bytes"
            )
            .contains("2 MiB")
        );
        assert!(read_error(&text, "not a regular file: /repo").contains("folder"));
        assert!(read_error(&text, "weird").contains("weird"));
    }

    #[test]
    fn markdown_documents_are_md_and_markdown_in_any_case() {
        for path in [
            "/r/README.md",
            "/r/notes.MD",
            "C:\\r\\Guide.Markdown",
            "/r/a.b.md",
        ] {
            assert!(markdown(path), "{path} renders");
        }
        for path in [
            "/r/a.mdx",
            "/r/md",
            "/r/.md",
            "/r/readme.md.txt",
            "/r/x.mkd",
        ] {
            assert!(!markdown(path), "{path} stays source");
        }
        let Link::File(target) = classify("/repo", "docs/GUIDE.MD:4") else {
            panic!("markdown path is a file");
        };
        assert!(target.markdown());
        let Link::File(image) = classify("/repo", "docs/shot.png") else {
            panic!("image path is a file");
        };
        assert!(!image.markdown());
    }

    #[test]
    fn document_links_resolve_against_the_document_folder() {
        assert_eq!(parent("/remote/repo/docs/guide.md"), "/remote/repo/docs");
        assert_eq!(parent("/guide.md"), "/");
        assert_eq!(parent("C:\\repo\\guide.md"), "C:\\repo");
        assert_eq!(parent("C:\\guide.md"), "C:\\");
        let doc = "/remote/repo/docs/guide.md";
        assert_eq!(
            classify_in_document(doc, "../src/lib.rs:12"),
            DocumentLink::Other(file(
                "/remote/repo/src/lib.rs",
                Some(12),
                None,
                FileKind::Text
            ))
        );
        assert_eq!(
            classify_in_document(doc, "img/diagram.png"),
            DocumentLink::Other(file(
                "/remote/repo/docs/img/diagram.png",
                None,
                None,
                FileKind::Image
            ))
        );
        assert_eq!(
            classify_in_document(doc, "other.md#setup"),
            DocumentLink::Other(file(
                "/remote/repo/docs/other.md",
                None,
                None,
                FileKind::Text
            ))
        );
        assert_eq!(
            classify_in_document("C:\\repo\\docs\\guide.md", "img\\a.png"),
            DocumentLink::Other(file(
                "C:\\repo\\docs\\img\\a.png",
                None,
                None,
                FileKind::Image
            ))
        );
        // Absolute paths and web links keep their own meaning.
        assert_eq!(
            classify_in_document(doc, "/etc/motd"),
            DocumentLink::Other(file("/etc/motd", None, None, FileKind::Text))
        );
        assert_eq!(
            classify_in_document(doc, "https://example.com/x"),
            DocumentLink::Other(Link::Web("https://example.com/x".into()))
        );
    }

    #[test]
    fn same_document_links_never_reread_the_file() {
        let doc = "/repo/docs/guide.md";
        assert_eq!(
            classify_in_document(doc, "#Getting%20Started"),
            DocumentLink::Heading("getting started".into())
        );
        assert_eq!(
            classify_in_document(doc, "#"),
            DocumentLink::Heading("".into())
        );
        assert_eq!(
            classify_in_document(doc, "#L40"),
            DocumentLink::Line(40, None)
        );
        assert_eq!(
            classify_in_document(doc, "guide.md#usage"),
            DocumentLink::Heading("usage".into())
        );
        assert_eq!(
            classify_in_document(doc, "./guide.md"),
            DocumentLink::Heading("".into())
        );
        assert_eq!(
            classify_in_document(doc, "../docs/guide.md:7:3"),
            DocumentLink::Line(7, Some(3))
        );
        assert_eq!(
            classify_in_document(doc, "file:///repo/docs/guide.md#L9"),
            DocumentLink::Line(9, None)
        );
    }

    #[test]
    fn document_links_refuse_unsafe_destinations() {
        let doc = "/repo/docs/guide.md";
        for raw in [
            "javascript:alert(1)",
            "mailto:a@b.c",
            "data:text/html,x",
            "vscode://file/a",
            "file://other-host/a.md",
            "~/secret.md",
        ] {
            assert!(
                matches!(
                    classify_in_document(doc, raw),
                    DocumentLink::Other(Link::Refused(_))
                ),
                "{raw} must be refused"
            );
        }
    }

    #[test]
    fn heading_slugs_follow_github() {
        assert_eq!(
            heading_slugs([
                "Getting Started",
                "API: `open()` & close!",
                "Getting Started",
                "  Ünïcode  héading ",
                "snake_case-and-dash",
            ]),
            [
                "getting-started",
                "api-open--close",
                "getting-started-1",
                "ünïcode--héading",
                "snake_case-and-dash"
            ]
        );
    }

    #[test]
    fn heading_slugs_never_reuse_an_anchor() {
        // github-slugger's own results for these orders.
        assert_eq!(
            heading_slugs(["Foo", "Foo", "Foo-1"]),
            ["foo", "foo-1", "foo-1-1"]
        );
        assert_eq!(
            heading_slugs(["Foo", "Foo-1", "Foo"]),
            ["foo", "foo-1", "foo-2"]
        );
        assert_eq!(
            heading_slugs(["Foo-1", "Foo", "Foo"]),
            ["foo-1", "foo", "foo-2"]
        );
        assert_eq!(
            heading_slugs(["Foo 1", "Foo", "Foo", "Foo-1"]),
            ["foo-1", "foo", "foo-2", "foo-1-1"]
        );
        assert_eq!(heading_slugs(["", "", "!!!"]), ["", "-1", "-2"]);
        assert_eq!(
            heading_slugs(["a.b", "a...b", "ab"]),
            ["ab", "ab-1", "ab-2"]
        );
        // Decomposed "café" keeps its combining acute (a mark), like GitHub.
        assert_eq!(
            heading_slugs(["cafe\u{301}", "Ⅻ ²_x"]),
            ["cafe\u{301}", "ⅻ-²_x"]
        );
        for order in [
            ["Foo", "Foo", "Foo-1", "Foo-1", "Foo-2"],
            ["Foo-2", "Foo-1", "Foo", "Foo", "Foo"],
            ["Foo-1", "Foo-1", "Foo", "Foo", "Foo-1-1"],
        ] {
            let slugs = heading_slugs(order);
            let unique: std::collections::HashSet<_> = slugs.iter().collect();
            assert_eq!(unique.len(), slugs.len(), "{order:?} -> {slugs:?}");
        }
    }

    #[test]
    fn viewer_languages_cover_common_names() {
        assert_eq!(language("/r/Makefile"), "make");
        assert_eq!(language("/r/src/lib.rs"), "rust");
        assert_eq!(language("/r/a.tsx"), "tsx");
        assert_eq!(language("/r/README"), "text");
        assert_eq!(language("/r/icon.svg"), "html");
    }
}
