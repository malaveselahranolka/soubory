//! OpenDocument (LibreOffice). A stub until its step.
use super::*;

pub(super) fn read<F: Read + Seek>(_: &mut Pack<F>) -> Result<Doc, Fail> {
    Err(Fail::Empty)
}
