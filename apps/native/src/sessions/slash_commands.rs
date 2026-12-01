//! The composer's `/` menu: the slash commands, skills and MCP prompts a
//! session offers, and how a draft filters and sections them.
use serde_json::Value;

/// One entry of the composer's `/` menu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlashCommand {
    pub name: String,
    /// The text the menu inserts (`/compact`, Codex's `$skill`).
    pub insert: String,
    pub description: String,
    /// The hub's `kind`: `"command"` or `"skill"` (empty when it sent none).
    pub kind: String,
}

/// Most menu entries kept per session.
pub const MAX_SLASH_COMMANDS: usize = 400;
/// Rows the composer's `/` menu shows before it scrolls.
pub const SLASH_MENU_ROWS: usize = 8;

/// The section a `/` menu entry is listed under while the user browses
/// (a bare `/`): built-in commands, skills, then each MCP server's prompts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SlashGroup<'a> {
    Commands,
    Skills,
    Mcp(&'a str),
}

impl SlashGroup<'_> {
    pub fn label(&self) -> String {
        match self {
            Self::Commands => "Commands".into(),
            Self::Skills => "Skills".into(),
            Self::Mcp(server) => format!("MCP: {server}"),
        }
    }
}

/// The server and prompt of a Claude MCP prompt's command name
/// (`mcp__<server>__<prompt>`).
pub fn mcp_prompt_parts(name: &str) -> Option<(&str, &str)> {
    let (server, prompt) = name.strip_prefix("mcp__")?.split_once("__")?;
    (!server.is_empty() && !prompt.is_empty()).then_some((server, prompt))
}

/// A sent command as the transcript reads it: an MCP prompt
/// (`/mcp__demo__greet Bob`) as its server, prompt and arguments; `None`
/// for anything else, which keeps its raw text.
pub fn mcp_prompt_invocation(text: &str) -> Option<(&str, &str, &str)> {
    let text = text.trim().strip_prefix('/')?;
    let (command, args) = text
        .split_once(char::is_whitespace)
        .map_or((text, ""), |(command, args)| (command, args.trim()));
    let (server, prompt) = mcp_prompt_parts(command)?;
    Some((server, prompt, args))
}

impl SlashCommand {
    /// The server and prompt when this is a Claude MCP prompt.
    pub fn mcp(&self) -> Option<(&str, &str)> {
        mcp_prompt_parts(&self.name)
    }

    pub fn group(&self) -> SlashGroup<'_> {
        match self.mcp() {
            Some((server, _)) => SlashGroup::Mcp(server),
            None if self.kind == "skill"
                || (self.kind.is_empty() && self.insert.starts_with('$')) =>
            {
                SlashGroup::Skills
            }
            None => SlashGroup::Commands,
        }
    }

    /// What the menu shows: `demo: greet` for an MCP prompt (the composer
    /// still gets [`Self::insert`], the name the CLI invokes), else the
    /// inserted text itself.
    pub fn label(&self) -> String {
        match self.mcp() {
            Some((server, prompt)) => format!("{server}: {prompt}"),
            None => self.insert.clone(),
        }
    }

    /// How well this entry answers a typed `/query` (lowercase): 0 when the
    /// name — or an MCP prompt's server or prompt on its own — starts with
    /// it, 1 when one only contains it, `None` when nothing does.
    fn rank(&self, query: &str) -> Option<u8> {
        let mut keys = vec![self.name.to_lowercase()];
        if let Some((server, prompt)) = self.mcp() {
            keys.push(server.to_lowercase());
            keys.push(prompt.to_lowercase());
        }
        if keys.iter().any(|k| k.starts_with(query)) {
            Some(0)
        } else if keys.iter().any(|k| k.contains(query)) {
            Some(1)
        } else {
            None
        }
    }
}

/// The menu for a composer draft: open only while the draft is a single
/// `/token` (nothing typed after it yet). A bare `/` browses everything by
/// section ([`SlashGroup`], built-ins first); a token ranks entries whose
/// name, MCP server or prompt starts with it above those that only contain
/// it, in catalog order within each. Empty means the menu is shut.
pub fn slash_matches<'a>(commands: &'a [SlashCommand], draft: &str) -> Vec<&'a SlashCommand> {
    let Some(query) = draft.strip_prefix('/') else {
        return Vec::new();
    };
    if query.chars().any(char::is_whitespace) {
        return Vec::new();
    }
    if query.is_empty() {
        return browse(commands);
    }
    let query = query.to_lowercase();
    let mut out: Vec<(u8, &SlashCommand)> = commands
        .iter()
        .filter_map(|c| c.rank(&query).map(|rank| (rank, c)))
        .collect();
    out.sort_by_key(|(rank, _)| *rank);
    out.into_iter().map(|(_, c)| c).collect()
}

/// Every entry by section: commands, skills, then MCP servers in the order
/// the catalog first names them.
fn browse(commands: &[SlashCommand]) -> Vec<&SlashCommand> {
    let mut servers: Vec<&str> = Vec::new();
    for command in commands {
        if let SlashGroup::Mcp(server) = command.group()
            && !servers.contains(&server)
        {
            servers.push(server);
        }
    }
    let order = |c: &SlashCommand| match c.group() {
        SlashGroup::Commands => 0,
        SlashGroup::Skills => 1,
        SlashGroup::Mcp(server) => 2 + servers.iter().position(|s| *s == server).unwrap_or(0),
    };
    let mut out: Vec<&SlashCommand> = commands.iter().collect();
    out.sort_by_key(|c| order(c));
    out
}

/// Where the menu's section labels go: `(row, label)` for each row that
/// starts a section. Only a bare `/` (browsing) is sectioned; a typed token
/// is one ranked list, whose MCP rows already name their server.
pub fn slash_sections(rows: &[SlashCommand], draft: &str) -> Vec<(usize, String)> {
    if draft != "/" {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut last = None;
    for (ix, row) in rows.iter().enumerate() {
        let group = row.group();
        if last != Some(group) {
            out.push((ix, group.label()));
            last = Some(group);
        }
    }
    out
}

impl SlashCommand {
    pub(crate) fn parse(value: &Value) -> Vec<Self> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| {
                let name = row.get("name")?.as_str()?.trim();
                let insert = row
                    .get("insert")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("/{name}"));
                let token = |t: &str| {
                    !t.is_empty() && t.len() <= 129 && !t.chars().any(char::is_whitespace)
                };
                let description = row.get("description").and_then(Value::as_str).unwrap_or("");
                let kind = row.get("kind").and_then(Value::as_str).unwrap_or("");
                (token(name) && token(&insert) && insert.starts_with(['/', '$'])).then(|| Self {
                    name: name.to_owned(),
                    insert,
                    description: crate::conversation::presentation::head(description, 200),
                    kind: crate::conversation::presentation::head(kind, 16),
                })
            })
            .take(MAX_SLASH_COMMANDS)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::transcript::Item;
    use crate::sessions::session::Session;

    #[test]
    fn slash_menu_parses_the_snapshot_and_filters_a_single_token_draft() {
        let mut session = Session::default();
        session.merge(&serde_json::json!({"slashCommands": [
            {"name": "compact", "insert": "/compact", "description": "Compact the context", "kind": "command"},
            {"name": "code-review", "insert": "/code-review", "kind": "skill"},
            {"name": "review-pr", "insert": "$review-pr", "kind": "skill"},
            {"name": "bad name", "insert": "/bad name"},
            {"name": "evil", "insert": "rm -rf"},
            {"name": "legacy"}
        ]}));
        let names = |draft: &str| {
            slash_matches(&session.slash_commands, draft)
                .iter()
                .map(|c| c.insert.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            session.slash_commands.len(),
            4,
            "malformed rows are dropped"
        );
        assert_eq!(session.slash_commands[0].description, "Compact the context");
        // A bare `/` browses by section: commands, then skills.
        assert_eq!(
            names("/"),
            ["/compact", "/legacy", "/code-review", "$review-pr"]
        );
        assert_eq!(names("/co"), ["/compact", "/code-review"]);
        // Prefix matches first, then names containing the token.
        assert_eq!(names("/rev"), ["$review-pr", "/code-review"]);
        assert_eq!(names("/CO"), ["/compact", "/code-review"]);
        assert!(
            names("/compact ").is_empty(),
            "shut once an argument starts"
        );
        assert!(names("compact").is_empty());
        assert!(names("/zzz").is_empty());
        // A row without the key keeps the list; an explicit list replaces it.
        session.merge(&serde_json::json!({"mode": "input"}));
        assert_eq!(session.slash_commands.len(), 4);
        session.merge(&serde_json::json!({"slashCommands": []}));
        assert!(session.slash_commands.is_empty());
    }

    #[test]
    fn mcp_prompts_name_their_server_in_the_menu_and_read_as_a_command_row() {
        let mut session = Session::default();
        session.merge(&serde_json::json!({"slashCommands": [
            {"name": "mcp__demo__greet", "insert": "/mcp__demo__greet", "description": "Greet someone by name", "kind": "command"},
            {"name": "mcp__demo__review-pr", "insert": "/mcp__demo__review-pr", "kind": "command"},
            {"name": "mcp__", "insert": "/mcp__", "kind": "command"}
        ]}));
        let rows: Vec<_> = slash_matches(&session.slash_commands, "/greet")
            .into_iter()
            .chain(slash_matches(&session.slash_commands, "/review"))
            .map(|c| (c.label(), c.insert.as_str(), c.description.as_str()))
            .collect();
        // The label names the server; the description is the prompt's own;
        // the inserted text stays the name the CLI invokes.
        assert_eq!(
            rows,
            [
                (
                    "demo: greet".into(),
                    "/mcp__demo__greet",
                    "Greet someone by name"
                ),
                ("demo: review-pr".into(), "/mcp__demo__review-pr", ""),
            ]
        );
        assert_eq!(session.slash_commands[1].mcp(), Some(("demo", "review-pr")));
        assert_eq!(session.slash_commands[2].label(), "/mcp__", "not a prompt");
        assert_eq!(session.slash_commands[2].mcp(), None);

        let item = |args: Option<&str>| Item {
            kind: "slash_command".into(),
            name: "mcp__demo__greet".into(),
            args: args.map(str::to_owned),
            ..Default::default()
        };
        assert_eq!(
            item(Some("Bob cheerful")).display(),
            Some(("Command", "/mcp__demo__greet Bob cheerful".to_string()))
        );
        assert_eq!(
            item(None).display(),
            Some(("Command", "/mcp__demo__greet".to_string()))
        );
        // The transcript reads the raw row back as server, prompt and args.
        assert_eq!(
            mcp_prompt_invocation("/mcp__demo__greet Bob cheerful"),
            Some(("demo", "greet", "Bob cheerful"))
        );
        assert_eq!(
            mcp_prompt_invocation("/mcp__demo__greet"),
            Some(("demo", "greet", ""))
        );
        assert_eq!(mcp_prompt_invocation("/compact"), None);
        assert_eq!(mcp_prompt_invocation("mcp__demo__greet"), None);
    }

    /// `/greet` finds a prompt by its own name and `/demo` by its server;
    /// names that start with the token rank above names that only contain
    /// it; a bare `/` lists every entry under its section, built-ins first.
    #[test]
    fn slash_menu_ranks_prefixes_first_and_matches_mcp_server_and_prompt() {
        let command = |name: &str, kind: &str| SlashCommand {
            name: name.into(),
            insert: format!("/{name}"),
            description: String::new(),
            kind: kind.into(),
        };
        let commands = [
            command("mcp__github__review-pr", "command"),
            command("compact", "command"),
            command("code-review", "skill"),
            command("mcp__demo__greet", "command"),
            command("review", "command"),
            command("regreet", "skill"),
            command("mcp__demo__wave", "command"),
            command("demos", "skill"),
        ];
        let names = |draft: &str| {
            slash_matches(&commands, draft)
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(names("/greet"), ["mcp__demo__greet", "regreet"]);
        assert_eq!(
            names("/demo"),
            ["mcp__demo__greet", "mcp__demo__wave", "demos"]
        );
        assert_eq!(names("/GRE"), ["mcp__demo__greet", "regreet"]);
        // `review` and the github prompt start with it; code-review contains it.
        assert_eq!(
            names("/review"),
            ["mcp__github__review-pr", "review", "code-review"]
        );
        // The invocable name still matches as typed.
        assert_eq!(names("/mcp__demo"), ["mcp__demo__greet", "mcp__demo__wave"]);
        assert_eq!(names("/github"), ["mcp__github__review-pr"]);

        let browse: Vec<SlashCommand> =
            slash_matches(&commands, "/").into_iter().cloned().collect();
        assert_eq!(
            browse.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            [
                "compact",
                "review",
                "code-review",
                "regreet",
                "demos",
                "mcp__github__review-pr",
                "mcp__demo__greet",
                "mcp__demo__wave",
            ]
        );
        assert_eq!(
            slash_sections(&browse, "/"),
            [
                (0, "Commands".to_string()),
                (2, "Skills".to_string()),
                (5, "MCP: github".to_string()),
                (6, "MCP: demo".to_string()),
            ]
        );
        assert!(
            slash_sections(&browse, "/re").is_empty(),
            "a typed token is one ranked list"
        );
        // Nothing is cut: the menu scrolls instead.
        let many: Vec<SlashCommand> = (0..30).map(|i| command(&format!("c{i}"), "")).collect();
        assert_eq!(slash_matches(&many, "/").len(), 30);
        assert_eq!(slash_matches(&many, "/c").len(), 30);
    }
}
