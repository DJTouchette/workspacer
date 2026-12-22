use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, Bounds, ClipboardItem, Context, Element, ElementId, Entity,
    EntityId, FocusHandle, GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId,
    InteractiveElement, IntoElement, KeyBinding, LayoutId, ListState, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, RenderOnce, SharedString,
    StyleRefinement, Styled, Timer, Window, div, px,
};
use smol::stream::StreamExt;

use crate::highlighter::HighlightTheme;
use crate::scroll::ScrollableElement;
use crate::text::node::CodeBlock;
use crate::{ActiveTheme, BlockHeights, LazyBlock, StyledExt, v_flex};
use crate::{
    global_state::GlobalState,
    input::{self},
    text::{
        TextViewStyle,
        node::{self, NodeContext},
    },
};

const CONTEXT: &'static str = "TextView";

pub(crate) fn init(cx: &mut App) {
    cx.bind_keys(vec![
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", input::Copy, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-c", input::Copy, Some(CONTEXT)),
    ]);
}

#[derive(IntoElement, Clone)]
struct TextViewElement {
    list_state: Option<ListState>,
    state: Entity<TextViewState>,
}

impl RenderOnce for TextViewElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if self.list_state.is_none()
            && let Some(blocks) = lazy_blocks(&self.state, window, cx)
        {
            return blocks;
        }
        self.state.update(cx, |state, cx| {
            v_flex()
                .size_full()
                .map(|this| match &mut state.parsed_result {
                    Some(Ok(content)) => this.child(content.root_node.render_root(
                        self.list_state.clone(),
                        &content.node_cx,
                        window,
                        cx,
                    )),
                    Some(Err(err)) => this.child(
                        v_flex()
                            .gap_1()
                            .child("Failed to parse content")
                            .child(err.to_string()),
                    ),
                    None => this,
                })
                .into_any_element()
        })
    }
}

/// A view shorter than this is drawn whole: it all shows, or nearly.
const LAZY_FROM: Pixels = px(400.);

/// The view's blocks as a column of [`LazyBlock`]s, for a view that is one
/// item of a `gpui::list` (Workspacer patch): those off screen are not built.
/// `None` elsewhere. While text is selected every block is built, since
/// each one works out its own part of the selection as it paints.
fn lazy_blocks(
    state: &Entity<TextViewState>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let read = state.read(cx);
    let Some(Ok(content)) = &read.parsed_result else {
        return None;
    };
    let count = content.root_node.blocks().len();
    if count == 0 || !read.heights.begin(count, window, cx) {
        return None;
    }
    let lazy = read.bounds.size.height > LAZY_FROM && !read.is_selecting && !read.has_selection();
    let heights = read.heights.clone();
    let blocks = (0..count).map(|ix| {
        let state = state.clone();
        LazyBlock::new(ix, heights.clone(), lazy, move |window, cx| {
            state.update(cx, |state, cx| match &state.parsed_result {
                Some(Ok(content)) => {
                    content
                        .root_node
                        .render_root_block(ix, &content.node_cx, window, cx)
                }
                _ => div().into_any_element(),
            })
        })
    });
    Some(
        v_flex()
            .size_full()
            .child(div().id("div").children(blocks))
            .into_any_element(),
    )
}

/// Application handle to a [`TextView`]'s parsed blocks and, in
/// `scrollable` mode, its virtual list: keyboard scrolling and heading links
/// for a document reader (workspacer patch).
#[derive(Clone)]
pub struct TextViewHandle(Entity<TextViewState>);

impl TextViewHandle {
    /// Whether the content has been parsed at least once.
    pub fn parsed(&self, cx: &App) -> bool {
        matches!(self.0.read(cx).parsed_result, Some(Ok(_)))
    }

    /// How many blocks the `scrollable` list currently holds. It is sized to
    /// the parsed content by the first render after a parse, so a scroll
    /// requested before then would be dropped (Workspacer patch).
    pub fn block_count(&self, cx: &App) -> usize {
        self.0.read(cx).list_state.item_count()
    }

    /// `(block index, level, plain text)` of every top-level heading. In
    /// `scrollable` mode a block index is its list item.
    pub fn headings(&self, cx: &App) -> Vec<(usize, u8, String)> {
        let Some(Ok(content)) = &self.0.read(cx).parsed_result else {
            return vec![];
        };
        let node::Node::Root { children } = &content.root_node else {
            return vec![];
        };
        children
            .iter()
            .enumerate()
            .filter_map(|(ix, node)| node.heading().map(|(level, text)| (ix, level, text)))
            .collect()
    }

    /// The kind of every top-level block (see `Node::kind_name`).
    pub fn block_kinds(&self, cx: &App) -> Vec<&'static str> {
        match &self.0.read(cx).parsed_result {
            Some(Ok(content)) => match &content.root_node {
                node::Node::Root { children } => children.iter().map(|n| n.kind_name()).collect(),
                other => vec![other.kind_name()],
            },
            _ => vec![],
        }
    }

    /// Put block `ix` at the top of a `scrollable` view.
    pub fn scroll_to_block(&self, ix: usize, cx: &App) {
        self.0.read(cx).list_state.scroll_to(gpui::ListOffset {
            item_ix: ix,
            offset_in_item: px(0.),
        });
    }

    /// Scroll a `scrollable` view by `distance` (positive is down).
    pub fn scroll_by(&self, distance: Pixels, cx: &App) {
        self.0.read(cx).list_state.scroll_by(distance);
    }

    /// The first visible block and how far into it the view is scrolled.
    pub fn scroll_top(&self, cx: &App) -> (usize, Pixels) {
        let top = self.0.read(cx).list_state.logical_scroll_top();
        (top.item_ix, top.offset_in_item)
    }

    /// Height of the visible area of a `scrollable` view.
    pub fn viewport_height(&self, cx: &App) -> Pixels {
        self.viewport_bounds(cx).size.height
    }

    /// Window bounds of the visible area of a `scrollable` view.
    pub fn viewport_bounds(&self, cx: &App) -> Bounds<Pixels> {
        self.0.read(cx).list_state.viewport_bounds()
    }

    /// The view's own focus handle (it receives focus when clicked).
    pub fn focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        self.0.read(cx).focus_handle.clone()
    }
}

thread_local! {
    static PARSED_DRAWING: Cell<usize> = const { Cell::new(0) };
}

/// How many texts this thread has parsed while drawing, which holds up the
/// frame, rather than in the background. For tests (Workspacer patch).
pub fn parsed_while_drawing() -> usize {
    PARSED_DRAWING.get()
}

/// Views kept after they leave the window (Workspacer patch), oldest first.
/// GPUI drops an element's state the first frame it is not drawn, so a chat
/// row that scrolled off, or a conversation switched away from, had its text
/// parsed and highlighted again, on the UI thread, when it came back.
#[derive(Clone, Default)]
struct Retained(Rc<RefCell<VecDeque<Kept>>>);
impl gpui::Global for Retained {}

struct Kept {
    key: (TextViewType, ElementId),
    bytes: usize,
    state: Entity<TextViewState>,
}

/// How many views, and how much source text, are kept. A parsed code block
/// takes many times its text, so the text is bounded well below what a
/// conversation holds.
const MAX_RETAINED: usize = 64;
const MAX_RETAINED_BYTES: usize = 512 * 1024;

/// A view's state while it is drawn; dropped, it becomes a [`Kept`] one.
struct Shown {
    key: (TextViewType, ElementId),
    bytes: Cell<usize>,
    state: Entity<TextViewState>,
    retained: Retained,
}

impl Drop for Shown {
    fn drop(&mut self) {
        let mut kept = self.retained.0.borrow_mut();
        kept.push_back(Kept {
            key: self.key.clone(),
            bytes: self.bytes.get(),
            state: self.state.clone(),
        });
        let mut bytes = kept.iter().map(|k| k.bytes).sum::<usize>();
        while kept.len() > MAX_RETAINED || bytes > MAX_RETAINED_BYTES {
            bytes -= kept.pop_front().map_or(0, |k| k.bytes);
        }
    }
}

/// The state of view `id`: the one it was drawn with last frame, else one
/// kept from when it was last drawn if that was parsed from this very text,
/// else a new one.
fn retained_state(
    type_: TextViewType,
    id: &ElementId,
    text: &SharedString,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TextViewState> {
    let retained = cx.default_global::<Retained>().clone();
    let key = SharedString::from(format!("{id}/state"));
    let shown = window.use_keyed_state(key, cx, |_, cx| {
        let key = (type_, id.clone());
        let found = {
            let mut kept = retained.0.borrow_mut();
            let ix = kept.iter().rposition(|k| k.key == key);
            ix.and_then(|ix| kept.remove(ix))
        };
        let state = found
            .map(|kept| kept.state)
            .filter(|state| {
                let state = state.read(cx);
                // A scrollable document starts again from its top.
                !state.scrollable
                    && state.parsed_text == *text
                    && matches!(state.parsed_result, Some(Ok(_)))
            })
            .unwrap_or_else(|| cx.new(TextViewState::new));
        state.update(cx, |state, _| state.clear_selection());
        Shown {
            key,
            bytes: Cell::new(0),
            state,
            retained: retained.clone(),
        }
    });
    let shown = shown.read(cx);
    shown.bytes.set(text.len());
    shown.state.clone()
}

/// Type for code block actions generator function.
pub(crate) type CodeBlockActionsFn =
    dyn Fn(&CodeBlock, &mut Window, &mut App) -> AnyElement + Send + Sync;

/// A text view that can render Markdown or HTML.
///
/// ## Goals
///
/// - Provide a rich text rendering component for such as Markdown or HTML,
/// used to display rich text in GPUI application (e.g., Help messages, Release notes)
/// - Support Markdown GFM and HTML (Simple HTML like Safari Reader Mode) for showing most common used markups.
/// - Support Heading, Paragraph, Bold, Italic, StrikeThrough, Code, Link, Image, Blockquote, List, Table, HorizontalRule, CodeBlock ...
///
/// ## Not Goals
///
/// - Customization of the complex style (some simple styles will be supported)
/// - As a Markdown editor or viewer (If you want to like this, you must fork your version).
/// - As a HTML viewer, we not support CSS, we only support basic HTML tags for used to as a content reader.
///
/// See also [`MarkdownElement`], [`HtmlElement`]
#[derive(Clone)]
pub struct TextView {
    id: ElementId,
    init_state: Option<InitState>,
    raw: SharedString,
    state: Entity<TextViewState>,
    /// The style given, when the state was already parsed with one.
    new_style: Option<TextViewStyle>,
    style: StyleRefinement,
    selectable: bool,
    scrollable: bool,
    code_block_actions: Option<Arc<CodeBlockActionsFn>>,
    on_selection: Option<Arc<super::SelectionFn>>,
}

#[derive(PartialEq)]
pub(crate) struct ParsedContent {
    pub(crate) root_node: node::Node,
    pub(crate) node_cx: node::NodeContext,
}

/// The type of the text view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextViewType {
    /// Markdown view
    Markdown,
    /// HTML view
    Html,
}

/// The text a parse was of, and what it came to.
type Parsed = (SharedString, Result<ParsedContent, SharedString>);

enum Update {
    Text(SharedString),
    Style(Box<TextViewStyle>),
}

struct UpdateFuture {
    type_: TextViewType,
    highlight_theme: Arc<HighlightTheme>,
    current_style: TextViewStyle,
    current_text: SharedString,
    timer: Timer,
    /// A reparse is scheduled. Further updates ride along instead of pushing
    /// it back, so text streamed faster than `delay` still repaints.
    armed: bool,
    /// How long the last parse took.
    took: Duration,
    rx: Pin<Box<smol::channel::Receiver<Update>>>,
    tx_result: smol::channel::Sender<Parsed>,
    /// The least time between two parses; a parse that took longer than a
    /// quarter of it waits four times what it took, so a long reply that
    /// streams costs a bounded share of a core.
    delay: Duration,
    code_block_actions: Option<Arc<CodeBlockActionsFn>>,
}

impl UpdateFuture {
    #[allow(clippy::too_many_arguments)]
    fn new(
        type_: TextViewType,
        style: TextViewStyle,
        text: SharedString,
        highlight_theme: Arc<HighlightTheme>,
        rx: smol::channel::Receiver<Update>,
        tx_result: smol::channel::Sender<Parsed>,
        delay: Duration,
        code_block_actions: Option<Arc<CodeBlockActionsFn>>,
    ) -> Self {
        Self {
            type_,
            highlight_theme,
            current_style: style,
            current_text: text,
            timer: Timer::never(),
            armed: false,
            took: Duration::ZERO,
            rx: Box::pin(rx),
            tx_result,
            delay,
            code_block_actions,
        }
    }
}

impl Future for UpdateFuture {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<Self::Output> {
        loop {
            match self.rx.poll_next(cx) {
                Poll::Ready(Some(update)) => {
                    let changed = match update {
                        Update::Text(text) if self.current_text != text => {
                            self.current_text = text;
                            true
                        }
                        Update::Style(style) if self.current_style != *style => {
                            // Re-highlight fenced code with the new theme; the
                            // init-time theme would otherwise outlive a switch.
                            self.highlight_theme = style.highlight_theme.clone();
                            self.current_style = *style;
                            true
                        }
                        _ => false,
                    };
                    // Throttle, not debounce: re-arming on every update starved
                    // a streaming reply until the provider paused.
                    if changed && !self.armed {
                        let delay = self.delay.max(self.took * 4);
                        self.timer.set_after(delay);
                        self.armed = true;
                    }
                    continue;
                }
                Poll::Ready(None) => return Poll::Ready(()),
                Poll::Pending => {}
            }

            match self.timer.poll_next(cx) {
                Poll::Ready(Some(_)) => {
                    self.armed = false;
                    let started = std::time::Instant::now();
                    let res = parse_content(
                        self.type_,
                        &self.current_text,
                        self.current_style.clone(),
                        &self.highlight_theme,
                        &self.code_block_actions.clone(),
                    );
                    self.took = started.elapsed();
                    let text = self.current_text.clone();
                    _ = self.tx_result.try_send((text, res));
                    continue;
                }
                Poll::Ready(None) | Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[derive(Clone)]
enum InitState {
    Initializing {
        type_: TextViewType,
        text: SharedString,
        style: Box<TextViewStyle>,
        highlight_theme: Arc<HighlightTheme>,
    },
    Initialized {
        tx: smol::channel::Sender<Update>,
    },
}

pub(crate) struct TextViewState {
    parent_entity: Option<EntityId>,
    tx: Option<smol::channel::Sender<Update>>,
    /// The text last sent through `tx`: an unchanged render sends nothing.
    sent: Option<SharedString>,
    /// The style last sent through `tx`, likewise.
    sent_style: Option<TextViewStyle>,
    /// What `parsed_result` was parsed from.
    parsed_text: SharedString,
    parsed_result: Option<Result<ParsedContent, SharedString>>,
    /// The heights of the root's blocks as last laid out.
    heights: BlockHeights,
    scrollable: bool,
    focus_handle: Option<FocusHandle>,
    /// The bounds of the text view
    bounds: Bounds<Pixels>,
    /// The local (in TextView) position of the selection.
    selection_positions: (Option<Point<Pixels>>, Option<Point<Pixels>>),
    /// Is current in selection.
    is_selecting: bool,
    is_selectable: bool,
    list_state: ListState,
}

impl TextViewState {
    fn new(cx: &mut Context<TextViewState>) -> Self {
        let focus_handle = cx.focus_handle();
        Self {
            parent_entity: None,
            tx: None,
            sent: None,
            sent_style: None,
            parsed_text: SharedString::default(),
            parsed_result: None,
            heights: BlockHeights::default(),
            scrollable: false,
            focus_handle: Some(focus_handle),
            bounds: Bounds::default(),
            selection_positions: (None, None),
            is_selecting: false,
            is_selectable: false,
            list_state: ListState::new(0, gpui::ListAlignment::Top, px(1000.)),
        }
    }
}

impl TextViewState {
    /// Take in a parse. Blocks before the first that changed keep their
    /// heights: a streaming reply re-measures only its end.
    fn parsed(&mut self, (text, parsed): Parsed) {
        let kept = match (&self.parsed_result, &parsed) {
            (Some(Ok(old)), Ok(new)) if old.node_cx == new.node_cx => {
                let (old, new) = (old.root_node.blocks(), new.root_node.blocks());
                let same = old.iter().zip(new).take_while(|(a, b)| a == b).count();
                // The last block has no gap under it.
                match old.len() == new.len() {
                    true => same,
                    false => same.min(old.len().min(new.len()).saturating_sub(1)),
                }
            }
            _ => 0,
        };
        self.heights.keep(kept);
        self.parsed_text = text;
        self.parsed_result = Some(parsed);
    }

    /// Hand `text` to the parser, unless it was the last thing handed.
    fn send_text(&mut self, text: &SharedString) {
        if let Some(tx) = &self.tx
            && self.sent.as_ref() != Some(text)
            && tx.try_send(Update::Text(text.clone())).is_ok()
        {
            self.sent = Some(text.clone());
        }
    }

    /// Hand `style` to the parser, unless it was the last thing handed.
    fn send_style(&mut self, style: TextViewStyle) {
        if let Some(tx) = &self.tx
            && self.sent_style.as_ref() != Some(&style)
            && tx.try_send(Update::Style(Box::new(style.clone()))).is_ok()
        {
            self.sent_style = Some(style);
        }
    }

    /// Save bounds and unselect if bounds changed.
    fn update_bounds(&mut self, bounds: Bounds<Pixels>) {
        if self.bounds.size != bounds.size {
            self.clear_selection();
        }
        self.bounds = bounds;
    }

    fn clear_selection(&mut self) {
        self.selection_positions = (None, None);
        self.is_selecting = false;
    }

    fn start_selection(&mut self, pos: Point<Pixels>) {
        let pos = pos - self.bounds.origin;
        self.selection_positions = (Some(pos), Some(pos));
        self.is_selecting = true;
    }

    fn update_selection(&mut self, pos: Point<Pixels>) {
        let pos = pos - self.bounds.origin;
        if let (Some(start), Some(_)) = self.selection_positions {
            self.selection_positions = (Some(start), Some(pos))
        }
    }

    fn end_selection(&mut self) {
        self.is_selecting = false;
    }

    pub(crate) fn has_selection(&self) -> bool {
        if let (Some(start), Some(end)) = self.selection_positions {
            start != end
        } else {
            false
        }
    }

    pub(crate) fn is_selectable(&self) -> bool {
        self.is_selectable
    }

    /// Where the selection drag started and where the pointer is, in
    /// window coordinates (workspacer: replaces the rectangle between
    /// them, which lost the drag's direction).
    pub(crate) fn selection_points(&self) -> Option<(Point<Pixels>, Point<Pixels>)> {
        selection_points(
            self.selection_positions.0,
            self.selection_positions.1,
            self.bounds,
        )
    }

    fn selection_text(&self) -> Option<String> {
        Some(
            self.parsed_result
                .as_ref()?
                .as_ref()
                .ok()?
                .root_node
                .selected_text()
                .replace(super::format::markdown::INLINE_CODE_MARGIN, ""),
        )
    }
}

#[derive(IntoElement, Clone)]
pub enum Text {
    String(SharedString),
    TextView(Box<TextView>),
}

impl From<SharedString> for Text {
    fn from(s: SharedString) -> Self {
        Self::String(s)
    }
}

impl From<&str> for Text {
    fn from(s: &str) -> Self {
        Self::String(SharedString::from(s.to_string()))
    }
}

impl From<String> for Text {
    fn from(s: String) -> Self {
        Self::String(s.into())
    }
}

impl From<TextView> for Text {
    fn from(e: TextView) -> Self {
        Self::TextView(Box::new(e))
    }
}

impl Text {
    /// Set the style for [`TextView`].
    ///
    /// Do nothing if this is `String`.
    pub fn style(self, style: TextViewStyle) -> Self {
        match self {
            Self::String(s) => Self::String(s),
            Self::TextView(e) => Self::TextView(Box::new(e.style(style))),
        }
    }

    /// Get the str
    pub fn as_str(&self) -> &str {
        match self {
            Self::String(s) => s.as_str(),
            Self::TextView(view) => view.raw.as_str(),
        }
    }
}

impl RenderOnce for Text {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        match self {
            Self::String(s) => s.into_any_element(),
            Self::TextView(e) => e.into_any_element(),
        }
    }
}

impl Styled for TextView {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl TextView {
    fn create_init_state(
        type_: TextViewType,
        text: &SharedString,
        highlight_theme: &Arc<HighlightTheme>,
        state: &Entity<TextViewState>,
        cx: &mut App,
    ) -> InitState {
        let state = state.read(cx);
        if let Some(tx) = &state.tx {
            InitState::Initialized { tx: tx.clone() }
        } else {
            InitState::Initializing {
                type_,
                text: text.clone(),
                style: Default::default(),
                highlight_theme: highlight_theme.clone(),
            }
        }
    }

    /// Create a new markdown text view.
    pub fn markdown(
        id: impl Into<ElementId>,
        markdown: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let id: ElementId = id.into();
        let markdown = markdown.into();
        let highlight_theme = cx.theme().highlight_theme.clone();
        let state = retained_state(TextViewType::Markdown, &id, &markdown, window, cx);
        let init_state = Self::create_init_state(
            TextViewType::Markdown,
            &markdown,
            &highlight_theme,
            &state,
            cx,
        );
        state.update(cx, |state, _| state.send_text(&markdown));
        Self {
            id,
            init_state: Some(init_state),
            raw: markdown.clone(),
            style: StyleRefinement::default(),
            state,
            new_style: None,
            selectable: false,
            scrollable: false,
            code_block_actions: None,
            on_selection: None,
        }
    }

    /// Create a new html text view.
    pub fn html(
        id: impl Into<ElementId>,
        html: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let id: ElementId = id.into();
        let html = html.into();
        let highlight_theme = cx.theme().highlight_theme.clone();
        let state = retained_state(TextViewType::Html, &id, &html, window, cx);
        let init_state =
            Self::create_init_state(TextViewType::Html, &html, &highlight_theme, &state, cx);
        state.update(cx, |state, _| state.send_text(&html));
        Self {
            id,
            init_state: Some(init_state),
            style: StyleRefinement::default(),
            state,
            new_style: None,
            raw: html,
            selectable: false,
            scrollable: false,
            code_block_actions: None,
            on_selection: None,
        }
    }

    /// Set the source text of the text view.
    pub fn text(mut self, raw: impl Into<SharedString>) -> Self {
        let raw: SharedString = raw.into();
        if let Some(init_state) = &mut self.init_state {
            match init_state {
                InitState::Initializing { text, .. } => *text = raw.clone(),
                InitState::Initialized { tx } => {
                    let _ = tx.try_send(Update::Text(raw.clone()));
                }
            }
        }
        self.raw = raw;
        self
    }

    /// Set [`TextViewStyle`].
    pub fn style(mut self, style: TextViewStyle) -> Self {
        if let Some(init_state) = &mut self.init_state {
            match init_state {
                InitState::Initializing { style: s, .. } => **s = style,
                // Sent as it is laid out, if it changed.
                InitState::Initialized { .. } => self.new_style = Some(style),
            }
        }
        self
    }

    /// Handle for application scrolling and heading lookup (workspacer patch).
    pub fn handle(&self) -> TextViewHandle {
        TextViewHandle(self.state.clone())
    }

    /// Set the text view to be selectable, default is false.
    pub fn selectable(mut self, selectable: bool) -> Self {
        self.selectable = selectable;
        self
    }

    /// Report this view's selection to the application (Workspacer patch):
    /// see [`SelectionFn`](super::SelectionFn). Only a selectable view reports.
    pub fn on_selection<F>(mut self, f: F) -> Self
    where
        F: Fn(Option<&str>, Point<Pixels>, &mut Window, &mut App) + Send + Sync + 'static,
    {
        self.on_selection = Some(Arc::new(f));
        self
    }

    /// Set the text view to be scrollable, default is false.
    ///
    /// ## If true for `scrollable`
    ///
    /// The `scrollable` mode used for large content,
    /// will show scrollbar, but requires the parent to have a fixed height,
    /// and use [`gpui::list`] to render the content in a virtualized way.
    ///
    /// ## If false to fit content
    ///
    /// The TextView will expand to fit all content, no scrollbar.
    /// This mode is suitable for small content, such as a few lines of text, a label, etc.
    pub fn scrollable(mut self, scrollable: bool) -> Self {
        self.scrollable = scrollable;
        self
    }

    fn on_action_copy(state: &Entity<TextViewState>, cx: &mut App) {
        let Some(selected_text) = state.read(cx).selection_text() else {
            return;
        };

        cx.write_to_clipboard(ClipboardItem::new_string(selected_text.trim().to_string()));
    }

    /// Set custom block actions for code blocks.
    ///
    /// The closure receives the [`CodeBlock`],
    /// and returns an element to display.
    pub fn code_block_actions<F, E>(mut self, f: F) -> Self
    where
        F: Fn(&CodeBlock, &mut Window, &mut App) -> E + Send + Sync + 'static,
        E: IntoElement,
    {
        self.code_block_actions = Some(Arc::new(move |code_block, window, cx| {
            f(&code_block, window, cx).into_any_element()
        }));
        self
    }
}

impl IntoElement for TextView {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextView {
    type RequestLayoutState = AnyElement;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let (scrollable, new_style) = (self.scrollable, self.new_style.take());
        self.state.update(cx, |state, _| {
            state.scrollable = scrollable;
            if let Some(style) = new_style {
                state.send_style(style);
            }
        });
        if let Some(InitState::Initializing {
            type_,
            text,
            style,
            highlight_theme,
        }) = self.init_state.take()
        {
            let style = *style;
            let highlight_theme = highlight_theme.clone();
            let code_block_actions = self.code_block_actions.clone();
            let (tx, rx) = smol::channel::unbounded::<Update>();
            let (tx_result, rx_result) =
                smol::channel::unbounded::<Parsed>();
            PARSED_DRAWING.set(PARSED_DRAWING.get() + 1);
            let parsed_result = parse_content(
                type_,
                &text,
                style.clone(),
                &highlight_theme,
                &code_block_actions,
            );

            self.state.update(cx, {
                let tx = tx.clone();
                let (text, style) = (text.clone(), style.clone());
                |state, _| {
                    state.parsed((text.clone(), parsed_result));
                    state.sent = Some(text);
                    state.sent_style = Some(style);
                    state.tx = Some(tx);
                }
            });

            cx.spawn({
                let state = self.state.downgrade();
                async move |cx| {
                    while let Ok(parsed_result) = rx_result.recv().await {
                        if let Some(state) = state.upgrade() {
                            _ = state.update(cx, |state, cx| {
                                state.parsed(parsed_result);
                                if let Some(parent_entity) = state.parent_entity {
                                    let app = &mut **cx;
                                    app.notify(parent_entity);
                                }
                                state.clear_selection();
                            });
                        } else {
                            // state released, stopping processing
                            break;
                        }
                    }
                }
            })
            .detach();

            cx.background_spawn(UpdateFuture::new(
                type_,
                style,
                text,
                highlight_theme,
                rx,
                tx_result,
                Duration::from_millis(50),
                code_block_actions,
            ))
            .detach();

            self.init_state = Some(InitState::Initialized { tx });
        }

        let list_state = &self.state.read(cx).list_state;

        let focus_handle = self
            .state
            .read(cx)
            .focus_handle
            .as_ref()
            .expect("focus_handle should init by TextViewState::new");

        let mut el = div()
            .key_context(CONTEXT)
            .track_focus(focus_handle)
            .size_full()
            .relative()
            .on_action({
                let state = self.state.clone();
                move |_: &input::Copy, _, cx| {
                    Self::on_action_copy(&state, cx);
                }
            })
            .child(TextViewElement {
                list_state: if self.scrollable {
                    Some(list_state.clone())
                } else {
                    None
                },
                state: self.state.clone(),
            })
            .refine_style(&self.style)
            .vertical_scrollbar(list_state)
            .into_any_element();
        let layout_id = el.request_layout(window, cx);
        (layout_id, el)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        // Workspacer: selection presses are hit-tested, so an occluding
        // element drawn over the text (a floating title bar) keeps them.
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        request_layout.prepaint(window, cx);
        hitbox
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let entity_id = window.current_view();
        let is_selectable = self.selectable;

        self.state.update(cx, |state, _| {
            state.parent_entity = Some(entity_id);
            state.update_bounds(bounds);
            state.is_selectable = is_selectable;
        });

        GlobalState::global_mut(cx)
            .text_view_state_stack
            .push(self.state.clone());
        request_layout.paint(window, cx);
        GlobalState::global_mut(cx).text_view_state_stack.pop();

        if self.selectable {
            let is_selecting = self.state.read(cx).is_selecting;

            // Workspacer: a press starts a selection only where this view is
            // hit (`bounds.contains` let a press on an occluding control over
            // the text start one), and any other press clears it, as a press
            // outside the text does in a browser. Clearing runs in the
            // capture phase, so a control that stops propagation still does.
            window.on_mouse_event({
                let state = self.state.clone();
                let hitbox = hitbox.clone();
                let on_selection = self.on_selection.clone();
                move |event: &MouseDownEvent, phase, window, cx| {
                    if hitbox.is_hovered(window) {
                        if phase.bubble() {
                            // A new drag replaces whatever was selected.
                            let had = state.read(cx).has_selection();
                            state.update(cx, |state, _| {
                                state.start_selection(event.position);
                            });
                            if had && let Some(on_selection) = &on_selection {
                                on_selection(None, event.position, window, cx);
                            }
                            cx.notify(entity_id);
                        }
                    } else if phase.capture() {
                        let current = state.read(cx);
                        if current.is_selecting || current.has_selection() {
                            let had = current.has_selection();
                            state.update(cx, |state, _| state.clear_selection());
                            if had && let Some(on_selection) = &on_selection {
                                on_selection(None, event.position, window, cx);
                            }
                            cx.notify(entity_id);
                        }
                    }
                }
            });

            if is_selecting {
                // move to update end position.
                window.on_mouse_event({
                    let state = self.state.clone();
                    move |event: &MouseMoveEvent, phase, _, cx| {
                        if !phase.bubble() {
                            return;
                        }

                        state.update(cx, |state, _| {
                            // Workspacer: a release this view never saw
                            // (outside the window) ends the drag here.
                            if event.pressed_button == Some(MouseButton::Left) {
                                state.update_selection(event.position);
                            } else {
                                state.end_selection();
                            }
                        });
                        cx.notify(entity_id);
                    }
                });
            }

            // Workspacer: always listening, in the capture phase. A press and
            // its release can arrive before the frame that would add this
            // listener (a touchpad tap, a quick click), and a selection left
            // running then followed the pointer until the next release.
            window.on_mouse_event({
                let state = self.state.clone();
                let on_selection = self.on_selection.clone();
                move |event: &MouseUpEvent, phase, window, cx| {
                    if phase.capture() && state.read(cx).is_selecting {
                        state.update(cx, |state, _| {
                            state.end_selection();
                        });
                        // The drag is over: hand the application what it
                        // selected (as Copy would read it), where it ended.
                        if let Some(on_selection) = &on_selection {
                            let current = state.read(cx);
                            let text = current
                                .has_selection()
                                .then(|| current.selection_text())
                                .flatten()
                                .filter(|text| !text.trim().is_empty());
                            if let Some(text) = text {
                                on_selection(Some(text.trim()), event.position, window, cx);
                            }
                        }
                        cx.notify(entity_id);
                    }
                }
            });
        }
    }
}

fn parse_content(
    type_: TextViewType,
    text: &str,
    style: TextViewStyle,
    highlight_theme: &HighlightTheme,
    code_block_actions: &Option<Arc<CodeBlockActionsFn>>,
) -> Result<ParsedContent, SharedString> {
    let mut node_cx = NodeContext {
        style: style.clone(),
        code_block_actions: code_block_actions.clone(),
        ..NodeContext::default()
    };

    let res = match type_ {
        TextViewType::Markdown => {
            super::format::markdown::parse(text, &style, &mut node_cx, highlight_theme)
        }
        TextViewType::Html => super::format::html::parse(text, &mut node_cx),
    };
    res.map(move |root_node| ParsedContent { root_node, node_cx })
}

fn selection_points(
    start: Option<Point<Pixels>>,
    end: Option<Point<Pixels>>,
    bounds: Bounds<Pixels>,
) -> Option<(Point<Pixels>, Point<Pixels>)> {
    Some((start? + bounds.origin, end? + bounds.origin))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, point, px, size};

    #[test]
    fn streamed_text_reparses_before_the_stream_pauses() {
        let (tx, rx) = smol::channel::unbounded();
        let (tx_result, rx_result) = smol::channel::unbounded();
        let worker = std::thread::spawn(move || {
            smol::block_on(UpdateFuture::new(
                TextViewType::Html,
                TextViewStyle::default(),
                SharedString::default(),
                crate::highlighter::HighlightTheme::default_dark(),
                rx,
                tx_result,
                Duration::from_millis(50),
                None,
            ))
        });
        // A token every 10ms for 400ms: well inside the reparse delay.
        let mut text = String::new();
        for _ in 0..40 {
            text.push_str("token ");
            tx.try_send(Update::Text(text.clone().into())).unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
        let during = rx_result.len();
        drop(tx);
        worker.join().unwrap();
        assert!(
            during >= 3,
            "only {during} reparses while text streamed for 400ms"
        );
    }

    #[test]
    fn test_text_view_state_selection_points() {
        let bounds = Bounds {
            origin: point(px(100.), px(200.)),
            size: size(px(300.), px(300.)),
        };
        assert_eq!(selection_points(None, None, bounds), None);
        assert_eq!(
            selection_points(None, Some(point(px(10.), px(20.))), bounds),
            None
        );
        // Order is kept: a backward drag ends before it starts.
        assert_eq!(
            selection_points(
                Some(point(px(50.), px(50.))),
                Some(point(px(10.), px(10.))),
                bounds
            ),
            Some((point(px(150.), px(250.)), point(px(110.), px(210.))))
        );
    }
}
