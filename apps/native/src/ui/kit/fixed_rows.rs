//! A column of equally tall rows that builds only the ones on screen.
//!
//! `uniform_list` does this for a panel that scrolls itself. These rows sit
//! inside something else that scrolls (an open diff in a chat row), so the
//! column takes its full height and goes by the visible part of the window.
use super::*;
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, LayoutId, Pixels, Style, relative, size,
};
use std::ops::Range;

#[cfg(test)]
thread_local! {
    static BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many rows this thread has built.
#[cfg(test)]
pub(in crate::ui) fn rows_built() -> usize {
    BUILT.get()
}

pub(in crate::ui) struct FixedRows {
    count: usize,
    height: Pixels,
    widest: usize,
    row: Box<dyn Fn(usize) -> AnyElement>,
}

/// `count` rows of `height`. The column is as wide as row `widest`, or as
/// the room it has when that is more.
pub(in crate::ui) fn fixed_rows(
    count: usize,
    height: Pixels,
    widest: usize,
    row: impl Fn(usize) -> AnyElement + 'static,
) -> FixedRows {
    FixedRows {
        count,
        height,
        widest,
        row: Box::new(row),
    }
}

/// The rows of a column at `bounds` that show through `mask`.
fn visible(
    count: usize,
    height: Pixels,
    bounds: Bounds<Pixels>,
    mask: Bounds<Pixels>,
) -> Range<usize> {
    let shown = bounds.intersect(&mask);
    if shown.size.height <= px(0.) || shown.size.width <= px(0.) {
        return 0..0;
    }
    let first = ((shown.top() - bounds.top()) / height).floor() as usize;
    let last = ((shown.bottom() - bounds.top()) / height).ceil() as usize;
    first.min(count)..last.min(count)
}

impl FixedRows {
    fn build(&self, ix: usize) -> AnyElement {
        #[cfg(test)]
        BUILT.set(BUILT.get() + 1);
        (self.row)(ix)
    }
}

impl IntoElement for FixedRows {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for FixedRows {
    type RequestLayoutState = ();
    type PrepaintState = Vec<AnyElement>;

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
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        if self.widest < self.count {
            let room = size(
                AvailableSpace::MaxContent,
                AvailableSpace::Definite(self.height),
            );
            let widest = self.build(self.widest).layout_as_root(room, window, cx);
            style.size.width = widest.width.into();
        }
        style.min_size.width = relative(1.).into();
        style.size.height = (self.height * self.count).into();
        style.flex_shrink = 0.;
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let room = size(
            AvailableSpace::Definite(bounds.size.width),
            AvailableSpace::Definite(self.height),
        );
        visible(
            self.count,
            self.height,
            bounds,
            window.content_mask().bounds,
        )
        .map(|ix| {
            let mut row = self.build(ix);
            row.layout_as_root(room, window, cx);
            let top = bounds.top() + self.height * ix;
            row.prepaint_at(gpui::point(bounds.left(), top), window, cx);
            row
        })
        .collect()
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        rows: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for row in rows {
            row.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(top: f32, mask: Range<f32>) -> Range<usize> {
        let at = |top: f32, height: f32| {
            Bounds::new(gpui::point(px(0.), px(top)), size(px(100.), px(height)))
        };
        visible(
            10,
            px(20.),
            at(top, 200.),
            at(mask.start, mask.end - mask.start),
        )
    }

    #[test]
    fn only_rows_inside_the_mask_are_visible() {
        assert_eq!(column(0., 0.0..500.0), 0..10, "all of it");
        assert_eq!(column(-50., 0.0..45.0), 2..5, "partly shown rows count");
        assert_eq!(column(-40., 0.0..40.0), 2..4, "none past an exact edge");
        assert_eq!(column(600., 0.0..500.0), 0..0, "below");
        assert_eq!(column(-300., 0.0..500.0), 0..0, "above");
    }
}
