//! Per-session agent skills and trusted manager doctrine.
//!
//! The skills are bundled from `assets/skills` and the doctrine from
//! `assets/manager-doctrine.md` (see scripts/generate-rust-launch-assets.py)
//! and written once to a
//! content-addressed `~/.workspacer/agent-skills/<version>/`, laid out as one
//! Claude Code plugin per role (`workspacer`, `workspacer-fleet`,
//! `workspacer-lookout`). A launch then hands its role's plugin to that
//! session only: Claude via `--plugin-dir`, Codex via claudemon's
//! `skill_roots` (the app-server's `skills/extraRoots/set`), other harnesses
//! through an instruction line naming each SKILL.md. The user's own skills
//! ([`super::user_skills`]) ride the same rail as a second plugin,
//! `workspacer-user`, in every role. Nothing is written into the project or a
//! harness discovery root.
use anyhow::{Result, bail};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};
#[derive(Deserialize)]
struct Templates {
    native: String,
    pointer: String,
}
#[derive(Deserialize)]
struct Assets {
    version: String,
    instructions: BTreeMap<String, Templates>,
    files: BTreeMap<String, String>,
    manager: String,
}
fn assets() -> &'static Assets {
    static ASSETS: OnceLock<Assets> = OnceLock::new();
    ASSETS.get_or_init(|| {
        serde_json::from_str(include_str!("../../../assets/launch-instructions.json"))
            .expect("generated launch assets")
    })
}
pub fn manager_doctrine() -> &'static str {
    &assets().manager
}
pub fn skill_version() -> &'static str {
    &assets().version
}
pub const ORDINARY_PLUGIN: &str = "workspacer";
pub const MANAGER_PLUGIN: &str = "workspacer-fleet";
pub const LOOKOUT_PLUGIN: &str = "workspacer-lookout";

/// Which role's plugin a launch carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillRole {
    Ordinary,
    /// A Fleet Manager (`isWakeTarget`).
    Manager,
    /// The hub's Lookout (the user's assistant).
    Lookout,
}

impl From<bool> for SkillRole {
    /// `manager` as the older launch signature spelled it.
    fn from(manager: bool) -> Self {
        if manager {
            Self::Manager
        } else {
            Self::Ordinary
        }
    }
}

impl SkillRole {
    pub fn plugin(self) -> &'static str {
        match self {
            Self::Ordinary => ORDINARY_PLUGIN,
            Self::Manager => MANAGER_PLUGIN,
            Self::Lookout => LOOKOUT_PLUGIN,
        }
    }
}

/// The names of every skill Workspacer bundles, in any role's plugin. A
/// user's skill may not take one.
pub fn bundled_skill_names() -> BTreeSet<String> {
    skill_files()
        .keys()
        .filter_map(|relative| relative.split('/').next())
        .map(str::to_owned)
        .collect()
}

/// How a launch hands its role's skills to the harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loading {
    PluginDir,
    SkillRoots,
    Pointer,
}
pub fn loading(provider: &str) -> Loading {
    match provider {
        "" | "claude" => Loading::PluginDir,
        "codex" | "antigravity" => Loading::SkillRoots,
        _ => Loading::Pointer,
    }
}

/// One launch's skills: Claude argv, Codex skill roots and the instruction
/// line that names the files (also the fallback when a plugin does not load).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillLaunch {
    pub args: Vec<String>,
    pub skill_roots: Vec<String>,
    pub instruction: String,
    /// Claude permission rules that let the session read its own skill
    /// folders without a prompt (`Read(//abs/dir/**)`): a skill loaded with
    /// `--plugin-dir` lives outside the session's folder.
    pub read_rules: Vec<String>,
}

/// A Claude rule allowing reads under `dir` (an absolute path is written
/// with a leading `//`). None for a path `--allowedTools` would split (it
/// takes a comma- or space-separated list): that session asks instead.
pub fn read_rule(dir: &Path) -> Option<String> {
    let dir = dir.to_string_lossy();
    if !dir.starts_with('/') || dir.contains(|c: char| c == ',' || c.is_whitespace() || c == ')') {
        return None;
    }
    Some(format!("Read(/{}/**)", dir.trim_end_matches('/')))
}

pub fn bundle_root(home: &Path) -> PathBuf {
    home.join(".workspacer")
        .join("agent-skills")
        .join(skill_version())
}

fn owned_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        bail!("skill directory is not an owned directory");
    }
    Ok(())
}

fn relative_parts(relative: &str) -> Result<Vec<&str>> {
    let parts: Vec<&str> = relative.split('/').collect();
    if Path::new(relative)
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
        || parts.iter().any(|p| p.is_empty())
    {
        bail!("invalid bundled skill path");
    }
    Ok(parts)
}

/// Write every bundled file under the versioned root, verifying what is already
/// there. The root is app-owned and content-addressed, so a missing or altered
/// file is restored atomically (temporary file + rename); a symlink anywhere in
/// the tree refuses the whole root.
pub fn materialize(home: &Path) -> Result<PathBuf> {
    let root = bundle_root(home);
    let mut dir = home.to_path_buf();
    for part in [".workspacer", "agent-skills", skill_version()] {
        dir.push(part);
        owned_directory(&dir)?;
    }
    for (relative, content) in &assets().files {
        let parts = relative_parts(relative)?;
        let mut path = root.clone();
        for part in &parts[..parts.len() - 1] {
            path.push(part);
            owned_directory(&path)?;
        }
        path.push(parts[parts.len() - 1]);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => bail!("bundled skill is a symlink"),
            Ok(meta) if meta.is_file() && fs::read(&path)? == content.as_bytes() => continue,
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        let tmp = path.with_file_name(format!(
            "{}.{}.{}.tmp",
            parts[parts.len() - 1],
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, &path)?;
    }
    Ok(root)
}

fn quoted(path: &Path) -> String {
    serde_json::to_string(&path.to_string_lossy()).unwrap()
}

/// The instruction line for `plugin`, with `{dir}` / `{skill:<name>}` bound to
/// JSON-quoted absolute paths.
pub fn skill_instruction(plugin_dir: &Path, plugin: &str, native: bool) -> String {
    let skills = plugin_dir.join("skills");
    let templates = &assets().instructions[plugin];
    let template = if native {
        &templates.native
    } else {
        &templates.pointer
    };
    let mut out = String::new();
    let mut rest = template.as_str();
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        let key = &rest[start + 1..start + end];
        if key == "dir" {
            out.push_str(&quoted(&skills));
        } else if let Some(name) = key.strip_prefix("skill:") {
            out.push_str(&quoted(&skills.join(name).join("SKILL.md")));
        } else {
            out.push_str(&rest[start..=start + end]);
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

/// Prepare one launch's skills: its role's plugin and the user's own.
/// Pi gets no role plugin (no MCP bridge, so the tool-driven skills would be
/// decorative), only the user's skills. A materialization failure omits the
/// skills rather than blocking the launch, and a malformed user skill is
/// skipped (see [`super::user_skills::prepare`]).
pub fn prepare_skills(
    provider: &str,
    cwd: &Path,
    home: &Path,
    role: impl Into<SkillRole>,
) -> SkillLaunch {
    remove_legacy_skills(cwd, home);
    let loading = loading(provider);
    let mut launch = if provider == "pi" {
        SkillLaunch::default()
    } else {
        match materialize(home) {
            Ok(root) => role_skills(&root, role.into().plugin(), loading),
            Err(error) => {
                eprintln!("could not prepare Workspacer agent skills: {error}");
                return SkillLaunch::default();
            }
        }
    };
    if let Some(user) = super::user_skills::prepare(home) {
        add_user_skills(&mut launch, &user, loading);
    }
    launch
}

fn role_skills(root: &Path, plugin: &str, loading: Loading) -> SkillLaunch {
    let plugin_dir = root.join(plugin);
    SkillLaunch {
        args: if loading == Loading::PluginDir {
            vec![
                "--plugin-dir".into(),
                plugin_dir.to_string_lossy().into_owned(),
            ]
        } else {
            vec![]
        },
        skill_roots: if loading == Loading::SkillRoots {
            vec![plugin_dir.join("skills").to_string_lossy().into_owned()]
        } else {
            vec![]
        },
        instruction: skill_instruction(&plugin_dir, plugin, loading != Loading::Pointer),
        read_rules: if loading == Loading::PluginDir {
            read_rule(&plugin_dir).into_iter().collect()
        } else {
            vec![]
        },
    }
}

/// Most of the user's skills a launch line names, in characters; the rest
/// are counted and found under their folder.
const USER_LINE_BUDGET: usize = 4_000;
/// A user skill's description in a pointer line, in characters.
const USER_DESCRIPTION_CLIP: usize = 150;

/// Hand the user's skills over like the role's, and extend the one skills
/// line (it stays the launch block's last line, which claudemon's preamble
/// stripping relies on).
fn add_user_skills(
    launch: &mut SkillLaunch,
    user: &super::user_skills::UserLaunch,
    loading: Loading,
) {
    let dir = user.skills_dir();
    match loading {
        Loading::PluginDir => {
            launch.args.extend([
                "--plugin-dir".into(),
                user.plugin_dir.to_string_lossy().into_owned(),
            ]);
            launch.read_rules.extend(read_rule(&user.plugin_dir));
        }
        Loading::SkillRoots => launch.skill_roots.push(dir.to_string_lossy().into_owned()),
        Loading::Pointer => (),
    }
    let native = loading != Loading::Pointer;
    let mut items = Vec::new();
    let mut used = 0;
    for skill in &user.skills {
        let item = if native {
            skill.name.clone()
        } else {
            let description: String = skill
                .description
                .chars()
                .take(USER_DESCRIPTION_CLIP)
                .collect();
            format!(
                "read {} ({description})",
                quoted(&dir.join(&skill.name).join("SKILL.md"))
            )
        };
        if used + item.len() > USER_LINE_BUDGET {
            break;
        }
        used += item.len() + 2;
        items.push(item);
    }
    let rest = user.skills.len() - items.len();
    let mut list = items.join(if native { ", " } else { "; " });
    if rest > 0 {
        list.push_str(&format!(" and {rest} more under {}", quoted(&dir)));
    }
    let standalone = launch.instruction.is_empty();
    let sentence = match (native, standalone) {
        (true, false) => format!(
            " The user's own skills load too: {list}. If one is missing from your available skills, read its SKILL.md under {}.",
            quoted(&dir)
        ),
        (true, true) => format!(
            "Workspacer loads these skills into this session: the user's own skills {list}. If one is missing from your available skills, read its SKILL.md under {}.",
            quoted(&dir)
        ),
        (false, false) => format!(" The user's own skills: {list}."),
        (false, true) => {
            format!("Workspacer provides these skills: the user's own skills: {list}.")
        }
    };
    launch.instruction.push_str(&sentence);
}

fn safe_project(cwd: &Path, home: &Path) -> Result<PathBuf> {
    if !cwd.is_absolute() || fs::symlink_metadata(cwd)?.file_type().is_symlink() {
        bail!("unsafe skill cwd");
    }
    let cwd = fs::canonicalize(cwd)?;
    if cwd.parent().is_none() || fs::canonicalize(home).ok().as_ref() == Some(&cwd) {
        bail!("skills cannot be cleaned in home or filesystem root");
    }
    Ok(cwd)
}

fn real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// skill-relative path ("spawn-agent/SKILL.md") → every bundled body for it.
fn skill_files() -> &'static BTreeMap<String, BTreeSet<String>> {
    static FILES: OnceLock<BTreeMap<String, BTreeSet<String>>> = OnceLock::new();
    FILES.get_or_init(|| {
        let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (relative, body) in &assets().files {
            if let Some((_, rest)) = relative.split_once("/skills/") {
                map.entry(rest.into()).or_default().insert(body.clone());
            }
        }
        map
    })
}

/// Remove exact bundled copies under `skills_root/<skill>/…` (one `<hash>`
/// level first when `hashed`), then the directories that leaves empty.
fn remove_exact_copies(skills_root: &Path, hashed: bool) {
    if !real_dir(skills_root) {
        return;
    }
    let bases: Vec<PathBuf> = if hashed {
        fs::read_dir(skills_root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| real_dir(path))
            .collect()
    } else {
        vec![skills_root.to_path_buf()]
    };
    for base in bases {
        for (relative, bodies) in skill_files() {
            let parts: Vec<&str> = relative.split('/').collect();
            let mut dir = base.clone();
            if !parts[..parts.len() - 1].iter().all(|part| {
                dir.push(part);
                real_dir(&dir)
            }) {
                continue;
            }
            let path = dir.join(parts[parts.len() - 1]);
            let exact = fs::symlink_metadata(&path)
                .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
                && fs::read_to_string(&path).is_ok_and(|body| bodies.contains(&body));
            if !exact || fs::remove_file(&path).is_err() {
                continue;
            }
            let mut current = dir;
            while current.starts_with(skills_root) && fs::remove_dir(&current).is_ok() {
                if current == skills_root {
                    break;
                }
                current.pop();
            }
        }
    }
}

/// Older releases installed these assets into the project: native discovery
/// roots (`.claude/skills`, `.agents/skills`) and a pointer copy under
/// `.workspacer/skills/<hash>/`. Remove only byte-identical regular files and
/// the directories that leaves empty; never follow a symlinked parent.
fn remove_legacy_skills(cwd: &Path, home: &Path) {
    let Ok(cwd) = safe_project(cwd, home) else {
        return;
    };
    for native in [".claude", ".agents"] {
        if real_dir(&cwd.join(native)) {
            remove_exact_copies(&cwd.join(native).join("skills"), false);
        }
    }
    if real_dir(&cwd.join(".workspacer")) {
        remove_exact_copies(&cwd.join(".workspacer").join("skills"), true);
    }
}

/// The launch's private instructions plus its skill delivery.
pub struct LaunchInstructions {
    pub text: String,
    pub skills: SkillLaunch,
}

pub fn launch(
    session: &str,
    provider: &str,
    cwd: &Path,
    home: &Path,
    role: impl Into<SkillRole>,
) -> LaunchInstructions {
    let role = role.into();
    let skills = prepare_skills(provider, cwd, home, role);
    let mut parts = vec![format!("You are running inside Workspacer session {session} with access to the local workspacer MCP facade."),"Use the workspacer MCP tools when they are relevant to the task. Your tool scope for this session is operator.".into()];
    if role == SkillRole::Manager {
        parts.push(manager_doctrine().into());
    }
    if !skills.instruction.is_empty() {
        parts.push(skills.instruction.clone());
    }
    LaunchInstructions {
        text: parts.join("\n"),
        skills,
    }
}
