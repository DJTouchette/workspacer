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

/// The height a block is laid out at while it is not built.
#[derive(Clone, Copy, Default, PartialEq)]
enum Known {
    #[default]
    No,
    /// An estimate of a kind (see [`Estimate`]), or a height from another
    /// setting. Whatever shows is measured before it is painted.
    Guess(Pixels, Option<u8>),
    Measured(Pixels),
}

impl Known {
    fn height(self) -> Option<Pixels> {
        match self {
            Known::No => None,
            Known::Guess(height, _) | Known::Measured(height) => Some(height),
        }
    }
}

/// A guess at the height of a block that was never laid out.
pub struct Estimate {
    /// Blocks that are drawn alike. The first ones measured correct the
    /// guesses for the rest of their kind.
    pub kind: u8,
    pub height: Pixels,
}

/// A block whose height was corrected in this layout pass.
struct Change {
    ix: usize,
    from: Known,
    to: Pixels,
}

#[derive(Default)]
struct Heights {
    setting: Option<Setting>,
    known: Vec<Known>,
    /// Blocks are laid out by estimate (`begin_estimated`).
    estimated: bool,
    /// The kinds whose guesses were corrected by a first measurement.
    calibrated: Vec<u8>,
    /// Blocks to measure though they may not show: a typical one of each
    /// kind that no guess was checked for yet.
    samples: Vec<usize>,
    changes: Vec<Change>,
    /// The block the reader is on ([`Window::list_held_line`]), and how much
    /// of it is above that line, 0 to 1.
    held: Option<(usize, f32)>,
}

impl Heights {
    /// How much further down the held line is with the corrected heights.
    fn shift(&self) -> Pixels {
        let Some((held, above)) = self.held else {
            return px(0.);
        };
        let mut shift = px(0.);
        for change in &self.changes {
            let grown = change.to - change.from.height().unwrap_or_default();
            shift += match change.ix.cmp(&held) {
                std::cmp::Ordering::Less => grown,
                std::cmp::Ordering::Greater => px(0.),
                // A guess stands for the same text, so the reader is as far
                // through it as before. What was measured and changed since
                // (a card that opened) grows below the line.
                std::cmp::Ordering::Equal if matches!(change.from, Known::Guess(..)) => {
                    grown * above
                }
                std::cmp::Ordering::Equal if above >= 1. => grown,
                std::cmp::Ordering::Equal => px(0.),
            };
        }
        shift
    }

    /// The block of middling height of every kind still to be calibrated.
    fn choose_samples(&mut self) {
        let mut guesses: Vec<(u8, Pixels, usize)> = self
            .known
            .iter()
            .enumerate()
            .filter_map(|(ix, known)| match known {
                Known::Guess(height, Some(kind))
                    if *height > px(0.) && !self.calibrated.contains(kind) =>
                {
                    Some((*kind, *height, ix))
                }
                _ => None,
            })
            .collect();
        guesses.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        self.samples = guesses
            .chunk_by(|a, b| a.0 == b.0)
            .map(|kind| kind[kind.len() / 2].2)
            .collect();
    }

    /// The first time blocks of a kind are measured, correct the guesses
    /// still standing for the rest of it: to the height an equal guess of the
    /// kind turned out to have, or else in proportion.
    fn calibrate(&mut self) {
        let measured: Vec<(u8, Pixels, Pixels)> = self
            .changes
            .iter()
            .filter_map(|change| match change.from {
                Known::Guess(guess, Some(kind)) if !self.calibrated.contains(&kind) => {
                    Some((kind, guess, change.to))
                }
                _ => None,
            })
            .collect();
        if measured.is_empty() {
            return;
        }
        self.calibrated
            .extend(measured.iter().map(|(kind, ..)| *kind));
        self.calibrated.sort_unstable();
        self.calibrated.dedup();
        for (ix, known) in self.known.iter_mut().enumerate() {
            let Known::Guess(guess, Some(kind)) = *known else {
                continue;
            };
            let alike = measured.iter().filter(|(k, ..)| *k == kind);
            let to = match alike.clone().find(|(_, g, _)| *g == guess) {
                Some((.., to)) => *to,
                None => {
                    let (from, to) = alike.fold((px(0.), px(0.)), |sum, (_, from, to)| {
                        (sum.0 + *from, sum.1 + *to)
                    });
                    if from <= px(0.) {
                        continue;
                    }
                    guess * (to / from).clamp(0.25, 4.)
                }
            };
            if to != guess {
                self.changes.push(Change {
                    ix,
                    from: *known,
                    to,
                });
                *known = Known::Guess(to, Some(kind));
            }
        }
    }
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
        let Some(changed) = self.set_up(count, window, cx) else {
            return false;
        };
        let mut heights = self.0.borrow_mut();
        heights.estimated = false;
        if changed {
            heights.known.clear();
        }
        heights.known.resize(count, Known::No);
        true
    }

    /// Like [`begin`](Self::begin), but a block that was never laid out takes
    /// the room `estimate` gives, and after a change of width the room it
    /// took before, until it shows. Then it is measured, and the list lays
    /// its items out again in the same frame, around what the reader is on.
    /// The column must end with [`end`](Self::end).
    pub fn begin_estimated(
        &self,
        count: usize,
        window: &Window,
        cx: &App,
        estimate: impl Fn(usize) -> Estimate,
    ) -> bool {
        let Some(changed) = self.set_up(count, window, cx) else {
            return false;
        };
        let mut heights = self.0.borrow_mut();
        heights.estimated = true;
        heights.known.resize(count, Known::No);
        let unknown = heights.known.contains(&Known::No);
        for (ix, known) in heights.known.iter_mut().enumerate() {
            match *known {
                Known::No => {
                    let Estimate { kind, height } = estimate(ix);
                    *known = Known::Guess(height, Some(kind));
                }
                Known::Measured(height) if changed => *known = Known::Guess(height, None),
                _ => {}
            }
        }
        if unknown {
            heights.choose_samples();
        }
        true
    }

    /// Whether the setting changed, or `None` outside a list.
    fn set_up(&self, count: usize, window: &Window, cx: &App) -> Option<bool> {
        let mut heights = self.0.borrow_mut();
        let Some(width) = window.list_item_width() else {
            *heights = Heights::default();
            return None;
        };
        let setting = Setting {
            width,
            rem_size: window.rem_size(),
            text: window.text_style(),
            mono: (
                cx.theme().mono_font_family.clone(),
                cx.theme().mono_font_size,
            ),
        };
        heights.changes.clear();
        heights.held = None;
        heights.known.truncate(count);
        let changed = heights.setting.as_ref() != Some(&setting);
        heights.setting = Some(setting);
        Some(changed)
    }

    /// What a column laid out by [`begin_estimated`](Self::begin_estimated)
    /// ends with: it takes no room, and hands the corrected heights to the
    /// list once every block was looked at.
    pub fn end(&self) -> impl IntoElement + use<> {
        let heights = self.0.clone();
        gpui::canvas(
            move |_, window, _| {
                let mut heights = heights.borrow_mut();
                if window.list_held_line().is_none() || heights.changes.is_empty() {
                    return;
                }
                heights.calibrate();
                window.relayout_list_item(heights.shift());
            },
            |_, _, _, _| {},
        )
        .w_full()
        .h(px(0.))
        .flex_shrink_0()
    }

    /// Forget every block from `count` on.
    pub fn keep(&self, count: usize) {
        self.0.borrow_mut().known.truncate(count);
    }

    /// The room the blocks before `ix` take, as far as it is known.
    pub fn above(&self, ix: usize) -> Pixels {
        let heights = self.0.borrow();
        let before = heights.known.iter().take(ix);
        before
            .filter_map(|known| known.height())
            .fold(px(0.), |sum, height| sum + height)
    }

    /// How many blocks have been measured.
    pub fn known(&self) -> usize {
        let heights = self.0.borrow();
        let measured = |known: &&Known| matches!(known, Known::Measured(_));
        heights.known.iter().filter(measured).count()
    }

    /// The room block `ix` takes without being built.
    fn get(&self, ix: usize) -> Option<Pixels> {
        let heights = self.0.borrow();
        if heights.samples.contains(&ix) {
            return None;
        }
        heights.known.get(ix)?.height()
    }

    /// Block `ix` was laid out in its column. True as for `correct`.
    fn set(&self, ix: usize, height: Pixels, window: &mut Window, cx: &mut App) -> bool {
        let guess = {
            let mut heights = self.0.borrow_mut();
            heights.samples.retain(|sample| *sample != ix);
            heights.known.get(ix).and_then(|known| known.height())
        };
        if let Some(guess) = guess.filter(|_| self.0.borrow().estimated) {
            return self.correct(ix, guess, height, window, cx);
        }
        if let Some(known) = self.0.borrow_mut().known.get_mut(ix) {
            *known = Known::Measured(height);
        }
        false
    }

    /// Note where block `ix` is against the line the reader is on.
    fn place(&self, ix: usize, bounds: Bounds<Pixels>, window: &Window) {
        let mut heights = self.0.borrow_mut();
        if let Some(line) = window.list_held_line()
            && heights.estimated
            && bounds.top() < line
        {
            let above = (line - bounds.top()) / bounds.size.height.max(px(1.));
            heights.held = Some((ix, above.min(1.)));
        }
    }

    /// Record what block `ix` really takes. True when the list will lay the
    /// column out again for it before anything is painted.
    fn correct(
        &self,
        ix: usize,
        laid_out: Pixels,
        actual: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        // Layout rounds to whole device pixels by position, so on its own an
        // unchanged block can come out one taller or shorter than it did in
        // its column.
        let rounding = (actual - laid_out).abs() <= px(1.1 / window.scale_factor());
        let mut heights = self.0.borrow_mut();
        let Some(known) = heights.known.get_mut(ix) else {
            return false;
        };
        let from = *known;
        if rounding && matches!(from, Known::Measured(_)) {
            return false;
        }
        *known = Known::Measured(actual);
        if heights.estimated && window.list_held_line().is_some() {
            if from.height() == Some(actual) {
                return false;
            }
            heights.changes.push(Change {
                ix,
                from,
                to: actual,
            });
            return true;
        }
        if !rounding {
            // Something the setting does not cover changed it (an image that
            // loaded): right from the next frame, drawn at once.
            let view = window.current_view();
            cx.defer(move |cx| cx.notify(view));
        }
        false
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
            self.heights.place(self.ix, bounds, window);
            if !self.heights.set(self.ix, bounds.size.height, window, cx) {
                block.prepaint(window, cx);
            }
            return None;
        }
        self.heights.place(self.ix, bounds, window);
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
        let actual = actual.height;
        if self
            .heights
            .correct(self.ix, bounds.size.height, actual, window, cx)
        {
            return None;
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
