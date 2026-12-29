//! Words marked in every text view on screen (Workspacer patch): what a find
//! bar looks for, painted behind the text wherever it is.
use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui::{Global, Hsla, Pixels};

/// Set as a global while something is looked for, and removed after.
#[derive(Clone)]
pub struct TextMarks {
    /// The places in a text to mark, in order.
    pub find: Rc<dyn Fn(&str) -> Vec<Range<usize>>>,
    pub background: Hsla,
    /// Where marks were painted, top edge in window coordinates, for whoever
    /// asked to know by putting a list here.
    pub painted: Rc<RefCell<Option<Vec<Pixels>>>>,
}

impl Global for TextMarks {}
