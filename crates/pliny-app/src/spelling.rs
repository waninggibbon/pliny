use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    ptr::NonNull,
    rc::Rc,
    sync::{Arc, Mutex},
};

use block2::RcBlock;
use futures_channel::oneshot;
use futures_util::future::{LocalBoxFuture, join_all};
use gpui::Task;
use objc2_app_kit::NSSpellChecker;
use objc2_foundation::{
    NSArray, NSInteger, NSOrthography, NSRange, NSString, NSTextCheckingResult, NSTextCheckingType,
};
use pliny_doc::{Position, Prose};

/// How much prose goes to the checker at a time. The first part is what's near the cursor and the
/// page, so its marks show first.
const BATCH_BYTES: usize = 8_000;

/// A spelling checker with the system's word lists.
pub(crate) trait Spelling {
    /// Starts a list of the words that the writer ignores in one draft.
    fn open_draft(&self) -> isize;
    fn close_draft(&self, draft: isize);
    /// Finds the misspelled words in each text, as bytes in it.
    fn check(
        &self,
        draft: isize,
        texts: Vec<String>,
    ) -> LocalBoxFuture<'static, Vec<Vec<Range<usize>>>>;
    /// Other spellings of a word, the likeliest first.
    fn guesses(&self, draft: isize, word: &str) -> Vec<String>;
    /// Adds a word to the writer's own list, which other apps use too.
    fn learn(&self, word: &str);
    fn ignore(&self, draft: isize, word: &str);
}

/// The Mac's spelling checker.
///
/// AppKit doesn't say that `NSSpellChecker` can be used from other threads, so Pliny calls it only
/// on the thread that draws the window. `requestCheckingOfString` checks in the background, and
/// calls back on a thread of its own.
pub(crate) struct MacSpelling;

impl Spelling for MacSpelling {
    fn open_draft(&self) -> isize {
        NSSpellChecker::uniqueSpellDocumentTag()
    }

    fn close_draft(&self, draft: isize) {
        NSSpellChecker::sharedSpellChecker().closeSpellDocumentWithTag(draft);
    }

    fn check(
        &self,
        draft: isize,
        texts: Vec<String>,
    ) -> LocalBoxFuture<'static, Vec<Vec<Range<usize>>>> {
        let checker = NSSpellChecker::sharedSpellChecker();
        let requests: Vec<_> = texts
            .into_iter()
            .map(|text| request(&checker, draft, text))
            .collect();
        Box::pin(async move {
            let answers = join_all(requests).await;
            // A request that AppKit drops without an answer finds nothing.
            answers.into_iter().map(Result::unwrap_or_default).collect()
        })
    }

    fn guesses(&self, draft: isize, word: &str) -> Vec<String> {
        let string = NSString::from_str(word);
        let range = NSRange::new(0, string.length());
        let checker = NSSpellChecker::sharedSpellChecker();
        let guesses = checker.guessesForWordRange_inString_language_inSpellDocumentWithTag(
            range, &string, None, draft,
        );
        let guesses =
            guesses.map(|guesses| guesses.iter().map(|guess| guess.to_string()).collect());
        guesses.unwrap_or_default()
    }

    fn learn(&self, word: &str) {
        NSSpellChecker::sharedSpellChecker().learnWord(&NSString::from_str(word));
    }

    fn ignore(&self, draft: isize, word: &str) {
        let checker = NSSpellChecker::sharedSpellChecker();
        checker.ignoreWord_inSpellDocumentWithTag(&NSString::from_str(word), draft);
    }
}

fn request(
    checker: &NSSpellChecker,
    draft: isize,
    text: String,
) -> oneshot::Receiver<Vec<Range<usize>>> {
    let (sender, receiver) = oneshot::channel();
    let string = NSString::from_str(&text);
    let range = NSRange::new(0, string.length());
    let sender = Mutex::new(Some(sender));
    let answer = RcBlock::new(
        move |_: NSInteger,
              results: NonNull<NSArray<NSTextCheckingResult>>,
              _: NonNull<NSOrthography>,
              _: NSInteger| {
            // SAFETY: AppKit passes an array that stays valid while the block runs.
            let results = unsafe { results.as_ref() };
            let misspelled = results.iter().filter_map(|result| {
                if !result.resultType().contains(NSTextCheckingType::Spelling) {
                    return None;
                }
                let range = result.range();
                byte_range(
                    &text,
                    range.location..range.location.checked_add(range.length)?,
                )
            });
            let misspelled = misspelled.collect();
            let sender = sender.lock().ok().and_then(|mut sender| sender.take());
            let Some(sender) = sender else {
                return;
            };
            if let Err(unwanted) = sender.send(misspelled) {
                // The draft stopped waiting, because its text changed.
                drop(unwanted);
            }
        },
    );
    // SAFETY: there are no options, and the block takes what the method passes.
    unsafe {
        checker
            .requestCheckingOfString_range_types_options_inSpellDocumentWithTag_completionHandler(
                &string,
                range,
                NSTextCheckingType::Spelling.bits(),
                None,
                draft,
                Some(&answer),
            );
    }
    receiver
}

/// The bytes of a range of UTF-16 code units, unless it starts or ends inside a character.
pub(crate) fn byte_range(text: &str, units: Range<usize>) -> Option<Range<usize>> {
    let byte_offset = |target: usize| {
        let mut counted = 0;
        for (offset, character) in text.char_indices() {
            if counted >= target {
                return (counted == target).then_some(offset);
            }
            counted += character.len_utf16();
        }
        (counted == target).then_some(text.len())
    };
    let range = byte_offset(units.start)?..byte_offset(units.end)?;
    (range.start < range.end).then_some(range)
}

/// What one open draft knows about its spelling.
pub(crate) struct DraftSpelling {
    pub checker: Rc<dyn Spelling>,
    /// The draft's list of ignored words.
    pub draft: isize,
    pub found: Arc<Found>,
    pub marks: Vec<Mark>,
    /// Whether the writer is typing the word at the cursor, which has no mark until they leave it.
    pub is_typing: bool,
    /// Counts the changes to the text, so that what's found in an older text is dropped.
    pub version: u64,
    /// Checks what changed. The next change to the text cancels it.
    pub checking: Option<Task<()>>,
}

impl DraftSpelling {
    pub fn new(checker: Rc<dyn Spelling>) -> Self {
        Self {
            draft: checker.open_draft(),
            checker,
            found: Arc::default(),
            marks: Vec::new(),
            is_typing: false,
            version: 0,
            checking: None,
        }
    }
}

impl Drop for DraftSpelling {
    fn drop(&mut self) {
        self.checker.close_draft(self.draft);
    }
}

/// A misspelled word that the writer asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Misspelling {
    pub mark: Mark,
    pub guesses: Vec<String>,
    /// The version of the text that the mark is in.
    pub version: u64,
}

/// A misspelled word in the draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Mark {
    pub section: usize,
    /// Bytes in the section's source, which can have markdown symbols in the word.
    pub range: Range<usize>,
    /// The word as the checker read it.
    pub word: String,
}

/// What the checker found in each text of prose.
pub(crate) type Found = HashMap<String, Vec<Range<usize>>>;

pub(crate) fn marks(prose: &[Prose], found: &Found) -> Vec<Mark> {
    let mut marks = Vec::new();
    for prose in prose {
        let Some(ranges) = found.get(&prose.text) else {
            continue;
        };
        for range in ranges {
            let word = prose.text.get(range.clone());
            let source = prose.source_range(range.clone());
            if let Some((word, source)) = word.zip(source) {
                marks.push(Mark {
                    section: prose.section,
                    range: source,
                    word: word.into(),
                });
            }
        }
    }
    marks
}

/// The texts that the checker hasn't read, in parts, with those nearest to a place in `near` first.
pub(crate) fn to_check(prose: &[Prose], found: &Found, near: &[Position]) -> Vec<Vec<String>> {
    let distance = |prose: &Prose| {
        let to = |place: &Position| {
            let sections = place.section.abs_diff(prose.section);
            let bytes = if place.offset < prose.block.start {
                prose.block.start - place.offset
            } else {
                place.offset.saturating_sub(prose.block.end)
            };
            (sections, if sections == 0 { bytes } else { 0 })
        };
        near.iter().map(to).min().unwrap_or_default()
    };
    let mut missing: Vec<&Prose> = prose
        .iter()
        .filter(|prose| !found.contains_key(&prose.text))
        .collect();
    missing.sort_by_key(|prose| distance(prose));
    let mut seen = HashSet::new();
    let mut batches: Vec<Vec<String>> = Vec::new();
    let mut size = 0;
    for prose in missing {
        if !seen.insert(prose.text.as_str()) {
            continue;
        }
        match batches.last_mut() {
            Some(batch) if size < BATCH_BYTES => batch.push(prose.text.clone()),
            _ => {
                batches.push(vec![prose.text.clone()]);
                size = 0;
            }
        }
        size += prose.text.len();
    }
    batches
}

#[cfg(test)]
mod tests {
    use pliny_doc::Document;

    use super::*;

    #[test]
    fn utf16_ranges_become_bytes() {
        let text = "été 👍🏽 最初 x";
        assert_eq!(byte_range(text, 0..3), Some(0..5));
        assert_eq!(&text[byte_range(text, 4..8).unwrap()], "👍🏽");
        assert_eq!(&text[byte_range(text, 9..11).unwrap()], "最初");
        assert_eq!(&text[byte_range(text, 12..13).unwrap()], "x");
        assert_eq!(byte_range(text, 5..6), None, "inside an emoji");
        assert_eq!(byte_range(text, 12..14), None, "past the end");
        assert_eq!(byte_range(text, 3..3), None);
        assert_eq!(byte_range("", 0..0), None);
    }

    #[test]
    fn marks_are_in_the_source() {
        let text = "Teh **brd** rose.\n\n`teh` code\n\nun**believ**abel\n";
        let prose = Prose::of(&Document::new([text]));
        let mut found = Found::new();
        found.insert("Teh brd rose.".into(), vec![0..3, 4..7]);
        let whole = 0..12;
        found.insert("unbelievabel".into(), vec![whole]);
        let marks = marks(&prose, &found);
        let shown: Vec<(&str, &str)> = marks
            .iter()
            .map(|mark| (&text[mark.range.clone()], mark.word.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("Teh", "Teh"),
                ("brd", "brd"),
                ("un**believ**abel", "unbelievabel")
            ]
        );
    }

    #[test]
    fn what_is_near_is_checked_first_and_once() {
        let paragraphs: Vec<String> = (0..12)
            .map(|index| format!("{index} {}", "word ".repeat(400)))
            .collect();
        let text = paragraphs.join("\n\n") + "\n\nOne\n\nOne\n\nKnown\n";
        let prose = Prose::of(&Document::new([text.as_str()]));
        let mut found = Found::new();
        found.insert("Known".into(), Vec::new());
        let end = Position {
            section: 0,
            offset: text.len(),
        };
        let batches = to_check(&prose, &found, &[end]);
        assert_eq!(batches[0][0], "One");
        let all: Vec<&String> = batches.iter().flatten().collect();
        assert_eq!(all.len(), 13, "each text once, and none that's known");
        assert!(batches.len() > 1);
    }
}
