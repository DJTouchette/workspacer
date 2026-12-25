//! What an agent sent as an artifact's content: what cannot work is refused
//! with what to do instead, and what only weakens the page comes back as a
//! note.
use anyhow::{Result, bail};
use regex::Regex;
use std::{collections::BTreeSet, sync::LazyLock};

/// What an artifact is for. Each has a guide in the `artifacts` skill
/// (`references/<kind>.md`), which a test holds to this list.
pub(super) const KINDS: &[(&str, &str)] = &[
    ("screenshots", "Screenshots"),
    ("report", "Report"),
    ("comparison", "Comparison"),
    ("plan", "Plan"),
    ("explainer", "Explainer"),
    ("dashboard", "Dashboard"),
    ("review", "Review"),
    ("prototype", "Prototype"),
];

pub(super) fn label(kind: &str) -> Option<&'static str> {
    KINDS.iter().find(|(id, _)| *id == kind).map(|(_, l)| *l)
}

static WHOLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<(!doctype|html|head|body)[\s>]").unwrap());
static REMOTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)<(script|img|iframe|link|source|video|audio|embed|object)\b[^>]*?\b(src|href|data|srcset)\s*=\s*["']?\s*((https?:)?//[^\s"'>]+)"#,
    )
    .unwrap()
});
static IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)@import|url\(\s*["']?\s*(https?:)?//"#).unwrap());
static PICTURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<img\b[^>]*?\bsrc\s*=\s*["']?([\w./~-]+\.(?:png|jpe?g|gif|webp|svg))\b"#)
        .unwrap()
});
static COLOUR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:color|background|fill|stroke|border|shadow)[\w-]*\s*[:=][^;>{}]*?(#[0-9a-f]{3,8}\b|\b(?:rgb|hsl)a?\([^)]*\))",
    )
    .unwrap()
});
static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<h1[\s>]").unwrap());

/// The names of the pictures `html` shows.
pub(super) fn pictures(html: &str) -> BTreeSet<String> {
    PICTURE
        .captures_iter(html)
        .map(|found| found[1].trim_start_matches("./").to_owned())
        .collect()
}

/// Refuse what cannot work, and answer what could be better.
pub(super) fn content(kind: &str, html: &str, known: &BTreeSet<String>) -> Result<Vec<String>> {
    if html.trim().is_empty() {
        bail!("There is no content. Pass html, or path to a file that has it.");
    }
    if let Some(found) = WHOLE.captures(html) {
        bail!(
            "Send only the content, without <{}>: Workspacer adds the page around it, with the title and the user's design.",
            found[1].to_ascii_lowercase()
        );
    }
    if let Some(found) = REMOTE.captures(html) {
        bail!(
            "{} would not load: an artifact has no network. Add a picture with artifact_image and use its name; write a script or style in the content itself.",
            &found[3]
        );
    }
    if IMPORT.is_match(html) {
        bail!("A stylesheet or font from the network would not load: an artifact has no network.");
    }
    if let Some(missing) = pictures(html).iter().find(|name| !known.contains(*name)) {
        bail!(
            "There is no picture {missing}. Add it with artifact_image, and use the name that answers."
        );
    }
    let mut notes = Vec::new();
    if kind == "prototype" {
        return Ok(notes);
    }
    if HEADING.is_match(html) {
        notes.push(
            "The page already shows the title: start with a paragraph or <h2>, not <h1>.".into(),
        );
    }
    if let Some(found) = COLOUR.captures(html) {
        notes.push(format!(
            "{} does not follow the user's theme. Use a colour of the design, such as var(--accent) or var(--muted).",
            &found[1]
        ));
    }
    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(kind: &str, html: &str) -> Result<Vec<String>> {
        content(kind, html, &BTreeSet::from(["img-1a.png".to_owned()]))
    }

    #[test]
    fn what_cannot_work_is_refused_with_what_to_do() {
        for (html, words) in [
            (" ", "no content"),
            ("<!doctype html><p>x", "without <!doctype>"),
            ("<body><p>x", "without <body>"),
            (
                r#"<img alt=x src="https://a.test/x.png">"#,
                "https://a.test/x.png",
            ),
            (
                r#"<script src='//cdn.test/d3.js'></script>"#,
                "//cdn.test/d3.js",
            ),
            (
                r#"<link rel="stylesheet" href="https://fonts.test/a">"#,
                "no network",
            ),
            ("<style>@import 'x';</style>", "no network"),
            (
                "<style>a{background:url(https://a.test/x)}</style>",
                "no network",
            ),
            (r#"<img src="shot.png">"#, "no picture shot.png"),
            (
                r#"<img alt="" src='/home/me/a.jpeg'>"#,
                "no picture /home/me/a.jpeg",
            ),
        ] {
            let error = check("report", html).unwrap_err().to_string();
            assert!(error.contains(words), "{html}: {error}");
        }
    }

    #[test]
    fn ordinary_content_passes_and_weak_content_gets_a_note() {
        for html in [
            r#"<p>See <a href="https://example.com">the docs</a> and &lt;body&gt;.</p>"#,
            r#"<img src="img-1a.png" alt="x"><img src="data:image/png;base64,aa">"#,
            r##"<a href="#abc">x</a><p>Issue #123456, color: red</p>"##,
            r#"<header>x</header><script>el.innerHTML = `<img src="${name}">`</script>"#,
            r#"<i style="background:var(--accent)"></i>"#,
        ] {
            assert_eq!(
                check("report", html).unwrap(),
                Vec::<String>::new(),
                "{html}"
            );
        }
        let html = r#"<h1>Again</h1><p style="color: #ff0000">x</p>"#;
        let notes = check("report", html).unwrap();
        assert!(
            notes[0].contains("<h1>") && notes[1].contains("#ff0000"),
            "{notes:?}"
        );
        assert!(check("prototype", html).unwrap().is_empty());
        assert_eq!(
            check("plan", "<b style='background: rgb(1, 2, 3)'>")
                .unwrap()
                .len(),
            1
        );
    }
}
