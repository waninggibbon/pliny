use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Instant,
};

use futures_util::{FutureExt as _, future::Shared};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, Pixels,
    SharedString, Subscription, Task, TaskExt as _, px,
};
use pliny_core::{
    Asked, Draft, DraftPlace, Event, FileAccess, FileError, Finished, Problem, Recovered,
    SAVE_PAUSE, Theirs, Work,
};
use pliny_doc::{
    Command, Document, Fallback, FormatState, Formats, Found, FromHtml, Mark, Outline,
    ParagraphStyle, Part, PastedHtml, Position, Prose, Search, SelectedStyle, Selection, ViewMode,
    Viewpoint, Words, read_pasted_html,
};
use pliny_editor::{Editor, EditorEvent, EditorPlace, Passage, PassageLook, Tokens};

use crate::{
    bars::WordCount,
    clipboard::{self, Formatted},
    spelling::{self, DraftSpelling, Misspelling, Spelling},
};

/// HTML or RTF up to this long becomes markdown in a few milliseconds, so it's pasted right away.
const QUICK_PASTE: usize = 32 << 10;

/// One open draft with its text, and everything that keeps the text safe. It goes on by itself
/// whether or not it's on screen.
///
/// It emits what only the window can do something about, and calls `notify` when anything else
/// that shows has changed.
pub(crate) struct OpenDraft {
    files: Arc<dyn FileAccess>,
    draft: Draft,
    editor: Entity<Editor>,
    _editor_events: [Subscription; 2],

    /// Where the draft's words are, unless that isn't known yet for the text as it is now.
    words: Option<Words>,
    /// The draft's sections, which can be from right before the last change.
    outline: Arc<Outline>,
    /// The text that the outline is from.
    outlined: Document,
    /// The section with the cursor. It's an index into the parts of the outline.
    part: Option<usize>,
    /// The section that the writer chose while `words` wasn't known, and the space above the draft.
    /// Whatever the writer does next cancels it.
    next_part: Option<(Part, Pixels)>,
    /// Finds the words and the sections. The next change to the text cancels it.
    counting: Option<Task<()>>,
    /// What the bottom row shows, which can be from right before the last change.
    word_count: Option<WordCount>,
    /// What the text at the cursor or in the selection has. It can be from right before the last
    /// change.
    formats: FormatState,
    /// Reads the formats. The next change to the text or the selection cancels it.
    reading: Option<Task<()>>,
    spelling: DraftSpelling,
    finding: Finding,

    working: Option<Working>,
    /// Calls `go_on` when something is due.
    next_due: Option<Task<()>>,
    /// Ends the run of typing that one undo takes back.
    pause: Option<Task<()>>,

    /// What the draft was asked and hasn't answered yet. It answers in this order.
    pending: VecDeque<Pending>,
    closing: Option<Closing>,
    /// Goes away with the next edit or move.
    passing_problem: Option<SharedString>,
    /// Why the last answer to a conflict didn't work.
    conflict_problem: Option<Problem>,
    /// Turns the latest formatted paste into markdown, after the pastes before it. Its number
    /// tells it apart from those.
    pasting: Option<(u64, Task<()>)>,
    pastes: u64,
    /// Where each paste that's still becoming markdown goes, in the order they were asked for.
    paste_places: VecDeque<PastePlace>,
}

fn pictures_message(left_out: usize) -> Option<String> {
    match left_out {
        0 => None,
        1 => Some("Pliny left out a picture, because it isn't on the web".into()),
        count => Some(format!(
            "Pliny left out {count} pictures, because they aren't on the web"
        )),
    }
}

/// What the window says about a paste of formatted text that went in as its plain text.
pub(crate) fn fallback_message(fallback: Fallback, is_empty: bool) -> String {
    let pasted = if is_empty { "nothing" } else { "plain text" };
    let reason = match fallback {
        Fallback::TooLong => "the copy is too long to keep its formatting",
        Fallback::TooDeep => "the copy's formatting is nested too deep",
        Fallback::TooMuchWork => "the copy's formatting is too tangled",
        Fallback::Unreadable => "it couldn't read the copy's formatting",
    };
    format!("Pliny pasted {pasted}, because {reason}")
}

/// What a paste puts in the draft.
struct Copied {
    pasted: PastedHtml,
    /// The plain text of a copy that came with formatting, which is what goes in code.
    plain_text: Option<String>,
}

/// What the window says when a paste that took a while has no place to go any more.
const LOST_PLACE: &str = "Pliny didn't paste, because another app changed the text there";

/// Where a paste that's still becoming markdown goes: the selection when it was asked for, which
/// the draft keeps with its text.
struct PastePlace {
    paste: u64,
    mark: Mark,
}

/// What the find bar looks for in the draft, and where it found it.
#[derive(Default)]
struct Finding {
    search: Arc<Search>,
    /// Whether the matches show in the text.
    is_shown: bool,
    /// Counts the changes to the text and to the search, so that matches in an older text are
    /// dropped.
    version: u64,
    /// The mode of the last search, which is what the matches are in once they're found.
    mode: ViewMode,
    /// In the text and the mode of `found_version`.
    found: Vec<Found>,
    found_version: u64,
    /// Where the first match is chosen from, once the search that the writer is typing finds it.
    /// It's a place in the text that was searched, so a change to the text clears it.
    selects_from: Option<Position>,
    /// The next change to the text or the search cancels it.
    searching: Option<Task<()>>,
}

/// How many matches there are, and which of them is selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FoundCount {
    pub selected: Option<usize>,
    pub all: usize,
}

/// Work on another thread. The result stays here if the draft goes before it's taken.
pub(crate) type Working = Shared<Task<Arc<Mutex<Option<Finished>>>>>;

#[derive(Clone, Debug)]
pub(crate) enum Pending {
    SaveAs(PathBuf),
    KeepMine,
    KeepTheirs,
    Recover(Box<Recovered>),
}

/// The last answer of a draft that's closing. The draft can still change until it's gone, so only
/// `close_state` says whether the answer still counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Closing {
    /// There's none yet, or it was `Refused`.
    Asked,
    Saved,
    /// Only a copy in the app folder has the text.
    WithoutSaving,
}

/// How far a draft is with closing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloseState {
    /// Nobody asked it to close, or it changed since it said that it could.
    Open,
    /// `Closed` or `Refused` follows. After `Refused`, the writer has to choose what's next, with
    /// `close`, `close_without_saving`, `save_as` or `stay_open`.
    Asked,
    /// Nothing is lost if it goes now.
    Closed,
}

#[derive(Clone, Debug)]
pub(crate) enum DraftEvent {
    /// The writer did something in the text, and the draft knows about it.
    Edited(EditorEvent),
    /// The draft has this file now.
    SavedAs(PathBuf),
    /// `close_state` is `Closed` now, until the draft changes.
    Closed,
    /// See `Event::Refused`. A conflict's own bar shows why an answer to it was refused, so that
    /// isn't an event.
    Refused {
        asked: Asked,
        problem: Problem,
        pending: Option<Pending>,
    },
}

impl EventEmitter<DraftEvent> for OpenDraft {}

impl Focusable for OpenDraft {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl OpenDraft {
    pub fn new(
        files: Arc<dyn FileAccess>,
        spelling: Rc<dyn Spelling>,
        draft: Draft,
        text: &str,
        mode: ViewMode,
        tokens: Tokens,
        cx: &mut Context<Self>,
    ) -> Self {
        let document = Document::new([text]);
        let editor = cx.new(|cx| Editor::new(document, mode, tokens, Rc::new(|_| None), cx));
        let editor_events = [
            cx.subscribe(&editor, Self::on_editor_event),
            cx.subscribe(&editor, Self::on_editor_problem),
        ];
        let mut this = Self {
            files,
            draft,
            editor,
            _editor_events: editor_events,
            words: None,
            outline: Arc::default(),
            outlined: Document::new([]),
            part: None,
            next_part: None,
            counting: None,
            word_count: None,
            formats: FormatState {
                formats: Formats::default(),
                is_bulleted_list: false,
                is_numbered_list: false,
                is_task_list: false,
                style: SelectedStyle::Shared(ParagraphStyle::Text),
            },
            reading: None,
            spelling: DraftSpelling::new(spelling),
            finding: Finding::default(),
            working: None,
            next_due: None,
            pause: None,
            pending: VecDeque::new(),
            closing: None,
            passing_problem: None,
            conflict_problem: None,
            pasting: None,
            pastes: 0,
            paste_places: VecDeque::new(),
        };
        this.read_text(cx);
        this
    }

    pub fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    pub fn id(&self) -> u64 {
        self.draft.id()
    }

    pub fn path(&self) -> Option<&Path> {
        self.draft.path()
    }

    pub fn is_saved(&self) -> bool {
        self.draft.is_saved()
    }

    pub fn conflict(&self) -> Option<&Theirs> {
        self.draft.conflict()
    }

    /// Whether this is a new draft in which nobody has done anything, not even close it.
    pub fn is_untouched(&self, cx: &App) -> bool {
        let editor = self.editor.read(cx);
        let document = editor.document();
        self.draft.path().is_none()
            && self.draft.is_saved()
            && self.pending.is_empty()
            && self.closing.is_none()
            && !editor.is_composing()
            && !document.can_undo()
            && !document.can_redo()
            && document.file_text(0).is_none_or(|text| text.is_empty())
    }

    /// Whether the file isn't there any more. Only `save_as` creates it again.
    pub fn is_file_gone(&self) -> bool {
        self.draft.save_problem() == Some(&Problem::File(FileError::Gone))
    }

    pub fn word_count(&self) -> Option<WordCount> {
        self.word_count
    }

    pub fn outline(&self) -> &Arc<Outline> {
        &self.outline
    }

    pub fn part(&self) -> Option<usize> {
        self.part
    }

    /// Puts the cursor at the start of a section, and the section at the top of the page. If the text
    /// just changed, it waits until the sections are known again.
    pub fn go_to_part(&mut self, part: usize, page_margin: Pixels, cx: &mut Context<Self>) {
        if let Some(part) = self.outline.parts().get(part) {
            self.go_to(part.clone(), page_margin, cx);
        }
    }

    fn go_to(&mut self, part: Part, page_margin: Pixels, cx: &mut Context<Self>) {
        if self.finish_composition(cx) {
            // The event about that change comes first.
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                log(this.update(cx, |this, cx| this.go_to(part, page_margin, cx)));
            });
            return;
        }
        if self.words.is_none() {
            self.next_part = Some((part, page_margin));
            return;
        }
        let selection = Selection::cursor(part.cursor);
        let is_first = part.start.section == 0 && part.start.offset == 0;
        let place = EditorPlace {
            selection,
            page: part.start,
            page_top: if is_first { page_margin } else { px(0.) },
        };
        self.editor.update(cx, |editor, cx| {
            editor.go_back_to(place, cx);
            // This is what tells everyone that the cursor moved. It's on the page already, so the
            // page stays.
            editor.select(selection, cx);
        });
    }

    pub fn formats(&self) -> &FormatState {
        &self.formats
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// The file it's being saved as.
    pub fn next_path(&self) -> Option<&Path> {
        self.pending.iter().find_map(|pending| match pending {
            Pending::SaveAs(path) => Some(path.as_path()),
            _ => None,
        })
    }

    pub fn saved_state(&self) -> &'static str {
        match self.draft.path() {
            None if self.draft.is_saved() => "New draft",
            None => "Not in a file yet",
            Some(_) if self.draft.is_saved() => "Saved",
            Some(_) if self.draft.conflict().is_some() || self.draft.save_problem().is_some() => {
                "Not saved"
            }
            Some(_) => "Not saved yet",
        }
    }

    pub fn problem(&self) -> Option<SharedString> {
        let passing = self.passing_problem.clone();
        passing.or_else(|| self.lasting_problem())
    }

    /// A problem that doesn't go away when the writer goes on.
    pub fn lasting_problem(&self) -> Option<SharedString> {
        let save_problem = self.draft.save_problem();
        if let Some(problem) = self.conflict_problem.as_ref().or(save_problem) {
            return Some(match problem {
                Problem::File(FileError::Gone) => {
                    "The file or its folder is gone. Save to create it again.".into()
                }
                Problem::File(error) => format!("Not saved: {error}").into(),
                problem => problem.to_string().into(),
            });
        }
        if let Some(error) = self.draft.recovery_problem() {
            return Some(format!("A crash could lose text now: {error}").into());
        }
        let error = self.draft.copy_problem()?;
        let message = format!("Pliny has no copy of the draft as you opened it: {error}");
        Some(message.into())
    }

    /// Finds the words and the sections again and reads the formats, away from the thread that draws
    /// the window. This has to follow every change to the text.
    fn read_text(&mut self, cx: &mut Context<Self>) {
        self.words = None;
        let document = self.editor.read(cx).document().without_history();
        let counting = cx.background_spawn(async move {
            let (words, outline) = Words::with_outline(&document);
            (document, words, outline)
        });
        self.counting = Some(cx.spawn(async move |this, cx| {
            let (document, words, outline) = counting.await;
            log(this.update(cx, |this, cx| {
                this.words = Some(words);
                let next_part = this.next_part.take().and_then(|(part, page_margin)| {
                    let part = outline.find_again(&part, &this.outlined, &document)?;
                    Some((part.clone(), page_margin))
                });
                this.outlined = document;
                if *this.outline != outline {
                    this.outline = Arc::new(outline);
                    cx.notify();
                }
                this.show_word_count(cx);
                if let Some((part, page_margin)) = next_part {
                    this.go_to(part, page_margin, cx);
                }
            }));
        }));
        self.show_word_count(cx);
        self.read_formats(cx);
        self.check_spelling(cx);
        self.finding.selects_from = None;
        self.search(cx);
    }

    /// Checks the prose that the checker hasn't read, nearest to the cursor and the page first, and
    /// marks the misspelled words. This has to follow every change to the text.
    fn check_spelling(&mut self, cx: &mut Context<Self>) {
        let spelling = &mut self.spelling;
        spelling.version += 1;
        let version = spelling.version;
        let editor = self.editor.read(cx);
        let document = editor.document().without_history();
        let place = editor.writer_place();
        let near = [place.selection.head, place.page];
        let found = spelling.found.clone();
        let (checker, draft) = (spelling.checker.clone(), spelling.draft);
        spelling.checking = Some(cx.spawn(async move |this, cx| {
            let reading = cx.background_spawn(async move {
                let prose: Vec<Arc<Prose>> =
                    Prose::of(&document).into_iter().map(Arc::new).collect();
                let batches = spelling::to_check(&prose, &found, &near);
                (prose, batches)
            });
            let (prose, batches) = reading.await;
            if batches.is_empty() {
                log(this.update(cx, |this, cx| this.show_spelling(&prose, version, cx)));
            }
            for batch in batches {
                let misspelled = checker.check(draft, batch.clone()).await;
                let is_current = this.update(cx, |this, cx| {
                    if this.spelling.version != version {
                        return false;
                    }
                    let answered = batch.into_iter().zip(misspelled);
                    let answered = answered.filter_map(|(text, found)| Some((text, found?)));
                    Arc::make_mut(&mut this.spelling.found).extend(answered);
                    this.show_spelling(&prose, version, cx);
                    true
                });
                match is_current {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(error) => return log(Err(error)),
                }
            }
            log(this.update(cx, |this, _| {
                if this.spelling.version == version {
                    let texts: HashSet<&str> = prose.iter().map(|it| it.text.as_str()).collect();
                    let found = Arc::make_mut(&mut this.spelling.found);
                    found.retain(|text, _| texts.contains(text.as_str()));
                    this.spelling.checking = None;
                }
            }));
        }));
    }

    fn show_spelling(&mut self, prose: &[Arc<Prose>], version: u64, cx: &mut Context<Self>) {
        if version != self.spelling.version {
            return;
        }
        self.spelling.marks = spelling::marks(prose, &self.spelling.found);
        self.spelling.marks_version = version;
        self.mark_spelling(cx);
    }

    /// Counts the changes to the text, and to what the checker knows.
    pub fn spelling_version(&self) -> u64 {
        self.spelling.version
    }

    /// Gives the editor the spelling marks, apart from the one on a word that the writer is typing,
    /// and the matches of the search while they show. Marks and matches from older text stay where
    /// the editor moved them until they're found again.
    fn mark_spelling(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let selection = editor.viewpoint().selection();
        let cursor = selection.head;
        let kept = |looks: &[PassageLook]| {
            let passages = editor.passages().iter();
            let kept = passages.filter(|passage| looks.contains(&passage.look));
            kept.cloned().collect::<Vec<Passage>>()
        };
        let is_typed = |mark: &&spelling::Mark| {
            self.spelling.is_typing
                && mark.section == cursor.section
                && mark.range.start < cursor.offset
                && cursor.offset <= mark.range.end
        };
        let mut passages = if self.spelling.marks_version == self.spelling.version {
            let marks = self.spelling.marks.iter().filter(|mark| !is_typed(mark));
            let marks = marks.map(|mark| Passage {
                section: mark.section,
                range: mark.range.clone(),
                look: PassageLook::Wavy,
            });
            marks.collect()
        } else {
            kept(&[PassageLook::Wavy])
        };
        let finding = &self.finding;
        if finding.is_shown && finding.found_version == finding.version {
            let is_selected = |found: &Found| {
                (found.start(), found.end()) == (selection.start(), selection.end())
            };
            passages.extend(finding.found.iter().map(|found| Passage {
                section: found.section,
                range: found.range.clone(),
                look: if is_selected(found) {
                    PassageLook::Inverted
                } else {
                    PassageLook::Grey
                },
            }));
        } else if finding.is_shown {
            passages.extend(kept(&[PassageLook::Grey, PassageLook::Inverted]));
        }
        self.editor.update(cx, |editor, cx| {
            if editor.passages() != passages {
                editor.set_passages(passages, cx);
            }
        });
    }

    /// Looks for text in the draft and shows the matches, as the writer types it in the find bar.
    /// The first match from `selects_from` on is selected once it's found.
    pub fn find(&mut self, text: &str, selects_from: Option<Position>, cx: &mut Context<Self>) {
        let search = Arc::new(Search::new(text));
        self.editor
            .update(cx, |editor, _| editor.set_search(search.clone()));
        self.finding.search = search;
        self.finding.is_shown = true;
        self.finding.selects_from = selects_from;
        self.search(cx);
    }

    /// Takes the matches off the text. The search stays for finding the next one.
    pub fn hide_found(&mut self, cx: &mut Context<Self>) {
        self.finding.is_shown = false;
        self.finding.searching = None;
        self.finding.selects_from = None;
        self.finding.version += 1;
        self.mark_spelling(cx);
        cx.notify();
    }

    /// How many matches there are. It can be from right before the last change.
    pub fn found_count(&self, cx: &App) -> Option<FoundCount> {
        let finding = &self.finding;
        if !finding.is_shown || finding.search.is_empty() {
            return None;
        }
        let selection = self.editor.read(cx).viewpoint().selection();
        let index = finding
            .found
            .partition_point(|found| found.start() < selection.start());
        let is_selected = |found: &Found| found.end() == selection.end();
        let selected = finding
            .found
            .get(index)
            .filter(|found| found.start() == selection.start() && is_selected(found));
        let selected = selected.map(|_| index);
        Some(FoundCount {
            selected,
            all: finding.found.len(),
        })
    }

    /// Finds the matches of the search again, away from the thread that draws the window. This has
    /// to follow every change to the text or the mode while they show.
    fn search(&mut self, cx: &mut Context<Self>) {
        let finding = &mut self.finding;
        if !finding.is_shown {
            return;
        }
        finding.version += 1;
        let version = finding.version;
        let search = finding.search.clone();
        let editor = self.editor.read(cx);
        let document = editor.document().without_history();
        let mode = editor.viewpoint().mode();
        finding.mode = mode;
        finding.searching = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { search.find_all(&document, mode) })
                .await;
            log(this.update(cx, |this, cx| this.show_found(found, version, mode, cx)));
        }));
    }

    /// Counts the searches started. Matches are shown only if they come from the latest.
    #[cfg(test)]
    pub(crate) fn search_version(&self) -> u64 {
        self.finding.version
    }

    pub(crate) fn show_found(
        &mut self,
        found: Vec<Found>,
        version: u64,
        mode: ViewMode,
        cx: &mut Context<Self>,
    ) {
        let finding = &mut self.finding;
        if version != finding.version || mode != self.editor.read(cx).viewpoint().mode() {
            return;
        }
        finding.found = found;
        finding.found_version = version;
        finding.searching = None;
        if let Some(from) = finding.selects_from.take() {
            let mut later = finding.found.iter();
            let first = later.find(|found| found.start() >= from);
            let first = first.or(finding.found.first());
            let selection = first.map_or(Selection::cursor(from), Found::selection);
            self.editor
                .update(cx, |editor, cx| editor.select(selection, cx));
        }
        self.mark_spelling(cx);
        cx.notify();
    }

    /// The misspelled word that a passage marks, with the other spellings that can take its place.
    /// There's none while the marks are from older text.
    pub fn misspelling(&self, passage: &Passage, cx: &App) -> Option<Misspelling> {
        let spelling = &self.spelling;
        if spelling.marks_version != spelling.version {
            return None;
        }
        let mut marks = spelling.marks.iter();
        let is_mark = |mark: &&spelling::Mark| {
            passage.look == PassageLook::Wavy
                && mark.section == passage.section
                && mark.range == passage.range
        };
        let mark = marks.find(is_mark)?.clone();
        let source = self.editor.read(cx).document().section_text(mark.section)?;
        let mut guesses = spelling.checker.guesses(spelling.draft, &mark.word);
        guesses.retain(|guess| spelling::correction(&mark, guess, &source).is_some());
        guesses.truncate(spelling::MOST_GUESSES);
        Some(Misspelling {
            guesses,
            mark,
            version: spelling.version,
        })
    }

    /// Puts another spelling in place of a misspelled word, as one undo step, after finishing any
    /// text from an input method. The word stays as it is if the text changed since it was found.
    pub fn correct_spelling(
        &mut self,
        misspelling: &Misspelling,
        spelling: &str,
        cx: &mut Context<Self>,
    ) {
        if misspelling.version != self.spelling.version || spelling.is_empty() {
            return;
        }
        let mark = &misspelling.mark;
        self.editor.update(cx, |editor, cx| {
            editor.finish_composition(cx);
        });
        let document = self.editor.read(cx).document();
        // The version doesn't count text from an input method that has only just been finished.
        let mut prose = Prose::of(document).into_iter();
        if !prose.any(|prose| prose == *mark.prose) {
            return;
        }
        let Some(source) = document.section_text(mark.section) else {
            return;
        };
        let Some(edits) = spelling::correction(mark, spelling, &source) else {
            return;
        };
        self.editor.update(cx, |editor, cx| {
            editor.replace_parts(mark.section, &edits, cx);
            editor.end_run();
        });
    }

    /// Adds the word to the writer's own list, and takes the marks off it in this draft. The
    /// other open drafts need `forget_misspelling`.
    pub fn learn_spelling(&mut self, word: &str, cx: &mut Context<Self>) {
        self.spelling.checker.learn(word);
        self.forget_misspelling(word, cx);
    }

    /// Takes the marks off the word in this draft for as long as it's open.
    pub fn ignore_spelling(&mut self, word: &str, cx: &mut Context<Self>) {
        let spelling = &self.spelling;
        spelling.checker.ignore(spelling.draft, word);
        self.forget_misspelling(word, cx);
    }

    /// Checks again what had the word misspelled, after the checker learned it or ignores it.
    pub fn forget_misspelling(&mut self, word: &str, cx: &mut Context<Self>) {
        self.spelling.marks.retain(|mark| mark.word != word);
        let found = Arc::make_mut(&mut self.spelling.found);
        found.retain(|text, ranges| {
            let mut words = ranges.iter().filter_map(|range| text.get(range.clone()));
            !words.any(|misspelled| misspelled == word)
        });
        if self.spelling.marks_version == self.spelling.version {
            self.mark_spelling(cx);
        }
        self.check_spelling(cx);
    }

    /// Works out the count and the current section from what's known. This is quick enough for every
    /// key.
    fn show_word_count(&mut self, cx: &mut Context<Self>) {
        let selection = self.editor.read(cx).viewpoint().selection();
        if self.words.is_some() {
            let part = self.outline.part_at(selection.head);
            if self.part != part {
                self.part = part;
                cx.notify();
            }
        }
        let word_count = match &self.words {
            Some(words) => Some(WordCount {
                all: words.count(),
                selected: (!selection.is_cursor())
                    .then(|| words.count_between(selection.start(), selection.end())),
            }),
            None => self.word_count.map(|count| WordCount {
                selected: count.selected.filter(|_| !selection.is_cursor()),
                ..count
            }),
        };
        if self.word_count != word_count {
            self.word_count = word_count;
            cx.notify();
        }
    }

    /// Reads what the toolbar shows, away from the thread that draws the window. This has to follow
    /// every change to the text, the selection and what's typed next.
    fn read_formats(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let viewpoint: Viewpoint = editor.viewpoint().clone();
        let document = editor.document().without_history();
        let reading = cx.background_spawn(async move { viewpoint.format_state(&document) });
        self.reading = Some(cx.spawn(async move |this, cx| {
            let state = reading.await;
            log(this.update(cx, |this, cx| match state {
                Ok(state) if state != this.formats => {
                    this.formats = state;
                    cx.notify();
                }
                Ok(_) => {}
                Err(error) => eprintln!("The toolbar can't show the format: {error}"),
            }));
        }));
    }

    /// Lets the draft do what's due. This has to follow every call to the draft.
    fn go_on(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let work = self.draft.next_work(now, self.editor.read(cx).document());
        if let Some(work) = work {
            let files = self.files.clone();
            let working = cx
                .background_spawn(async move { Arc::new(Mutex::new(Some(work.run(&*files)))) })
                .shared();
            self.wait_for(working, cx);
        }
        self.next_due = self.draft.next_due().map(|due| {
            let wait = due.saturating_duration_since(now);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                log(this.update(cx, |this, cx| this.go_on(cx)));
            })
        });
        if self.draft.conflict().is_none() {
            self.conflict_problem = None;
        }
        cx.notify();
    }

    /// Takes in the result of some work once it's there.
    pub fn wait_for(&mut self, working: Working, cx: &mut Context<Self>) {
        self.working = Some(working.clone());
        cx.spawn(async move |this, cx| {
            let finished = take(&*working.await);
            this.update(cx, |this, cx| this.finish(finished, cx))
        })
        .detach_and_log_err(cx);
    }

    /// Takes in the result of work that has ended, without waiting for this draft's turn.
    pub fn finish_now(&mut self, cx: &mut Context<Self>) {
        let ended = self
            .working
            .clone()
            .and_then(|working| working.now_or_never());
        if let Some(finished) = ended {
            self.finish(take(&finished), cx);
        }
    }

    /// Whether `hold_for_rename` would hold it now.
    pub fn is_free(&self) -> bool {
        self.working.is_none() && !self.has_pending() && self.draft.is_free()
    }

    /// Keeps the draft from reading or writing its file until the work that this returns has
    /// ended. Give the draft what comes of it with `wait_for`. See `Draft::hold_for_rename`.
    pub fn hold_for_rename(&mut self, cx: &mut Context<Self>) -> Option<Work> {
        if !self.is_free() {
            return None;
        }
        let document = self.editor.read(cx).document();
        self.draft.hold_for_rename(document)
    }

    fn finish(&mut self, finished: Option<Finished>, cx: &mut Context<Self>) {
        // Someone else took the result, and other work can be running by now.
        let Some(finished) = finished else {
            return;
        };
        self.working = None;
        let now = cx.background_executor().now();
        let document = self.editor.read(cx).document();
        match self.draft.finish(finished, now, document) {
            None => {}
            Some(Event::Reload(text)) => {
                let is_answer = match self.pending.front() {
                    Some(Pending::KeepTheirs) => true,
                    Some(Pending::Recover(recovered)) => recovered.text == text,
                    _ => false,
                };
                if is_answer {
                    self.pending.pop_front();
                }
                self.text_changes();
                let reloaded = self
                    .editor
                    .update(cx, |editor, cx| editor.reload(0, &text, cx));
                if let Err(error) = reloaded {
                    self.passing_problem = Some(format!("Nothing changed: {error}").into());
                }
                self.read_text(cx);
            }
            Some(Event::SavedAs) => {
                if let Some(Pending::SaveAs(path)) = self.pending.pop_front() {
                    if self.closing.is_some() {
                        self.draft.close();
                    }
                    cx.emit(DraftEvent::SavedAs(path));
                }
            }
            Some(Event::Closed) if self.closing.is_some() => {
                self.closing = Some(if self.draft.is_saved() {
                    Closing::Saved
                } else {
                    Closing::WithoutSaving
                });
                cx.emit(DraftEvent::Closed);
            }
            Some(Event::Closed) => self.go_on_unsaved(now),
            Some(Event::Refused { asked, problem }) => self.refused(asked, problem, cx),
        }
        self.go_on(cx);
    }

    fn refused(&mut self, asked: Asked, problem: Problem, cx: &mut Context<Self>) {
        let pending = match asked {
            Asked::SaveAs | Asked::KeepMine | Asked::KeepTheirs | Asked::Recover => {
                self.pending.pop_front()
            }
            Asked::Close | Asked::CloseWithoutSaving => None,
        };
        match (asked, problem) {
            (Asked::KeepMine | Asked::KeepTheirs, Problem::NoConflict) => {}
            (Asked::KeepMine | Asked::KeepTheirs, problem) => self.conflict_problem = Some(problem),
            (asked, problem) => cx.emit(DraftEvent::Refused {
                asked,
                problem,
                pending,
            }),
        }
    }

    fn on_editor_event(&mut self, _: Entity<Editor>, event: &EditorEvent, cx: &mut Context<Self>) {
        if self.passing_problem.take().is_some() {
            cx.notify();
        }
        self.next_part = None;
        match event {
            EditorEvent::CursorMoved => {
                self.show_word_count(cx);
                self.read_formats(cx);
                let was_typing = std::mem::take(&mut self.spelling.is_typing);
                if was_typing && self.spelling.checking.is_none() || self.finding.is_shown {
                    self.mark_spelling(cx);
                }
            }
            EditorEvent::ViewpointChanged => {
                self.read_formats(cx);
                if self.mode(cx) != self.finding.mode {
                    self.search(cx);
                }
            }
            EditorEvent::TextChanged => {
                let editor = self.editor.read(cx);
                let is_cursor = editor.viewpoint().selection().is_cursor();
                self.spelling.is_typing = is_cursor && editor.document().is_in_run();
                self.read_text(cx);
                self.text_changes();
                self.draft.changed(cx.background_executor().now());
                self.pause = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SAVE_PAUSE).await;
                    log(this.update(cx, |this, cx| {
                        this.editor.update(cx, |editor, _| editor.end_run());
                    }));
                }));
                self.go_on(cx);
            }
        }
        cx.emit(DraftEvent::Edited(*event));
    }

    /// Pastes what another app copied, as markdown made from its formatting if there is some.
    /// Large HTML becomes markdown away from the thread that draws the window. It then goes where
    /// the selection was, with what's typed meanwhile after it, and after the pastes before it.
    pub fn paste(
        &mut self,
        plain_text: String,
        formatted: Option<Formatted>,
        cx: &mut Context<Self>,
    ) {
        let is_quick = self.pasting.is_none()
            && match &formatted {
                None => true,
                Some(Formatted::Html(html)) => html.len() <= QUICK_PASTE,
                Some(Formatted::Rtf(rtf)) => rtf.len() <= QUICK_PASTE,
            };
        let read = move || match formatted.and_then(clipboard::html_of) {
            Some(html) => Copied {
                pasted: read_pasted_html(&html, &plain_text),
                plain_text: Some(plain_text),
            },
            None => Copied {
                pasted: PastedHtml::plain(plain_text),
                plain_text: None,
            },
        };
        if is_quick {
            self.land_paste(read(), None, cx);
            return;
        }
        let before = self.pasting.take().map(|(_, task)| task);
        self.pastes += 1;
        let paste = self.pastes;
        let mark = self.editor.update(cx, |editor, _| {
            let selection = editor.viewpoint().selection();
            editor.mark(selection)
        });
        self.paste_places.push_back(PastePlace { paste, mark });
        let reading = cx.background_spawn(async move { read() });
        let task = cx.spawn(async move |this, cx| {
            if let Some(before) = before {
                before.await;
            }
            let copied = reading.await;
            log(this.update(cx, |this, cx| {
                let is_last = this
                    .pasting
                    .as_ref()
                    .is_some_and(|(last, _)| *last == paste);
                if let Some((_, this_task)) = this.pasting.take_if(|_| is_last) {
                    this_task.detach();
                }
                this.land_paste(copied, Some(paste), cx);
            }));
        });
        self.pasting = Some((paste, task));
    }

    /// Pastes a copy where the paste with this number was asked for, or at the selection.
    fn land_paste(&mut self, copied: Copied, paste: Option<u64>, cx: &mut Context<Self>) {
        let Copied { pasted, plain_text } = copied;
        let place = paste.and_then(|paste| {
            let index = self
                .paste_places
                .iter()
                .position(|place| place.paste == paste)?;
            self.paste_places.remove(index)
        });
        let writers_selection = self.editor.read(cx).viewpoint().selection();
        let selection = match place {
            None => writers_selection,
            Some(place) => {
                let marked = self.editor.update(cx, |editor, _| {
                    let marked = editor.document().marked(place.mark);
                    editor.forget_mark(place.mark);
                    marked
                });
                let Some(selection) = marked else {
                    self.say_after_paste(LOST_PLACE.into(), cx);
                    return;
                };
                selection
            }
        };
        let section_text = if pasted.has_notes() {
            let document = self.editor.read(cx).document();
            document.section_text(selection.head.section)
        } else {
            None
        };
        let FromHtml {
            text,
            pictures_left_out,
            fallback,
        } = pasted.labeled(&section_text.unwrap_or_default());
        let mut message = match fallback {
            Some(fallback) => Some(fallback_message(fallback, text.is_empty())),
            None => pictures_message(pictures_left_out),
        };
        if !text.is_empty() {
            let is_elsewhere = selection != writers_selection;
            let later = &mut self.paste_places;
            let is_plain = self.editor.update(cx, |editor, cx| {
                let is_beside = |other: Selection| {
                    other.start() <= selection.end() && selection.start() <= other.end()
                };
                let mut later: Vec<&mut PastePlace> = later
                    .iter_mut()
                    .filter(|place| editor.document().marked(place.mark).is_some_and(is_beside))
                    .collect();
                let writers_mark = is_elsewhere.then(|| editor.mark(writers_selection));
                if is_elsewhere {
                    editor.select(selection, cx);
                }
                let before = editor.viewpoint().selection();
                let is_plain = match plain_text {
                    Some(plain_text) => editor.paste_copy(text, plain_text, cx),
                    None => {
                        editor.run(&Command::Paste(text), cx);
                        false
                    }
                };
                let after = editor.viewpoint().selection();
                let has_pasted = after != before;
                // A mark stays before text that's added at it, but the pastes that were asked
                // for later come after this one.
                for place in later.iter_mut().filter(|_| has_pasted) {
                    editor.forget_mark(place.mark);
                    place.mark = editor.mark(Selection::cursor(after.end()));
                }
                if let Some(mark) = writers_mark {
                    let marked = editor.document().marked(mark);
                    editor.forget_mark(mark);
                    let stays_after = has_pasted && is_beside(writers_selection);
                    if let Some(writers_selection) = marked.filter(|_| !stays_after) {
                        editor.select(writers_selection, cx);
                    }
                }
                is_plain
            });
            if is_plain && fallback.is_none() {
                message = None;
            }
        }
        if let Some(message) = message {
            self.say_after_paste(message, cx);
        }
    }

    fn say_after_paste(&mut self, message: String, cx: &mut Context<Self>) {
        // The editor's events about the paste come first, and would take the message away.
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            log(this.update(cx, |this, cx| {
                this.passing_problem = Some(message.into());
                cx.notify();
            }));
        });
    }

    fn on_editor_problem(
        &mut self,
        _: Entity<Editor>,
        problem: &pliny_editor::Problem,
        cx: &mut Context<Self>,
    ) {
        self.passing_problem = Some(problem.to_string().into());
        cx.notify();
    }

    /// Puts unfinished text from an input method in the draft. Returns whether there was some.
    pub fn finish_composition(&mut self, cx: &mut Context<Self>) -> bool {
        let editor = &self.editor;
        let has_changed = editor.update(cx, |editor, cx| editor.finish_composition(cx));
        if has_changed {
            // The editor's own event comes only after this update.
            self.text_changes();
            self.draft.changed(cx.background_executor().now());
        }
        has_changed
    }

    pub fn mode(&self, cx: &App) -> ViewMode {
        self.editor.read(cx).viewpoint().mode()
    }

    /// Where the writer is, for the next time Pliny opens. The draft is one section, so the
    /// offsets are in its file.
    pub fn place(&self, cx: &App) -> DraftPlace {
        let place = self.editor.read(cx).writer_place();
        DraftPlace {
            anchor: place.selection.anchor.offset,
            head: place.selection.head.offset,
            page: place.page.offset,
            page_top: place.page_top.as_f32().round() as i32,
        }
    }

    pub fn go_back_to(&mut self, place: DraftPlace, cx: &mut Context<Self>) {
        let position = |offset| Position { section: 0, offset };
        let place = EditorPlace {
            selection: Selection {
                anchor: position(place.anchor),
                head: position(place.head),
            },
            page: position(place.page),
            page_top: px(place.page_top as f32),
        };
        self.editor
            .update(cx, |editor, cx| editor.go_back_to(place, cx));
        self.show_word_count(cx);
        self.read_formats(cx);
    }

    pub fn check_file(&mut self, cx: &mut Context<Self>) {
        self.draft.check_file();
        self.go_on(cx);
    }

    /// Only for a draft with a file.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        self.draft.save();
        self.go_on(cx);
    }

    /// The answer is `SavedAs` or `Refused`.
    pub fn save_as(&mut self, path: PathBuf, can_replace: bool, cx: &mut Context<Self>) {
        self.pending.push_back(Pending::SaveAs(path.clone()));
        self.draft.save_as(path, can_replace);
        self.go_on(cx);
    }

    pub fn keep_mine(&mut self, cx: &mut Context<Self>) {
        self.pending.push_back(Pending::KeepMine);
        self.conflict_problem = None;
        self.draft.keep_mine();
        self.go_on(cx);
    }

    pub fn keep_theirs(&mut self, cx: &mut Context<Self>) {
        self.pending.push_back(Pending::KeepTheirs);
        self.conflict_problem = None;
        self.draft.keep_theirs();
        self.go_on(cx);
    }

    /// Goes on with text from before a crash. The answer is `Refused`, or the text is there.
    pub fn recover(&mut self, recovered: Recovered, cx: &mut Context<Self>) {
        self.draft.recover(&recovered);
        self.pending
            .push_back(Pending::Recover(Box::new(recovered)));
        self.go_on(cx);
    }

    /// Saves first. The answer is `Closed` or `Refused`.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.finish_composition(cx);
        self.closing = Some(Closing::Asked);
        // A draft that's being saved as another file closes after that.
        if self.next_path().is_none() {
            self.draft.close();
        }
        self.go_on(cx);
    }

    pub fn close_state(&self) -> CloseState {
        match self.closing {
            Some(Closing::Asked) => CloseState::Asked,
            Some(Closing::WithoutSaving) => CloseState::Closed,
            Some(Closing::Saved) if self.draft.is_saved() => CloseState::Closed,
            Some(Closing::Saved) | None => CloseState::Open,
        }
    }

    /// The writer changed their mind about closing.
    pub fn stay_open(&mut self, cx: &mut Context<Self>) {
        if self.closing.take() == Some(Closing::WithoutSaving) {
            self.go_on_unsaved(cx.background_executor().now());
            self.go_on(cx);
        }
    }

    /// Closing without saving takes away the recovery copies, so a draft that stays needs new ones.
    fn go_on_unsaved(&mut self, now: Instant) {
        if !self.draft.is_saved() {
            self.draft.changed(now);
        }
    }

    /// What was safe for closing isn't all of the text any more.
    fn text_changes(&mut self) {
        if self.closing != Some(Closing::Asked) {
            self.closing = None;
        }
    }

    /// The answer is `Closed` or `Refused`.
    pub fn close_without_saving(&mut self, cx: &mut Context<Self>) {
        self.draft.close_without_saving();
        self.go_on(cx);
    }

    /// The first half of what's left to do when the system quits Pliny. The recovery copy is there
    /// before this returns.
    pub fn record_now(&mut self, cx: &mut Context<Self>) {
        self.finish_composition(cx);
        let document = self.editor.read(cx).document();
        if let Err(error) = self.draft.record_now(document, &*self.files) {
            eprintln!("Pliny couldn't write a recovery copy before it quit: {error}");
        }
    }

    /// The other half, which doesn't need this draft any more.
    pub fn save_and_go(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let document = self.editor.read(cx).document().clone();
        let mut draft = std::mem::replace(&mut self.draft, Draft::new(0));
        let working = self.working.take();
        let files = self.files.clone();
        let now = cx.background_executor().now();
        cx.background_spawn(async move {
            if let Some(working) = working
                && let Some(finished) = take(&*working.await)
            {
                save_and_close(&mut draft, Some(finished), now, &document, &*files);
            } else {
                save_and_close(&mut draft, None, now, &document, &*files);
            }
        })
    }
}

/// Goes on until the draft says whether it could close.
fn save_and_close(
    draft: &mut Draft,
    mut finished: Option<Finished>,
    now: Instant,
    document: &Document,
    files: &dyn FileAccess,
) {
    draft.close();
    loop {
        let event = finished.and_then(|finished| draft.finish(finished, now, document));
        if let Some(
            Event::Closed
            | Event::Refused {
                asked: Asked::Close,
                ..
            },
        ) = event
        {
            return;
        }
        let Some(work) = draft.next_work(now, document) else {
            return;
        };
        finished = Some(work.run(files));
    }
}

fn take(finished: &Mutex<Option<Finished>>) -> Option<Finished> {
    finished.lock().ok()?.take()
}

pub(crate) fn log(result: anyhow::Result<()>) {
    if let Err(error) = result {
        eprintln!("Pliny's draft or window is gone: {error:#}");
    }
}
