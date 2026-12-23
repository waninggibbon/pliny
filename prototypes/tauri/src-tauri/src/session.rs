//! The open draft: the core's document and comments, plus Rust's copy of the editor text.
//!
//! CodeMirror owns the live text. It sends each change here just after drawing it, so that the
//! core can move the comments. Nothing in this module knows about Tauri.

use std::path::Path;

use pliny_proto_core::{
    Comments, DetachReason, DiskState, Document, Edit, Error, OffsetError, Placement, offset,
};
use serde::{Deserialize, Serialize};

pub struct Session {
    document: Document,
    comments: Comments,
    text: String,
}

/// One thing that happened in the editor. Offsets are UTF-16, in the text as it was just before
/// the step.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Step {
    Edit {
        from: usize,
        to: usize,
        insert: String,
    },
    /// Undo or redo put a comment back on an exact range that the editor remembered.
    Place { id: String, from: usize, to: usize },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommentView {
    pub id: String,
    pub body: String,
    pub quote: String,
    /// UTF-16 range in the editor text, or `None` if detached.
    pub range: Option<(usize, usize)>,
    pub detached: Option<DetachReason>,
}

#[derive(Debug, Serialize)]
pub struct DocumentView {
    pub name: String,
    pub text: String,
    pub comments: Vec<CommentView>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SaveReply {
    Saved,
    /// The draft or its comments file changed on disk. The one that changed was left alone.
    Conflict {
        missing: bool,
        comments_only: bool,
    },
}

impl Session {
    pub fn open(path: &Path) -> Result<Self, Error> {
        let document = Document::open(path)?;
        let comments = Comments::load(&document)?;
        let text = document.text().to_owned();
        Ok(Self {
            document,
            comments,
            text,
        })
    }

    pub fn path(&self) -> &Path {
        self.document.path()
    }

    pub fn name(&self) -> String {
        let name = self.path().file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    pub fn view(&self) -> Result<DocumentView, Error> {
        Ok(DocumentView {
            name: self.name(),
            text: self.text.clone(),
            comments: self.comment_views()?,
        })
    }

    /// Follows the editor through `steps`, in order.
    pub fn sync(&mut self, steps: &[Step]) -> Result<Vec<CommentView>, Error> {
        for step in steps {
            match step {
                Step::Edit { from, to, insert } => {
                    let edit = Edit::from_utf16(&self.text, *from..*to, insert)?;
                    self.comments.apply_edit(&self.text, &edit)?;
                    edit.apply_to(&mut self.text)?;
                }
                Step::Place { id, from, to } => {
                    let range = offset::utf16_range_to_bytes(&self.text, *from..*to)?;
                    self.comments.set_range(id, &self.text, range)?;
                }
            }
        }
        self.comment_views()
    }

    /// Saves the editor's whole text, then the comments.
    ///
    /// Sending all 50 KB on a save costs nothing noticeable, and it means that a bug in
    /// [`sync`](Self::sync) can't write the wrong words to someone's draft.
    pub fn save(&mut self, text: &str) -> Result<SaveReply, Error> {
        self.adopt(text)?;
        match self.document.save(&self.text) {
            Ok(_) => {}
            Err(Error::Conflict { state, .. }) => {
                return Ok(SaveReply::Conflict {
                    missing: state == DiskState::Missing,
                    comments_only: false,
                });
            }
            Err(e) => return Err(e),
        }
        match self.comments.save(&self.text) {
            Ok(_) => Ok(SaveReply::Saved),
            Err(Error::Conflict { state, .. }) => Ok(SaveReply::Conflict {
                missing: state == DiskState::Missing,
                comments_only: true,
            }),
            Err(e) => Err(e),
        }
    }

    /// Throws away unsaved edits and takes the version on disk. Comments find their passages again.
    pub fn reload(&mut self) -> Result<DocumentView, Error> {
        let document = Document::open(self.document.path())?;
        self.comments.reattach(&self.text, document.text())?;
        self.text = document.text().to_owned();
        self.document = document;
        self.view()
    }

    /// Replaces the version on disk with the editor's. Only for when the writer asks for it.
    pub fn overwrite(&mut self, text: &str) -> Result<SaveReply, Error> {
        self.document = Document::open(self.document.path())?;
        self.save(text)
    }

    pub fn changed_on_disk(&self) -> Result<bool, Error> {
        Ok(self.document.disk_state()? != DiskState::Unchanged)
    }

    /// Takes the editor's text as the truth if the two copies ever differ.
    fn adopt(&mut self, text: &str) -> Result<(), OffsetError> {
        if self.text != text {
            eprintln!("pliny: the editor and Rust disagreed about the text; using the editor's");
            self.comments.reattach(&self.text, text)?;
            text.clone_into(&mut self.text);
        }
        Ok(())
    }

    fn comment_views(&self) -> Result<Vec<CommentView>, Error> {
        self.comments
            .iter()
            .map(|comment| {
                let (range, detached) = match comment.placement() {
                    Placement::Attached { range, .. } => {
                        let range = offset::byte_range_to_utf16(&self.text, range.clone())?;
                        (Some((range.start, range.end)), None)
                    }
                    Placement::Detached(reason) => (None, Some(*reason)),
                };
                Ok(CommentView {
                    id: comment.id().to_owned(),
                    body: comment.body().to_owned(),
                    quote: comment.quote().to_owned(),
                    range,
                    detached,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures");

    struct Copy {
        _folder: tempfile::TempDir,
        path: PathBuf,
    }

    /// Tests only ever touch copies of the fixtures.
    fn copy(name: &str) -> Copy {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(name);
        fs::copy(Path::new(FIXTURES).join(name), &path).unwrap();
        let comments = format!(".pliny/{name}.comments.json");
        if Path::new(FIXTURES).join(&comments).exists() {
            fs::create_dir(folder.path().join(".pliny")).unwrap();
            fs::copy(
                Path::new(FIXTURES).join(&comments),
                folder.path().join(&comments),
            )
            .unwrap();
        }
        Copy {
            _folder: folder,
            path,
        }
    }

    fn edit(from: usize, to: usize, insert: &str) -> Step {
        Step::Edit {
            from,
            to,
            insert: insert.to_owned(),
        }
    }

    fn passage(session: &Session) -> String {
        let (from, to) = session.comment_views().unwrap()[0].range.unwrap();
        let units: Vec<u16> = session.text.encode_utf16().collect();
        String::from_utf16(&units[from..to]).unwrap()
    }

    const PASSAGE: &str = "A printer isn't broken in the sense that a lamp is broken.";

    #[test]
    fn saving_without_edits_keeps_every_byte() {
        for name in [
            "bom.md",
            "crlf.md",
            "draft-10k.md",
            "empty.md",
            "mixed-endings.md",
            "no-final-newline.md",
            "trailing-spaces.md",
        ] {
            let copy = copy(name);
            let before = fs::read(&copy.path).unwrap();
            let mut session = Session::open(&copy.path).unwrap();
            let text = session.view().unwrap().text;
            assert_eq!(session.save(&text).unwrap(), SaveReply::Saved);
            assert_eq!(fs::read(&copy.path).unwrap(), before, "{name}");
        }
    }

    #[test]
    fn invalid_utf8_is_refused() {
        let copy = copy("invalid-utf8.md");
        assert!(matches!(
            Session::open(&copy.path),
            Err(Error::NotUtf8 { .. })
        ));
    }

    #[test]
    fn steps_use_utf16_and_move_the_comment() {
        let copy = copy("draft-10k.md");
        let mut session = Session::open(&copy.path).unwrap();
        assert_eq!(passage(&session), PASSAGE);
        let (from, _) = session.comment_views().unwrap()[0].range.unwrap();
        // An emoji is two UTF-16 units and four bytes, so mixing up the two would show here.
        let views = session.sync(&[edit(0, 0, "🌊"), edit(from + 2 + 2, from + 2 + 2, "🌊")]);
        assert_eq!(views.unwrap()[0].range.unwrap().0, from + 2);
        assert_eq!(passage(&session), PASSAGE.replacen("A ", "A 🌊", 1));
    }

    #[test]
    fn an_autocorrected_word_stays_inside_its_passage() {
        let copy = copy("draft-10k.md");
        let mut session = Session::open(&copy.path).unwrap();
        let (from, to) = session.comment_views().unwrap()[0].range.unwrap();
        let word = from + 2;
        session.sync(&[edit(word, word, "teh ")]).unwrap();
        // macOS replaces the whole word, not just the letters that differ.
        let views = session.sync(&[edit(word, word + 3, "the")]).unwrap();
        assert_eq!(views[0].range, Some((from, to + 4)));
        assert_eq!(passage(&session), PASSAGE.replacen("A ", "A the ", 1));
        // The same just outside each end.
        let views = session.sync(&[edit(from, from, "teh "), edit(from, from + 3, "the")]);
        assert_eq!(views.unwrap()[0].range, Some((from + 4, to + 8)));
        let end = to + 8;
        let views = session.sync(&[edit(end, end, " teh"), edit(end + 1, end + 4, "the")]);
        assert_eq!(views.unwrap()[0].range, Some((from + 4, end)));
    }

    #[test]
    fn deleting_a_passage_detaches_and_place_brings_it_back() {
        let copy = copy("draft-10k.md");
        let mut session = Session::open(&copy.path).unwrap();
        let view = session.comment_views().unwrap().remove(0);
        let (from, to) = view.range.unwrap();
        let after = session.sync(&[edit(from, to, "")]).unwrap();
        assert_eq!(after[0].detached, Some(DetachReason::PassageDeleted));
        let place = Step::Place {
            id: view.id,
            from,
            to,
        };
        session.sync(&[edit(from, from, PASSAGE), place]).unwrap();
        assert_eq!(passage(&session), PASSAGE);
    }

    #[test]
    fn conflict_leaves_the_disk_alone_until_told() {
        let copy = copy("crlf.md");
        let mut session = Session::open(&copy.path).unwrap();
        session.sync(&[edit(0, 0, "Mine. ")]).unwrap();
        let mine = session.text.clone();
        fs::write(&copy.path, "Theirs.\r\n").unwrap();
        assert!(session.changed_on_disk().unwrap());

        let conflict = SaveReply::Conflict {
            missing: false,
            comments_only: false,
        };
        assert_eq!(session.save(&mine).unwrap(), conflict);
        assert_eq!(fs::read(&copy.path).unwrap(), b"Theirs.\r\n");

        assert_eq!(session.overwrite(&mine).unwrap(), SaveReply::Saved);
        assert!(fs::read(&copy.path).unwrap().starts_with(b"Mine. "));
        fs::write(&copy.path, "Theirs again.\r\n").unwrap();
        assert_eq!(session.reload().unwrap().text, "Theirs again.\n");
    }

    #[test]
    fn save_trusts_the_editor_over_our_copy() {
        let copy = copy("draft-10k.md");
        let mut session = Session::open(&copy.path).unwrap();
        let text = format!("New first line\n{}", session.text);
        assert_eq!(session.save(&text).unwrap(), SaveReply::Saved);
        assert_eq!(fs::read_to_string(&copy.path).unwrap(), text);
        assert_eq!(passage(&session), PASSAGE);
    }

    #[test]
    fn comments_file_conflict_is_reported_separately() {
        let copy = copy("draft-10k.md");
        let mut session = Session::open(&copy.path).unwrap();
        session.sync(&[edit(0, 0, "x")]).unwrap();
        let comments = session.document.comments_path();
        fs::write(&comments, "{\"version\": 1, \"other\": true}").unwrap();
        let text = session.text.clone();
        assert_eq!(
            session.save(&text).unwrap(),
            SaveReply::Conflict {
                missing: false,
                comments_only: true
            }
        );
    }
}
