//! The docked side pane: the files the agent changed.

use super::*;
use crate::changes::{total, Change, ChangedFile, Lines};
use crate::render::{truncate_width, wrap::display_width};

/// The pane docked beside the agent: the agent's own changes.
/// The border says when it has the keys, so `Ctrl-w` is never a guess.
pub(super) fn render_side_pane(f: &mut Frame, area: Rect, app: &App) {
    match app.side.as_ref().map(|p| p.kind) {
        Some(crate::app::SideKind::Changes) => render_changes(f, area, app),
        None => {}
    }
}

/// Files the agent changed, newest turn first.
///
/// What the agent did, not what the work tree looks like now (see
/// [`crate::changes`]).
pub(super) fn render_changes(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let focused = app.side_focused();
    let Some(pane) = app.side_of(crate::app::SideKind::Changes) else {
        return;
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" changes ")
        .title_bottom(Line::from(Span::styled(
            if focused {
                " j/k scroll · ctrl-w back · esc close "
            } else {
                " ctrl-w to focus "
            },
            Style::default().fg(t.dim),
        )))
        .border_style(Style::default().fg(if focused { t.accent } else { t.dim }));

    let Some(fold) = app.folds.get(pane.session_id.as_str()) else {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "open the agent's chat to load its transcript",
                Style::default().fg(t.dim),
            )))
            .block(block),
            area,
        );
        return;
    };

    let w = area.width.saturating_sub(2);
    let mut lines: Vec<Line> = Vec::new();

    let dim = Style::default().fg(t.dim);
    let bold = |color| Style::default().fg(color).add_modifier(Modifier::BOLD);
    let asked = app.changed_files.get(pane.session_id.as_str());
    let answer = asked.and_then(|asked| asked.answer.as_ref());
    let changes = fold.changes(answer);
    let count = changes.count;

    if count == 0 {
        let none = "this agent hasn't changed any files yet";
        lines.push(Line::from(Span::styled(none, dim)));
    } else {
        let files = if count == 1 { "file" } else { "files" };
        lines.push(Line::from(vec![
            Span::styled(format!("{count} {files}"), bold(t.fg)),
            Span::styled("  this session", dim),
        ]));
    }
    if let Some(why) = answer.and_then(|answer| answer.unchecked.as_ref()) {
        let why = format!("commands not checked: {why}");
        let why = truncate_width(why.trim_end_matches([' ', ':']), w as usize);
        lines.push(Line::from(Span::styled(why, dim)));
    }
    let listed = || changes.turns.iter().flat_map(|turn| &turn.files);
    let folder = [
        "~ changed during this turn, no tool named it",
        "~ changed during this turn",
        "~ during this turn",
    ];
    let shared = [
        "~* the same, and other agents work in its folder",
        "~* other agents work there",
        "~* folder shared",
    ];
    let marks = [
        (listed().any(|file| file.folder), folder),
        (listed().any(|file| file.shared), shared),
    ];
    for (_, words) in marks.iter().filter(|(is_there, _)| *is_there) {
        // One row each, or none.
        let words = words.iter().find(|words| words.len() <= w as usize);
        lines.extend(words.map(|words| Line::from(Span::styled(*words, dim))));
    }
    lines.push(Line::raw(""));

    // Grouped by turn, newest first: "what did that last turn touch" is the
    // question, and a flat file list can't answer it.
    let more = |more: u64| Line::from(Span::styled(format!("  … and {more} more"), dim));
    for (i, turn) in changes.turns.iter().enumerate() {
        let (name, color) = match i {
            _ if !turn.is_held => ("earlier".to_owned(), t.dim),
            0 => ("latest turn".to_owned(), t.accent),
            _ => (format!("{i} turns back"), t.dim),
        };
        let mut head = vec![Span::styled(name, bold(color))];
        head.extend(count_spans(
            t,
            total(&turn.files).filter(|_| turn.more == 0),
        ));
        lines.push(Line::from(head));
        lines.extend(turn.files.iter().map(|file| change_row(t, file, w)));
        if turn.more > 0 {
            lines.push(more(turn.more));
        }
        lines.push(Line::raw(""));
    }
    if changes.earlier > 0 {
        lines.push(more(changes.earlier));
    }

    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .scroll((pane.scroll, 0))
            .wrap(ratatui::widgets::Wrap { trim: false }),
        area,
    );
}

/// `  +3 −2`; nothing where nobody knows, or no line changed.
fn count_spans(t: &Theme, lines: Lines) -> Vec<Span<'static>> {
    let Some((added, removed)) = lines.filter(|lines| *lines != (0, 0)) else {
        return Vec::new();
    };
    vec![
        Span::styled(format!("  +{added}"), Style::default().fg(t.ok)),
        Span::styled(format!(" −{removed}"), Style::default().fg(t.bad)),
    ]
}

/// One changed file in one line: what happened to it, its path, whether only
/// the folder shows it, and its lines.
fn change_row(t: &Theme, file: &ChangedFile, width: u16) -> Line<'static> {
    let (kind, color) = match file.change {
        Change::Added => ("A", t.ok),
        Change::Modified => ("M", t.accent),
        Change::Deleted => ("D", t.bad),
        Change::Renamed => ("R", t.accent),
        Change::Unknown => ("·", t.dim),
    };
    let mark = match (file.folder, file.shared) {
        (true, true) => " ~*",
        (true, false) => " ~",
        (false, _) => "",
    };
    let mut counts = count_spans(t, file.lines);
    let taken = counts.iter().map(|span| display_width(&span.content));
    let taken = taken.sum::<usize>();
    let all = (width as usize).saturating_sub(4 + mark.len());
    let mut room = all.saturating_sub(taken);
    if room < 8 {
        // The name matters more.
        counts.clear();
        room = all;
    }

    let path = file.short_path();
    let mut row = vec![
        Span::raw("  "),
        Span::styled(format!("{kind} "), Style::default().fg(color)),
    ];
    // The new name is the one to find it by: the old one gives way.
    let left = room.saturating_sub(display_width(&path) + 3);
    if let Some(old) = file.short_old_path().filter(|_| left >= 4) {
        let old = format!("{} → ", truncate_width(&old, left));
        row.push(Span::styled(old, Style::default().fg(t.dim)));
    }
    row.push(Span::styled(
        truncate_width(&path, room),
        Style::default().fg(t.fg),
    ));
    row.push(Span::styled(mark, Style::default().fg(t.dim)));
    row.extend(counts);
    Line::from(row)
}

// ── footer ────────────────────────────────────────────────────────────────────
