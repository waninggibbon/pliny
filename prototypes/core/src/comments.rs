use std::cell::OnceCell;
use std::fs;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::ops::Range;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::anchor::{Anchor, MatchMethod, NoMatch, Passage};
use crate::files::{read_if_present, write_atomic};
use crate::offset::check_range;
use crate::{DiskState, Document, Edit, Error, OffsetError, SaveOutcome};

const FORMAT_VERSION: u32 = 1;

/// A comment on a passage of the draft.
#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    id: String,
    body: String,
    placement: Placement,
    /// The passage as of the last save, load or manual placement, or just before it was deleted.
    anchor: Anchor,
    recovery: Option<Recovery>,
}

/// Where a comment is now.
#[derive(Debug, Clone, PartialEq)]
pub enum Placement {
    /// `range` is in UTF-8 bytes of the editor text. It is never empty.
    Attached {
        range: Range<usize>,
        matched: MatchMethod,
    },
    Detached(DetachReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetachReason {
    /// An edit in this editor removed or replaced the whole passage.
    PassageDeleted,
    /// The text changed elsewhere and nothing in it is close enough.
    NotFound,
    /// The text changed elsewhere and more than one place could be the passage.
    Ambiguous,
}

/// What a passage looked like before deletions started eating into it, so that undo can bring the
/// comment back whole.
#[derive(Debug, Clone, PartialEq)]
struct Recovery {
    passage: Passage,
    /// Where the passage was, including anything typed there since.
    region: Range<usize>,
}

impl Comment {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn body(&self) -> &str {
        &self.body
    }

    /// The passage's words when last recorded. For an attached comment, slice the editor text with
    /// [`range`](Self::range) to get the current words.
    pub fn quote(&self) -> &str {
        &self.anchor.passage.quote
    }

    pub fn placement(&self) -> &Placement {
        &self.placement
    }

    /// The passage's current range in UTF-8 bytes, or `None` if the comment is detached.
    pub fn range(&self) -> Option<Range<usize>> {
        match &self.placement {
            Placement::Attached { range, .. } => Some(range.clone()),
            Placement::Detached(_) => None,
        }
    }

    fn apply_edit(&mut self, before: &str, edit: &Edit, after: &OnceCell<String>) {
        let Range { start: a, end: b } = edit.range;
        let mut typed_inside = false;
        if let Placement::Attached { range, .. } = &mut self.placement {
            if a < range.end && b > range.start && a < b && self.recovery.is_none() {
                self.recovery = Some(Recovery {
                    passage: Passage::capture(before, range),
                    region: range.clone(),
                });
            }
            let old = range.clone();
            match move_range(&old, edit) {
                Some(moved) => {
                    typed_inside = !edit.insert.is_empty()
                        && a < old.end
                        && b > old.start
                        && a >= old.start
                        && b <= old.end;
                    *range = moved;
                }
                None => {
                    self.placement = Placement::Detached(DetachReason::PassageDeleted);
                    if let Some(recovery) = &self.recovery {
                        self.anchor = Anchor {
                            start: old.start,
                            passage: recovery.passage.clone(),
                            lookalike: None,
                        };
                    }
                }
            }
        }

        let Some(recovery) = &mut self.recovery else {
            return;
        };
        let touched = recovery.absorb(edit);
        if touched && !edit.insert.is_empty() {
            let after = after.get_or_init(|| [&before[..a], &edit.insert, &before[b..]].concat());
            if let Some(range) = recovery.passage.find_restored(after, &recovery.region) {
                let matched = MatchMethod::ExactQuote;
                self.placement = Placement::Attached { range, matched };
                self.recovery = None;
                return;
            }
        }
        // New words in the passage make it a new version, and the next deletion should record that.
        if typed_inside {
            self.recovery = None;
        }
    }

    /// Records the passage as it is in `text`.
    fn record(&mut self, text: &str) -> Result<(), OffsetError> {
        match &self.placement {
            Placement::Attached { range, .. } => {
                check_range(text, range)?;
                self.anchor = Anchor::capture(text, range);
            }
            // The passage is gone, so any similar text that remains is something else.
            Placement::Detached(DetachReason::PassageDeleted) => {
                self.anchor.lookalike = self.anchor.passage.lookalike(text, None);
            }
            Placement::Detached(_) => {}
        }
        Ok(())
    }

    fn locate(&mut self, text: &str) {
        let was_detached = match self.placement {
            Placement::Attached { .. } => None,
            Placement::Detached(reason) => Some(reason),
        };
        self.recovery = None;
        self.placement = match self.anchor.locate(text, was_detached.is_some()) {
            Ok((range, matched)) => Placement::Attached { range, matched },
            Err(reason) => Placement::Detached(was_detached.unwrap_or(match reason {
                NoMatch::NotFound => DetachReason::NotFound,
                NoMatch::Ambiguous => DetachReason::Ambiguous,
            })),
        };
    }
}

impl Recovery {
    /// Moves the region through an edit and returns whether the edit touched it. Unlike a comment's
    /// range, the region grows to include text typed at its edges.
    fn absorb(&mut self, edit: &Edit) -> bool {
        let Range { start: a, end: b } = edit.range;
        let Range { start, end } = self.region;
        let shift = |x: usize| x - b + a + edit.insert.len();
        let touched = a <= end && b >= start;
        if touched {
            self.region = a.min(start)..shift(end.max(b));
        } else if b < start {
            self.region = shift(start)..shift(end);
        }
        touched
    }
}

/// Moves a passage's range through an edit, or returns `None` if nothing of the passage is left.
fn move_range(range: &Range<usize>, edit: &Edit) -> Option<Range<usize>> {
    let Range { start: a, end: b } = edit.range;
    let Range { start, end } = *range;
    let shift = |x: usize| x - b + a + edit.insert.len();
    if b <= start {
        Some(shift(start)..shift(end))
    } else if a >= end {
        Some(start..end)
    } else if a <= start && b >= end {
        None
    } else {
        let new_start = if a < start { shift(b) } else { start };
        let new_end = if b > end { a } else { shift(end) };
        Some(new_start..new_end)
    }
}

/// All the comments on one document, and the file they are saved in.
///
/// # How comments follow edits
///
/// - Text typed right before or right after a passage stays outside it. Text typed or replaced
///   within it joins it.
/// - An edit that crosses one end of a passage trims it. The replacement text stays outside.
/// - An edit that removes or replaces the whole passage detaches the comment, with
///   [`DetachReason::PassageDeleted`]. The comment keeps its words and is still saved.
/// - If the deleted words come back in the same place, as with undo, the comment reattaches. This
///   also restores a trimmed passage. An undo that brings the text back in a different form may not
///   be recognised, so an editor that needs certainty can clone `Comments` into its undo history.
#[derive(Debug, Clone)]
pub struct Comments {
    path: PathBuf,
    disk: Option<Vec<u8>>,
    comments: Vec<Comment>,
}

impl Comments {
    /// Reads the document's comments and finds each one's passage in its current text. If there is
    /// no comments file yet, the result is empty.
    ///
    /// Check each comment's [`placement`](Comment::placement) for how it matched, or why it didn't.
    pub fn load(document: &Document) -> Result<Self, Error> {
        let mut path = document.comments_path();
        if let Ok(target) = fs::canonicalize(&path) {
            path = target;
        }
        let disk = read_if_present(&path).map_err(Error::io(&path))?;
        let comments = match &disk {
            Some(bytes) => parse(bytes, document.text(), &path)?,
            None => Vec::new(),
        };
        Ok(Self {
            path,
            disk,
            comments,
        })
    }

    /// Saves every comment, recording passages as they are in `text`. `text` must be the text that
    /// the edits passed to [`apply_edit`](Self::apply_edit) led to.
    ///
    /// Creates `.pliny/` if needed. Returns [`Error::Conflict`] if the comments file changed on
    /// disk since it was read.
    pub fn save(&mut self, text: &str) -> Result<SaveOutcome, Error> {
        for comment in &mut self.comments {
            comment.record(text)?;
        }
        let bytes = self.to_json(text)?;
        let disk = read_if_present(&self.path).map_err(Error::io(&self.path))?;
        let nothing_to_save = disk.is_none() && self.disk.is_none() && self.comments.is_empty();
        if nothing_to_save || disk.as_ref() == Some(&bytes) {
            self.disk = disk;
            return Ok(SaveOutcome::Unchanged);
        }
        if disk != self.disk {
            let state = match disk {
                Some(_) => DiskState::Changed,
                None => DiskState::Missing,
            };
            let path = self.path.clone();
            return Err(Error::Conflict { path, state });
        }
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder).map_err(Error::io(folder))?;
        }
        let permissions = fs::metadata(&self.path).ok().map(|m| m.permissions());
        if permissions.as_ref().is_some_and(|p| p.readonly()) {
            let path = self.path.clone();
            return Err(Error::ReadOnly { path });
        }
        write_atomic(&self.path, &bytes, permissions).map_err(Error::io(&self.path))?;
        self.disk = Some(bytes);
        Ok(SaveOutcome::Written)
    }

    /// Adds a comment on `range` (UTF-8 bytes) of `text` and returns its id.
    pub fn add(
        &mut self,
        text: &str,
        range: Range<usize>,
        body: impl Into<String>,
    ) -> Result<String, OffsetError> {
        let (placement, anchor) = place(text, range)?;
        let id = new_id();
        self.comments.push(Comment {
            id: id.clone(),
            body: body.into(),
            placement,
            anchor,
            recovery: None,
        });
        Ok(id)
    }

    /// Puts an existing comment on `range` (UTF-8 bytes) of `text`. Use it to reattach a comment by
    /// hand, or when the editor tracks ranges itself.
    pub fn set_range(&mut self, id: &str, text: &str, range: Range<usize>) -> Result<(), Error> {
        let comment = self
            .comments
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or_else(|| Error::UnknownComment(id.to_owned()))?;
        (comment.placement, comment.anchor) = place(text, range)?;
        comment.recovery = None;
        Ok(())
    }

    /// Deletes a comment and returns it.
    pub fn remove(&mut self, id: &str) -> Option<Comment> {
        let index = self.comments.iter().position(|c| c.id == id)?;
        Some(self.comments.remove(index))
    }

    pub fn get(&self, id: &str) -> Option<&Comment> {
        self.comments.iter().find(|c| c.id == id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Comment> {
        self.comments.iter()
    }

    /// Moves every comment through one edit. Call it before changing the text: `text_before` is the
    /// text that the edit's offsets refer to. On error nothing moves.
    pub fn apply_edit(&mut self, text_before: &str, edit: &Edit) -> Result<(), OffsetError> {
        check_range(text_before, &edit.range)?;
        let after = OnceCell::new();
        for comment in &mut self.comments {
            comment.apply_edit(text_before, edit, &after);
        }
        Ok(())
    }

    /// Finds every passage again after the text was replaced from outside, such as when reloading a
    /// file that changed on disk. `old_text` is the text the comments were following.
    pub fn reattach(&mut self, old_text: &str, new_text: &str) -> Result<(), OffsetError> {
        if old_text == new_text {
            return Ok(());
        }
        for comment in &mut self.comments {
            comment.record(old_text)?;
        }
        for comment in &mut self.comments {
            comment.locate(new_text);
        }
        Ok(())
    }

    fn to_json(&self, text: &str) -> Result<Vec<u8>, Error> {
        let file = CommentsFile {
            version: FORMAT_VERSION,
            text_hash: hash(text),
            comments: self.comments.iter().map(SavedComment::from).collect(),
        };
        let mut bytes = serde_json::to_vec_pretty(&file).map_err(|source| {
            let path = self.path.clone();
            Error::BadCommentsFile { path, source }
        })?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

fn place(text: &str, range: Range<usize>) -> Result<(Placement, Anchor), OffsetError> {
    check_range(text, &range)?;
    if range.is_empty() {
        return Err(OffsetError::EmptyPassage);
    }
    let anchor = Anchor::capture(text, &range);
    let matched = MatchMethod::Position;
    Ok((Placement::Attached { range, matched }, anchor))
}

#[derive(Deserialize)]
struct FileVersion {
    version: u32,
}

#[derive(Serialize, Deserialize)]
struct CommentsFile {
    version: u32,
    /// Hash of the editor text the positions refer to. If it still matches, positions are certain.
    text_hash: String,
    comments: Vec<SavedComment>,
}

#[derive(Serialize, Deserialize)]
struct SavedComment {
    id: String,
    body: String,
    #[serde(flatten)]
    anchor: Anchor,
    detached: Option<DetachReason>,
}

impl From<&Comment> for SavedComment {
    fn from(comment: &Comment) -> Self {
        Self {
            id: comment.id.clone(),
            body: comment.body.clone(),
            anchor: comment.anchor.clone(),
            detached: match comment.placement {
                Placement::Attached { .. } => None,
                Placement::Detached(reason) => Some(reason),
            },
        }
    }
}

fn parse(bytes: &[u8], text: &str, path: &std::path::Path) -> Result<Vec<Comment>, Error> {
    let bad_file = |source| Error::BadCommentsFile {
        path: path.to_owned(),
        source,
    };
    let FileVersion { version } = serde_json::from_slice(bytes).map_err(bad_file)?;
    if version != FORMAT_VERSION {
        let path = path.to_owned();
        return Err(Error::UnsupportedCommentsVersion { path, version });
    }
    let file: CommentsFile = serde_json::from_slice(bytes).map_err(bad_file)?;
    let same_text = file.text_hash == hash(text);
    let comments = file.comments.into_iter().map(|saved| {
        let trusted = same_text && saved.anchor.is_at_start(text);
        let placement = match saved.detached {
            Some(reason) => Placement::Detached(reason),
            None => Placement::Attached {
                // Only a placeholder unless `trusted`. `locate` replaces it below.
                range: if trusted { saved.anchor.range() } else { 0..0 },
                matched: MatchMethod::Position,
            },
        };
        let mut comment = Comment {
            id: saved.id,
            body: saved.body,
            anchor: saved.anchor,
            placement,
            recovery: None,
        };
        let settled = match comment.placement {
            Placement::Attached { .. } => trusted,
            Placement::Detached(_) => same_text,
        };
        if !settled {
            comment.locate(text);
        }
        comment
    });
    Ok(comments.collect())
}

/// 64-bit FNV-1a, in hex. Written out here because std's hasher may change between releases.
fn hash(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

/// A random id. std seeds `RandomState` from the system's random source.
fn new_id() -> String {
    let random = || RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", random(), random())
}
