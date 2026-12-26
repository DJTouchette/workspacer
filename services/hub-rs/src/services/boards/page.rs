//! Puts a page together: the design, the heading, and what the agent wrote.
use super::{
    check,
    store::{Board, DAY, Gone, Shot, Why},
};
use regex::Regex;
use std::{fmt::Write as _, sync::LazyLock};

const SCRIPT: &str = include_str!("../../../assets/boards/page.js");
/// The design's own script: none, beside the page's, or the only one that runs.
enum Script<'a> {
    None,
    Any,
    Nonce(&'a str),
}
const SAMPLE: &str = include_str!("../../../assets/boards/sample.html");

/// A phone's screen: narrow, or as tall as one where each point is several
/// pixels (a picture taken as a phone is 780 or 1170 wide).
fn is_phone(shot: &Shot) -> bool {
    let shape = f64::from(shot.height) / f64::from(shot.width.max(1));
    match shot.width {
        0 => false,
        1..=600 => true,
        601..=1320 => (1.7..=2.4).contains(&shape),
        _ => false,
    }
}

pub(super) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn date(at: i64) -> String {
    chrono::DateTime::from_timestamp_millis(at)
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%-d %b %Y, %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// `styles` are the design's, in order. The script is in the head, so that an
/// element the content leaves open cannot swallow it.
fn document(styles: &[String; 3], kind: &str, title: &str, script: Script, main: &str) -> String {
    let title = escape(title);
    let [base, theme, own] = styles;
    let script = match script {
        Script::None => String::new(),
        Script::Any => format!("<script>{SCRIPT}</script>"),
        Script::Nonce(nonce) => format!("<script nonce=\"{nonce}\">{SCRIPT}</script>"),
    };
    format!(
        "<!doctype html>\n<html lang=\"en\" data-kind=\"{kind}\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{title}</title>\n<style>{base}</style>\n<style>{theme}</style>\n<style>{own}</style>\n{script}\n</head>\n<body>\n<main>\n{main}\n</main>\n</body>\n</html>\n"
    )
}

fn heading(title: &str, summary: &str, meta: &str) -> String {
    let mut out = format!("<header class=\"page-head\">\n<h1>{}</h1>\n", escape(title));
    if !summary.is_empty() {
        let _ = writeln!(out, "<p class=\"summary\">{}</p>", escape(summary));
    }
    let _ = write!(out, "<p class=\"meta\">{}</p>\n</header>\n", escape(meta));
    out
}

/// The board as a small picture in the list: only the script with this nonce
/// runs, and it cannot load itself again.
pub(super) fn preview(styles: &[String; 3], board: &Board, content: &str, nonce: &str) -> String {
    static META: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<meta\b").unwrap());
    let content = META.replace_all(content, "<x-meta");
    whole(styles, board, &content, Script::Nonce(nonce))
}

pub(super) fn board(styles: &[String; 3], board: &Board, content: &str) -> String {
    whole(styles, board, content, Script::Any)
}

fn whole(styles: &[String; 3], board: &Board, content: &str, script: Script) -> String {
    let kind = check::label(&board.kind).map_or("report", |_| board.kind.as_str());
    let main = if kind == "prototype" {
        content.to_owned()
    } else {
        let mut meta = check::label(kind).unwrap_or_default().to_owned();
        if !board.agent.is_empty() {
            let _ = write!(meta, " by {}", board.agent);
        }
        let _ = write!(meta, " · {}", date(board.updated_at));
        if board.revision > 1 {
            let _ = write!(meta, " · version {}", board.revision);
        }
        heading(&board.title, &board.summary, &meta) + content
    };
    document(styles, kind, &board.title, script, &tidy(&main))
}

/// In a diff, a changed line is a block and so ends itself: a line break after
/// it would show as an empty line.
fn tidy(html: &str) -> std::borrow::Cow<'_, str> {
    static PRE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<pre\b.*?</pre>").unwrap());
    static AFTER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(</(?:ins|del)>)\r?\n").unwrap());
    PRE.replace_all(html, |pre: &regex::Captures| {
        AFTER.replace_all(&pre[0], "$1").into_owned()
    })
}

/// The content of a page of pictures: under their sections, phones together.
pub(super) fn pictures(shots: &[Shot]) -> String {
    let mut sections: Vec<(&str, Vec<&Shot>)> = Vec::new();
    for shot in shots {
        match sections.iter_mut().find(|(name, _)| *name == shot.section) {
            Some((_, own)) => own.push(shot),
            None => sections.push((&shot.section, vec![shot])),
        }
    }
    let mut out = String::new();
    for (name, shots) in sections {
        out.push_str("<section>\n");
        if !name.is_empty() {
            let _ = writeln!(out, "<h2>{}</h2>", escape(name));
        }
        // The agent's order says which kind comes first.
        let phones_first = is_phone(shots[0]);
        let (phones, wide): (Vec<_>, Vec<_>) = shots.into_iter().partition(|shot| is_phone(shot));
        if let ([phone], [wide]) = (&phones[..], &wide[..]) {
            let (class, pair) = match phones_first {
                true => ("shots phone-first", [*phone, *wide]),
                false => ("shots phone-last", [*wide, *phone]),
            };
            figures(&mut out, class, &pair);
            out.push_str("</section>\n");
            continue;
        }
        let mut groups = [
            (
                if wide.len() == 1 {
                    "shots one"
                } else {
                    "shots"
                },
                wide,
            ),
            ("shots phones", phones),
        ];
        if phones_first {
            groups.reverse();
        }
        for (class, shots) in groups {
            if !shots.is_empty() {
                figures(&mut out, class, &shots);
            }
        }
        out.push_str("</section>\n");
    }
    out
}

fn figures(out: &mut String, class: &str, shots: &[&Shot]) {
    let _ = writeln!(out, "<div class=\"{class}\">");
    for shot in shots {
        let size = match shot.width {
            0 => String::new(),
            width => format!(" width=\"{width}\" height=\"{}\"", shot.height),
        };
        let caption = escape(&shot.caption);
        let _ = write!(
            out,
            "<figure><img src=\"{}\" alt=\"{caption}\"{size}>",
            shot.name
        );
        if !caption.is_empty() {
            let _ = write!(out, "<figcaption>{caption}</figcaption>");
        }
        out.push_str("</figure>\n");
    }
    out.push_str("</div>\n");
}

pub(super) fn sample(styles: &[String; 3]) -> String {
    let head = heading(
        "How boards look",
        "Pages agents make for you wear your Workspacer theme.",
        "A sample",
    );
    document(
        styles,
        "report",
        "How boards look",
        Script::Any,
        &(head + SAMPLE),
    )
}

/// In place of a board that went.
pub(super) fn gone(styles: &[String; 3], gone: &Gone) -> String {
    let (what, more) = match gone.why {
        Why::Expired => (
            "expired",
            "Boards nobody opens or updates expire. How long they stay is in Settings, Integrations, Boards; Keep, in the list of all boards, makes one stay for good.",
        ),
        Why::Room => (
            "was removed to make room",
            "Boards took up too much space, and the ones unused longest went first. Keep, in the list of all boards, makes one stay for good.",
        ),
        Why::Deleted => ("was deleted", "You deleted it from the list of all boards."),
    };
    let title = format!("\u{201c}{}\u{201d} {what}", gone.title);
    let main = heading(&title, "", &date(gone.at))
        + &format!("<p>{more}</p><p>Ask the agent to publish it again if you need it.</p>");
    document(styles, "report", &title, Script::None, &main)
}

fn amount(bytes: u64) -> String {
    match bytes as f64 / 1e6 {
        mega if mega < 0.1 => format!("{} KB", bytes.div_ceil(1000)),
        mega => format!("{mega:.1} MB"),
    }
}

/// When a board goes, in words.
fn left(board: &Board, days: Option<i64>) -> String {
    let Some(days) = days.filter(|_| !board.keep) else {
        return if board.keep {
            "kept"
        } else {
            "does not expire"
        }
        .to_owned();
    };
    let left = board.used_at + days * DAY - chrono::Utc::now().timestamp_millis();
    match (left + DAY - 1).div_euclid(DAY) {
        ..=1 => "expires today".to_owned(),
        n => format!("expires in {n} days"),
    }
}

/// Every board with its size, for the owner: this page can keep, rename and
/// delete them, without a script.
pub(super) fn all(styles: &[String; 3], boards: &[(u64, Board)], days: Option<i64>) -> String {
    let bytes: u64 = boards.iter().map(|(bytes, _)| bytes).sum();
    let mut main = heading(
        "Boards",
        &match days {
            Some(days) => format!(
                "Pages agents made for you. One that nobody opened or updated for {days} days expires, unless you keep it."
            ),
            None => "Pages agents made for you. They do not expire. Past 2 GB in all, the ones unused longest go first, unless you keep them.".to_owned(),
        },
        &match boards.len() {
            0 => "None yet".to_owned(),
            1 => format!("1 board · {}", amount(bytes)),
            n => format!("{n} boards · {}", amount(bytes)),
        },
    );
    if boards.is_empty() {
        main.push_str("<p>Ask any agent for one: \u{201c}show me the screens you changed as a board\u{201d}.</p>");
        return document(styles, "list", "Boards", Script::None, &main);
    }
    main.push_str("<form id=\"many\" class=\"bulk\" method=\"post\" action=\"delete/\"><details><summary>Delete selected</summary><button>Delete the ticked boards for good</button></details><span>Tick boards to delete several at once.</span></form>\n<ul class=\"list\">\n");
    for (bytes, one) in boards {
        let id = &one.id;
        let title = escape(&one.title);
        let summary = match one.summary.as_str() {
            "" => String::new(),
            text => format!("<p>{}</p>", escape(text)),
        };
        let kind = check::label(&one.kind).unwrap_or_default();
        let mut facts = Vec::new();
        match (one.agent.as_str(), one.project.as_str()) {
            ("", "") => {}
            ("", place) => facts.push(format!("In {}", escape(place))),
            (who, "") => facts.push(format!("By {}", escape(who))),
            (who, place) => facts.push(format!("By {} in {}", escape(who), escape(place))),
        }
        facts.extend([date(one.updated_at), amount(*bytes), left(one, days)]);
        let facts = facts.join(" · ");
        let (act, word) = if one.keep {
            ("release", "Stop keeping")
        } else {
            ("keep", "Keep")
        };
        let _ = writeln!(
            main,
            "<li><input type=\"checkbox\" name=\"id\" value=\"{id}\" form=\"many\" aria-label=\"Select {title}\"><a class=\"thumb\" href=\"../{id}/\" tabindex=\"-1\" aria-hidden=\"true\"><iframe src=\"../{id}/?preview\" sandbox=\"allow-scripts\" loading=\"lazy\" scrolling=\"no\" tabindex=\"-1\"></iframe></a><div><h2><a href=\"../{id}/\">{title}</a> <span class=\"badge\">{kind}</span></h2>{summary}<p class=\"muted\">{facts}</p><div class=\"acts\"><form method=\"post\" action=\"{act}/{id}\"><button>{word}</button></form><details name=\"act\"><summary>Rename</summary><form method=\"post\" action=\"rename/{id}\"><input name=\"title\" value=\"{title}\" maxlength=\"120\" required aria-label=\"New name\"><button>Save</button></form></details><details name=\"act\"><summary>Delete</summary><form method=\"post\" action=\"delete/{id}\"><button>Delete for good</button></form></details></div></div></li>",
        );
    }
    main.push_str("</ul>");
    document(styles, "list", "Boards", Script::None, &main)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn shot(name: &str, section: &str, width: u32) -> Shot {
        Shot {
            name: name.into(),
            caption: format!("<{name}>"),
            section: section.into(),
            width,
            height: 800,
        }
    }

    #[test]
    fn pictures_go_under_their_sections_with_phones_together() {
        let html = pictures(&[
            shot("img-a.png", "Checkout", 1280),
            shot("img-b.png", "Profile", 1280),
            shot("img-c.png", "Checkout", 390),
            shot("img-d.png", "Profile", 1280),
        ]);
        let at = |text: &str| {
            html.find(text)
                .unwrap_or_else(|| panic!("{text} in {html}"))
        };
        assert!(at("<h2>Checkout") < at("img-a.png") && at("shots phone-last") < at("img-a.png"));
        assert!(at("img-a.png") < at("img-c.png") && at("img-c.png") < at("<h2>Profile"));
        assert!(html.contains("&lt;img-a.png&gt;") && !html.contains("<img-a"));
        assert!(html.contains("<div class=\"shots\">"));

        // As a phone's browser takes it, and the phone first when it comes first.
        let phone = Shot {
            height: 1688,
            ..shot("img-p.png", "", 780)
        };
        let wide = shot("img-w.png", "", 1280);
        let html = pictures(&[phone.clone(), wide.clone()]);
        assert!(html.contains("shots phone-first"), "{html}");
        let html = pictures(&[phone.clone(), wide, phone]);
        assert!(html.find("shots phones") < html.find("shots one"), "{html}");
    }

    #[test]
    fn a_changed_line_of_a_diff_ends_itself() {
        assert_eq!(
            tidy("<pre>a\n<del>- b</del>\n<ins>+ c</ins>\n  d</pre><p><ins>x</ins>\ny"),
            "<pre>a\n<del>- b</del><ins>+ c</ins>  d</pre><p><ins>x</ins>\ny"
        );
    }

    /// The sample shows what the guides offer, and both are in the stylesheet.
    #[test]
    fn the_guides_name_only_what_the_design_has() {
        let css = super::super::design::BASE;
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/skills/boards");
        let read =
            |path: String| std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let mut texts = vec![("sample".to_owned(), SAMPLE.to_owned())];
        texts.push(("SKILL.md".into(), read(format!("{folder}/SKILL.md"))));
        // `: ` twice on a line is no YAML, and a strict reader then drops the
        // skill.
        for line in texts[1].1.lines().skip(1).take_while(|line| *line != "---") {
            assert_eq!(line.matches(": ").count(), 1, "{line}");
        }
        for (kind, _) in check::KINDS {
            texts.push((
                kind.to_string(),
                read(format!("{folder}/references/{kind}.md")),
            ));
            assert!(
                texts[1].1.contains(&format!("references/{kind}.md")),
                "{kind}"
            );
        }
        assert_eq!(
            std::fs::read_dir(format!("{folder}/references"))
                .unwrap()
                .count(),
            check::KINDS.len()
        );
        let class = regex::Regex::new(r#"class="([\w -]+)""#).unwrap();
        let value = regex::Regex::new(r"var\((--[\w-]+)").unwrap();
        let set = super::super::design::Designs::open("/nowhere".into())
            .styles()
            .concat();
        for (name, text) in &texts {
            for found in class.captures_iter(text) {
                for class in found[1].split_whitespace() {
                    let rule = regex::Regex::new(&format!(r"\.{class}\b")).unwrap();
                    assert!(
                        rule.is_match(css),
                        "{name} uses .{class}, which has no rule"
                    );
                }
            }
            for found in value.captures_iter(text) {
                assert!(
                    set.contains(&format!("{}:", &found[1])),
                    "{name}: {}",
                    &found[1]
                );
            }
            // An example an agent copies must be one the hub takes.
            for example in text.split("```html\n").skip(1) {
                let example = example.split("```").next().unwrap();
                let known: BTreeSet<_> = check::pictures(example);
                let notes = check::content("report", example, &known)
                    .unwrap_or_else(|error| panic!("{name}: {error}"));
                assert_eq!(notes, Vec::<String>::new(), "{name}");
            }
        }
        assert!(
            check::content("report", SAMPLE, &BTreeSet::new())
                .unwrap()
                .is_empty()
        );
    }
}
