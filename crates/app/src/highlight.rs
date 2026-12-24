//! Colours for code in the preview. A stub until the text branch: nothing is coloured.
use crate::flow::Style;
use std::ops::Range;

/// What a piece of code is; [`crate::theme::Theme::code`] has its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Keyword,
    Text,
    Number,
    Comment,
    /// Keys and tags.
    Key,
    Added,
    Removed,
}

/// Where the text before a piece ended (inside a comment, a string). The default is a file's start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State;

/// Colours one piece of a file: `lang` is its extension, or the name a Markdown fence gives.
pub fn spans(_lang: &str, _text: &str, from: State) -> (Vec<(Range<usize>, Style)>, State) {
    (Vec::new(), from)
}
