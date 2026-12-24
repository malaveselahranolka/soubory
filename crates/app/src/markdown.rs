//! Markdown for the preview. A stub until the text branch: shown as plain text.
use crate::flow::Doc;
// Keeps the parser in the build until it is used here.
use pulldown_cmark as _;

/// None: plain text.
pub fn read(_text: &str) -> Option<Doc> {
    None
}
