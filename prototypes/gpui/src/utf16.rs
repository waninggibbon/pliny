//! Fast conversions between byte and UTF-16 offsets.
//!
//! The shared core's conversions scan the text from the start. UIKit asks for thousands in a row,
//! so this remembers the UTF-16 offset of a place in every block of text and scans from there.

use pliny_proto_core::{OffsetError, offset};

const BLOCK: usize = 256;

#[derive(Debug, Default)]
pub struct Utf16Index {
    /// Matching byte and UTF-16 offsets, about one for each [`BLOCK`] of bytes.
    marks: Vec<(usize, usize)>,
    len: usize,
}

impl Utf16Index {
    pub fn new(text: &str) -> Self {
        let mut marks = vec![(0, 0)];
        let mut at = (0, 0);
        while at.0 < text.len() {
            let end = text.ceil_char_boundary(at.0 + BLOCK);
            at.1 += text[at.0..end].encode_utf16().count();
            at.0 = end;
            marks.push(at);
        }
        Self { marks, len: at.1 }
    }

    /// The length of the text in UTF-16.
    pub fn len(&self) -> usize {
        self.len
    }

    /// `text` must be the text that this was made from, and `byte` a character boundary in it.
    pub fn to_utf16(&self, text: &str, byte: usize) -> usize {
        let mark = self.marks.partition_point(|mark| mark.0 <= byte) - 1;
        let (start, utf16) = self.marks[mark];
        utf16 + text[start..byte].encode_utf16().count()
    }

    /// Offsets that aren't valid move to the nearest place before them that is.
    pub fn to_byte(&self, text: &str, utf16: usize) -> usize {
        let mark = self.marks.partition_point(|mark| mark.1 <= utf16) - 1;
        let (start, before) = self.marks[mark];
        let rest = &text[start..];
        let found = match offset::utf16_to_byte(rest, utf16 - before) {
            Err(OffsetError::InsideCharacter { offset, .. }) => {
                offset::utf16_to_byte(rest, offset - 1)
            }
            found => found,
        };
        start + found.unwrap_or(rest.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agrees_with_the_core() {
        let text = "a👍é日本\n".repeat(300);
        let index = Utf16Index::new(&text);
        assert_eq!(index.len(), text.encode_utf16().count());
        for (byte, _) in text.char_indices().chain([(text.len(), ' ')]) {
            let utf16 = offset::byte_to_utf16(&text, byte).unwrap();
            assert_eq!(index.to_utf16(&text, byte), utf16);
            assert_eq!(index.to_byte(&text, utf16), byte);
        }
        assert_eq!(index.to_byte(&text, 2), 1); // Inside the thumb.
        assert_eq!(index.to_byte(&text, usize::MAX), text.len());
        assert_eq!(Utf16Index::new("").to_byte("", 0), 0);
    }
}
