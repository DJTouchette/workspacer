//! Tickets from the hub's issue trackers (Jira, GitHub, GitLab, Gitea): the list assigned to the
//! user (`tickets.mine`), one ticket's details (`tickets.get`), the tracker's
//! status (`tickets.providers`) and attachments (`tickets.attachment`), as
//! the Tickets page shows them.
use serde_json::Value;

fn text(value: &Value, key: &str, limit: usize) -> String {
    crate::conversation::presentation::head(value[key].as_str().unwrap_or("").trim(), limit)
}

/// Where a status sits, whatever the tracker calls it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Category {
    #[default]
    Todo,
    InProgress,
    Done,
}

impl Category {
    pub fn parse(value: &Value) -> Self {
        match value.as_str() {
            Some("done") => Self::Done,
            Some("inProgress") => Self::InProgress,
            _ => Self::Todo,
        }
    }
}

/// The part of a ticket's key that names its project: `PROJ` of `PROJ-123`,
/// `owner/repo` of `owner/repo#12`.
pub fn project_of(key: &str) -> &str {
    let mark = if key.contains('/') { '#' } else { '-' };
    key.rsplit_once(mark).map_or(key, |(project, _)| project)
}

/// How a tracker is called, by the id the hub gives it.
pub fn tracker_label(id: &str) -> &'static str {
    match id {
        "gitlab" => "GitLab",
        "gitea" => "Gitea",
        "github" => "GitHub",
        _ => "Jira",
    }
}

/// The button that opens a tracker's page.
pub fn open_label(tracker: &str) -> &'static str {
    match tracker {
        "GitLab" => "Open in GitLab",
        "Gitea" => "Open in Gitea",
        "GitHub" => "Open in GitHub",
        _ => "Open in Jira",
    }
}

/// One ticket as a list row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// The tracker it is on: `jira`, `gitlab`, `gitea` or `github`.
    pub provider: String,
    /// `PROJ-123`, or `owner/repo#12`.
    pub key: String,
    /// The ticket's page on the tracker; empty when the hub did not know it.
    pub url: String,
    pub title: String,
    pub status: String,
    pub category: Category,
    pub issue_type: String,
    pub priority: String,
    pub assignee: String,
    /// The tracker's timestamp, as sent.
    pub updated: String,
}

impl Summary {
    pub fn parse(value: &Value) -> Option<Self> {
        let key = text(value, "key", 300);
        if key.is_empty() {
            return None;
        }
        Some(Self {
            provider: text(value, "provider", 32),
            key,
            url: text(value, "url", 2048),
            title: text(value, "title", 500),
            status: text(value, "status", 100),
            category: Category::parse(&value["statusCategory"]),
            issue_type: text(value, "issueType", 100),
            priority: text(value, "priority", 100),
            assignee: text(value, "assignee", 200),
            updated: text(value, "updated", 64),
        })
    }

    /// What its tracker is called.
    pub fn tracker(&self) -> &'static str {
        tracker_label(&self.provider)
    }

    /// "Bug · High", skipping what the tracker left out.
    pub fn kind(&self) -> String {
        [self.issue_type.as_str(), self.priority.as_str()]
            .into_iter()
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// Most rows kept from one list reply.
const MAX_ROWS: usize = 200;

/// `tickets.mine` / `tickets.search`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TicketList {
    pub tickets: Vec<Summary>,
    /// The tracker had more than it sent.
    pub truncated: bool,
    /// Why some tracker's tickets are missing from it.
    pub problem: String,
}

impl TicketList {
    pub fn parse(value: &Value) -> Option<Self> {
        let tickets = value["tickets"].as_array()?;
        Some(Self {
            tickets: tickets
                .iter()
                .take(MAX_ROWS)
                .filter_map(Summary::parse)
                .collect(),
            truncated: value["truncated"] == true,
            problem: text(value, "problem", 1000),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    /// Markdown.
    pub body: String,
    pub created: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub size: u64,
    pub author: String,
    pub created: String,
    /// Opens it in a browser signed in to the tracker.
    pub url: String,
    /// The hub can fetch it (`tickets.attachment`).
    pub downloadable: bool,
}

impl Attachment {
    pub fn image(&self) -> bool {
        self.mime_type.starts_with("image/") && self.mime_type != "image/svg+xml"
            || [".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp"]
                .iter()
                .any(|ext| self.name.to_ascii_lowercase().ends_with(ext))
    }

    /// Text the page can show as it is.
    pub fn text(&self) -> bool {
        self.mime_type.starts_with("text/")
            || matches!(
                self.mime_type.as_str(),
                "application/json" | "application/xml" | "application/x-yaml"
            )
            || [
                ".txt", ".log", ".md", ".json", ".csv", ".yaml", ".yml", ".xml", ".har",
            ]
            .iter()
            .any(|ext| self.name.to_ascii_lowercase().ends_with(ext))
    }
}

/// `tickets.get`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ticket {
    pub summary: Summary,
    pub description: String,
    pub reporter: String,
    pub created: String,
    pub labels: Vec<String>,
    pub parent: Option<Summary>,
    pub subtasks: Vec<Summary>,
    pub comments: Vec<Comment>,
    pub comments_truncated: bool,
    pub attachments: Vec<Attachment>,
}

const MAX_COMMENTS: usize = 300;
const MAX_ATTACHMENTS: usize = 200;

impl Ticket {
    pub fn parse(value: &Value) -> Option<Self> {
        let summary = Summary::parse(value)?;
        let list = |key: &str| value[key].as_array().cloned().unwrap_or_default();
        Some(Self {
            summary,
            description: text(value, "description", 256 * 1024),
            reporter: text(value, "reporter", 200),
            created: text(value, "created", 64),
            labels: list("labels")
                .iter()
                .filter_map(|l| {
                    l.as_str()
                        .map(|l| crate::conversation::presentation::head(l, 100))
                })
                .take(50)
                .collect(),
            parent: Summary::parse(&value["parent"]),
            subtasks: list("subtasks")
                .iter()
                .take(MAX_ROWS)
                .filter_map(Summary::parse)
                .collect(),
            comments: list("comments")
                .iter()
                .take(MAX_COMMENTS)
                .map(|c| Comment {
                    id: text(c, "id", 64),
                    author: text(c, "author", 200),
                    body: text(c, "body", 64 * 1024),
                    created: text(c, "created", 64),
                })
                .collect(),
            comments_truncated: value["commentsTruncated"] == true,
            attachments: list("attachments")
                .iter()
                .take(MAX_ATTACHMENTS)
                .map(|a| Attachment {
                    id: text(a, "id", 32),
                    name: text(a, "name", 300),
                    mime_type: text(a, "mimeType", 100),
                    size: a["size"].as_u64().unwrap_or_default(),
                    author: text(a, "author", 200),
                    created: text(a, "created", 64),
                    url: text(a, "url", 2048),
                    downloadable: a["downloadable"] == true,
                })
                .collect(),
        })
    }
}

/// `tickets.providers`: how the hub reaches the tracker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tracker {
    /// `jira`, `gitlab`, `gitea` or `github`.
    pub id: String,
    pub label: String,
    /// The tracker's site, when configured.
    pub site: String,
    /// `token` or `acli`; empty when neither is available.
    pub transport: String,
    pub available: bool,
    pub signed_in: bool,
    /// Who the hub is signed in as, when the tracker said.
    pub user: String,
    pub error: String,
    /// How to set the tracker up.
    pub install: String,
    /// Project keys `#123` tries, from the tracker's settings.
    pub projects: Vec<String>,
    /// Problems with the tracker's settings.
    pub problems: Vec<String>,
    /// Attachments can be fetched and previewed here.
    pub attachments: bool,
    /// This connection may comment on, move and create tickets.
    pub can_write: bool,
    /// Why not, when the hub said.
    pub write_problem: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trackers(pub Vec<Tracker>);

impl Trackers {
    pub fn parse(value: &Value) -> Option<Self> {
        let strings = |v: &Value| -> Vec<String> {
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| {
                    s.as_str()
                        .map(|s| crate::conversation::presentation::head(s, 300))
                })
                .take(50)
                .collect()
        };
        Some(Self(
            value
                .as_array()?
                .iter()
                .take(8)
                .map(|t| Tracker {
                    id: text(t, "id", 32),
                    label: text(t, "label", 64),
                    site: text(t, "site", 2048),
                    transport: text(t, "transport", 16),
                    available: t["available"] == true,
                    signed_in: t["signedIn"] == true,
                    user: text(t, "user", 200),
                    error: text(t, "error", 1000),
                    install: text(t, "install", 1000),
                    projects: strings(&t["projects"]),
                    problems: strings(&t["problems"]),
                    attachments: t["attachments"] == true,
                    can_write: t["canWrite"] == true,
                    write_problem: text(t, "writeProblem", 300),
                })
                .collect(),
        ))
    }

    /// The first tracker that is set up and signed in.
    pub fn ready(&self) -> Option<&Tracker> {
        self.0.iter().find(|t| t.available && t.signed_in)
    }

    /// The tracker a ticket or project is on: a repository is
    /// one its settings list, anything else is Jira's.
    pub fn of(&self, key: &str) -> Option<&Tracker> {
        let project = project_of(key);
        if project.contains('/') {
            let lists = |t: &&Tracker| t.projects.iter().any(|p| p.eq_ignore_ascii_case(project));
            return self.0.iter().find(lists);
        }
        self.0
            .iter()
            .find(|t| !matches!(t.id.as_str(), "gitlab" | "gitea" | "github"))
    }

    /// The page of the ticket `key` on its tracker, when the site is known.
    pub fn url(&self, key: &str) -> Option<String> {
        let tracker = self.of(key).filter(|t| !t.site.is_empty())?;
        let site = tracker.site.trim_end_matches('/');
        let Some((project, number)) = key.split_once('#') else {
            return Some(format!("{site}/browse/{key}"));
        };
        let issues = if tracker.id == "gitlab" {
            "-/issues"
        } else {
            "issues"
        };
        Some(format!("{site}/{project}/{issues}/{number}"))
    }
}

/// What an attachment holds, made ready to show off the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    /// A PNG no larger than the viewer needs, with the original size.
    Image {
        png: Vec<u8>,
        width: u32,
        height: u32,
    },
    /// UTF-8 text, cut to what the page shows.
    Text { text: String, cut: bool },
    /// Neither: it can be saved or opened in the browser.
    Other,
}

/// `tickets.attachment`, prepared by [`prepare`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentContent {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub content: Content,
}

/// Most text shown from a text attachment.
pub const MAX_TEXT: usize = 256 * 1024;
/// The largest attachment this client fetches: base64 in a JSON reply must
/// stay under the bus's 16 MiB message limit (the hub enforces the same).
pub const MAX_DOWNLOAD: u64 = 11 * 1024 * 1024;

/// Turns a `tickets.attachment` reply into what the page shows: images are
/// decoded under bounded limits and re-encoded as a viewer-sized PNG, text
/// is cut to [`MAX_TEXT`]. Runs off the UI thread. The answer is JSON so it
/// travels like every other reply.
pub fn prepare(reply: &Value) -> anyhow::Result<Value> {
    use base64::Engine;
    let url = reply["dataUrl"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("The hub sent no attachment"))?;
    let (head, encoded) = url
        .split_once(";base64,")
        .ok_or_else(|| anyhow::anyhow!("The hub sent the attachment in an unknown encoding"))?;
    anyhow::ensure!(
        encoded.len() <= 24 * 1024 * 1024,
        "The attachment is too large to show here"
    );
    let mime = head.strip_prefix("data:").unwrap_or_default();
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    let mut answer = serde_json::json!({
        "id": reply["id"],
        "name": reply["name"],
        "size": bytes.len(),
    });
    let named = Attachment {
        name: text(reply, "name", 300),
        mime_type: mime.to_owned(),
        ..Attachment::default()
    };
    if named.image() {
        let mut reader =
            image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        if let Ok(image) = reader.decode() {
            let (width, height) = (image.width(), image.height());
            let side = crate::conversation::links::MAX_IMAGE_SIDE;
            let image = if width > side || height > side {
                image.resize(side, side, image::imageops::FilterType::Triangle)
            } else {
                image
            };
            let mut png = std::io::Cursor::new(Vec::new());
            image.write_to(&mut png, image::ImageFormat::Png)?;
            answer["image"] = serde_json::json!({
                "width": width,
                "height": height,
                "png": base64::engine::general_purpose::STANDARD.encode(png.into_inner()),
            });
            return Ok(answer);
        }
    }
    // Text by its type, or by its first bytes decoding (a character the
    // sample cut in two still counts).
    let sample = &bytes[..bytes.len().min(4096)];
    let decodes = match std::str::from_utf8(sample) {
        Ok(_) => true,
        Err(error) => sample.len() < bytes.len() && error.error_len().is_none(),
    };
    if named.text() || decodes {
        let cut = bytes.len() > MAX_TEXT;
        let shown = &bytes[..bytes.len().min(MAX_TEXT)];
        // A cut can land inside a character: keep what decodes.
        let text = match std::str::from_utf8(shown) {
            Ok(text) => Some(text.to_owned()),
            Err(error) if cut && error.error_len().is_none() => {
                Some(String::from_utf8_lossy(&shown[..error.valid_up_to()]).into_owned())
            }
            // A log or text file in another encoding still reads.
            Err(_) if named.text() => Some(String::from_utf8_lossy(shown).into_owned()),
            Err(_) => None,
        };
        if let Some(text) = text {
            answer["text"] = serde_json::json!({"text": text, "cut": cut});
        }
    }
    Ok(answer)
}

impl AttachmentContent {
    pub fn parse(value: &Value) -> Option<Self> {
        use base64::Engine;
        let content = if let Some(image) = value.get("image").filter(|i| i.is_object()) {
            Content::Image {
                png: base64::engine::general_purpose::STANDARD
                    .decode(image["png"].as_str()?)
                    .ok()?,
                width: image["width"].as_u64().unwrap_or_default() as u32,
                height: image["height"].as_u64().unwrap_or_default() as u32,
            }
        } else if let Some(text) = value.get("text").filter(|t| t.is_object()) {
            Content::Text {
                text: text["text"].as_str()?.to_owned(),
                cut: text["cut"] == true,
            }
        } else {
            Content::Other
        };
        Some(Self {
            id: self::text(value, "id", 32),
            name: self::text(value, "name", 300),
            size: value["size"].as_u64().unwrap_or_default(),
            content,
        })
    }
}

/// A file name safe to create in the downloads folder: no separators, no
/// leading dots, nothing Windows refuses, and no invisible characters that
/// could make `invoice<U+202E>gnp.exe` read as `invoiceexe.png`. A long name is
/// shortened before its extension, which it keeps.
pub fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !invisible(*c))
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let cleaned = cleaned
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' ']);
    let cleaned = match cleaned.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty()
                && (1..=16).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            let stem = crate::conversation::presentation::head(stem, 100);
            format!("{}.{ext}", stem.trim_end_matches(['.', ' ']))
        }
        _ => crate::conversation::presentation::head(cleaned, 120)
            .trim_end_matches(['.', ' '])
            .to_owned(),
    };
    let stem = cleaned
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    };
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT");
    if cleaned.is_empty() || reserved {
        format!("attachment-{cleaned}")
    } else {
        cleaned
    }
}

/// Zero-width, bidirectional and byte-order marks: they change how a name
/// reads without showing.
pub(super) fn invisible(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}' | '\u{061C}')
}

/// `dir/name`, or `dir/name (2).ext` and so on when it is taken (by
/// anything, a dangling link included).
pub fn unused_path(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let taken = |p: &std::path::Path| std::fs::symlink_metadata(p).is_ok();
    let first = dir.join(name);
    if !taken(&first) {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    (2..1000)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !taken(p))
        .unwrap_or(first)
}

/// Marks a downloaded file as from the internet, as browsers do, so
/// Windows asks before running it.
fn mark_downloaded(path: &std::path::Path) {
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// Writes a `tickets.attachment` reply's bytes into `dir` under a fresh
/// name, never replacing a file; answers `{path}`.
pub fn save(reply: &Value, dir: &std::path::Path) -> anyhow::Result<Value> {
    use base64::Engine;
    let url = reply["dataUrl"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("The hub sent no attachment"))?;
    let encoded = url
        .split_once(";base64,")
        .ok_or_else(|| anyhow::anyhow!("The hub sent the attachment in an unknown encoding"))?
        .1;
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    std::fs::create_dir_all(dir)?;
    let name = safe_file_name(reply["name"].as_str().unwrap_or("attachment"));
    // create_new: a file that appeared after the check is never replaced.
    for _ in 0..3 {
        let path = unused_path(dir, &name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                std::io::Write::write_all(&mut file, &bytes)?;
                drop(file);
                mark_downloaded(&path);
                return Ok(serde_json::json!({"path": path.to_string_lossy()}));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("Could not find a free file name in {}", dir.display())
}

/// Where a saved attachment went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedAttachment {
    pub path: String,
}

impl SavedAttachment {
    pub fn parse(value: &Value) -> Option<Self> {
        let path = value["path"].as_str()?.to_owned();
        Some(Self { path })
    }
}

/// Where saved attachments go: the user's downloads folder, else home.
pub fn downloads_dir() -> Option<std::path::PathBuf> {
    let dirs = directories::UserDirs::new()?;
    Some(
        dirs.download_dir()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| dirs.home_dir().join("Downloads")),
    )
}

/// "1.2 MB", "340 KB", "12 B".
pub fn size_label(bytes: u64) -> String {
    crate::conversation::links::size(bytes)
}

/// `2026-11-30T10:00:00.000+0000` as `2026-11-30`; anything else as sent.
pub fn day(stamp: &str) -> &str {
    stamp
        .get(..10)
        .filter(|d| d.as_bytes().get(4) == Some(&b'-'))
        .unwrap_or(stamp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_key_says_which_tracker_and_page_it_has() {
        let trackers = Trackers::parse(&serde_json::json!([
            {"id": "gitlab", "site": "https://git.test", "projects": ["team/sub/app"]},
            {"id": "gitea", "site": "https://tea.test/", "projects": ["me/app"]},
            {"id": "github", "site": "https://github.com", "projects": ["acme/web"]},
            {"id": "jira", "site": "https://acme.atlassian.net", "projects": ["PROJ"]},
        ]))
        .unwrap();
        let page = |key: &str| trackers.url(key);
        for (key, url) in [
            (
                "Team/sub/app#12",
                "https://git.test/Team/sub/app/-/issues/12",
            ),
            ("me/app#3", "https://tea.test/me/app/issues/3"),
            ("acme/web#4", "https://github.com/acme/web/issues/4"),
            ("OPS-7", "https://acme.atlassian.net/browse/OPS-7"),
        ] {
            assert_eq!(page(key).as_deref(), Some(url));
        }
        assert_eq!(page("other/app#1"), None);
        assert_eq!(project_of("my-team/app#1"), "my-team/app");
        assert_eq!(project_of("A_B-12"), "A_B");
        assert_eq!(trackers.of("me/app").unwrap().id, "gitea");
        for tracker in &trackers.0 {
            let label = tracker_label(&tracker.id);
            assert_eq!(open_label(label), format!("Open in {label}"));
            assert_eq!(label.to_lowercase(), tracker.id);
        }
    }

    #[test]
    fn lists_and_tickets_parse_and_skip_rows_without_keys() {
        let list = TicketList::parse(&json!({"tickets": [
            {"key": "PROJ-1", "title": "One", "statusCategory": "inProgress", "issueType": "Bug", "priority": "High"},
            {"title": "no key"}
        ], "truncated": true}))
        .unwrap();
        assert_eq!(list.tickets.len(), 1);
        assert!(list.truncated);
        assert_eq!(list.tickets[0].category, Category::InProgress);
        assert_eq!(list.tickets[0].kind(), "Bug · High");

        let ticket = Ticket::parse(&json!({
            "key": "PROJ-1", "title": "One", "description": "**hi**",
            "parent": {"key": "PROJ-0", "title": "Epic"},
            "comments": [{"id": "1", "author": "Ada", "body": "ok"}],
            "commentsTruncated": true,
            "attachments": [{"id": "5", "name": "shot.PNG", "size": 10, "downloadable": true},
                            {"id": "6", "name": "log.txt", "mimeType": "text/plain"}]
        }))
        .unwrap();
        assert_eq!(ticket.parent.unwrap().key, "PROJ-0");
        assert!(ticket.comments_truncated);
        assert!(ticket.attachments[0].image() && ticket.attachments[0].downloadable);
        assert!(ticket.attachments[1].text() && !ticket.attachments[1].image());
        assert_eq!(Ticket::parse(&json!({"title": "x"})), None);
    }

    #[test]
    fn trackers_report_readiness() {
        let trackers = Trackers::parse(&json!([
            {"label": "Jira", "available": true, "signedIn": true, "transport": "acli",
             "projects": ["PROJ"], "user": "Ada"}
        ]))
        .unwrap();
        let ready = trackers.ready().unwrap();
        assert_eq!(
            (ready.transport.as_str(), ready.projects.len()),
            ("acli", 1)
        );
        assert!(Trackers::parse(&json!({})).is_none());
    }

    #[test]
    fn attachments_prepare_as_images_text_or_other() {
        use base64::Engine;
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(3, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let reply = json!({"id": "5", "name": "a.png", "dataUrl": format!("data:image/png;base64,{}", encode(&png))});
        let content = AttachmentContent::parse(&prepare(&reply).unwrap()).unwrap();
        assert!(matches!(
            content.content,
            Content::Image {
                width: 3,
                height: 2,
                ..
            }
        ));

        let reply = json!({"id": "6", "name": "log.txt", "dataUrl": format!("data:text/plain;base64,{}", encode(b"hello"))});
        let content = AttachmentContent::parse(&prepare(&reply).unwrap()).unwrap();
        assert_eq!(
            content.content,
            Content::Text {
                text: "hello".into(),
                cut: false
            }
        );

        let reply = json!({"id": "7", "name": "a.bin", "dataUrl": format!("data:application/octet-stream;base64,{}", encode(&[0xff, 0xfe, 0x00]))});
        let content = AttachmentContent::parse(&prepare(&reply).unwrap()).unwrap();
        assert_eq!(content.content, Content::Other);
    }

    #[test]
    fn saved_names_are_safe_and_never_replace_a_file() {
        assert_eq!(safe_file_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_file_name("CON.txt"), "attachment-CON.txt");
        assert_eq!(safe_file_name("..."), "attachment-");
        assert_eq!(safe_file_name("shot 1.png"), "shot 1.png");
        assert_eq!(safe_file_name("invoice\u{202E}gnp.exe"), "invoicegnp.exe");
        assert_eq!(safe_file_name("NUL .txt"), "attachment-NUL.txt");
        assert_eq!(safe_file_name("com1.log"), "attachment-com1.log");
        assert_eq!(safe_file_name("COM10.log"), "COM10.log");
        let long = format!("{}.pdf", "a".repeat(300));
        let short = safe_file_name(&long);
        assert!(short.ends_with(".pdf") && short.len() <= 110, "{short}");

        let dir = std::env::temp_dir().join(format!(
            "wks-ticket-save-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        use base64::Engine;
        let reply = json!({"name": "a.txt", "dataUrl": format!("data:text/plain;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(b"one"))});
        let first = save(&reply, &dir).unwrap();
        let second = save(&reply, &dir).unwrap();
        assert!(first["path"].as_str().unwrap().ends_with("a.txt"));
        assert!(second["path"].as_str().unwrap().ends_with("a (2).txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn days_trim_timestamps() {
        assert_eq!(day("2026-11-30T10:00:00.000+0000"), "2026-11-30");
        assert_eq!(day("yesterday"), "yesterday");
    }
}
