//! The commands a session's composer can offer when the user types `/`:
//! Claude's `system/init.slash_commands` (described from its skill
//! inventory where the names match) and Codex's `skills/list`.
//!
//! Each entry carries the exact text a client inserts. Claude invokes a
//! command or skill as `/name`; Codex mentions a skill as `$name` in the
//! message text (its tool-mention sigil) and has no text slash commands over
//! the app-server, so a Codex entry inserts `$name`.
use super::state::ContextInventory;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Most entries kept per session; a menu longer than this is not browsed.
pub const MAX_COMMANDS: usize = 400;
const MAX_NAME: usize = 128;
const MAX_DESCRIPTION: usize = 300;

/// JSON-RPC id of the Codex `skills/list` request. A string, so it never
/// collides with the numeric ids the bootstrap and user turns count up.
pub const CODEX_SKILLS_RPC_ID: &str = "workspacer-skills-list";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommand {
    /// The bare name (`compact`, `code-review`, `plugin:skill`).
    pub name: String,
    /// What the composer inserts on selection (`/compact`, `$review-pr`).
    pub insert: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `"command"` or `"skill"`.
    pub kind: String,
}

fn clip(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.len() <= max {
        return line.to_owned();
    }
    let mut end = max;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

/// A name a composer can insert: one token, no whitespace or control text.
fn usable(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with(['/', '$'])
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn push(
    out: &mut Vec<SlashCommand>,
    name: &str,
    sigil: char,
    kind: &str,
    description: Option<&str>,
) {
    if out.len() >= MAX_COMMANDS || !usable(name) || out.iter().any(|c| c.name == name) {
        return;
    }
    out.push(SlashCommand {
        name: name.to_owned(),
        insert: format!("{sigil}{name}"),
        description: description
            .map(|d| clip(d, MAX_DESCRIPTION))
            .filter(|d| !d.is_empty()),
        kind: kind.to_owned(),
    });
}

/// One row of the Claude CLI's own command catalog: the `commands` list of
/// its `initialize` control response and of the `system/commands_changed`
/// frame it sends whenever that list changes, notably once an MCP server
/// finishes connecting and its prompts become commands (observed live on CLI
/// 2.1.332). `name` is the invocable name (`compact`, `mcp__srv__prompt`):
/// the catalog spells an MCP prompt by its display name `srv:prompt (MCP)`,
/// which [`claude_catalog`] maps back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogEntry {
    pub name: String,
    pub description: Option<String>,
}

/// The suffix Claude Code puts on an MCP prompt's display name.
const MCP_SUFFIX: &str = " (MCP)";

/// Claude Code's server-name normalization in its `mcp__<server>__<x>`
/// names (CLI 2.1.332: `t.replace(/[^a-zA-Z0-9_-]/g,"_")`, then for a
/// `claude.ai ` connector `.replace(/_+/g,"_").replace(/^_|_$/g,"")`).
/// The regex has no `u` flag, so it runs over UTF-16 code units: a
/// character outside the BMP (an emoji) becomes TWO underscores.
fn mcp_server_segment(server: &str) -> String {
    let mut out = String::with_capacity(server.len());
    for c in server.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            out.push(c);
        } else {
            out.extend(std::iter::repeat_n('_', c.len_utf16()));
        }
    }
    if !server.starts_with("claude.ai ") {
        return out;
    }
    let mut collapsed = String::with_capacity(out.len());
    for c in out.chars() {
        if !(c == '_' && collapsed.ends_with('_')) {
            collapsed.push(c);
        }
    }
    collapsed.trim_matches('_').to_owned()
}

/// The invocable `mcp__<server>__<prompt>` name behind an MCP prompt's
/// display name (`<server>:<prompt> (MCP)`, with or without the leading
/// `/`): every reading of it, LAST colon first. The CLI builds the display
/// name as `${server}:${prompt} (MCP)` and the invocable one as
/// `"mcp__" + normalize(server) + "__" + prompt`; a server name often holds
/// colons (a plugin's servers are named `plugin:<plugin>:<server>`), a
/// prompt name rarely does, so the last colon is the likely split and the
/// others are kept for [`claude_catalog`] to match against init's list.
/// Empty for a name that is not an MCP prompt's.
pub fn mcp_prompt_names(display: &str) -> Vec<String> {
    let Some(core) = display
        .trim()
        .trim_start_matches('/')
        .strip_suffix(MCP_SUFFIX)
    else {
        return Vec::new();
    };
    core.rmatch_indices(':')
        .map(|(ix, _)| (&core[..ix], &core[ix + 1..]))
        .filter(|(server, prompt)| !server.is_empty() && !prompt.is_empty())
        .map(|(server, prompt)| format!("mcp__{}__{prompt}", mcp_server_segment(server)))
        .collect()
}

/// A command name as Claude invokes it, without the leading `/`: an MCP
/// prompt's display name (`srv:prompt (MCP)`, which the CLI writes into the
/// transcript echo when the prompt fails) becomes its `mcp__srv__prompt`
/// name; anything else is unchanged.
pub fn claude_command_name(name: &str) -> String {
    mcp_prompt_names(name)
        .into_iter()
        .next()
        .unwrap_or_else(|| name.trim().trim_start_matches('/').to_owned())
}

/// Parse a Claude command catalog (`[{name, description, argumentHint, …}]`).
/// `known` is the latest init frame's command names, when one has arrived:
/// an MCP display name maps to the reading of it that list contains.
pub fn claude_catalog(commands: &Value, known: &[String]) -> Vec<CatalogEntry> {
    let mut out: Vec<CatalogEntry> = Vec::new();
    for row in commands.as_array().into_iter().flatten() {
        let Some(display) = row.get("name").and_then(Value::as_str) else {
            continue;
        };
        let readings = mcp_prompt_names(display);
        let name = match readings.iter().find(|r| known.contains(r)) {
            Some(known) => known.clone(),
            None => readings
                .first()
                .cloned()
                .unwrap_or_else(|| display.trim().to_owned()),
        };
        if out.len() >= MAX_COMMANDS || out.iter().any(|c| c.name == name) {
            continue;
        }
        out.push(CatalogEntry {
            name,
            description: row
                .get("description")
                .and_then(Value::as_str)
                .map(|d| clip(d, MAX_DESCRIPTION))
                .filter(|d| !d.is_empty()),
        });
    }
    out
}

/// Claude: the init frame's command names, then any skill it did not list
/// (a skill is invoked by the same `/name`). Descriptions come from the
/// CLI's command catalog, else the skill inventory's frontmatter, when a
/// name matches. The CLI sends an init frame at the start of each turn, so
/// none exists before the first message: until then the catalog alone is
/// the menu.
pub fn from_claude_inventory(
    inventory: Option<&ContextInventory>,
    catalog: &[CatalogEntry],
) -> Vec<SlashCommand> {
    let described = |name: &str| {
        catalog
            .iter()
            .find(|c| c.name == name)
            .and_then(|c| c.description.as_deref())
    };
    let mut out = Vec::new();
    let Some(inventory) = inventory else {
        for entry in catalog {
            push(
                &mut out,
                &entry.name,
                '/',
                "command",
                entry.description.as_deref(),
            );
        }
        return out;
    };
    let skill = |name: &str| inventory.skills.iter().find(|s| s.name == name);
    for name in &inventory.slash_commands {
        let found = skill(name);
        push(
            &mut out,
            name,
            '/',
            if found.is_some() { "skill" } else { "command" },
            described(name).or_else(|| found.and_then(|s| s.description.as_deref())),
        );
    }
    for item in &inventory.skills {
        push(
            &mut out,
            &item.name,
            '/',
            "skill",
            item.description.as_deref(),
        );
    }
    out
}

/// Codex: the enabled skills of a `skills/list` result
/// (`{data: [{cwd, skills: [{name, description, shortDescription?,
/// interface?: {shortDescription?}, enabled}]}]}`).
pub fn from_codex_skills(result: &Value) -> Vec<SlashCommand> {
    let mut out = Vec::new();
    let entries = result.get("data").and_then(Value::as_array);
    for skill in entries
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("skills").and_then(Value::as_array))
        .flatten()
    {
        if skill.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let Some(name) = skill.get("name").and_then(Value::as_str) else {
            continue;
        };
        let description = skill
            .pointer("/interface/shortDescription")
            .or_else(|| skill.get("shortDescription"))
            .or_else(|| skill.get("description"))
            .and_then(Value::as_str);
        push(&mut out, name, '$', "skill", description);
    }
    out
}

/// ACP (Antigravity CLI): an `available_commands_update` payload
/// (`{availableCommands: [{name, description?}]}`). Invoked with `/name`.
pub fn from_acp_commands(update: &Value) -> Vec<SlashCommand> {
    let mut out = Vec::new();
    let Some(entries) = update.get("availableCommands").and_then(Value::as_array) else {
        return out;
    };
    for entry in entries {
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        let description = entry.get("description").and_then(Value::as_str);
        push(&mut out, name, '/', "command", description);
    }
    out
}

/// The Codex request that lists this session's skills (`cwds` empty: the
/// app-server's own working directory, which is the session's), as ask
/// number `ask` — its id is `workspacer-skills-list-<ask>`. `force_reload`
/// re-scans disk (after the skill roots change).
pub fn codex_skills_request(ask: u64, force_reload: bool) -> Value {
    let mut params = serde_json::json!({});
    if force_reload {
        params["forceReload"] = Value::Bool(true);
    }
    serde_json::json!({
        "jsonrpc": "2.0", "id": format!("{CODEX_SKILLS_RPC_ID}-{ask}"),
        "method": "skills/list", "params": params
    })
}

/// The ask number of a `skills/list` answer's id, if it is one of ours.
pub fn codex_skills_answer(id: &str) -> Option<u64> {
    id.strip_prefix(CODEX_SKILLS_RPC_ID)?
        .strip_prefix('-')?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::state::ContextItem;
    use serde_json::json;

    #[test]
    fn claude_commands_take_skill_descriptions_and_list_unlisted_skills() {
        let inventory = ContextInventory {
            slash_commands: vec![
                "compact".into(),
                "code-review".into(),
                "compact".into(),
                "bad name".into(),
                "/slashed".into(),
            ],
            skills: vec![
                ContextItem {
                    name: "code-review".into(),
                    description: Some("Review the diff\nsecond line".into()),
                    ..Default::default()
                },
                ContextItem {
                    name: "dataviz".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let got = from_claude_inventory(Some(&inventory), &[]);
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            json!([
                { "name": "compact", "insert": "/compact", "kind": "command" },
                { "name": "code-review", "insert": "/code-review",
                  "description": "Review the diff", "kind": "skill" },
                { "name": "dataviz", "insert": "/dataviz", "kind": "skill" }
            ])
        );
        assert!(from_claude_inventory(None, &[]).is_empty());
    }

    /// The catalog frame as CLI 2.1.332 sent it for a stdio server named
    /// `demo` exposing three prompts (captured live; trimmed).
    fn demo_catalog() -> Value {
        json!([
            { "name": "compact", "description": "Free up context by summarizing the conversation so far",
              "argumentHint": "<optional custom summarization instructions>", "builtin": true },
            { "name": "demo:greet (MCP)", "description": "Greet someone by name", "argumentHint": "" },
            { "name": "demo:review-pr (MCP)", "description": "Review a pull request", "argumentHint": "" },
            { "name": "demo:Code Review (MCP)", "description": "spaced name", "argumentHint": "" }
        ])
    }

    #[test]
    fn mcp_prompt_display_names_map_to_their_invocable_names() {
        assert_eq!(mcp_prompt_names("demo:greet (MCP)"), ["mcp__demo__greet"]);
        assert_eq!(
            mcp_prompt_names("/demo:review-pr (MCP)"),
            ["mcp__demo__review-pr"]
        );
        assert_eq!(
            mcp_prompt_names("my server.v2:run (MCP)"),
            ["mcp__my_server_v2__run"]
        );
        assert_eq!(
            mcp_prompt_names("claude.ai Linear:triage (MCP)"),
            ["mcp__claude_ai_Linear__triage"]
        );
        // A server name with a colon reads two ways, last colon first.
        assert_eq!(
            mcp_prompt_names("a:b:c (MCP)"),
            ["mcp__a_b__c", "mcp__a__b:c"]
        );
        // A plugin's MCP server is named `plugin:<plugin>:<server>` (CLI
        // 2.1.332); its prompt invokes as `mcp__plugin_<plugin>_<server>__…`.
        assert_eq!(
            mcp_prompt_names("plugin:p:srv:greet (MCP)")[0],
            "mcp__plugin_p_srv__greet"
        );
        assert_eq!(
            claude_command_name("/plugin:p:srv:greet (MCP)"),
            "mcp__plugin_p_srv__greet"
        );
        // The CLI's regex runs over UTF-16 units: an astral character is
        // two of them, so two underscores; a BMP one is one.
        assert_eq!(
            mcp_prompt_names("srv\u{1F600}é:go (MCP)"),
            ["mcp__srv_____go"]
        );
        assert!(mcp_prompt_names("compact").is_empty());
        assert!(mcp_prompt_names("plugin:skill").is_empty());
        assert_eq!(claude_command_name("/demo:greet (MCP)"), "mcp__demo__greet");
        assert_eq!(claude_command_name("/compact"), "compact");
        assert_eq!(claude_command_name("mcp__demo__greet"), "mcp__demo__greet");
    }

    #[test]
    fn catalog_describes_mcp_prompts_and_fills_the_menu_before_init() {
        let catalog = claude_catalog(&demo_catalog(), &[]);
        assert_eq!(catalog[1].name, "mcp__demo__greet");
        assert_eq!(
            catalog[1].description.as_deref(),
            Some("Greet someone by name")
        );
        // Before the first init frame: the catalog is the menu, minus names
        // no composer can insert (the CLI cannot parse a spaced name either).
        let early = from_claude_inventory(None, &catalog);
        assert_eq!(
            early.iter().map(|c| c.insert.as_str()).collect::<Vec<_>>(),
            ["/compact", "/mcp__demo__greet", "/mcp__demo__review-pr"]
        );
        // Init names the same prompts (as CLI 2.1.332 does); the catalog
        // still supplies their descriptions.
        let inventory = ContextInventory {
            slash_commands: vec![
                "compact".into(),
                "mcp__demo__greet".into(),
                "mcp__demo__review-pr".into(),
                "mcp__demo__Code Review".into(),
            ],
            ..Default::default()
        };
        let got = from_claude_inventory(Some(&inventory), &catalog);
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            json!([
                { "name": "compact", "insert": "/compact",
                  "description": "Free up context by summarizing the conversation so far",
                  "kind": "command" },
                { "name": "mcp__demo__greet", "insert": "/mcp__demo__greet",
                  "description": "Greet someone by name", "kind": "command" },
                { "name": "mcp__demo__review-pr", "insert": "/mcp__demo__review-pr",
                  "description": "Review a pull request", "kind": "command" }
            ])
        );
        // The init list decides between two readings of a colon name.
        let known = vec!["mcp__a__b:c".to_string()];
        let odd = claude_catalog(&json!([{ "name": "a:b:c (MCP)" }]), &known);
        assert_eq!(odd[0].name, "mcp__a__b:c");
        // Without one, the last-colon reading: a plugin server's prompt.
        let plugin = claude_catalog(&json!([{ "name": "plugin:p:srv:greet (MCP)" }]), &[]);
        assert_eq!(plugin[0].name, "mcp__plugin_p_srv__greet");
        assert!(claude_catalog(&json!({}), &[]).is_empty());
    }

    #[test]
    fn codex_skills_insert_their_mention_sigil_and_skip_disabled_ones() {
        let result = json!({ "data": [
            { "cwd": "/p", "errors": [], "skills": [
                { "name": "review-pr", "description": "Long", "enabled": true,
                  "interface": { "shortDescription": "Review a PR" } },
                { "name": "off", "description": "x", "enabled": false },
                { "name": "plain", "description": "Plain skill", "enabled": true }
            ] },
            { "cwd": "/q", "errors": [], "skills": [
                { "name": "review-pr", "description": "dup", "enabled": true }
            ] }
        ] });
        let got = from_codex_skills(&result);
        assert_eq!(
            got.iter()
                .map(|c| (c.insert.as_str(), c.description.as_deref()))
                .collect::<Vec<_>>(),
            vec![
                ("$review-pr", Some("Review a PR")),
                ("$plain", Some("Plain skill"))
            ]
        );
        assert!(from_codex_skills(&json!({})).is_empty());
        let ask = codex_skills_request(3, true);
        assert_eq!(ask["method"], "skills/list");
        assert_eq!(ask["params"], json!({ "forceReload": true }));
        assert_eq!(codex_skills_answer(ask["id"].as_str().unwrap()), Some(3));
        assert_eq!(codex_skills_request(1, false)["params"], json!({}));
        assert_eq!(codex_skills_answer(CODEX_SKILLS_RPC_ID), None);
        assert_eq!(codex_skills_answer("workspacer-skill-roots"), None);
    }

    #[test]
    fn acp_commands_insert_slash_and_deduplicate() {
        let update = json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [
                { "name": "compact", "description": "Compact the conversation now\nmore" },
                { "name": "goal", "description": "Run until finished." },
                { "name": "compact", "description": "dup" },
                { "name": "/already-slashed", "description": "skip" }
            ]
        });
        let got = from_acp_commands(&update);
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            json!([
                { "name": "compact", "insert": "/compact", "description": "Compact the conversation now", "kind": "command" },
                { "name": "goal", "insert": "/goal", "description": "Run until finished.", "kind": "command" }
            ])
        );
        assert!(from_acp_commands(&json!({})).is_empty());
    }
}
