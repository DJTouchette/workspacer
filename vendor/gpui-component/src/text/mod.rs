mod format;
mod inline;
mod node;
mod style;
mod text_view;
mod utils;

use gpui::App;
#[doc(hidden)]
pub use inline::{caret_chars_placed, caret_for_point};
pub use style::*;
pub use text_view::*;

pub(crate) fn init(cx: &mut App) {
    text_view::init(cx);
}
