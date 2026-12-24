//! What a preview scrolls: text, tables, lines of a listing and pages below one another. A worker
//! makes the [`Doc`], [`crate::preview`] shows it, in Quick Look and in the preview pane.
use crate::fileicons::Own;
use crate::highlight::Class;
use std::ops::Range;

/// What a reader made of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Doc {
    pub pieces: Vec<Piece>,
    /// What the rows belong to ([`Row::table`]).
    pub tables: Vec<Table>,
    /// Addresses of the links ([`Style::Link`]), each place in the text with a number of its own,
    /// in reading order. Only http, https and mailto.
    pub links: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Text(Para),
    Row(Row),
    File(Line),
    /// A page, by its natural size in DIPs. What stands on it is drawn by whoever has it.
    Page(f32, f32),
    Rule,
}

/// One paragraph, or a stretch of a long text (at most some 4000 bytes: it is laid out whole).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Para {
    pub text: String,
    pub look: Look,
    /// Bytes of `text`, in order; styles may overlap (bold and a link), colours may not.
    pub spans: Vec<(Range<usize>, Style)>,
    /// In front of the first line of a list item: "•", "1.1.", "a)".
    pub mark: String,
    /// Steps of indentation.
    pub level: u8,
    /// Depth of quoting: a line at the left for each.
    pub quote: u8,
}

impl Para {
    pub fn new(look: Look, text: impl Into<String>) -> Para {
        Para { text: text.into(), look, ..Default::default() }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    /// A plain text file: over the whole width.
    Mono,
    /// Code inside a document. Pieces that follow one another are one block.
    Code,
    #[default]
    Body,
    H1,
    H2,
    H3,
    /// What fm itself says about the content („Zobrazeno prvních 8 MB z 12 MB.“).
    Note,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Bold,
    Italic,
    Code,
    /// Index into [`Doc::links`].
    Link(u16),
    Ink(Class),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    /// Index into [`Doc::tables`].
    pub table: u16,
    pub cells: Vec<Para>,
    pub head: bool,
    /// Right-aligned cells, a bit for each.
    pub right: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    /// `fit`: shares of the width, the cells wrap. Otherwise pixels, one line per row, and what is
    /// wider than the view scrolls sideways.
    pub widths: Vec<f32>,
    pub fit: bool,
}

/// An item of a folder or an archive.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub icon: Own,
    pub name: String,
    pub size: String,
    pub level: u8,
}
