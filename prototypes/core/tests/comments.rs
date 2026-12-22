mod common;

use std::fs;
use std::path::Path;

use common::{PHRASE, file, fixture};
use pliny_proto_core::{
    Comments, DetachReason, DiskState, Document, Edit, Error, MatchMethod, OffsetError, Placement,
    SaveOutcome,
};

/// An editor in miniature: text and its comments, kept in step.
struct Editor {
    text: String,
    comments: Comments,
    id: String,
}

impl Editor {
    /// Opens `text` with a comment on the only `[bracketed]` passage. The brackets are removed.
    fn new(marked: &str) -> Self {
        let start = marked.find('[').unwrap();
        let end = marked.find(']').unwrap() - 1;
        let text = marked.replace(['[', ']'], "");
        let (_folder, path) = file(&text);
        let mut comments = Comments::load(&Document::open(path).unwrap()).unwrap();
        let id = comments.add(&text, start..end, "note").unwrap();
        Self { text, comments, id }
    }

    /// Replaces the first `old` with `new`, as one edit.
    fn replace(&mut self, old: &str, new: &str) {
        let start = self.text.find(old).unwrap();
        self.edit(start..start + old.len(), new);
    }

    fn edit(&mut self, range: std::ops::Range<usize>, new: &str) {
        let edit = Edit::new(range, new);
        self.comments.apply_edit(&self.text, &edit).unwrap();
        edit.apply_to(&mut self.text).unwrap();
    }

    fn placement(&self) -> &Placement {
        self.comments.get(&self.id).unwrap().placement()
    }

    /// The words the comment is on, or `None` if it is detached.
    fn passage(&self) -> Option<&str> {
        let range = self.comments.get(&self.id).unwrap().range()?;
        Some(&self.text[range])
    }
}

/// Comments on the bracketed passage, saves, replaces the file from outside and reopens it.
/// Returns the text the comment is on now, where it is, and how it was placed.
fn reopen(marked: &str, new_text: &str) -> (Option<String>, Placement) {
    let mut editor = Editor::new(marked);
    let (_folder, path) = file(&editor.text);
    let mut comments = Comments::load(&Document::open(&path).unwrap()).unwrap();
    let range = editor.comments.get(&editor.id).unwrap().range().unwrap();
    editor.id = comments.add(&editor.text, range, "note").unwrap();
    comments.save(&editor.text).unwrap();
    fs::write(&path, new_text).unwrap();

    let doc = Document::open(&path).unwrap();
    let comments = Comments::load(&doc).unwrap();
    let comment = comments.get(&editor.id).unwrap();
    let words = comment.range().map(|r| doc.text()[r].to_owned());
    (words, comment.placement().clone())
}

fn method(placement: &Placement) -> MatchMethod {
    match placement {
        Placement::Attached { matched, .. } => *matched,
        Placement::Detached(reason) => panic!("detached: {reason:?}"),
    }
}

// Following edits in the editor

#[test]
fn edits_outside_a_passage_move_it() {
    let mut e = Editor::new("The boat was [slow and green] that year.");
    e.replace("The", "Our old");
    assert_eq!(e.passage(), Some("slow and green"));
    e.replace(" that year", "");
    assert_eq!(e.passage(), Some("slow and green"));
    e.edit(0..0, "日本 👩‍🔧\n\n");
    assert_eq!(e.passage(), Some("slow and green"));
}

#[test]
fn edits_inside_a_passage_resize_it() {
    let mut e = Editor::new("The boat was [slow and green] that year.");
    e.replace("and", "but very");
    assert_eq!(e.passage(), Some("slow but very green"));
    e.replace("slow", "fast");
    assert_eq!(e.passage(), Some("fast but very green"));
    e.replace("green", "blue");
    assert_eq!(e.passage(), Some("fast but very blue"));
    e.replace("but very ", "");
    assert_eq!(e.passage(), Some("fast blue"));
}

#[test]
fn text_typed_at_the_edges_stays_outside() {
    let mut e = Editor::new("a [middle] z");
    e.replace("middle", "middle"); // No visible change, but replaces it all.
    assert_eq!(e.passage(), Some("middle"));
    let mut e = Editor::new("a [middle] z");
    e.edit(2..2, "X");
    assert_eq!(e.passage(), Some("middle"));
    e.edit(9..9, "Y");
    assert_eq!(e.passage(), Some("middle"));
    assert_eq!(e.text, "a XmiddleY z");
}

#[test]
fn an_edit_across_one_end_trims_the_passage() {
    let mut e = Editor::new("The boat was [slow and green] that year.");
    e.replace("was slow", "looked");
    assert_eq!(e.passage(), Some(" and green"));
    let mut e = Editor::new("The boat was [slow and green] that year.");
    e.replace("green that", "tired this");
    assert_eq!(e.passage(), Some("slow and "));
}

#[test]
fn deleting_or_replacing_the_whole_passage_detaches() {
    for (old, new) in [
        ("slow and green", ""),
        ("slow and green", "fast"),
        ("was slow and green that", ""),
    ] {
        let mut e = Editor::new("The boat was [slow and green] that year.");
        e.replace(old, new);
        let deleted = Placement::Detached(DetachReason::PassageDeleted);
        assert_eq!(*e.placement(), deleted);
        let comment = e.comments.get(&e.id).unwrap();
        assert_eq!(
            (comment.quote(), comment.body()),
            ("slow and green", "note")
        );
    }
}

#[test]
fn undoing_a_deletion_brings_the_comment_back() {
    let mut e = Editor::new("The boat was [slow and green] that year.");
    e.replace("was slow and green that", "x");
    assert_eq!(e.passage(), None);
    e.edit(0..0, "Now: ");
    e.replace("x", "was slow and green that");
    assert_eq!(e.passage(), Some("slow and green"));

    // Backspacing one letter at a time, then one undo that restores them all.
    let mut e = Editor::new("The boat was [slow and green] that year.");
    for end in (14..=27).rev() {
        e.edit(end - 1..end, "");
    }
    assert_eq!(e.passage(), None);
    e.edit(13..13, "slow and green");
    assert_eq!(e.passage(), Some("slow and green"));

    // A trimmed passage gets its first word back, letter by letter.
    let mut e = Editor::new("The boat was [slow and green] that year.");
    e.replace("slow ", "");
    assert_eq!(e.passage(), Some("and green"));
    for (i, c) in "slow ".char_indices() {
        e.edit(13 + i..13 + i, &c.to_string());
    }
    assert_eq!(e.passage(), Some("slow and green"));
}

#[test]
fn undo_recovers_words_edited_since_the_last_save() {
    let mut e = Editor::new("The boat was [slow and green] that year.");
    e.replace("slow", "fast");
    e.replace("fast and green", "");
    assert_eq!(e.passage(), None);
    e.edit(13..13, "fast and green");
    assert_eq!(e.passage(), Some("fast and green"));
}

#[test]
fn a_deleted_comment_does_not_jump_to_the_same_words_elsewhere() {
    let mut e = Editor::new("Out past the point, [the sea] was flat. Nobody spoke. Then rain.");
    e.replace("the sea", "it");
    e.edit(e.text.len()..e.text.len(), " We could hear ");
    e.edit(e.text.len()..e.text.len(), "the sea");
    assert_eq!(e.passage(), None);
    let old = e.text.clone();
    let new = format!("{old} again.");
    e.comments.reattach(&old, &new).unwrap();
    let deleted = Placement::Detached(DetachReason::PassageDeleted);
    assert_eq!(*e.placement(), deleted);
}

#[test]
fn bad_edits_and_ranges_are_errors_and_change_nothing() {
    let mut e = Editor::new("caf[é] 👩‍🔧");
    let before = e.comments.get(&e.id).unwrap().clone();
    #[allow(clippy::reversed_empty_ranges)]
    for range in [4..4, 0..4, 0..999, 3..1] {
        let edit = Edit::new(range.clone(), "x");
        assert!(e.comments.apply_edit(&e.text, &edit).is_err(), "{range:?}");
        assert!(edit.apply_to(&mut e.text).is_err(), "{range:?}");
        assert!(e.comments.add(&e.text, range, "").is_err());
    }
    let empty = e.comments.add(&e.text, 1..1, "");
    assert_eq!(empty, Err(OffsetError::EmptyPassage));
    assert_eq!(*e.comments.get(&e.id).unwrap(), before);
    assert_eq!(e.text, "café 👩‍🔧");
}

#[test]
fn comments_can_be_moved_by_hand_and_removed() {
    let mut e = Editor::new("one [two] three");
    e.replace("two", "");
    let text = e.text.clone();
    e.comments.set_range(&e.id, &text, 5..10).unwrap();
    assert_eq!(e.passage(), Some("three"));
    let unknown = e.comments.set_range("nope", &text, 0..1);
    assert!(matches!(unknown, Err(Error::UnknownComment(_))));
    let id = e.id.clone();
    assert_eq!(e.comments.remove(&id).unwrap().body(), "note");
    assert_eq!(e.comments.iter().count(), 0);
    assert!(e.comments.remove(&id).is_none());
}

// Finding passages again after outside edits

const HARBOUR: &str = "\
The harbour was empty when we got there. Two gulls stood on the wall.\n\n\
Further out, [the grey boat turned slowly] on its rope, and nobody was aboard.\n\n\
We ate our sandwiches in the car and waited for the rain to stop.\n";

fn harbour() -> String {
    HARBOUR.replace(['[', ']'], "")
}

#[test]
fn an_unmoved_passage_matches_by_position() {
    let edited = harbour().replace("to stop", "to pass");
    for text in [harbour(), edited] {
        let (words, placement) = reopen(HARBOUR, &text);
        assert_eq!(words.as_deref(), Some("the grey boat turned slowly"));
        assert_eq!(method(&placement), MatchMethod::Position);
    }
}

#[test]
fn a_passage_pushed_down_matches_by_quote() {
    let (words, placement) = reopen(HARBOUR, &format!("# A new title\n\n{}", harbour()));
    assert_eq!(words.as_deref(), Some("the grey boat turned slowly"));
    assert_eq!(method(&placement), MatchMethod::ExactQuote);
}

#[test]
fn an_edited_passage_is_a_close_match() {
    let edited = harbour().replace("grey boat turned", "gray boats turned");
    let (words, placement) = reopen(HARBOUR, &edited);
    assert_eq!(words.as_deref(), Some("the gray boats turned slowly"));
    let MatchMethod::CloseMatch { similarity } = method(&placement) else {
        panic!("{placement:?}");
    };
    assert!((0.9..1.0).contains(&similarity), "{similarity}");
}

#[test]
fn a_rewritten_or_deleted_passage_detaches() {
    let lost = Placement::Detached(DetachReason::NotFound);
    for new in ["a red buoy knocked about", "", "the grey"] {
        let edited = harbour().replace("the grey boat turned slowly", new);
        assert_eq!(reopen(HARBOUR, &edited), (None, lost.clone()), "{new:?}");
    }
    let other = "Bread needs four things and patience. Weigh the flour first.\n";
    assert_eq!(reopen(HARBOUR, other), (None, lost.clone()));
    assert_eq!(reopen(HARBOUR, ""), (None, lost));
}

#[test]
fn context_chooses_between_repeated_quotes() {
    let marked = "At dawn we saw the sea from the hill.\n\n\
                  By noon [the sea] had gone the colour of slate.\n\n\
                  At night we only heard the sea through the wall.\n";
    // The first mention now sits closer to the old position than the right one does.
    let edited = format!(
        "{}{}",
        "Some new words first. ",
        marked.replace(['[', ']'], "")
    );
    let expected = edited.find("the sea had gone").unwrap();
    let (_, placement) = reopen(marked, &edited);
    let range = expected..expected + 7;
    let matched = MatchMethod::ExactQuote;
    assert_eq!(placement, Placement::Attached { range, matched });
}

#[test]
fn a_repeated_quote_does_not_move_to_another_copy_when_its_own_is_deleted() {
    let marked = "At dawn we saw the sea from the hill.\n\n\
                  By noon [the sea] had gone the colour of slate.\n";
    let edited = "At dawn we saw the sea from the hill.\n\nBy noon it was raining.\n";
    let (words, _) = reopen(marked, edited);
    assert_eq!(words, None);

    // The same with a long quote, which would be accepted anywhere had it been unique.
    let marked = "Oh, the wind and the rain and the rain. He sang it once.\n\n\
                  She joined him. Oh, [the wind and the rain and the rain]. Then they slept.\n";
    let edited = "Oh, the wind and the rain and the rain. He sang it once.\n\nMorning came.\n";
    assert_eq!(reopen(marked, edited).0, None);
}

#[test]
fn lookalike_sections_detach_instead_of_guessing() {
    let section = "## Task\n\nOwner: Sam\n\nStatus: open\n\nNotes: none yet\n\n";
    let marked = format!("{section}{}{section}", section.replace("open", "[open]"));
    // Deleting any one section leaves two that look the same.
    let (words, placement) = reopen(&marked, &section.repeat(2));
    assert_eq!(words, None);
    assert_eq!(placement, Placement::Detached(DetachReason::Ambiguous));
    // Leaving a single candidate must not make it look certain.
    assert_eq!(reopen(&marked, section).0, None);
    // With the text unchanged there is nothing to guess.
    let (words, placement) = reopen(&marked, &section.repeat(3));
    assert_eq!(words.as_deref(), Some("open"));
    assert_eq!(method(&placement), MatchMethod::Position);
}

#[test]
fn a_repeated_word_that_slides_into_the_old_position_is_not_trusted() {
    // Deleting eight characters at the start puts the second "very" where the first one was.
    let marked = "12345678It was [very] odd, very cold and rather late in the day.";
    let old = marked.replace(['[', ']'], "");
    let first = old.find("very").unwrap();
    let edited = &old[old.rfind("very").unwrap() - first..];
    assert_eq!(&edited[first..first + 4], "very");
    let right = edited.find("very odd");
    let (_, placement) = reopen(marked, edited);
    match placement {
        Placement::Attached { range, .. } => assert_eq!(Some(range.start), right),
        Placement::Detached(_) => {}
    }
}

#[test]
fn a_long_unique_passage_is_found_in_new_surroundings() {
    let edited = "A new opening.\n\nIn the end the grey boat turned slowly. That was all.\n";
    let (words, placement) = reopen(HARBOUR, edited);
    assert_eq!(words.as_deref(), Some("the grey boat turned slowly"));
    assert_eq!(method(&placement), MatchMethod::ExactQuote);
}

#[test]
fn passages_with_multibyte_text_reattach() {
    let marked =
        "Her word was *mottainai*, [もったいない、と祖母は言った]。 The bowl was café-blue 👩‍🔧.\n";
    let edited = marked
        .replace(['[', ']'], "")
        .replace("Her", "Élodie's")
        .replace("祖母は", "祖母が");
    let (words, placement) = reopen(marked, &edited);
    assert_eq!(words.as_deref(), Some("もったいない、と祖母が言った"));
    assert!(matches!(method(&placement), MatchMethod::CloseMatch { .. }));
}

#[test]
fn a_comment_detached_outside_comes_back_if_the_text_does() {
    let (_folder, path) = file(harbour());
    let doc = Document::open(&path).unwrap();
    let mut comments = Comments::load(&doc).unwrap();
    let start = doc.text().find("the grey").unwrap();
    comments.add(doc.text(), start..start + 27, "note").unwrap();
    comments.save(doc.text()).unwrap();

    fs::write(&path, "Gone.\n").unwrap();
    let doc = Document::open(&path).unwrap();
    let mut comments = Comments::load(&doc).unwrap();
    assert_eq!(comments.iter().next().unwrap().range(), None);
    comments.save(doc.text()).unwrap();

    fs::write(&path, harbour()).unwrap();
    let comments = Comments::load(&Document::open(&path).unwrap()).unwrap();
    assert_eq!(
        comments.iter().next().unwrap().range(),
        Some(start..start + 27)
    );
}

#[test]
fn reattach_follows_a_reload_with_unsaved_comments() {
    let mut e = Editor::new(HARBOUR);
    e.replace("Two gulls", "Three gulls");
    let old = e.text.clone();
    let new = format!("Intro.\n\n{}", harbour());
    e.comments.reattach(&old, &new).unwrap();
    e.text = new;
    assert_eq!(e.passage(), Some("the grey boat turned slowly"));
}

/// The words a comment is on after `quote` becomes `edited` outside the editor.
fn after_rewrite(before: &str, quote: &str, after: &str, edited: &str) -> Option<String> {
    let marked = format!("{before}[{quote}]{after}");
    reopen(&marked, &format!("{before}{edited}{after}")).0
}

#[test]
fn a_close_match_reaches_past_an_inserted_word() {
    let marked = "The lamp was old. Nobody wanted it.\n\n\
                  [The lamp was old]. She kept it anyway because it worked.\n";
    let edited = "The lamp was old. Nobody wanted it.\n\n\
                  The lamp was very old. She kept it anyway because it worked.\n";
    let (words, placement) = reopen(marked, edited);
    assert_eq!(words.as_deref(), Some("The lamp was very old"));
    assert_eq!(placement, {
        let (range, similarity) = (37..58, 1.0 - 3.0 / 16.0);
        let matched = MatchMethod::CloseMatch { similarity };
        Placement::Attached { range, matched }
    });
}

#[test]
fn a_close_match_covers_edits_at_the_start_middle_and_end() {
    let before = "Nobody had been up there since the spring.\n\nThat evening ";
    let quote = "the lamp on the landing was old and heavy";
    let after = ", so she carried it down in both hands.\n";
    for edited in [
        // Inserted
        "the brass lamp on the landing was old and heavy",
        "the lamp on the upper landing was old and heavy",
        "the lamp on the landing was old and very heavy",
        "the lamp on the landing was old and quite unreasonably heavy",
        // Removed
        "lamp on the landing was old and heavy",
        "the lamp on the landing was heavy",
        "the lamp on the landing was old",
        // Replaced
        "her lamp on the landing was old and heavy",
        "one small lamp on the landing was old and heavy",
        "the lamp on the staircase was old and heavy",
        "the lamp on the landing was old and dusty",
        "the lamp on the landing was old and covered in dust",
        "the lamp on the landing was old and heavier",
        // At both ends
        "a lamp on the landing was old and dusty",
    ] {
        let words = after_rewrite(before, quote, after, edited);
        assert_eq!(words.as_deref(), Some(edited));
    }
}

#[test]
fn a_close_match_covers_edits_to_multibyte_text() {
    let before = "彼女は笑った。 Élodie 👩‍🔧 ";
    let after = " 。それから雨が降った。\n";
    let quote = "a dit que la théière était fêlée";
    for edited in [
        "a déjà dit que la théière était fêlée",
        "a dit que la théière bleue était fêlée",
        "a dit que la théière était très fêlée",
        "dit que la théière était fêlée",
        "a dit que la théière était",
        "a dit que la théière était cassée",
        "a dit que la the\u{301}ie\u{300}re était fêlée",
        "a dit que la théière était 👩🏽‍🔧 fêlée",
    ] {
        let words = after_rewrite(before, quote, after, edited);
        assert_eq!(words.as_deref(), Some(edited));
    }

    let before = "祖母はよく話した。";
    let after = "。窓の外は雨だった。\n";
    let quote = "港の古い時計は毎晩止まる";
    for edited in [
        "港の古い大きな時計は毎晩止まる",
        "港の古い時計は毎晩必ず止まる",
        "港の時計は毎晩止まる",
        "古い時計は毎晩止まる",
        "港の古い時計は毎晩鳴る",
        "町の古い時計は毎晩止まる",
    ] {
        let words = after_rewrite(before, quote, after, edited);
        assert_eq!(words.as_deref(), Some(edited));
    }
}

#[test]
fn a_close_match_leaves_neighbouring_words_out() {
    // A new word beside an intact edge is outside, as it would be if typed there.
    let marked = "It had rained since the morning. Then [the lamp on the landing went out] and we sat still.\n";
    for (edited, expected) in [
        (
            "It had rained since the morning. Then suddenly the lamp on the top landing went out and we sat still.\n",
            "the lamp on the top landing went out",
        ),
        (
            "It had rained since the morning. Then the lamp on the top landing went out again and we sat still.\n",
            "the lamp on the top landing went out",
        ),
        // The words around the passage changed too.
        (
            "It had rained since the morning. Later the lamp on the top landing went out while we sat still.\n",
            "the lamp on the top landing went out",
        ),
        (
            "It had rained since the morning. Then the lamp on the landing went dark, but we sat still.\n",
            "the lamp on the landing went dark",
        ),
        // Everything after it is new, and there's nothing to stop at.
        (
            "It had rained since the morning. Then the lamp on the top landing went out. Morning came at last.\n",
            "the lamp on the top landing went out",
        ),
    ] {
        assert_eq!(reopen(marked, edited).0.as_deref(), Some(expected));
    }
}

#[test]
fn a_close_match_works_at_the_edges_of_the_document() {
    let quote = "The lamp on the landing was old";
    for edited in [
        "One lamp on the landing was old",
        "The lamp on the landing was very old",
        "The lamp on the landing was quite new",
        "The lamp on the top landing was old",
    ] {
        let words = after_rewrite("", quote, ". She kept it for years and years.\n", edited);
        assert_eq!(words.as_deref(), Some(edited));
        let words = after_rewrite("She kept it for years and years. ", quote, "", edited);
        assert_eq!(words.as_deref(), Some(edited));
    }
    let more = "The lamp on the top landing was old\n\nA new paragraph follows it.\n";
    let words = after_rewrite("She kept it for years and years. ", quote, "", more);
    assert_eq!(
        words.as_deref(),
        Some("The lamp on the top landing was old")
    );
}

#[test]
fn a_close_match_keeps_the_kind_of_edges_the_quote_had() {
    // The quote ended with a space.
    let marked = "We could hear [the sea behind the wall ]all through that night.\n";
    let edited = "We could hear the sea behind the old wall all through that night.\n";
    let words = reopen(marked, edited).0;
    assert_eq!(words.as_deref(), Some("the sea behind the old wall "));
    // The quote began and ended inside words.
    let marked = "We could over[hear the sea behind the wall]paper all that night.\n";
    let edited = "We could overhear the sea behind the old wallpaper all that night.\n";
    let words = reopen(marked, edited).0;
    assert_eq!(words.as_deref(), Some("hear the sea behind the old wall"));
}

#[test]
fn a_last_word_that_grew_is_covered_whole() {
    let marked = "We sat and listened to [the slow sea] behind the wall.\n";
    let edited = "We sat and listened to the slow seas behind the wall.\n";
    let (words, placement) = reopen(marked, edited);
    assert_eq!(words.as_deref(), Some("the slow seas"));
    assert!(matches!(method(&placement), MatchMethod::CloseMatch { .. }));
}

// The comments file

#[test]
fn comments_are_saved_beside_the_document_and_never_in_it() {
    let (folder, path) = file("one two three\n");
    let doc = Document::open(&path).unwrap();
    let mut comments = Comments::load(&doc).unwrap();
    assert_eq!(comments.save(doc.text()).unwrap(), SaveOutcome::Unchanged);
    assert!(!folder.path().join(".pliny").exists());

    let id = comments.add(doc.text(), 4..7, "Say \"zwei\" 👩‍🔧\n").unwrap();
    assert_eq!(comments.save(doc.text()).unwrap(), SaveOutcome::Written);
    assert_eq!(comments.save(doc.text()).unwrap(), SaveOutcome::Unchanged);
    assert!(folder.path().join(".pliny/draft.md.comments.json").exists());
    assert_eq!(fs::read(&path).unwrap(), b"one two three\n");

    let mut loaded = Comments::load(&doc).unwrap();
    assert_eq!(loaded.get(&id), comments.get(&id));
    assert_eq!(loaded.save(doc.text()).unwrap(), SaveOutcome::Unchanged);
    loaded.remove(&id);
    loaded.save(doc.text()).unwrap();
    assert_eq!(Comments::load(&doc).unwrap().iter().count(), 0);
}

#[test]
fn a_detached_comment_is_still_saved() {
    let (_folder, path) = file("one two three\n");
    let mut doc = Document::open(&path).unwrap();
    let mut comments = Comments::load(&doc).unwrap();
    let id = comments.add(doc.text(), 4..7, "note").unwrap();
    let edit = Edit::new(3..7, "");
    comments.apply_edit(doc.text(), &edit).unwrap();
    doc.save("one three\n").unwrap();
    comments.save(doc.text()).unwrap();
    let loaded = Comments::load(&doc).unwrap();
    let comment = loaded.get(&id).unwrap();
    let deleted = Placement::Detached(DetachReason::PassageDeleted);
    assert_eq!(*comment.placement(), deleted);
    assert_eq!((comment.quote(), comment.body()), ("two", "note"));
}

#[test]
fn an_outside_change_to_the_comments_file_is_a_conflict() {
    let (_folder, path) = file("one two three\n");
    let doc = Document::open(&path).unwrap();
    let mut here = Comments::load(&doc).unwrap();
    let mut there = Comments::load(&doc).unwrap();
    there.add(doc.text(), 0..3, "theirs").unwrap();
    there.save(doc.text()).unwrap();
    here.add(doc.text(), 4..7, "mine").unwrap();
    let changed = DiskState::Changed;
    let result = here.save(doc.text());
    assert!(matches!(result, Err(Error::Conflict { state, .. }) if state == changed));
    let kept = Comments::load(&doc).unwrap();
    assert_eq!(kept.iter().next().unwrap().body(), "theirs");
}

#[test]
fn unreadable_comments_files_are_errors() {
    let write = |path: &Path, json: &str| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, json).unwrap();
    };
    let (_folder, path) = file("one two three\n");
    let doc = Document::open(&path).unwrap();
    for bad in ["", "{", "[]", r#"{"version": 1}"#, "{\"version\": \"x\"}"] {
        write(&doc.comments_path(), bad);
        let result = Comments::load(&doc);
        assert!(
            matches!(result, Err(Error::BadCommentsFile { .. })),
            "{bad}"
        );
    }
    write(&doc.comments_path(), r#"{"version": 2, "new": true}"#);
    let result = Comments::load(&doc);
    assert!(matches!(
        result,
        Err(Error::UnsupportedCommentsVersion { version: 2, .. })
    ));
}

#[test]
fn nonsense_positions_in_the_file_do_not_panic() {
    let (_folder, path) = file("caf\u{e9} one two\n");
    let doc = Document::open(&path).unwrap();
    let mut comments = Comments::load(&doc).unwrap();
    comments.add(doc.text(), 6..9, "note").unwrap();
    comments.save(doc.text()).unwrap();
    let json = fs::read_to_string(doc.comments_path()).unwrap();
    for start in ["4", "9999", "18446744073709551615"] {
        let bad = json.replace("\"start\": 6", &format!("\"start\": {start}"));
        assert_ne!(bad, json);
        fs::write(doc.comments_path(), bad).unwrap();
        let loaded = Comments::load(&doc).unwrap();
        assert_eq!(loaded.iter().next().unwrap().range(), Some(6..9));
    }
    let empty = json.replace("\"quote\": \"one\"", "\"quote\": \"\"");
    fs::write(doc.comments_path(), empty).unwrap();
    let loaded = Comments::load(&doc).unwrap();
    assert_eq!(loaded.iter().next().unwrap().range(), None);
}

#[test]
fn the_seeded_comment_sits_in_the_middle_of_the_draft() {
    let (_folder, path) = fixture("draft-10k.md");
    let doc = Document::open(&path).unwrap();
    let comments = Comments::load(&doc).unwrap();
    let comment = comments.iter().next().unwrap();
    assert_eq!(comments.iter().count(), 1);
    assert_eq!(comment.quote(), PHRASE);
    let range = comment.range().unwrap();
    assert_eq!(&doc.text()[range.clone()], PHRASE);
    assert_eq!(method(comment.placement()), MatchMethod::Position);
    let words_before = doc.text()[..range.start].split_whitespace().count();
    let words = doc.text().split_whitespace().count();
    assert!((9_500..=10_500).contains(&words), "{words}");
    assert!((4_000..=6_000).contains(&words_before), "{words_before}");
}
