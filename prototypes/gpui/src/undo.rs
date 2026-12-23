//! Undo history.
//!
//! Each step is one replacement: what was there, and what replaced it. A run of typing merges into
//! one step until something closes it, such as a pause.

use std::ops::Range;
use std::time::{Duration, Instant};

/// Typing after a longer pause than this starts a new step.
pub const PAUSE: Duration = Duration::from_millis(1000);

/// What kind of change an edit is. Only edits of the same kind merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Typing,
    Deleting,
    /// Paste, cut and anything else that is always its own step.
    Single,
}

/// What undo restores besides the text.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    pub anchor: usize,
    pub head: usize,
    /// Each comment's id and passage.
    pub comments: Vec<(String, Option<Range<usize>>)>,
}

/// A replacement of `removed` at `start` by `inserted`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub start: usize,
    pub removed: String,
    pub inserted: String,
}

impl Change {
    fn inserted_range(&self) -> Range<usize> {
        self.start..self.start + self.inserted.len()
    }

    /// Folds in a later change, if the two touch. `next.start` counts bytes after this change.
    fn absorb(&mut self, next: &Change) -> bool {
        let ours = self.inserted_range();
        let theirs = next.start..next.start + next.removed.len();
        if theirs.start > ours.end || theirs.end < ours.start {
            return false;
        }
        // What the next change removed beyond our text on either side was there from the start.
        let left = ours.start.saturating_sub(theirs.start);
        let right = theirs.end.saturating_sub(ours.end);
        let removed_left = &next.removed[..left];
        let removed_right = &next.removed[next.removed.len() - right..];
        self.removed = [removed_left, &self.removed, removed_right].concat();

        let kept_left = theirs.start.saturating_sub(ours.start);
        let kept_right = theirs
            .end
            .saturating_sub(ours.start)
            .min(self.inserted.len());
        self.inserted = [
            &self.inserted[..kept_left],
            &next.inserted,
            &self.inserted[kept_right..],
        ]
        .concat();
        self.start -= left;
        true
    }
}

#[derive(Debug, Clone)]
pub struct Step {
    pub change: Change,
    pub before: Snapshot,
    pub after: Snapshot,
    kind: Kind,
}

#[derive(Debug, Default)]
pub struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// When the newest step last grew, while it can still grow.
    open: Option<Instant>,
}

impl History {
    /// Records a change. `composing` keeps an input method's half-typed text in one step however
    /// long it takes.
    pub fn record(
        &mut self,
        change: Change,
        kind: Kind,
        composing: bool,
        before: Snapshot,
        after: Snapshot,
        now: Instant,
    ) {
        self.redo.clear();
        let fresh = self
            .open
            .is_some_and(|last| composing || now.duration_since(last) < PAUSE);
        self.open = (kind != Kind::Single).then_some(now);
        if fresh
            && let Some(step) = self.undo.last_mut()
            && step.kind == kind
            && step.change.absorb(&change)
        {
            step.after = after;
            // A cancelled composition leaves nothing to undo.
            if step.change.removed == step.change.inserted {
                self.undo.pop();
                self.open = None;
            }
            return;
        }
        self.undo.push(Step {
            change,
            before,
            after,
            kind,
        });
    }

    /// Ends the current step, so that the next edit starts a new one.
    pub fn close_step(&mut self) {
        self.open = None;
    }

    /// Moves a step to the redo list and returns it to be reverted.
    pub fn undo(&mut self) -> Option<&Step> {
        self.open = None;
        self.redo.push(self.undo.pop()?);
        self.redo.last()
    }

    pub fn redo(&mut self) -> Option<&Step> {
        self.open = None;
        self.undo.push(self.redo.pop()?);
        self.undo.last()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Doc {
        text: String,
        history: History,
        now: Instant,
    }

    impl Doc {
        fn new(text: &str) -> Self {
            let (text, history, now) = (text.to_owned(), History::default(), Instant::now());
            Self { text, history, now }
        }

        fn edit(&mut self, range: Range<usize>, inserted: &str, kind: Kind) {
            let change = Change {
                start: range.start,
                removed: self.text[range.clone()].to_owned(),
                inserted: inserted.to_owned(),
            };
            self.text.replace_range(range, inserted);
            let (before, after) = Default::default();
            self.history
                .record(change, kind, false, before, after, self.now);
        }

        fn undo(&mut self) -> bool {
            let Some(Step { change, .. }) = self.history.undo().cloned() else {
                return false;
            };
            self.text
                .replace_range(change.inserted_range(), &change.removed);
            true
        }

        fn redo(&mut self) -> bool {
            let Some(Step { change, .. }) = self.history.redo().cloned() else {
                return false;
            };
            let end = change.start + change.removed.len();
            self.text.replace_range(change.start..end, &change.inserted);
            true
        }
    }

    #[test]
    fn typing_merges_until_a_pause() {
        let mut doc = Doc::new("ab");
        doc.edit(1..1, "x", Kind::Typing);
        doc.edit(2..2, "y", Kind::Typing);
        doc.now += PAUSE;
        doc.edit(3..3, "z", Kind::Typing);
        assert_eq!(doc.text, "axyzb");
        assert!(doc.undo());
        assert_eq!(doc.text, "axyb");
        assert!(doc.undo());
        assert_eq!(doc.text, "ab");
        assert!(!doc.undo());
        assert!(doc.redo() && doc.redo() && !doc.redo());
        assert_eq!(doc.text, "axyzb");
    }

    #[test]
    fn deleting_both_ways_merges_but_not_with_typing() {
        let mut doc = Doc::new("abcdef");
        doc.edit(2..3, "", Kind::Deleting);
        doc.edit(1..2, "", Kind::Deleting);
        doc.edit(1..2, "", Kind::Deleting);
        doc.edit(1..1, "X", Kind::Typing);
        assert_eq!(doc.text, "aXef");
        doc.undo();
        assert_eq!(doc.text, "aef");
        doc.undo();
        assert_eq!(doc.text, "abcdef");
    }

    #[test]
    fn closing_a_step_or_moving_away_splits() {
        let mut doc = Doc::new("abcd");
        doc.edit(0..0, "1", Kind::Typing);
        doc.history.close_step();
        doc.edit(1..1, "2", Kind::Typing);
        doc.edit(6..6, "3", Kind::Typing);
        doc.edit(7..7, "p", Kind::Single);
        doc.edit(8..8, "4", Kind::Typing);
        let mut texts = vec![doc.text.clone()];
        while doc.undo() {
            texts.push(doc.text.clone());
        }
        assert_eq!(
            texts,
            [
                "12abcd3p4",
                "12abcd3p",
                "12abcd3",
                "12abcd",
                "1abcd",
                "abcd"
            ]
        );
    }

    #[test]
    fn a_composition_is_one_step_and_a_cancelled_one_is_none() {
        let mut doc = Doc::new("[old]");
        doc.edit(1..4, "k", Kind::Typing);
        doc.edit(1..2, "か", Kind::Typing);
        doc.edit(1..4, "蚊", Kind::Typing);
        doc.undo();
        assert_eq!(doc.text, "[old]");
        doc.edit(1..1, "´", Kind::Typing);
        doc.edit(1..3, "", Kind::Typing);
        assert_eq!(doc.text, "[old]");
        assert!(!doc.undo());
    }

    #[test]
    fn overlapping_changes_merge_exactly() {
        let mut change = Change {
            start: 5,
            removed: "R".into(),
            inserted: "12345".into(),
        };
        // Removes two bytes before, all of ours, and one after.
        let wide = Change {
            start: 3,
            removed: "ab12345c".into(),
            inserted: "!".into(),
        };
        assert!(change.absorb(&wide));
        let expected = Change {
            start: 3,
            removed: "abRc".into(),
            inserted: "!".into(),
        };
        assert_eq!(change, expected);
    }
}
