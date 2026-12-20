use workspacer_hub::services::launch::launch_instructions::{
    LOOKOUT_PLUGIN, MANAGER_PLUGIN, ORDINARY_PLUGIN, SkillRole, bundle_root, launch,
    manager_doctrine, materialize, prepare_skills, skill_version,
};
use workspacer_hub::services::launch::user_skills::{
    self, Provenance, USER_PLUGIN, snapshot_root, store_root,
};

/// The bundled asset itself; `scripts/generate-rust-launch-assets.py --check`
/// holds it to the skill sources under `assets/skills`.
fn bundle() -> serde_json::Value {
    serde_json::from_str(include_str!("../assets/launch-instructions.json")).unwrap()
}

fn quoted(path: &std::path::Path) -> String {
    serde_json::to_string(&path.to_string_lossy()).unwrap()
}

#[test]
fn bundle_materializes_every_file_idempotently() {
    let home = tempfile::tempdir().unwrap();
    let bundle = bundle();
    assert_eq!(skill_version(), bundle["version"].as_str().unwrap());
    let root = materialize(home.path()).unwrap();
    assert_eq!(root, bundle_root(home.path()));
    for (relative, body) in bundle["files"].as_object().unwrap() {
        assert_eq!(
            std::fs::read_to_string(root.join(relative)).unwrap(),
            body.as_str().unwrap(),
            "{relative}"
        );
    }
    // App-owned and content-addressed: an altered or missing file is restored.
    let spawn = root.join("workspacer/skills/spawn-agent/SKILL.md");
    std::fs::write(&spawn, "tampered").unwrap();
    std::fs::remove_file(root.join("workspacer-fleet/skills/standup/SKILL.md")).unwrap();
    assert_eq!(materialize(home.path()).unwrap(), root);
    assert_eq!(
        std::fs::read_to_string(&spawn).unwrap(),
        bundle["files"]["workspacer/skills/spawn-agent/SKILL.md"]
            .as_str()
            .unwrap()
    );
    assert!(
        root.join("workspacer-fleet/skills/standup/SKILL.md")
            .is_file()
    );
    let leftovers = std::fs::read_dir(root.join("workspacer/skills/spawn-agent"))
        .unwrap()
        .count();
    assert_eq!(leftovers, 1, "no temporary files remain");
}

#[test]
fn claude_takes_the_role_plugin_by_plugin_dir_and_codex_by_skill_roots() {
    let cwd = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let root = bundle_root(home.path());

    let claude = launch("one", "claude", cwd.path(), home.path(), false);
    let plugin = root.join(ORDINARY_PLUGIN);
    assert_eq!(
        claude.skills.args,
        vec!["--plugin-dir".to_string(), plugin.to_string_lossy().into()]
    );
    assert!(claude.skills.skill_roots.is_empty());
    assert!(claude.text.contains(&quoted(&plugin.join("skills"))));
    assert!(
        claude
            .text
            .contains("spawn-agent (before spawning child agents)")
    );

    let codex = launch("two", "codex", cwd.path(), home.path(), true);
    let fleet = root.join(MANAGER_PLUGIN);
    assert!(codex.skills.args.is_empty());
    assert_eq!(
        codex.skills.skill_roots,
        vec![fleet.join("skills").to_string_lossy().into_owned()]
    );
    assert!(codex.text.contains(manager_doctrine()));
    assert!(
        codex
            .text
            .contains("standup (for an on-demand fleet status digest)")
    );

    let antigravity = launch("three", "antigravity", cwd.path(), home.path(), false);
    assert!(antigravity.skills.args.is_empty());
    assert_eq!(
        antigravity.skills.skill_roots,
        vec![plugin.join("skills").to_string_lossy().into_owned()]
    );
    assert!(
        antigravity
            .text
            .contains("spawn-agent (before spawning child agents)")
    );
    assert!(!antigravity.text.contains("standup"));
    // A manager never sees the ordinary plugin, nor the reverse.
    assert!(!codex.text.contains("spawn-agent"));
    assert!(!claude.text.contains("standup"));
    for dir in [".workspacer", ".claude", ".agents"] {
        assert!(!cwd.path().join(dir).exists(), "{dir}");
    }
}

#[test]
fn pointer_harnesses_get_each_file_and_pi_gets_nothing() {
    let cwd = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let skills = bundle_root(home.path())
        .join(ORDINARY_PLUGIN)
        .join("skills");
    for provider in ["copilot", "opencode"] {
        let launch = prepare_skills(provider, cwd.path(), home.path(), false);
        assert!(launch.args.is_empty() && launch.skill_roots.is_empty());
        for name in [
            "spawn-agent",
            "project-brief",
            "scheduled-jobs",
            "workspacer-response-cards",
        ] {
            assert!(
                launch
                    .instruction
                    .contains(&quoted(&skills.join(name).join("SKILL.md")))
            );
        }
    }
    let pi = launch("pi", "pi", cwd.path(), home.path(), false);
    assert_eq!(pi.skills, Default::default());
    assert!(!pi.text.contains("skills"));
}

#[test]
fn legacy_cleanup_removes_only_exact_project_copies() {
    let bundle = bundle();
    let body = |rel: &str| bundle["files"][rel].as_str().unwrap().to_owned();
    for manager in [false, true] {
        let cwd = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let write = |rel: &str, text: &str| {
            let path = cwd.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            ".claude/skills/spawn-agent/SKILL.md",
            &body("workspacer/skills/spawn-agent/SKILL.md"),
        );
        write(
            ".agents/skills/workspacer-response-cards/references/schema.md",
            &body("workspacer/skills/workspacer-response-cards/references/schema.md"),
        );
        write(".claude/skills/project-brief/SKILL.md", "user owned");
        write(
            ".workspacer/skills/8480e9fb4e9c36ed/scheduled-jobs/SKILL.md",
            &body("workspacer/skills/scheduled-jobs/SKILL.md"),
        );
        write(".workspacer/skills/feedface/spawn-agent/SKILL.md", "edited");
        write(".workspacer/brief.md", "keep");
        launch("session", "codex", cwd.path(), home.path(), manager);
        assert!(!cwd.path().join(".claude/skills/spawn-agent").exists());
        assert!(!cwd.path().join(".agents").join("skills").exists());
        assert_eq!(
            std::fs::read_to_string(cwd.path().join(".claude/skills/project-brief/SKILL.md"))
                .unwrap(),
            "user owned"
        );
        assert!(
            !cwd.path()
                .join(".workspacer/skills/8480e9fb4e9c36ed")
                .exists()
        );
        assert_eq!(
            std::fs::read_to_string(
                cwd.path()
                    .join(".workspacer/skills/feedface/spawn-agent/SKILL.md")
            )
            .unwrap(),
            "edited"
        );
        assert!(cwd.path().join(".workspacer/brief.md").is_file());
    }
}

#[cfg(unix)]
#[test]
fn symlinks_are_never_followed() {
    use std::os::unix::fs::symlink;
    // A symlinked bundle directory refuses materialization; the launch still
    // proceeds without skills rather than writing through the link.
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), home.path().join(".workspacer")).unwrap();
    assert!(materialize(home.path()).is_err());
    let cwd = tempfile::tempdir().unwrap();
    assert_eq!(
        prepare_skills("claude", cwd.path(), home.path(), false),
        Default::default()
    );
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);

    // Cleanup never follows a symlinked cwd or legacy parent.
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let exact = outside.path().join("skills/spawn-agent/SKILL.md");
    std::fs::create_dir_all(exact.parent().unwrap()).unwrap();
    let body = include_str!("../assets/skills/spawn-agent/SKILL.md");
    std::fs::write(&exact, body).unwrap();
    symlink(outside.path(), cwd.path().join(".agents")).unwrap();
    let links = tempfile::tempdir().unwrap();
    let alias = links.path().join("alias");
    symlink(cwd.path(), &alias).unwrap();
    launch("manager", "codex", cwd.path(), home.path(), true);
    launch("alias", "codex", &alias, home.path(), false);
    assert_eq!(std::fs::read_to_string(exact).unwrap(), body);
}

#[test]
fn manager_doctrine_carries_the_selected_fleet_policy() {
    assert!(manager_doctrine().contains("SELECTED FLEET POLICY:"));
}

#[test]
fn launch_text_names_no_removed_mcp_tool() {
    // Both tools left the catalog with their bus methods (fleet.dispatches,
    // agents.summarizeStatus); a manager told to call them fails on its turn.
    let bundle = bundle();
    let mut texts = vec![manager_doctrine()];
    texts.extend(
        bundle["files"]
            .as_object()
            .unwrap()
            .values()
            .map(|body| body.as_str().unwrap()),
    );
    for text in texts {
        for removed in ["list_dispatches", "summarize_agent_status"] {
            assert!(!text.contains(removed), "launch text still names {removed}");
        }
    }
}

/// Save a valid user skill into `home`'s store.
fn save_user_skill(home: &std::path::Path, name: &str, description: &str) {
    let skill = user_skills::clean(name, description, "1. Do the thing.").unwrap();
    user_skills::write(home, &skill, &Provenance::default()).unwrap();
}

#[test]
fn the_skill_writer_is_the_lookouts_alone() {
    let cwd = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let root = bundle_root(home.path());
    let lookout = launch(
        "juno",
        "claude",
        cwd.path(),
        home.path(),
        SkillRole::Lookout,
    );
    let plugin = root.join(LOOKOUT_PLUGIN);
    assert_eq!(
        lookout.skills.args,
        vec!["--plugin-dir".to_string(), plugin.to_string_lossy().into()]
    );
    assert!(plugin.join("skills/skill-writer/SKILL.md").is_file());
    assert!(lookout.text.contains("skill-writer ("));
    // No manager doctrine for the Lookout: it has its own.
    assert!(!lookout.text.contains(manager_doctrine()));
    for role in [SkillRole::Ordinary, SkillRole::Manager] {
        let other = launch("other", "codex", cwd.path(), home.path(), role);
        assert!(!other.text.contains("skill-writer"), "{role:?}");
        assert!(
            !root
                .join(role.plugin())
                .join("skills/skill-writer")
                .exists(),
            "{role:?}"
        );
    }
}

#[test]
fn every_provider_and_role_gets_the_users_skills() {
    let cwd = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    save_user_skill(
        home.path(),
        "release-notes",
        "Draft the release notes from merged work",
    );
    for role in [SkillRole::Ordinary, SkillRole::Manager, SkillRole::Lookout] {
        // Claude: a second --plugin-dir, the user plugin.
        let claude = prepare_skills("claude", cwd.path(), home.path(), role);
        assert_eq!(claude.args.len(), 4, "{role:?}");
        assert_eq!(claude.args[2], "--plugin-dir");
        let plugin = std::path::PathBuf::from(&claude.args[3]);
        assert!(plugin.starts_with(snapshot_root(home.path())));
        assert!(plugin.ends_with(USER_PLUGIN));
        assert!(plugin.join(".claude-plugin/plugin.json").is_file());
        assert!(plugin.join("skills/release-notes/SKILL.md").is_file());
        // Reading either skill folder never asks: one Read rule per plugin.
        // (A rule needs a `/`-rooted path, so a Windows session gets none and
        // asks instead.)
        let role_plugin = std::path::PathBuf::from(&claude.args[1]);
        let expected: Vec<String> = if cfg!(windows) {
            vec![]
        } else {
            vec![
                format!("Read(/{}/**)", role_plugin.display()),
                format!("Read(/{}/**)", plugin.display()),
            ]
        };
        assert_eq!(claude.read_rules, expected, "{role:?}");
        assert!(
            claude
                .instruction
                .contains("The user's own skills load too: release-notes.")
        );
        // Codex and Antigravity: a second skill root.
        for provider in ["codex", "antigravity"] {
            let roots = prepare_skills(provider, cwd.path(), home.path(), role).skill_roots;
            assert_eq!(roots.len(), 2, "{provider} {role:?}");
            assert_eq!(roots[1], plugin.join("skills").to_string_lossy());
        }
        // Others: the instruction line names the file and says when.
        for provider in ["copilot", "opencode", "pi"] {
            let pointer = prepare_skills(provider, cwd.path(), home.path(), role);
            assert!(pointer.args.is_empty() && pointer.skill_roots.is_empty());
            assert!(
                pointer.instruction.contains(&format!(
                    "read {} (Draft the release notes from merged work)",
                    quoted(&plugin.join("skills").join("release-notes").join("SKILL.md"))
                )),
                "{provider} {role:?}: {}",
                pointer.instruction
            );
        }
    }
    // Pi gets only the user's skills, as one skills line.
    let pi = launch("pi", "pi", cwd.path(), home.path(), false);
    assert!(
        pi.text
            .contains("\nWorkspacer provides these skills: the user's own skills: read ")
    );
    // The skills line stays one line, and the launch block's last.
    for provider in ["claude", "codex", "copilot"] {
        let text = launch("one", provider, cwd.path(), home.path(), false).text;
        let last = text.lines().last().unwrap();
        assert!(last.starts_with("Workspacer "), "{provider}");
        assert!(last.contains("release-notes"), "{provider}");
    }
    // Nothing in the project, nothing in a harness root.
    for dir in [".workspacer", ".claude", ".agents"] {
        assert!(!cwd.path().join(dir).exists(), "{dir}");
    }
    assert!(!home.path().join(".claude").exists());
}

#[test]
fn a_malformed_user_skill_never_breaks_a_launch() {
    let cwd = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let store = store_root(home.path());
    for (name, text) in [
        ("broken", "no frontmatter at all"),
        (
            "spawn-agent",
            "---\nname: spawn-agent\ndescription: shadow\n---\nbody",
        ),
        ("Bad Name", "---\nname: Bad Name\ndescription: d\n---\nbody"),
    ] {
        std::fs::create_dir_all(store.join(name)).unwrap();
        std::fs::write(store.join(name).join("SKILL.md"), text).unwrap();
    }
    // Only malformed skills: the launch carries just its role's plugin.
    let claude = prepare_skills("claude", cwd.path(), home.path(), false);
    assert_eq!(claude.args.len(), 2);
    assert!(!claude.instruction.contains("user's own"));
    assert!(!snapshot_root(home.path()).exists());
    // A good one beside them is the only one handed over.
    save_user_skill(home.path(), "good", "d");
    let claude = prepare_skills("claude", cwd.path(), home.path(), false);
    let plugin = std::path::PathBuf::from(&claude.args[3]);
    let names: Vec<_> = std::fs::read_dir(plugin.join("skills"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, ["good"]);
    assert!(!claude.instruction.contains("broken"));
}

#[test]
fn a_skill_folder_allowedtools_would_split_gets_no_read_rule() {
    use workspacer_hub::services::launch::launch_instructions::read_rule;
    assert_eq!(
        read_rule(std::path::Path::new("/home/a/.workspacer/skills")).as_deref(),
        Some("Read(//home/a/.workspacer/skills/**)")
    );
    for odd in ["/home/a b/x", "/home/a,b/x", "/home/a)b/x", "relative/x"] {
        assert_eq!(read_rule(std::path::Path::new(odd)), None, "{odd}");
    }
}
