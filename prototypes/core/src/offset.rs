//! Conversions between UTF-8 byte offsets (Rust, GPUI) and UTF-16 offsets (CodeMirror, UIKit).
//!
//! Each call scans the text up to the offset. In a release build that takes about 30 microseconds
//! at the far end of a 10,000-word draft.
//!
//! An offset inside a character or past the end is an error. Nothing is clamped. A "character" is
//! a Unicode scalar value, so an offset between the parts of a joined emoji is allowed.
//!
//! ```
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # let folder = tempfile::tempdir()?;
//! # let path = folder.path().join("draft.md");
//! # std::fs::write(&path, "🌊 The tide was out.\n")?;
//! use pliny_proto_core::{Comments, Document, Edit, offset};
//!
//! let mut doc = Document::open(&path)?; // "🌊 The tide was out.\n"
//! let mut comments = Comments::load(&doc)?;
//! let mut text = doc.text().to_owned(); // Rust's copy of the CodeMirror document
//!
//! // The selection arrives from CodeMirror in UTF-16.
//! let range = offset::utf16_range_to_bytes(&text, 7..11)?;
//! let id = comments.add(&text, range, "Which tide?")?;
//!
//! // So does each change. Send a transaction's changes from last to first.
//! for (from, to, insert) in [(3, 6, "That")] {
//!     let edit = Edit::from_utf16(&text, from..to, insert)?;
//!     comments.apply_edit(&text, &edit)?;
//!     edit.apply_to(&mut text)?;
//! }
//!
//! // Send ranges back in UTF-16 to draw them.
//! let range = comments.get(&id).and_then(|c| c.range()).ok_or("detached")?;
//! assert_eq!(offset::byte_range_to_utf16(&text, range)?, 8..12);
//! doc.save(&text)?;
//! comments.save(&text)?;
//! # Ok(())
//! # }
//! ```

use std::ops::Range;

use crate::{OffsetError, Unit};

/// Converts a UTF-8 byte offset to a UTF-16 offset.
pub fn byte_to_utf16(text: &str, offset: usize) -> Result<usize, OffsetError> {
    check(text, offset)?;
    Ok(text[..offset].encode_utf16().count())
}

/// Converts a UTF-16 offset to a UTF-8 byte offset.
pub fn utf16_to_byte(text: &str, offset: usize) -> Result<usize, OffsetError> {
    let unit = Unit::Utf16;
    let mut seen = 0;
    for (byte, c) in text.char_indices() {
        if seen == offset {
            return Ok(byte);
        }
        seen += c.len_utf16();
        if seen > offset {
            return Err(OffsetError::InsideCharacter { offset, unit });
        }
    }
    if seen == offset {
        Ok(text.len())
    } else {
        let len = seen;
        Err(OffsetError::OutOfBounds { offset, len, unit })
    }
}

/// Converts a UTF-8 byte range to a UTF-16 range.
pub fn byte_range_to_utf16(text: &str, range: Range<usize>) -> Result<Range<usize>, OffsetError> {
    check_range(text, &range)?;
    Ok(byte_to_utf16(text, range.start)?..byte_to_utf16(text, range.end)?)
}

/// Converts a UTF-16 range to a UTF-8 byte range.
pub fn utf16_range_to_bytes(text: &str, range: Range<usize>) -> Result<Range<usize>, OffsetError> {
    check_direction(&range)?;
    Ok(utf16_to_byte(text, range.start)?..utf16_to_byte(text, range.end)?)
}

fn check(text: &str, offset: usize) -> Result<(), OffsetError> {
    let unit = Unit::Utf8;
    if offset > text.len() {
        let len = text.len();
        Err(OffsetError::OutOfBounds { offset, len, unit })
    } else if !text.is_char_boundary(offset) {
        Err(OffsetError::InsideCharacter { offset, unit })
    } else {
        Ok(())
    }
}

fn check_direction(range: &Range<usize>) -> Result<(), OffsetError> {
    if range.start > range.end {
        let Range { start, end } = *range;
        return Err(OffsetError::Backwards { start, end });
    }
    Ok(())
}

pub(crate) fn check_range(text: &str, range: &Range<usize>) -> Result<(), OffsetError> {
    check_direction(range)?;
    check(text, range.start)?;
    check(text, range.end)
}
