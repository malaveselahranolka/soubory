//! Word, Excel, PowerPoint and OpenDocument read by fm itself, where no preview handler does it.
//! A stub until the documents branch.
use crate::preview::{Content, Job, Made};
// Keeps the unpacker in the build until it is used here.
use miniz_oxide as _;

pub fn read(_: &Job) -> Made {
    Content::Icon.into()
}
