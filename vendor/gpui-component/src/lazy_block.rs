//! Blocks of one tall list item that are built only where they show
//! (Workspacer patch).
//!
//! `gpui::list` skips whole items that are off screen, but an item it shows
//! is built, laid out and painted in full: a chat reply many screens tall
//! cost its whole height on every frame. A [`LazyBlock`] remembers the height
//! it was laid out at; while that still holds it takes that much room
//! without being built, and is built during prepaint only when it is inside
//! the visible part of the window.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels, SharedString, Style, Styled,
    TextStyle, Window, div, px, relative, size,
};

use crate::ActiveTheme;

thread_local! {
    static BUILT: Cell<usize> = const { Cell::new(0) };
}

/// How many blocks this thread has built. For tests.
pub fn blocks_built() -> usize {
    BUILT.get()
}

/// What a block's height depends on besides its own content.
#[derive(Clone, PartialEq)]
struct Setting {
    width: Pixels,
    rem_size: Pixels,
    text: TextStyle,
    mono: (SharedString, Pixels),
}

#[derive(Default)]
struct Heights {
    setting: Option<Setting>,
    known: Vec<Option<Pixels>>,
}

/// The heights a column of [`LazyBlock`]s was last laid out at. Whoever owns
/// it drops ([`keep`](Self::keep)) those whose content changed.
#[derive(Clone, Default)]
pub struct BlockHeights(Rc<RefCell<Heights>>);

impl BlockHeights {
    /// Ready the heights for this frame's layout of `count` blocks: false,
    /// with nothing remembered, where the width cannot be known ahead
    /// (outside a `gpui::list`), so every block must be built.
    pub fn begin(&self, count: usize, window: &Window, cx: &App) -> bool {
        let mut heights = self.0.borrow_mut();
        let Some(width) = window.list_item_width() else {
            *heights = Heights::default();
            return false;
        };
        let setting = Setting {
            width,
            rem_size: window.rem_size(),
            text: window.text_style(),
            mono: (cx.theme().mono_font_family.clone(), cx.theme().mono_font_size),
        };
        if heights.setting.as_ref() != Some(&setting) {
            heights.setting = Some(setting);
            heights.known.clear();
        }
        heights.known.resize(count, None);
        true
    }

    /// Forget every block from `count` on.
    pub fn keep(&self, count: usize) {
        self.0.borrow_mut().known.truncate(count);
    }

    /// How many blocks have a remembered height.
    pub fn known(&self) -> usize {
        self.0.borrow().known.iter().flatten().count()
    }

    fn get(&self, ix: usize) -> Option<Pixels> {
        self.0.borrow().known.get(ix).copied().flatten()
    }

    fn set(&self, ix: usize, height: Pixels) {
        if let Some(known) = self.0.borrow_mut().known.get_mut(ix) {
            *known = Some(height);
        }
    }
}

type Build = Box<dyn FnOnce(&mut Window, &mut App) -> AnyElement>;

/// Block `ix` of the column `heights` describes; see the module docs.
pub struct LazyBlock {
    ix: usize,
    heights: BlockHeights,
    /// Take the remembered height, if there is one, without building.
    lazy: bool,
    build: Option<Build>,
}

impl LazyBlock {
    pub fn new(
        ix: usize,
        heights: BlockHeights,
        lazy: bool,
        build: impl FnOnce(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        Self {
            ix,
            heights,
            lazy,
            build: Some(Box::new(build)),
        }
    }

    fn built(&mut self, window: &mut Window, cx: &mut App) -> AnyElement {
        let build = self.build.take().expect("a block is built once");
        BUILT.set(BUILT.get() + 1);
        // A column of its own, so the block's margins count in its height.
        div()
            .w_full()
            .flex()
            .flex_col()
            .child(build(window, cx))
            .into_any_element()
    }
}

impl IntoElement for LazyBlock {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for LazyBlock {
    /// The block, when it was built to be measured.
    type RequestLayoutState = Option<AnyElement>;
    /// The block, when it was built because it shows.
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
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
        if let Some(height) = self.heights.get(self.ix).filter(|_| self.lazy) {
            let mut style = Style::default();
            style.size.width = relative(1.).into();
            style.size.height = height.into();
            style.flex_shrink = 0.;
            return (window.request_layout(style, None, cx), None);
        }
        let mut block = self.built(window, cx);
        (block.request_layout(window, cx), Some(block))
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        laid_out: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if let Some(block) = laid_out {
            self.heights.set(self.ix, bounds.size.height);
            block.prepaint(window, cx);
            return None;
        }
        let shown = bounds.intersect(&window.content_mask().bounds);
        if shown.size.height <= px(0.) || shown.size.width <= px(0.) {
            return None;
        }
        let mut block = self.built(window, cx);
        let actual = block.layout_as_root(
            size(
                AvailableSpace::Definite(bounds.size.width),
                AvailableSpace::MinContent,
            ),
            window,
            cx,
        );
        // Something the setting does not cover changed it (an image that
        // loaded): right from the next frame, drawn at once. Layout rounds to
        // whole device pixels by position, so on its own an unchanged block
        // can come out one taller or shorter than it did in its column.
        if (actual.height - bounds.size.height).abs() > px(1.1 / window.scale_factor()) {
            self.heights.set(self.ix, actual.height);
            let view = window.current_view();
            cx.defer(move |cx| cx.notify(view));
        }
        block.prepaint_at(bounds.origin, window, cx);
        Some(block)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        laid_out: &mut Self::RequestLayoutState,
        shown: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(block) = laid_out.as_mut().or(shown.as_mut()) {
            block.paint(window, cx);
        }
    }
}
