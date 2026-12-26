//! The messages Changes and the Pull request page send to the session's agent
//! for the user: update the branch, fix the checks, resolve the conflicts.
use crate::workspace::{
    git::AgainstDefault,
    pull_requests::{Checks, Link},
};

/// How many files or checks a message names.
const NAMED: usize = 20;

fn list(items: impl ExactSizeIterator<Item = String>) -> String {
    let count = items.len();
    let mut lines: Vec<String> = items.take(NAMED).map(|item| format!("- {item}")).collect();
    if count > NAMED {
        lines.push(format!("- and {} more", count - NAMED));
    }
    lines.join("\n")
}

/// "Ask the agent to update from main".
pub fn update_from(base: &AgainstDefault) -> String {
    let AgainstDefault { name, remote, .. } = base;
    format!(
        "Update this branch from {name}: fetch {remote}, then merge {remote}/{name} into it, or \
         rebase if that is how this project works. Commit or stash uncommitted work first, so \
         none of it is lost. Resolve any conflicts so that both sides' changes still work, then \
         run the tests they touch. Tell me what came in and what you had to resolve."
    )
}

/// "Ask the agent to resolve": the working tree's conflicted files.
pub fn resolve_conflicts(paths: &[&str]) -> String {
    format!(
        "There are merge conflicts in this working tree:\n{}\n\nResolve them so that both sides' \
         changes still work, and leave no conflict markers. Stage what you resolved, run the \
         tests it touches, and tell me how you settled each one. If it is not clear which side \
         is right, ask me.",
        list(paths.iter().map(|path| (*path).to_owned()))
    )
}

fn named(link: &Link) -> String {
    match link.title.as_str() {
        "" => format!("pull request {}", link.short()),
        title => format!("pull request {} ({title})", link.short()),
    }
}

/// "Ask to resolve conflicts": the pull request cannot be merged.
pub fn resolve_pull_request(link: &Link) -> String {
    let target = match link.target_branch.as_str() {
        "" => "its target branch",
        target => target,
    };
    format!(
        "{} conflicts with {target}: {}\n\nFetch {target}, bring it into this branch the way this \
         project does (merge or rebase), and resolve the conflicts so that both sides' changes \
         still work. Run the tests they touch, push the branch, and tell me how you settled each \
         one.",
        capitalized(&named(link)),
        link.url
    )
}

/// "Ask to fix checks". `checks` are the pull request's details' own, when
/// they are known: a row says only how many failed.
pub fn fix_checks(link: &Link, checks: Option<&Checks>) -> String {
    let failing = checks.map(|c| c.failing.as_slice()).unwrap_or_default();
    let which = match failing.is_empty() {
        true => ".".to_owned(),
        false => format!(
            ":\n{}",
            list(failing.iter().map(|check| match &check.url {
                Some(url) => format!("{}: {url}", check.name),
                None => check.name.clone(),
            }))
        ),
    };
    format!(
        "Checks are failing on {}: {}\n\nThese failed{which}\n\nRead why, fix the cause rather \
         than the check, run the same checks here where you can, then commit and push. If one \
         fails for a reason this branch did not cause, tell me instead of working around it.",
        named(link),
        link.url
    )
    .replace("These failed.\n\n", "")
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::pull_requests::Link;
    use serde_json::json;

    fn link() -> Link {
        Link::parse(
            &json!({"url":"https://github.com/o/r/pull/7","provider":"github",
            "number":7,"repo":"o/r","title":"Fix login","state":"open",
            "targetBranch":"main"}),
        )
        .unwrap()
    }

    #[test]
    fn a_message_names_what_it_is_about() {
        let update = update_from(&AgainstDefault {
            name: "trunk".into(),
            remote: "upstream".into(),
            behind: 3,
        });
        assert!(update.contains("merge upstream/trunk into it"));
        let resolve = resolve_conflicts(&["a.rs", "b.rs"]);
        assert!(resolve.contains("- a.rs\n- b.rs\n"));
        let conflicts = resolve_pull_request(&link());
        assert!(conflicts.starts_with("Pull request #7 (Fix login) conflicts with main"));
        assert!(conflicts.contains("https://github.com/o/r/pull/7"));
    }

    #[test]
    fn failing_checks_are_named_when_they_are_known() {
        let unknown = fix_checks(&link(), None);
        assert!(!unknown.contains("These failed"), "{unknown}");
        let checks = Checks {
            failing: (0..25)
                .map(|n| crate::workspace::pull_requests::Check {
                    name: format!("check {n}"),
                    url: (n == 0).then(|| "https://ci.example/1".to_owned()),
                })
                .collect(),
            ..link().checks.unwrap_or_default()
        };
        let known = fix_checks(&link(), Some(&checks));
        assert!(known.contains("- check 0: https://ci.example/1\n- check 1\n"));
        assert!(known.contains("- and 5 more"));
    }
}
