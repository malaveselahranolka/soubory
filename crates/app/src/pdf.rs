//! The pages of a PDF. A stub until the documents branch: it fails at once, and the type's preview
//! handler comes next.
use crate::geom::Rect;
use crate::gfx::Canvas;
use crate::preview::{Job, Step, What, post};
use crate::theme::Theme;
pub use engine::serve;
use std::ops::Range;

mod engine;

pub struct Pages;

/// What the reading side sends back ([`What::Page`]).
pub struct Answer;

impl Pages {
    /// Starts reading; the pages' sizes come as [`Step::Sizes`].
    pub fn open(job: Job, _offscreen: bool) -> (Pages, Option<Step>) {
        post(job.id, job.generation, What::Page(Answer));
        (Pages, None)
    }

    pub fn at_work(&self) -> bool {
        false
    }

    pub fn stuck(&self) -> bool {
        false
    }

    pub fn state(&self) -> &'static str {
        ""
    }

    pub fn accept(&mut self, _: Answer) -> Step {
        Step::Failed(String::new())
    }

    /// Page `n` (from 0) in `r`; only what is inside `clip` can be seen.
    pub fn page(&mut self, _c: &mut Canvas, _t: &Theme, _n: usize, _r: Rect, _clip: Rect) {}

    /// After every frame: the pages in view.
    pub fn ask(&mut self, _shown: Range<usize>) {}

    /// The device the pictures were made for is gone.
    pub fn forget_bitmap(&mut self) {}
}
