//! The pop-up terminal: each agent's own interactive shell, opened in the
//! agent's folder on the hub's machine, docked under the conversation or
//! popped out into a window of its own. Hiding it keeps the shell running;
//! reopening the agent's terminal attaches to the same shell and replays its
//! screen. See `wks_native::sessions::terminal`.
use super::*;
use gpui::{AnyElement, FontStyle, FontWeight, Keystroke, Pixels, TextRun, UnderlineStyle};
use std::{cell::RefCell, rc::Rc};
use wks_native::requests::LaunchRequest;
use wks_native::sessions::terminal::{self as term, Status};
use wks_native::topology::federation;

/// Panel height as a share of the window, normal and enlarged.
const PANEL_SHARE: f32 = 0.4;
const PANEL_SHARE_TALL: f32 = 0.72;
/// Wheel lines per notch through scrollback.
const WHEEL_LINES: f32 = 3.;
/// Said of [`term::Terminal::replaced`].
const REPLACED: &str = "The shell that was open here has ended. This is a new one.";

#[derive(Default)]
pub(in crate::ui) struct TerminalUi {
    pub open: bool,
    pub tall: bool,
    /// The terminal the panel shows: the agent whose shell it is, or a saved
    /// command's key ([`term::SavedRun`]).
    pub agent: Option<wks_native::kernel::SessionId>,
    /// While the panel shows a saved command: the session it shows it under.
    pub run_for: Option<wks_native::kernel::SessionId>,
    /// The session whose project's commands are listed beside the live rail.
    pub menu: Option<String>,
    /// The live rail's button for that list, as last painted.
    pub menu_button: Option<gpui::Bounds<Pixels>>,
    /// A terminal asked for on a launch shown ahead of its receipt: started
    /// once the receipt names the session (and the folder it runs in), under
    /// that id. Named by the id shown until then.
    pub deferred: Option<wks_native::kernel::SessionId>,
    views: HashMap<String, Entity<TerminalView>>,
    /// A terminal in its own window, and the agent it belongs to.
    popout: Option<(gpui::WindowHandle<gpui_component::Root>, String)>,
    /// Where the panel keeps room for the grid, in window coordinates, as
    /// last painted; the workspace draws the terminal over it.
    slot: Option<gpui::Bounds<Pixels>>,
    /// The workspace's own top-left corner in the window.
    pub origin: gpui::Point<Pixels>,
}

pub(in crate::ui) struct TerminalView {
    agent: String,
    controller: Controller,
    /// The shell shown and the task running its output through an emulator,
    /// off the UI thread; dropping the task ends it.
    source: Option<Source>,
    /// The screen last taken from it.
    frame: Arc<term::Frame>,
    /// Grid size, rows and columns.
    size: (u16, u16),
    focus: FocusHandle,
    /// Cell width and line height at the current font size.
    cell: (Pixels, Pixels),
    font_size: f32,
    /// Size last sent to the hub.
    sent: (u16, u16),
    error: Option<String>,
    /// Redraws on focus and blur: the panel embeds this view cached, so it
    /// only redraws when notified, and the border and cursor follow focus.
    focus_watch: Option<[gpui::Subscription; 2]>,
    glyphs: Rc<RefCell<GlyphCache>>,
}

struct Source {
    shell: String,
    feed: Arc<term::Feed>,
    _parser: gpui::Task<()>,
}

impl TerminalView {
    fn new(agent: String, controller: Controller, cx: &mut Context<Self>) -> Self {
        Self {
            agent,
            controller,
            source: None,
            frame: Default::default(),
            size: (term::DEFAULT_ROWS, term::DEFAULT_COLS),
            focus: cx.focus_handle(),
            cell: (px(8.), px(17.)),
            font_size: 13.,
            sent: (0, 0),
            error: None,
            focus_watch: None,
            glyphs: Default::default(),
        }
    }

    pub(in crate::ui) fn has_focus(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    pub(in crate::ui) fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    pub(in crate::ui) fn text(&self) -> String {
        self.frame.text.clone()
    }

    fn send(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        // Typing returns to the live screen.
        if let Some(source) = &self.source {
            source.feed.scroll_to_live(&source.shell);
        }
        let result = self
            .controller
            .command(Command::Terminal(term::Command::Input {
                agent: self.agent.clone(),
                bytes,
            }));
        let error = result.err().map(|e| e.to_string());
        // The key itself draws nothing; its echo (and the live screen)
        // arrive as a frame. Redraw only for what this changed here.
        if error != self.error {
            self.error = error;
            cx.notify();
        }
    }

    /// A key while the terminal has focus. `false` leaves it to the app
    /// (its few reserved shortcuts and Quit).
    pub(in crate::ui) fn keystroke(
        &mut self,
        keystroke: &Keystroke,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = &keystroke.modifiers;
        let key = keystroke.key.as_str();
        let paste = (m.control && m.shift && key == "v") || (m.platform && key == "v");
        let copy = (m.control && m.shift && key == "c") || (m.platform && key == "c");
        if paste {
            if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                let bracketed = self.frame.bracketed_paste;
                self.send(term::paste_bytes(&text, bracketed), cx);
            }
            return true;
        }
        if copy {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.text()));
            return true;
        }
        // Reserved for the app: hide the terminal, Quit, open the editor,
        // search the project.
        if (m.control || m.platform) && key == "`"
            || (m.platform && key == "q")
            || (m.control && m.shift && matches!(key, "q" | "e" | "f"))
        {
            return false;
        }
        let application_cursor = self.frame.application_cursor;
        match term::key_bytes(
            key,
            keystroke.key_char.as_deref(),
            m.control,
            m.alt,
            m.shift,
            m.platform,
            application_cursor,
        ) {
            Some(bytes) => {
                self.send(bytes, cx);
                true
            }
            None => !m.platform,
        }
    }

    /// Follow the agent's current shell and take its latest screen.
    fn sync(
        &mut self,
        state: Option<&term::Terminal>,
        feed: &Arc<term::Feed>,
        cx: &mut Context<Self>,
    ) {
        // A shell that ended keeps its last screen. A re-attach to the same
        // one is a reset in the feed, in order with its output.
        if let Some(shell) = state.and_then(|s| s.shell.as_ref())
            && !(self.source.as_ref())
                .is_some_and(|s| s.shell == *shell && Arc::ptr_eq(&s.feed, feed))
        {
            let (rows, cols) = self.size;
            let parser = term::parse(feed.clone(), shell.clone(), rows, cols);
            self.source = Some(Source {
                shell: shell.clone(),
                feed: feed.clone(),
                _parser: cx.background_executor().spawn(parser),
            });
            self.frame = Default::default();
            cx.notify();
        }
        if let Some(source) = &self.source
            && let Some(frame) = source.feed.take_frame(&source.shell)
        {
            self.frame = frame;
            cx.notify();
        }
    }

    /// Fit the grid to the painted area and tell the hub.
    fn fit(&mut self, bounds: gpui::Bounds<Pixels>, cell: (Pixels, Pixels)) {
        self.cell = cell;
        let cols = (f32::from(bounds.size.width) / f32::from(cell.0))
            .floor()
            .max(2.) as u16;
        let rows = (f32::from(bounds.size.height) / f32::from(cell.1))
            .floor()
            .max(1.) as u16;
        if (cols, rows) == self.sent {
            return;
        }
        self.sent = (cols, rows);
        self.size = (rows, cols);
        if let Some(source) = &self.source {
            source.feed.resize(&source.shell, rows, cols);
        }
        let _ = self
            .controller
            .command(Command::Terminal(term::Command::Resize {
                agent: self.agent.clone(),
                cols,
                rows,
            }));
    }

    fn wheel(&mut self, event: &gpui::ScrollWheelEvent, window: &Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(self.cell.1);
        let lines =
            (f32::from(delta.y) / f32::from(self.cell.1) * WHEEL_LINES / 3.).round() as isize;
        if lines == 0 {
            return;
        }
        if self.frame.alternate_screen {
            // Full-screen programs (less, vim) scroll with the arrow keys.
            let key = if lines > 0 { "up" } else { "down" };
            let app = self.frame.application_cursor;
            let mut bytes = vec![];
            for _ in 0..lines.unsigned_abs().min(10) {
                bytes.extend(term::key_bytes(key, None, false, false, false, false, app).unwrap());
            }
            self.send(bytes, cx);
        } else if let Some(source) = &self.source {
            source.feed.scroll_by(&source.shell, lines);
        }
        let _ = window;
    }

    fn color(&self, color: vt100::Color, p: Palette, foreground: bool) -> Option<gpui::Hsla> {
        match color {
            vt100::Color::Default => None,
            vt100::Color::Idx(i) if i < 16 => Some(rgb(ansi(i, p)).into()),
            vt100::Color::Idx(i) => Some(rgb(term::xterm_color(i)).into()),
            vt100::Color::Rgb(r, g, b) => {
                Some(rgb((r as u32) << 16 | (g as u32) << 8 | b as u32).into())
            }
        }
        .or_else(|| foreground.then(|| rgb(p.text).into()))
    }
}

/// ANSI colours from the selected theme: red, green, yellow and blue are its
/// error/success/warning/accent tones and white is its text; the remaining
/// slots use VS Code's terminal palette for the theme's lightness.
fn ansi(index: u8, p: Palette) -> u32 {
    match index & 15 {
        1 | 9 => return p.error,
        2 | 10 => return p.success,
        3 | 11 => return p.warning,
        4 | 12 => return p.accent,
        5 | 13 => return p.busy,
        7 => return p.prose,
        15 => return p.text,
        8 => return p.muted,
        _ => {}
    }
    let light = term::is_light(p.code_block);
    const DARK: [u32; 16] = [
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666,
        0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
    ];
    const LIGHT: [u32; 16] = [
        0x000000, 0xcd3131, 0x00bc00, 0x949800, 0x0451a5, 0xbc05bc, 0x0598bc, 0x555555, 0x666666,
        0xcd3131, 0x14ce14, 0xb5ba00, 0x0451a5, 0xbc05bc, 0x0598bc, 0xa5a5a5,
    ];
    (if light { LIGHT } else { DARK })[index as usize & 15]
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _timer = wks_native::shell::perf::TERMINAL_RENDER.time();
        let family = gpui_component::Theme::global(cx).mono_font_family.clone();
        let p = cx.global::<TerminalPalette>().0;
        let font = gpui::font(family.clone());
        let measure = font.clone();
        let size = px(self.font_size);
        let line = px((self.font_size * 1.35).round());
        if self.focus_watch.is_none() {
            self.focus_watch = Some([
                cx.on_focus(&self.focus, window, |_, _, cx| cx.notify()),
                cx.on_blur(&self.focus, window, |_, _, cx| cx.notify()),
            ]);
        }
        let focused = self.focus.is_focused(window);
        // Resolve colours now; the canvas only places and paints.
        let default_bg: gpui::Hsla = rgb(p.code_block).into();
        let default_fg: gpui::Hsla = rgb(p.text).into();
        let frame = self.frame.clone();
        let colors: Vec<Vec<RunColors>> = frame
            .spans
            .iter()
            .map(|row| {
                row.iter()
                    .map(|span| {
                        let style = span.style;
                        let (fg, bg) = if style.inverse {
                            (
                                self.color(style.bg, p, false).unwrap_or(default_bg),
                                Some(self.color(style.fg, p, true).unwrap_or(default_fg)),
                            )
                        } else {
                            (
                                self.color(style.fg, p, true).unwrap_or(default_fg),
                                self.color(style.bg, p, false),
                            )
                        };
                        RunColors { fg, bg }
                    })
                    .collect()
            })
            .collect();
        // Glyphs are looked up for this font at this size.
        {
            let mut glyphs = self.glyphs.borrow_mut();
            if glyphs.family != family || glyphs.size != size {
                glyphs.family = family.clone();
                glyphs.size = size;
                glyphs.cells.clear();
            }
        }
        let glyphs = self.glyphs.clone();
        let accent: gpui::Hsla = rgb(p.accent).into();
        let view = cx.entity().downgrade();
        div()
            .id("terminal-view")
            .debug_selector(|| "terminal-view".into())
            .key_context("Terminal")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .font_family(family)
            .text_size(size)
            .line_height(line)
            .text_color(rgb(p.text))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus);
                    cx.notify();
                }),
            )
            .on_scroll_wheel(cx.listener(|this, event, window, cx| {
                this.wheel(event, window, cx);
                cx.stop_propagation();
            }))
            .child(
                // The grid is painted directly, a glyph per cell, not laid
                // out as rows of text: nothing is shaped, measured or
                // wrapped again when a key is typed.
                gpui::canvas(
                    move |bounds, window, cx| {
                        let font_id = window.text_system().resolve_font(&measure);
                        let width = window
                            .text_system()
                            .advance(font_id, size, 'M')
                            .map(|s| s.width)
                            .unwrap_or(size * 0.6);
                        let cell = (width, line);
                        cx.defer(move |cx| {
                            let _ = view.update(cx, |this, _| this.fit(bounds, cell));
                        });
                        cell
                    },
                    move |bounds, cell: (Pixels, Pixels), window, cx| {
                        let grid = Grid {
                            origin: bounds.origin,
                            cell,
                            size,
                            font,
                        };
                        grid.paint(&frame.spans, &colors, &mut glyphs.borrow_mut(), window, cx);
                        if let Some((row, col)) = frame.cursor {
                            let area = gpui::Bounds::new(
                                grid.at(row as usize, col),
                                gpui::size(cell.0, cell.1),
                            );
                            window.paint_quad(if focused {
                                gpui::fill(area, accent.opacity(0.55))
                            } else {
                                gpui::outline(area, accent, gpui::BorderStyle::Solid)
                            });
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
    }
}

/// The colours a [`term::Span`] is drawn with.
struct RunColors {
    fg: gpui::Hsla,
    bg: Option<gpui::Hsla>,
}

/// How each character is drawn, found once per font and size and kept for
/// the terminal's life: shaping is by far the most expensive step of
/// drawing text, and a terminal draws the same few characters over and over.
#[derive(Default)]
pub(in crate::ui) struct GlyphCache {
    family: gpui::SharedString,
    size: Pixels,
    cells: HashMap<(term::Glyph, bool, bool), Rc<CellGlyphs>>,
}

/// The shaped form of one cell's text.
struct CellGlyphs {
    /// Baseline below the cell's top, were the line exactly as tall as its
    /// font; the painter centres that in the cell.
    ascent: Pixels,
    descent: Pixels,
    glyphs: Vec<(gpui::FontId, gpui::GlyphId, gpui::Point<Pixels>, bool)>,
}

/// More distinct characters than this and the cache starts over (a binary
/// dumped to the screen must not grow it without bound).
const MAX_CACHED_GLYPHS: usize = 8192;

impl GlyphCache {
    fn get(
        &mut self,
        glyph: &term::Glyph,
        style: term::Style,
        font: &gpui::Font,
        size: Pixels,
        window: &Window,
    ) -> Rc<CellGlyphs> {
        let key = (glyph.clone(), style.bold, style.italic);
        if let Some(found) = self.cells.get(&key) {
            return found.clone();
        }
        let mut font = font.clone();
        if style.bold {
            font.weight = FontWeight::BOLD;
        }
        if style.italic {
            font.style = FontStyle::Italic;
        }
        let mut buffer = [0; 4];
        let text: &str = match glyph {
            term::Glyph::Char(c) => c.encode_utf8(&mut buffer),
            term::Glyph::Cluster(text) => text,
        };
        let layout = window.text_system().layout_line(
            text,
            size,
            &[TextRun {
                len: text.len(),
                font,
                color: gpui::Hsla::default(),
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );
        let shaped = Rc::new(CellGlyphs {
            ascent: layout.ascent,
            descent: layout.descent,
            glyphs: layout
                .runs
                .iter()
                .flat_map(|run| {
                    run.glyphs
                        .iter()
                        .map(|g| (run.font_id, g.id, g.position, g.is_emoji))
                })
                .collect(),
        });
        if self.cells.len() >= MAX_CACHED_GLYPHS {
            self.cells.clear();
        }
        self.cells.insert(key, shaped.clone());
        shaped
    }
}

/// Where the grid is and what it is drawn with.
struct Grid {
    origin: gpui::Point<Pixels>,
    /// Cell width and line height.
    cell: (Pixels, Pixels),
    size: Pixels,
    font: gpui::Font,
}

impl Grid {
    /// The top-left corner of a cell.
    fn at(&self, row: usize, col: u16) -> gpui::Point<Pixels> {
        gpui::point(
            self.origin.x + self.cell.0 * col as f32,
            self.origin.y + self.cell.1 * row as f32,
        )
    }

    /// Cell backgrounds, then each character on its cell, then underlines.
    fn paint(
        &self,
        rows: &[Vec<term::Span>],
        colors: &[Vec<RunColors>],
        glyphs: &mut GlyphCache,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (row, (spans, colors)) in rows.iter().zip(colors).enumerate() {
            for (span, run) in spans.iter().zip(colors) {
                if let Some(bg) = run.bg {
                    window.paint_quad(gpui::fill(
                        gpui::Bounds::new(
                            self.at(row, span.col),
                            gpui::size(self.cell.0 * span.cells as f32, self.cell.1),
                        ),
                        bg,
                    ));
                }
            }
            for (span, run) in spans.iter().zip(colors) {
                for (col, glyph) in &span.glyphs {
                    let shaped = glyphs.get(glyph, span.style, &self.font, self.size, window);
                    // As GPUI places a line of text: the font's own height
                    // centred in the line.
                    let baseline =
                        (self.cell.1 - shaped.ascent - shaped.descent) / 2. + shaped.ascent;
                    let cell = self.at(row, *col);
                    for (font, id, position, emoji) in &shaped.glyphs {
                        let origin =
                            gpui::point(cell.x + position.x, cell.y + baseline + position.y);
                        let _ = if *emoji {
                            window.paint_emoji(origin, *font, *id, self.size)
                        } else {
                            window.paint_glyph(origin, *font, *id, self.size, run.fg)
                        };
                    }
                }
                if span.style.underline {
                    let cell = self.at(row, span.col);
                    window.paint_underline(
                        gpui::point(cell.x, cell.y + self.cell.1 - px(3.)),
                        self.cell.0 * span.cells as f32,
                        &UnderlineStyle {
                            thickness: px(1.),
                            color: Some(run.fg),
                            wavy: false,
                        },
                    );
                }
            }
        }
        let _ = cx;
    }
}

/// The palette terminals draw with (set by the workspace on theme changes).
#[derive(Clone, Copy)]
pub(in crate::ui) struct TerminalPalette(pub Palette);
impl gpui::Global for TerminalPalette {}

impl Workspace {
    /// The selected agent's terminal, focused, or hidden again.
    pub(in crate::ui) fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal.open {
            self.hide_terminal(window, cx);
        } else {
            self.show_terminal(window, cx);
        }
    }

    pub(in crate::ui) fn show_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.selected_session().cloned() else {
            self.extras.notice = "Select a session to open its terminal.".into();
            cx.notify();
            return;
        };
        if self.raise_terminal_popout(session.id.as_str(), cx) {
            return;
        }
        self.leave_docked_terminal(session.id.as_str(), cx);
        self.terminal.open = true;
        self.terminal.agent = Some(session.id.clone());
        self.terminal.run_for = None;
        self.screen = Screen::Conversation;
        self.start_terminal(session.id.as_str(), &session.folder(), cx);
        self.focus_docked_terminal(window, cx);
        cx.notify();
    }

    /// Bring the window `key`'s terminal has to itself to the front; `false`
    /// when it has none.
    pub(in crate::ui) fn raise_terminal_popout(&self, key: &str, cx: &mut App) -> bool {
        let popped = self.terminal.popout.as_ref();
        let Some((handle, _)) = popped.filter(|(_, popped)| popped == key) else {
            return false;
        };
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        true
    }

    /// The panel is about to show `next`: what it showed stops streaming.
    pub(in crate::ui) fn leave_docked_terminal(&mut self, next: &str, cx: &mut Context<Self>) {
        if self.terminal.open
            && let Some(shown) = self.terminal.agent.clone()
            && shown.as_str() != next
            && !self.terminal_popped_out(shown.as_str())
        {
            self.command(
                Command::Terminal(term::Command::Hide {
                    agent: shown.to_string(),
                }),
                cx,
            );
        }
    }

    pub(in crate::ui) fn focus_docked_terminal(&self, window: &mut Window, cx: &App) {
        let shown = self.terminal.agent.as_ref();
        if let Some(view) = shown.and_then(|key| self.terminal.views.get(key.as_str())) {
            view.read(cx).focus(window);
        }
    }

    /// Ask the hub for the agent's shell (an existing one is re-attached).
    pub(in crate::ui) fn start_terminal(&mut self, agent: &str, cwd: &str, cx: &mut Context<Self>) {
        // No shell for a session the hub may not know yet, under an id it
        // may replace: it starts when the launch's receipt arrives.
        if self.defer_terminal(agent) {
            return;
        }
        let (cols, rows) = self.terminal_grid(agent, cx);
        self.command(
            Command::Terminal(term::Command::Open {
                agent: agent.to_owned(),
                cwd: cwd.to_owned(),
                cols,
                rows,
            }),
            cx,
        );
    }

    /// The size of the grid that shows the terminal `key`, made if there is
    /// none yet.
    pub(in crate::ui) fn terminal_grid(&mut self, key: &str, cx: &mut Context<Self>) -> (u16, u16) {
        self.set_terminal_palette(cx);
        let controller = self.controller.clone();
        let view = self
            .terminal
            .views
            .entry(key.to_owned())
            .or_insert_with(|| cx.new(|cx| TerminalView::new(key.to_owned(), controller, cx)));
        Some(view.read(cx).sent)
            .filter(|sent| sent.0 > 0)
            .unwrap_or((term::DEFAULT_COLS, term::DEFAULT_ROWS))
    }

    /// Run a project's saved command in a window of its own terminal, or
    /// show the one it runs in.
    pub(in crate::ui) fn run_project_command(
        &mut self,
        run: term::SavedRun,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = run.key();
        let (cols, rows) = self.terminal_grid(&key, cx);
        self.command(
            Command::Terminal(term::Command::Run {
                agent: key.clone(),
                cols,
                rows,
            }),
            cx,
        );
        if self.raise_terminal_popout(&key, cx) {
            return;
        }
        // One terminal draws in one place.
        let docked = self.terminal.agent.as_ref().map(|key| key.as_str());
        if self.terminal.open && docked == Some(key.as_str()) {
            self.terminal.open = false;
        }
        let title = self.run_title(&run);
        self.open_terminal_window(key, title, window, cx);
    }

    fn run_title(&self, run: &term::SavedRun) -> String {
        format!("{} — {}", run.name, self.project_name(&run.project))
    }

    /// The session's shell and the commands running in its folder, one of
    /// which the panel shows.
    fn render_terminal_tabs(
        &self,
        shown: Option<&term::SavedRun>,
        runs: &[term::SavedRun],
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let tab = |id: String, label: String, on: bool| {
            let selector = id.clone();
            chrome::interactive_control(div().id(SharedString::from(id)), p, true)
                .debug_selector(move || selector)
                .px_2()
                .py(px(2.))
                .max_w(px(160.))
                .truncate()
                .rounded(px(p.control_radius))
                .text_size(px(scale::META))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if on { p.text } else { p.muted }))
                .when(on, |d| d.bg(rgb(p.selected)))
                .hover(|s| s.bg(rgb(p.selected)))
                .child(label)
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .overflow_hidden()
            .child(
                tab(
                    "terminal-tab-shell".into(),
                    "Terminal".into(),
                    shown.is_none(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.show_terminal(window, cx))),
            )
            .children(runs.iter().enumerate().map(|(ix, run)| {
                let on = shown == Some(run);
                let run = run.clone();
                tab(format!("terminal-tab-run-{ix}"), run.name.clone(), on).on_click(
                    cx.listener(move |this, _, window, cx| this.show_run(&run, window, cx)),
                )
            }))
    }

    pub(in crate::ui) fn hide_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.terminal_has_focus(window, cx);
        self.terminal.open = false;
        if let Some(agent) = self.terminal.agent.clone()
            && !self.terminal_popped_out(agent.as_str())
        {
            self.command(
                Command::Terminal(term::Command::Hide {
                    agent: agent.to_string(),
                }),
                cx,
            );
        }
        if focused {
            self.focus_editor(window, cx);
        }
        cx.notify();
    }

    /// Whether `agent` is a launch shown ahead of its receipt; its terminal
    /// is then remembered as wanted and not asked for.
    fn defer_terminal(&mut self, agent: &str) -> bool {
        if let Some(shown) = self.launch_shown(agent).cloned() {
            self.terminal.deferred = Some(shown);
            return true;
        }
        false
    }

    /// `session`, when it is a launch shown ahead of its receipt.
    pub(in crate::ui) fn launch_shown(
        &self,
        session: &str,
    ) -> Option<&wks_native::kernel::SessionId> {
        let launch = &self.view.launch;
        { launch.shown.iter() }
            .chain(launch.setting_up.keys())
            .find(|shown| shown.as_str() == session)
    }

    fn restart_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = self.terminal.agent.clone() else {
            return;
        };
        if self.defer_terminal(agent.as_str()) {
            return;
        }
        let cwd = self
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == agent)
            .map(|s| s.folder())
            .or_else(|| {
                self.view
                    .sessions
                    .terminals
                    .get(agent.as_str())
                    .map(|t| federation::place(agent.as_str(), &t.cwd))
            })
            .unwrap_or_default();
        let (cols, rows) = self
            .terminal
            .views
            .get(agent.as_str())
            .map(|v| v.read(cx).sent)
            .filter(|s| s.0 > 0)
            .unwrap_or((term::DEFAULT_COLS, term::DEFAULT_ROWS));
        self.command(
            Command::Terminal(term::Command::Restart {
                agent: agent.to_string(),
                cwd,
                cols,
                rows,
            }),
            cx,
        );
        if let Some(view) = self.terminal.views.get(agent.as_str()) {
            view.read(cx).focus(window);
        }
    }

    pub(in crate::ui) fn terminal_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.terminal
            .agent
            .as_ref()
            .and_then(|a| self.terminal.views.get(a.as_str()))
            .is_some_and(|v| v.read(cx).has_focus(window))
    }

    /// Keys typed into a focused terminal go to its shell, ahead of every
    /// binding; `true` when the terminal took the key.
    pub(in crate::ui) fn terminal_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.terminal.open || !self.terminal_has_focus(window, cx) {
            return false;
        }
        let Some(view) = self
            .terminal
            .agent
            .as_ref()
            .and_then(|a| self.terminal.views.get(a.as_str()))
            .cloned()
        else {
            return false;
        };
        view.update(cx, |view, cx| view.keystroke(keystroke, cx))
    }

    fn set_terminal_palette(&self, cx: &mut App) {
        cx.set_global(TerminalPalette(self.palette()));
    }

    /// Popouts keep their palette and font metrics current even while the
    /// main terminal panel is hidden (for example while choosing a theme).
    pub(in crate::ui) fn refresh_terminals(&self, cx: &mut App) {
        self.set_terminal_palette(cx);
        for view in self.terminal.views.values() {
            view.update(cx, |_, cx| cx.notify());
        }
        if let Some((window, _)) = &self.terminal.popout {
            let _ = window.update(cx, |_, window, _| window.refresh());
        }
    }

    /// Hand each terminal its latest screen. Runs on the feed's wake and on
    /// every view update (which may change a terminal's attach).
    pub(in crate::ui) fn drain_terminals(&mut self, cx: &mut Context<Self>) {
        let feed = self.view.sessions.terminal_feed.clone();
        for (agent, view) in &self.terminal.views {
            let state = self.view.sessions.terminals.get(agent.as_str());
            view.update(cx, |view, cx| view.sync(state, &feed, cx));
        }
    }

    /// Hand each terminal its latest screen, follow the selected agent, and keep
    /// the remembered shells current.
    pub(in crate::ui) fn sync_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settle_setup_terminal(cx);
        self.adopt_shells(cx);
        self.drain_terminals(cx);
        if self.terminal.menu.as_deref()
            != self.view.sessions.selected.as_ref().map(|id| id.as_str())
        {
            self.terminal.menu = None;
        }
        // A saved command stays for another session in the folder it runs in.
        if self.terminal.run_for.is_some()
            && self.terminal.run_for != self.view.sessions.selected
            && let Some(run) =
                { self.terminal.agent.as_ref() }.and_then(|key| term::SavedRun::of(key.as_str()))
        {
            let same = self
                .selected_session()
                .is_some_and(|s| wks_native::workspace::projects::same_dir(&run.cwd, &s.folder()));
            self.terminal.run_for = self.view.sessions.selected.clone().filter(|_| same);
        }
        // The panel follows the selected agent: its own shell, if it has one.
        let followed = self.terminal.run_for.as_ref();
        if self.terminal.open
            && self.view.sessions.selected.as_ref() != followed.or(self.terminal.agent.as_ref())
        {
            let focused = self.terminal_has_focus(window, cx);
            if let Some(agent) = self.terminal.agent.take()
                && !self.terminal_popped_out(agent.as_str())
            {
                self.command(
                    Command::Terminal(term::Command::Hide {
                        agent: agent.to_string(),
                    }),
                    cx,
                );
            }
            self.terminal.agent = self.view.sessions.selected.clone();
            if let Some(session) = self.selected_session().cloned()
                && self
                    .view
                    .sessions
                    .terminals
                    .get(&session.id)
                    .is_some_and(term::Terminal::running)
            {
                self.start_terminal(session.id.as_str(), &session.folder(), cx);
                if focused && let Some(view) = self.terminal.views.get(session.id.as_str()) {
                    view.read(cx).focus(window);
                }
            }
        }
        // A terminal asked for while its session was only shown as starting:
        // once the launch has its receipt it opens, in the folder the agent
        // runs in, as soon as that session is the one selected (at once,
        // unless the next launch was opened meanwhile). A refused launch has
        // no session to open one for; one sent again with no id keeps it
        // until that receipt. It is let go when the panel is closed or the
        // session is no longer listed.
        let held = self.launch_held.as_ref().map(|(id, _)| id);
        if let Some(wanted) = self.terminal.deferred.clone()
            && self.view.launch.shown.as_ref() != Some(&wanted)
            && !self.view.launch.setting_up.contains_key(&wanted)
            && held != Some(&wanted)
        {
            let listed = self.view.sessions.roster.iter().any(|s| s.id == wanted);
            if !self.terminal.open || !listed {
                self.terminal.deferred = None;
            } else if let Some(session) = self.selected_session().cloned()
                && session.id == wanted
            {
                self.terminal.deferred = None;
                self.terminal.agent = Some(session.id.clone());
                self.terminal.run_for = None;
                self.start_terminal(session.id.as_str(), &session.folder(), cx);
            }
        }
        // Only the panel's terminal and a popped-out one stream. Any other
        // re-attaches (and resets its emulator) before it shows again, so
        // its view, parser and scrollback would only hold memory until then.
        let popped = self
            .terminal
            .popout
            .as_ref()
            .map(|(_, agent)| agent.clone());
        let shown = self.terminal.agent.clone();
        self.terminal.views.retain(|agent, _| {
            shown.as_ref().is_some_and(|s| s == agent) || Some(agent) == popped.as_ref()
        });
        self.sync_shells(cx);
    }

    /// The terminal the docked panel shows a live grid for: the panel is on
    /// screen and its agent has a shell (or one that failed, whose last
    /// screen stays readable).
    fn docked_terminal_view(&self) -> Option<Entity<TerminalView>> {
        if !self.terminal.open
            || self.resting
            || self.new_session
            || self.screen != Screen::Conversation
        {
            return None;
        }
        let agent = self.terminal.agent.as_ref()?;
        let state = self.view.sessions.terminals.get(agent.as_str())?;
        (state.running() || state.status == Status::Failed)
            .then(|| self.terminal.views.get(agent.as_str()).cloned())
            .flatten()
    }

    /// The docked terminal's grid, drawn by the workspace over the room the
    /// panel keeps for it (`TerminalUi::slot`, from the panel's last paint).
    /// Cached: redrawing the workspace reuses the grid unless the terminal
    /// itself changed (output, size, focus, palette).
    pub(in crate::ui) fn render_terminal_overlay(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let view = self.docked_terminal_view()?;
        let slot = self.terminal.slot?;
        Some(
            div()
                .absolute()
                .left(slot.origin.x - self.terminal.origin.x)
                .top(slot.origin.y - self.terminal.origin.y)
                .w(slot.size.width)
                .h(slot.size.height)
                .child(
                    gpui::AnyView::from(view).cached(gpui::StyleRefinement::default().size_full()),
                )
                .into_any_element(),
        )
    }

    /// The docked terminal under the conversation, when open.
    pub(in crate::ui) fn render_terminal_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.terminal.open {
            return None;
        }
        let p = self.palette();
        self.set_terminal_palette(cx);
        let agent = self.terminal.agent.clone()?;
        let session = self
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == agent)
            .cloned();
        let state = self.view.sessions.terminals.get(agent.as_str()).cloned();
        let view = self.terminal.views.get(agent.as_str()).cloned();
        let run = term::SavedRun::of(agent.as_str());
        let runs = self.docked_runs();
        let height = self.chat_size(window).height
            * if self.terminal.tall {
                PANEL_SHARE_TALL
            } else {
                PANEL_SHARE
            };
        let cwd = state
            .as_ref()
            .map(|t| t.cwd.to_string())
            .filter(|c| !c.is_empty())
            .or_else(|| session.as_ref().map(|s| s.cwd.to_string()))
            .unwrap_or_default();
        let (label, tone) = match state.as_ref().map(|t| t.status) {
            None if run.is_some() => ("Starting…", p.muted),
            None => ("No terminal yet", p.muted),
            Some(Status::Starting) => ("Starting…", p.muted),
            Some(Status::Attaching) => ("Connecting…", p.muted),
            // Its shell stays when the command ends.
            Some(Status::Live) if run.is_some() => ("Open", p.success),
            Some(Status::Live) => ("Running", p.success),
            Some(Status::Detached) => ("Running in the background", p.muted),
            Some(Status::Away) => ("Not connected", p.warning),
            Some(Status::Exited) if run.is_some() => ("Ended", p.muted),
            Some(Status::Exited) => ("Shell exited", p.warning),
            Some(Status::Failed) => ("Unavailable", p.error),
        };
        let error = state
            .as_ref()
            .and_then(|t| t.error.clone())
            .or_else(|| view.as_ref().and_then(|v| v.read(cx).error.clone()))
            .or_else(|| state.as_ref()?.replaced.then(|| REPLACED.to_owned()));
        let has_shell = state.as_ref().is_some_and(term::Terminal::running);
        let away = state.as_ref().is_some_and(|t| t.status == Status::Away);
        let can_start = match &run {
            Some(_) => self.can_run_commands(),
            None => self.view.shell.connected && session.is_some(),
        };
        let can_restart = can_start && state.is_some() && !away;
        let title = session
            .as_ref()
            .map(|s| self.session_title(s))
            .unwrap_or_else(|| "Session".into());
        let machine = federation::host_of(agent.as_str()).map(|host| format!("On {host}"));
        // What it is gives way in a narrow chat, so that the buttons stay.
        let about = div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .gap_2()
            .child(
                Icon::new(IconName::SquareTerminal)
                    .flex_shrink_0()
                    .size(px(icon_size::LG))
                    .text_color(rgb(p.accent)),
            )
            .map(|d| {
                if !runs.is_empty() {
                    return d.child(self.render_terminal_tabs(run.as_ref(), &runs, cx));
                }
                d.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(scale::META))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Terminal"),
                )
                .child(
                    div()
                        .min_w_0()
                        .max_w(px(200.))
                        .truncate()
                        .text_size(px(scale::META))
                        .text_color(rgb(p.muted))
                        .child(title),
                )
            })
            .children(machine.map(|machine| {
                div()
                    .debug_selector(|| "terminal-machine".into())
                    .flex_shrink_0()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child(machine)
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_font())
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(cwd.clone()),
            );
        let header = div()
            .flex_shrink_0()
            .h(px(36.))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(about)
            .child(
                div()
                    .debug_selector(|| "terminal-status".into())
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(tone))
                    .child(status_dot(tone))
                    .child(label),
            )
            .child(
                self.icon_button(
                    "terminal-copy",
                    "Copy screen text",
                    IconName::Copy,
                    view.is_some(),
                )
                .when_some(view.clone(), |d, view| {
                    d.on_click(move |_, _, cx| {
                        let text = view.read(cx).text();
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    })
                }),
            )
            .child(
                self.icon_button(
                    "terminal-restart",
                    if run.is_some() {
                        "Stop this command and run it again"
                    } else {
                        "End this shell and start a new one"
                    },
                    IconName::Redo,
                    can_restart,
                )
                .debug_selector(|| "terminal-restart".into())
                .when(can_restart, |d| {
                    d.on_click(cx.listener(|this, _, window, cx| this.restart_terminal(window, cx)))
                }),
            )
            .child(
                self.icon_button(
                    "terminal-popout",
                    "Open in a separate window",
                    IconName::ExternalLink,
                    has_shell,
                )
                .debug_selector(|| "terminal-popout".into())
                .when(has_shell, |d| {
                    d.on_click(cx.listener(|this, _, window, cx| this.pop_out_terminal(window, cx)))
                }),
            )
            .child(
                self.icon_button(
                    "terminal-size",
                    if self.terminal.tall {
                        "Shrink"
                    } else {
                        "Enlarge"
                    },
                    if self.terminal.tall {
                        IconName::Minimize
                    } else {
                        IconName::Maximize
                    },
                    true,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.terminal.tall = !this.terminal.tall;
                    cx.notify();
                })),
            )
            .child(
                self.icon_button(
                    "terminal-close",
                    "Hide terminal (the shell keeps running)",
                    IconName::Close,
                    true,
                )
                .debug_selector(|| "terminal-close".into())
                .on_click(cx.listener(|this, _, window, cx| this.hide_terminal(window, cx))),
            );
        let body: AnyElement = match self.docked_terminal_view() {
            // Room for the grid only: the workspace draws the terminal
            // itself over this place, outside the content this panel is
            // part of, so shell output does not redraw that content.
            Some(_) => div()
                .flex_1()
                .min_h_0()
                .px_2()
                .py_1()
                .bg(rgb(p.code_block))
                .child(div().relative().size_full().child(chrome::measure(
                    cx.entity().downgrade(),
                    |this: &mut Self, bounds, _| {
                        let moved = this.terminal.slot != Some(bounds);
                        this.terminal.slot = Some(bounds);
                        moved
                    },
                )))
                .into_any_element(),
            None => div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .bg(rgb(p.code_block))
                .text_size(px(scale::META))
                .text_color(rgb(p.muted))
                .child(if run.is_some() {
                    if state.is_some() {
                        "This command’s terminal has ended."
                    } else {
                        "Starting…"
                    }
                } else if state.as_ref().is_some_and(|t| t.status == Status::Exited) {
                    "The shell exited. Start a new one in this session’s folder."
                } else {
                    "This session has no terminal yet. Start a shell in its folder, on its machine."
                })
                .when(run.is_none() || state.is_some(), |d| {
                    d.child(
                        self.primary_button(
                            "terminal-start",
                            if run.is_some() {
                                "Run again"
                            } else {
                                "Start terminal"
                            },
                            can_start,
                        )
                        .debug_selector(|| "terminal-start".into())
                        .when(can_start, |d| {
                            d.on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(run) = &run {
                                    this.run_in_chat(run, window, cx);
                                } else if let Some(session) = this.selected_session().cloned() {
                                    this.start_terminal(session.id.as_str(), &session.folder(), cx);
                                    if let Some(view) = this.terminal.views.get(session.id.as_str())
                                    {
                                        view.read(cx).focus(window);
                                    }
                                }
                            }))
                        }),
                    )
                })
                .into_any_element(),
        };
        Some(
            div()
                .id("terminal-panel")
                .debug_selector(|| "terminal-panel".into())
                .flex_shrink_0()
                .h(height)
                .w_full()
                .px_2()
                .pb_2()
                .bg(rgb(p.chat))
                .child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .rounded(px(p.panel_radius))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.surface))
                        .overflow_hidden()
                        .child(header)
                        .when_some(error, |d, error| {
                            d.child(
                                div()
                                    .debug_selector(|| "terminal-error".into())
                                    .px_3()
                                    .py_1()
                                    .text_size(px(scale::CAPTION))
                                    .text_color(rgb(p.warning))
                                    .child(error),
                            )
                        })
                        .child(body),
                )
                .into_any_element(),
        )
    }
}

impl Workspace {
    fn terminal_popped_out(&self, agent: &str) -> bool {
        self.terminal
            .popout
            .as_ref()
            .is_some_and(|(_, popped)| popped == agent)
    }

    /// Move the panel's terminal into a window of its own. The shell keeps
    /// streaming; the panel closes. The window opens after this update (its
    /// first render reads the workspace).
    pub(in crate::ui) fn pop_out_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = self.terminal.agent.clone() else {
            return;
        };
        let Some(view) = self.terminal.views.get(agent.as_str()).cloned() else {
            return;
        };
        self.close_terminal_popout(cx);
        let focused = self.terminal_has_focus(window, cx);
        self.terminal.open = false;
        if focused {
            self.focus_editor(window, cx);
        }
        let title = self
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == agent)
            .map(|s| self.session_title(s))
            .or_else(|| term::SavedRun::of(agent.as_str()).map(|run| self.run_title(&run)))
            .unwrap_or_else(|| "Terminal".into());
        let workspace = cx.entity();
        let main = window.window_handle();
        cx.defer(move |cx| {
            let opened =
                open_terminal_window(workspace.downgrade(), agent.to_string(), view, title, cx);
            let _ = main.update(cx, |_, _, cx| {
                workspace.update(cx, |ws, cx| {
                    match opened {
                        Ok(handle) => ws.terminal.popout = Some((handle, agent.to_string())),
                        Err(error) => {
                            ws.extras.notice = format!("Couldn’t open a terminal window: {error}");
                            ws.terminal.open = true;
                        }
                    }
                    cx.notify();
                })
            });
        });
        cx.notify();
    }

    /// Open a window running `profile`'s provider sign-in (`claude`, or
    /// `codex login`) under that profile's config folder, on the hub's
    /// machine. One terminal per profile: asking again shows the same one,
    /// or starts a fresh one when the last sign-in ended.
    pub(in crate::ui) fn open_sign_in_terminal(
        &mut self,
        profile: &str,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_one_off_terminal(
            term::sign_in_key(profile),
            format!("Sign in — {name}"),
            window,
            cx,
        );
    }

    /// Open a window that installs `provider`'s CLI, or signs in to it, on
    /// the hub's machine. Only ever from a click. Provider setup is checked
    /// again when it ends.
    pub(in crate::ui) fn open_setup_terminal(
        &mut self,
        step: term::SetupStep,
        provider: &Provider,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = provider.label().to_owned();
        let title = match step {
            term::SetupStep::Install => format!("Install {name}"),
            term::SetupStep::SignIn => format!("Sign in — {name}"),
        };
        let key = term::setup_key(step, provider.as_str());
        self.extras.setup_terminal = Some(key.clone());
        self.open_one_off_terminal(key, title, window, cx);
    }

    /// The provider setup terminal ended, or its window closed: read what is
    /// installed again, and after a sign-in, whether it took.
    pub(in crate::ui) fn settle_setup_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.extras.setup_terminal.clone() else {
            return;
        };
        let open =
            self.terminal_popped_out(&key) || self.extras.opening_terminal.as_ref() == Some(&key);
        let state = self.view.sessions.terminals.get(key.as_str());
        if open && state.is_none_or(|t| t.running()) {
            return;
        }
        if !self.view.shell.connected || self.view.loading("setup") {
            return;
        }
        self.extras.setup_terminal = None;
        if let Some((step, provider)) = term::setup_step(&key) {
            self.request(
                LaunchRequest::Setup {
                    provider: Provider::from(provider),
                    check: step == term::SetupStep::SignIn,
                },
                cx,
            );
        }
    }

    /// The window of a terminal that runs one command (see
    /// [`term::one_off`]).
    fn open_one_off_terminal(
        &mut self,
        key: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.terminal_popped_out(&key)
            && let Some((handle, _)) = self.terminal.popout.clone()
        {
            // Its window is still open on a sign-in that finished (or
            // failed): asking again starts a fresh one there.
            let finished = self
                .view
                .sessions
                .terminals
                .get(key.as_str())
                .is_some_and(|t| !t.running());
            if finished {
                let (cols, rows) = self
                    .terminal
                    .views
                    .get(key.as_str())
                    .map(|v| v.read(cx).sent)
                    .filter(|s| s.0 > 0)
                    .unwrap_or((term::DEFAULT_COLS, term::DEFAULT_ROWS));
                self.command(
                    Command::Terminal(term::Command::Restart {
                        agent: key.clone(),
                        cwd: String::new(),
                        cols,
                        rows,
                    }),
                    cx,
                );
            }
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
        let ended = self
            .view
            .sessions
            .terminals
            .get(key.as_str())
            .is_some_and(|t| !t.running());
        if ended {
            self.command(
                Command::Terminal(term::Command::Close { agent: key.clone() }),
                cx,
            );
        }
        self.start_terminal(&key, "", cx);
        self.open_terminal_window(key, title, window, cx);
    }

    /// Give the started terminal `key` the terminal window.
    fn open_terminal_window(
        &mut self,
        key: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.terminal.views.get(key.as_str()).cloned() else {
            return;
        };
        // One terminal window at a time: hand the slot over.
        self.close_terminal_popout(cx);
        let focused = self.terminal_has_focus(window, cx);
        if focused {
            self.focus_editor(window, cx);
        }
        self.extras.opening_terminal = Some(key.clone());
        let workspace = cx.entity();
        let main = window.window_handle();
        cx.defer(move |cx| {
            let opened = open_terminal_window(workspace.downgrade(), key.clone(), view, title, cx);
            let _ = main.update(cx, |_, _, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.extras.opening_terminal = None;
                    match opened {
                        Ok(handle) => ws.terminal.popout = Some((handle, key)),
                        Err(error) => {
                            if term::sign_in_profile(&key).is_none() {
                                ws.extras.notice = format!("Couldn’t open the window: {error}");
                            } else {
                                ws.extras.profiles.sign_in_error =
                                    format!("Couldn’t open the sign-in window: {error}");
                            }
                            ws.release_popped_terminal(key, cx);
                        }
                    }
                    cx.notify();
                })
            });
        });
        cx.notify();
    }

    /// A terminal that left its window: a sign-in one ends, an agent's shell
    /// stops streaming unless the panel shows it.
    fn release_popped_terminal(&mut self, agent: String, cx: &mut Context<Self>) {
        if term::one_off(&agent) {
            self.terminal.views.remove(&agent);
            self.command(Command::Terminal(term::Command::Close { agent }), cx);
        } else if !(self.terminal.open && self.terminal.agent.as_ref().is_some_and(|a| *a == agent))
        {
            self.command(Command::Terminal(term::Command::Hide { agent }), cx);
        }
    }

    /// The terminal window closed: stop streaming unless the panel shows it.
    fn terminal_window_closed(&mut self, id: gpui::WindowId, cx: &mut Context<Self>) {
        let Some((handle, agent)) = self.terminal.popout.clone() else {
            return;
        };
        if handle.window_id() != id {
            return;
        }
        self.terminal.popout = None;
        if term::one_off(&agent) {
            self.release_popped_terminal(agent, cx);
        } else if !(self.terminal.open && self.terminal.agent.as_ref().is_some_and(|a| *a == agent))
        {
            self.command(Command::Terminal(term::Command::Hide { agent }), cx);
        }
        cx.notify();
    }

    /// Bring a popped-out terminal back under the conversation.
    fn dock_terminal(&mut self, id: gpui::WindowId, window: &mut Window, cx: &mut Context<Self>) {
        let Some((handle, agent)) = self.terminal.popout.clone() else {
            return;
        };
        if handle.window_id() != id {
            return;
        }
        self.terminal.popout = None;
        let _ = handle.update(cx, |_, window, _| window.remove_window());
        if !self.view.is_selected(&agent) {
            self.command(Command::Select(agent.as_str().into()), cx);
        }
        self.terminal.open = true;
        self.terminal.agent = Some(agent.as_str().into());
        self.terminal.run_for = None;
        self.screen = Screen::Conversation;
        if let Some(view) = self.terminal.views.get(&agent) {
            view.read(cx).focus(window);
        }
        cx.notify();
    }

    /// Has a window of its own open.
    pub(in crate::ui) fn terminal_in_window(&self) -> bool {
        self.terminal.popout.is_some()
    }

    /// Close a popped-out terminal with its owner (main window closing).
    pub(in crate::ui) fn close_terminal_popout(&mut self, cx: &mut App) {
        if let Some((handle, agent)) = self.terminal.popout.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
            // Nothing shows a sign-in terminal but its window: end it too.
            if term::one_off(&agent) {
                self.terminal.views.remove(&agent);
                let _ = self
                    .controller
                    .command(Command::Terminal(term::Command::Close { agent }));
            } else if !self.terminal.open
                || self.terminal.agent.as_ref().map(|key| key.as_str()) != Some(agent.as_str())
            {
                let _ = self
                    .controller
                    .command(Command::Terminal(term::Command::Hide { agent }));
            }
        }
    }
}

/// The root of a popped-out terminal's window.
struct TerminalWindow {
    workspace: gpui::WeakEntity<Workspace>,
    agent: String,
    title: String,
    view: Entity<TerminalView>,
    _keys: gpui::Subscription,
}

impl Render for TerminalWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.global::<TerminalPalette>().0;
        let (status, cwd, error) = self
            .workspace
            .upgrade()
            .and_then(|ws| {
                ws.read(cx)
                    .view
                    .sessions
                    .terminals
                    .get(self.agent.as_str())
                    .cloned()
            })
            .map(|t| {
                (
                    match t.status {
                        Status::Live if term::SavedRun::of(&self.agent).is_some() => "Open",
                        Status::Live => "Running",
                        Status::Exited if term::one_off(&self.agent) => {
                            "Finished — close this window"
                        }
                        Status::Exited if term::SavedRun::of(&self.agent).is_some() => "Ended",
                        Status::Exited => "Shell exited — dock it to start a new one",
                        Status::Failed => "Unavailable",
                        Status::Starting | Status::Attaching => "Connecting…",
                        Status::Detached => "Detached",
                        Status::Away => "Not connected",
                    },
                    t.cwd,
                    t.error.or_else(|| t.replaced.then(|| REPLACED.to_owned())),
                )
            })
            .unwrap_or(("Connecting…", String::new(), None));
        let id = window.window_handle().window_id();
        div()
            .id("terminal-window")
            .debug_selector(|| "terminal-window".into())
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.surface))
            .text_color(rgb(p.text))
            .font_family(gpui_component::Theme::global(cx).font_family.clone())
            .child(
                div()
                    .h(px(36.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .child(
                        Icon::new(IconName::SquareTerminal)
                            .size(px(icon_size::LG))
                            .text_color(rgb(p.accent)),
                    )
                    .child(
                        div()
                            .text_size(px(scale::META))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title.clone()),
                    )
                    .children(federation::host_of(&self.agent).map(|host| {
                        div()
                            .debug_selector(|| "terminal-window-machine".into())
                            .flex_shrink_0()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.muted))
                            .child(format!("On {host}"))
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font())
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(cwd),
                    )
                    .child(
                        div()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(status),
                    )
                    .when(
                        !term::one_off(&self.agent) && term::SavedRun::of(&self.agent).is_none(),
                        |d| {
                            d.child(
                                div()
                                    .id("terminal-window-dock")
                                    .debug_selector(|| "terminal-window-dock".into())
                                    .px_2()
                                    .py_1()
                                    .rounded(px(p.control_radius))
                                    .text_size(px(scale::META))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(p.selected)))
                                    .child("Dock under the chat")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let workspace = this.workspace.clone();
                                        cx.defer(move |cx| {
                                            let Some(workspace) = workspace.upgrade() else {
                                                return;
                                            };
                                            let Some(main) = workspace.read(cx).main_window else {
                                                return;
                                            };
                                            let _ = main.update(cx, |_, window, cx| {
                                                workspace.update(cx, |ws, cx| {
                                                    ws.dock_terminal(id, window, cx)
                                                })
                                            });
                                        });
                                    })),
                            )
                        },
                    ),
            )
            .children(error.map(|error| {
                div()
                    .debug_selector(|| "terminal-window-error".into())
                    .px_3()
                    .py_1()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.warning))
                    .child(error)
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .py_1()
                    .bg(rgb(p.code_block))
                    .child(self.view.clone()),
            )
    }
}

/// Open the terminal's own window. Keys typed there go to its shell ahead of
/// every binding, as in the docked panel.
fn open_terminal_window(
    workspace: gpui::WeakEntity<Workspace>,
    agent: String,
    view: Entity<TerminalView>,
    title: String,
    cx: &mut App,
) -> anyhow::Result<gpui::WindowHandle<gpui_component::Root>> {
    let bounds = gpui::Bounds::centered(None, gpui::size(px(900.), px(560.)), cx);
    let window_title = format!("{title} — Terminal — Workspacer");
    let handle = cx.open_window(
        gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
            window_min_size: Some(gpui::size(px(360.), px(200.))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(window_title.clone().into()),
                ..Default::default()
            }),
            app_id: Some("workspacer-native".into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title(&window_title);
            window.set_app_id("workspacer-native");
            let own = window.window_handle();
            let keys_view = view.clone();
            let keys = cx.intercept_keystrokes(move |event, window, cx| {
                if window.window_handle() != own || !keys_view.read(cx).has_focus(window) {
                    return;
                }
                if keys_view.update(cx, |view, cx| view.keystroke(&event.keystroke, cx)) {
                    cx.stop_propagation();
                }
            });
            let closing = workspace.clone();
            window.on_window_should_close(cx, move |window, cx| {
                let id = window.window_handle().window_id();
                let workspace = closing.clone();
                cx.defer(move |cx| {
                    if let Some(workspace) = workspace.upgrade() {
                        workspace.update(cx, |ws, cx| ws.terminal_window_closed(id, cx));
                    }
                });
                true
            });
            view.read(cx).focus(window);
            let root = cx.new(|_| TerminalWindow {
                workspace,
                agent,
                title,
                view,
                _keys: keys,
            });
            cx.new(|cx| gpui_component::Root::new(root, window, cx))
        },
    )?;
    Ok(handle)
}

#[cfg(all(test, feature = "ui-tests"))]
impl Workspace {
    pub(in crate::ui) fn terminal_view(&self, agent: &str) -> Option<Entity<TerminalView>> {
        self.terminal.views.get(agent).cloned()
    }
    pub(in crate::ui) fn terminal_popout(
        &self,
    ) -> Option<gpui::WindowHandle<gpui_component::Root>> {
        self.terminal.popout.as_ref().map(|(h, _)| *h)
    }
}
