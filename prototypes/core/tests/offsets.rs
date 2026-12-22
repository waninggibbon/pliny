mod common;

use common::fixture;
use pliny_proto_core::offset::*;
use pliny_proto_core::{Document, Edit, OffsetError, Unit};

#[test]
fn offsets_convert_at_every_boundary_and_fail_everywhere_else() {
    // One, two, three and four bytes, then a joined emoji.
    let text = "aé日😀👩‍🔧z";
    let mut utf16 = 0;
    for (byte, c) in text.char_indices() {
        assert_eq!(byte_to_utf16(text, byte), Ok(utf16));
        assert_eq!(utf16_to_byte(text, utf16), Ok(byte));
        for offset in byte + 1..byte + c.len_utf8() {
            let unit = Unit::Utf8;
            let inside = OffsetError::InsideCharacter { offset, unit };
            assert_eq!(byte_to_utf16(text, offset), Err(inside));
        }
        if c.len_utf16() == 2 {
            let (offset, unit) = (utf16 + 1, Unit::Utf16);
            let inside = OffsetError::InsideCharacter { offset, unit };
            assert_eq!(utf16_to_byte(text, offset), Err(inside));
        }
        utf16 += c.len_utf16();
    }
    assert_eq!(byte_to_utf16(text, text.len()), Ok(utf16));
    assert_eq!(utf16_to_byte(text, utf16), Ok(text.len()));
    for past in [1, 1000] {
        let offset = utf16 + past;
        let error = utf16_to_byte(text, offset).unwrap_err();
        let (len, unit) = (utf16, Unit::Utf16);
        assert_eq!(error, OffsetError::OutOfBounds { offset, len, unit });
        assert!(byte_to_utf16(text, text.len() + past).is_err());
    }
    assert_eq!(utf16_to_byte("", 0), Ok(0));
    assert_eq!(byte_to_utf16("", 0), Ok(0));
}

#[test]
#[allow(clippy::reversed_empty_ranges)]
fn ranges_convert_both_ways_and_reject_backwards_ones() {
    let text = "x 日本 😀 y";
    assert_eq!(utf16_range_to_bytes(text, 2..4), Ok(2..8));
    assert_eq!(byte_range_to_utf16(text, 9..13), Ok(5..7));
    let backwards = OffsetError::Backwards { start: 4, end: 2 };
    assert_eq!(utf16_range_to_bytes(text, 4..2), Err(backwards.clone()));
    assert_eq!(byte_range_to_utf16(text, 4..2), Err(backwards));
    assert!(utf16_range_to_bytes(text, 5..6).is_err());
}

#[test]
fn a_utf16_edit_matches_the_byte_edit() {
    let (_folder, path) = fixture("draft-10k.md");
    let doc = Document::open(&path).unwrap();
    let text = doc.text();
    let start = text.find("back thurs").unwrap(); // Just after the emoji.
    let bytes = start..start + 4;
    let utf16 = byte_range_to_utf16(text, bytes.clone()).unwrap();
    assert!(utf16.start < bytes.start);
    let edit = Edit::from_utf16(text, utf16, "round").unwrap();
    assert_eq!(edit, Edit::new(bytes, "round"));
    assert!(Edit::from_utf16("😀", 1..1, "x").is_err());
    assert_eq!(Edit::new(0..0, "a\r\nb\rc").insert, "a\nb\nc");
}
