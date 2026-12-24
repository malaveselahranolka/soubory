//! What is in a folder or an archive, for the preview. A stub until the text branch.
use crate::preview::{Content, Job, Made};

pub fn folder(_: &Job) -> Made {
    Content::Icon.into()
}

pub fn archive(_: &Job) -> Made {
    Content::Icon.into()
}

/// `fm --list-archive`.
pub fn serve() -> i32 {
    0
}
