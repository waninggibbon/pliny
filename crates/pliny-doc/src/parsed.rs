use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::markdown::{self, Block};

/// How many texts an edit can try before the first of them has to be parsed again.
const TRIED: usize = 8;

/// One section's text and the blocks in it. Everything that reads a draft shares this.
#[derive(Debug)]
pub(crate) struct Parsed {
    pub text: String,
    pub blocks: Vec<Block>,
    /// What edits have made of this text, with the latest last.
    tried: Mutex<Vec<Arc<Self>>>,
}

impl Parsed {
    pub fn new(text: String) -> Arc<Self> {
        Arc::new(Self {
            blocks: markdown::parse(&text),
            text,
            tried: Mutex::default(),
        })
    }

    /// The same for a text that an edit makes of this one. An edit has to try its text before it
    /// goes in the document, so this remembers the last few.
    pub fn with_text(self: &Arc<Self>, text: String) -> Arc<Self> {
        if text == self.text {
            return Arc::clone(self);
        }
        let mut tried = self.tried();
        let known = tried.iter().position(|parsed| parsed.text == text);
        let parsed = match known {
            Some(index) => tried.remove(index),
            None => Self::new(text),
        };
        if tried.len() == TRIED {
            tried.remove(0);
        }
        tried.push(Arc::clone(&parsed));
        parsed
    }

    fn tried(&self) -> MutexGuard<'_, Vec<Arc<Self>>> {
        self.tried.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A section's text with its blocks, once something asks for them. Copies of a document share it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Latest(Arc<Mutex<State>>);

#[derive(Debug)]
enum State {
    /// The text has changed since this, if there was anything before it.
    Before(Option<Arc<Parsed>>),
    Now(Arc<Parsed>),
}

impl Default for State {
    fn default() -> Self {
        Self::Before(None)
    }
}

impl Latest {
    /// `text` is the section's text, which this needs only if nothing has asked for it before.
    pub fn get(&self, text: impl FnOnce() -> String) -> Arc<Parsed> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let parsed = match &*state {
            State::Now(parsed) => return Arc::clone(parsed),
            State::Before(Some(before)) => {
                let parsed = before.with_text(text());
                // Something can still hold the text before. It would hold every later one too.
                before.tried().clear();
                parsed
            }
            State::Before(None) => Parsed::new(text()),
        };
        *state = State::Now(Arc::clone(&parsed));
        parsed
    }

    /// The same for the section after a change to its text.
    pub fn after_change(&self) -> Self {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let before = match &*state {
            State::Now(parsed) => Some(Arc::clone(parsed)),
            State::Before(before) => before.clone(),
        };
        Self(Arc::new(Mutex::new(State::Before(before))))
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        Command, Document, Outcome, Position, Selection, View, ViewMode, Viewpoint, Words,
        markdown::PARSED,
    };

    const PARAGRAPH: &str = "The jar *stays* on the shelf and the **lid** does too.\n\n";

    /// How often the parser reads all of a draft for a key and for everything that Pliny shows
    /// after it.
    fn full_parses(draft: &str, offset: usize, mode: ViewMode, command: &Command) -> usize {
        let mut document = Document::new([draft]);
        let cursor = Selection::cursor(Position { section: 0, offset });
        let mut viewpoint = Viewpoint::new(&document, cursor, mode);
        View::new(&document, 0, mode).unwrap();
        PARSED.take();
        let outcome = command.run(&mut document, &mut viewpoint);
        assert_eq!(outcome, Ok(Outcome::Done));
        View::new(&document, 0, mode).unwrap();
        let copy = document.without_history();
        viewpoint.format_state(&copy).unwrap();
        Words::with_outline(&copy);
        let lengths = PARSED.take();
        lengths
            .iter()
            .filter(|length| **length > draft.len() / 2)
            .count()
    }

    #[test]
    fn a_key_parses_the_draft_once() {
        let draft = PARAGRAPH.repeat(8);
        let offset = PARAGRAPH.len() * 4 + "The ja".len();
        let typed = |text: &str| Command::Type(text.into());
        let keys = [
            (typed("a"), [1, 1]),
            (typed(" "), [1, 1]),
            (typed("*"), [1, 1]),
            (Command::Backspace, [1, 1]),
            // In faded mode, the text before the cursor decides what Enter does.
            (Command::NewLine, [1, 2]),
        ];
        for (command, expected) in keys {
            let modes = [ViewMode::Hidden, ViewMode::Faded];
            let counts = modes.map(|mode| full_parses(&draft, offset, mode, &command));
            assert_eq!(counts, expected, "{command:?}");
        }
    }
}
