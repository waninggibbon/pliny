use std::ops::Range;

use crate::offset::{check_range, utf16_range_to_bytes};
use crate::{OffsetError, normalize_newlines};

/// One replacement in the editor text: remove `range`, then put `insert` there.
///
/// `range` is in UTF-8 bytes of the text as it was just before this edit. When an editor reports
/// several changes that all use the old text's offsets (a CodeMirror `ChangeSet` does), apply them
/// from last to first so that the earlier offsets stay right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub insert: String,
}

impl Edit {
    /// Builds an edit in UTF-8 byte offsets. Line breaks in `insert` become LF.
    pub fn new(range: Range<usize>, insert: &str) -> Self {
        let insert = normalize_newlines(insert).into_owned();
        Self { range, insert }
    }

    /// Builds an edit from UTF-16 offsets into `text_before`.
    pub fn from_utf16(
        text_before: &str,
        range: Range<usize>,
        insert: &str,
    ) -> Result<Self, OffsetError> {
        Ok(Self::new(utf16_range_to_bytes(text_before, range)?, insert))
    }

    /// Applies the edit to `text`. On error `text` is unchanged.
    pub fn apply_to(&self, text: &mut String) -> Result<(), OffsetError> {
        check_range(text, &self.range)?;
        text.replace_range(self.range.clone(), &self.insert);
        Ok(())
    }
}
