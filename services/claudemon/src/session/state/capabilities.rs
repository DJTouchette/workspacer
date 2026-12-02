//! Session capabilities and the itemized context inventory from the stream
//! `init` frame.

use serde::{Deserialize, Serialize};

/// Session capabilities parsed from the stream `system/init` frame (stream
/// transport only — the PTY statusLine doesn't carry them). Static for the life
/// of the session; ride the StatusLine channel so they reach clients on the
/// first tick without a separate feed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    /// Whether fast mode is active (`fast_mode_state`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_mode: Option<bool>,
    /// Active output style, e.g. "default" / "explanatory".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_style: Option<String>,
    /// Where the session's credentials come from ("none"/"user"/… — subscription
    /// vs API key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_source: Option<String>,
    /// Counts of the capabilities available to the session.
    #[serde(default)]
    pub mcp_servers: u32,
    #[serde(default)]
    pub skills: u32,
    #[serde(default)]
    pub plugins: u32,
    #[serde(default)]
    pub agents: u32,
    #[serde(default)]
    pub memory_files: u32,
    /// Itemized inventory behind the counts (names, paths, size estimates) —
    /// what the Context pane renders. Absent on PTY sessions and on stream
    /// frames that predate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory: Option<ContextInventory>,
}

/// One named thing loaded into the session's context: an MCP server, skill,
/// agent, plugin, or memory file. `bytes`/`est_tokens` are best-effort
/// estimates from the backing file on disk (~4 chars per token) — absent when
/// there is no file we can find (builtin agents, MCP tool schemas).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextItem {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// MCP server connection status ("connected" / "pending" / "failed").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Plugin origin, e.g. "rust-analyzer-lsp@claude-plugins-official".
    ///
    /// For skills and agents this is the ORIGIN enrichment resolved them to —
    /// "project", "user", a plugin name, or "built-in" for the ones compiled
    /// into the CLI binary (deep-research, dataviz, verify, …), which have no
    /// file anywhere and so can never carry a path or a size. Without it every
    /// unresolved skill rendered as a bare word with no way to tell "shipped
    /// inside claude" apart from "we failed to find its file".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// One-line description from the item's frontmatter (`description:` in a
    /// SKILL.md / agent file). Absent for built-ins and for anything whose file
    /// we couldn't read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub est_tokens: Option<u64>,
}

/// Itemized inventory of what the stream `init` frame reports loaded into the
/// session: names straight off the frame, sizes enriched from disk where the
/// item is file-backed. Rides [`Capabilities`] so every client that already
/// sees the counts gets the detail for free.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextInventory {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<ContextItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<ContextItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<ContextItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<ContextItem>,
    /// Memory *files* — directories from the frame's `memory_paths` are
    /// expanded to the files inside them during enrichment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memory_files: Vec<ContextItem>,
    /// Builtin tool names available to the session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slash_commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_code_version: Option<String>,
}
