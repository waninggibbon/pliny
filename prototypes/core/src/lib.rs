//! What both editor prototypes share: opening and saving markdown without disturbing it, and
//! keeping comments on their passages.
//!
//! All offsets are UTF-8 bytes of the *editor text*, which has LF line breaks and no BOM. Use
//! [`offset`] to convert to and from UTF-16.
//!
//! ```
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # let folder = tempfile::tempdir()?;
//! # let path = folder.path().join("draft.md");
//! # std::fs::write(&path, "The tide was out.\r\n")?;
//! use pliny_proto_core::{Comments, Document, Edit};
//!
//! let mut doc = Document::open(&path)?;
//! let mut comments = Comments::load(&doc)?;
//! let mut text = doc.text().to_owned();
//!
//! let id = comments.add(&text, 4..8, "Which tide?")?;
//!
//! // For each change in the editor: move the comments, then change the text.
//! let edit = Edit::new(0..3, "That");
//! comments.apply_edit(&text, &edit)?;
//! edit.apply_to(&mut text)?;
//!
//! assert_eq!(comments.get(&id).unwrap().range(), Some(5..9));
//! doc.save(&text)?;
//! comments.save(&text)?;
//! # assert_eq!(std::fs::read(&path)?, b"That tide was out.\r\n");
//! # Ok(())
//! # }
//! ```

mod anchor;
mod comments;
mod document;
mod edit;
mod endings;
mod error;
mod extent;
mod files;
pub mod offset;

pub use anchor::MatchMethod;
pub use comments::{Comment, Comments, DetachReason, Placement};
pub use document::{DiskState, Document, SaveOutcome};
pub use edit::Edit;
pub use endings::normalize_newlines;
pub use error::{Error, OffsetError, Unit};
