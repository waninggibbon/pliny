//! Random edits checked against slow, obvious models. A failure prints its seed.

mod common;

use std::fs;
use std::ops::Range;

use common::{Random, file};
use pliny_proto_core::{Comments, Document, Edit, OffsetError, Placement, normalize_newlines};

const PIECES: [&str; 14] = [
    "a",
    "word",
    " ",
    "  ",
    "é",
    "日本",
    "😀",
    "👩‍🔧",
    "\u{feff}",
    "- ",
    "\n",
    "\r\n",
    "\r",
    "\n\n",
];

fn random_text(random: &mut Random, pieces: usize) -> String {
    (0..pieces).map(|_| random.pick(&PIECES)).collect()
}

/// Splits raw text into lines that keep their own endings.
fn raw_lines(raw: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let bytes = raw.as_bytes();
    for (i, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' || (byte == b'\r' && bytes.get(i + 1) != Some(&b'\n')) {
            lines.push(&raw[start..=i]);
            start = i + 1;
        }
    }
    lines.push(&raw[start..]);
    lines
}

#[test]
fn random_edits_save_exactly_and_leave_other_lines_alone() {
    for seed in 0..400 {
        let mut random = Random(seed);
        let count = random.below(60);
        let mut raw = random_text(&mut random, count);
        if raw.starts_with('\u{feff}') && random.below(2) == 0 {
            raw.insert(0, 'x');
        }
        let (_folder, path) = file(&raw);
        let mut doc = Document::open(&path).unwrap();
        let mut text = doc.text().to_owned();

        for _ in 0..random.below(5) {
            let (x, y) = (random.boundary(&text), random.boundary(&text));
            let end = x
                .max(y)
                .min(text.ceil_char_boundary(x.min(y) + random.below(12)));
            let count = random.below(3);
            let insert = random_text(&mut random, count);
            let edit = Edit::new(x.min(y)..end.max(x.min(y)), &insert);
            edit.apply_to(&mut text).unwrap();
        }
        let original_text = doc.text().to_owned();
        doc.save(&text).unwrap();
        let saved = String::from_utf8(fs::read(&path).unwrap()).unwrap();

        // The file means what the editor showed.
        let had_bom = raw.starts_with('\u{feff}');
        let body = if had_bom {
            saved.strip_prefix('\u{feff}').expect("the BOM was lost")
        } else {
            &saved
        };
        assert_eq!(normalize_newlines(body), text, "seed {seed}");

        // Lines before the first change and after the last one keep their exact bytes.
        let raw_body = if had_bom { &raw[3..] } else { &raw[..] };
        let (old, new) = (raw_lines(raw_body), raw_lines(body));
        let old_text: Vec<_> = original_text.split_inclusive('\n').collect();
        let new_text: Vec<_> = text.split_inclusive('\n').collect();
        let same = old_text.iter().zip(&new_text).take_while(|(a, b)| a == b);
        let same = same.count();
        assert_eq!(old[..same], new[..same], "seed {seed}, start");
        if original_text == text {
            assert_eq!(saved, raw, "seed {seed}");
        }
        let room = old_text.len().min(new_text.len()) - same;
        let tail = old_text.iter().rev().zip(new_text.iter().rev()).take(room);
        let tail = tail.take_while(|(a, b)| a == b).count();
        let ends = |lines: &[&str], text_lines: usize| -> Vec<String> {
            let lines = &lines[..text_lines];
            lines[text_lines - tail..]
                .iter()
                .map(|l| (*l).to_owned())
                .collect()
        };
        let (old_tail, new_tail) = (ends(&old, old_text.len()), ends(&new, new_text.len()));
        // The one exception: an LF right after a lone CR would merge with it, so it becomes CR.
        let skip = usize::from(old_tail.first() != new_tail.first());
        if skip == 1 {
            assert_eq!((&*old_tail[0], &*new_tail[0]), ("\n", "\r"), "seed {seed}");
        }
        assert_eq!(old_tail[skip..], new_tail[skip..], "seed {seed}, end");
    }
}

/// Where the passage should be, worked out one character at a time: each original character is
/// tagged with whether it belongs to the passage.
struct Model(Vec<(char, bool)>);

impl Model {
    fn new(text: &str, passage: &Range<usize>) -> Self {
        let tag = |(i, c)| (c, passage.contains(&i));
        Self(text.char_indices().map(tag).collect())
    }

    fn edit(&mut self, text: &str, edit: &Edit) {
        let start = text[..edit.range.start].chars().count();
        let end = text[..edit.range.end].chars().count();
        let inside = |i: Option<usize>| i.and_then(|i| self.0.get(i)).is_some_and(|c| c.1);
        // New text joins the passage if it has passage text on both sides, or if it replaced
        // only passage text and some of the passage is left.
        let between = inside(start.checked_sub(1)) && inside(Some(end));
        let removed = &self.0[start..end];
        let within = !removed.is_empty() && removed.iter().all(|c| c.1);
        let left = inside(start.checked_sub(1)) || inside(Some(end));
        let joins = between || (within && left);
        let insert: Vec<_> = edit.insert.chars().map(|c| (c, joins)).collect();
        self.0.splice(start..end, insert);
    }

    fn passage(&self) -> Option<Range<usize>> {
        let mut at = 0;
        let mut found: Option<Range<usize>> = None;
        for (c, inside) in &self.0 {
            let end = at + c.len_utf8();
            if *inside {
                found = Some(found.map_or(at, |r| r.start)..end);
            }
            at = end;
        }
        found
    }
}

/// Text in which no two words are the same, so that a passage can't be confused with another.
fn distinct_words(random: &mut Random) -> String {
    let mut text = String::new();
    for i in 0..40 {
        let gap = random.pick(&[" ", " ", " ", "\n\n", " é ", " 日 "]);
        text.push_str(&format!("w{:x}{gap}", (i * 7919 + 13) % 65536));
    }
    text
}

fn random_edit(random: &mut Random, text: &str) -> Edit {
    let start = random.boundary(text);
    let length = random.pick(&[&0, &0, &1, &4, &12, &40]);
    let end = text.floor_char_boundary((start + random.below(length + 1)).min(text.len()));
    // None of these characters appear in the text, so an insertion can't recreate part of a passage.
    let insert = random.pick(&["", "", "X", "NEW", "Ж\tЖ", "👩‍🔧", "本語"]);
    Edit::new(start..end.max(start), insert)
}

fn commented(random: &mut Random) -> Result<(String, Comments, String, Range<usize>), OffsetError> {
    let text = distinct_words(random);
    let (_folder, path) = file(&text);
    let mut comments = Comments::load(&Document::open(path).unwrap()).unwrap();
    let start = text.floor_char_boundary(random.below(text.len() - 30));
    let end = text.ceil_char_boundary(start + 1 + random.below(29));
    let id = comments.add(&text, start..end, "note")?;
    Ok((text, comments, id, start..end))
}

#[test]
fn random_edits_move_comments_as_the_model_says() {
    let mut deleted = 0;
    for seed in 0..1_500 {
        let mut random = Random(seed);
        let (mut text, mut comments, id, passage) = commented(&mut random).unwrap();
        let mut model = Model::new(&text, &passage);
        for step in 0..12 {
            let edit = random_edit(&mut random, &text);
            comments.apply_edit(&text, &edit).unwrap();
            model.edit(&text, &edit);
            edit.apply_to(&mut text).unwrap();
            let range = comments.get(&id).unwrap().range();
            assert_eq!(range, model.passage(), "seed {seed}, step {step}, {edit:?}");
            let Some(range) = range else {
                deleted += 1;
                break;
            };
            assert!(!text[range].is_empty());
        }
    }
    assert!((100..1_400).contains(&deleted), "{deleted} deletions");
}

#[test]
fn undoing_one_random_edit_restores_the_comment() {
    for seed in 0..3_000 {
        let mut random = Random(seed);
        let (text, mut comments, id, passage) = commented(&mut random).unwrap();
        let edit = random_edit(&mut random, &text);
        let mut edited = text.clone();
        comments.apply_edit(&text, &edit).unwrap();
        edit.apply_to(&mut edited).unwrap();

        let start = edit.range.start;
        let undo = Edit::new(start..start + edit.insert.len(), &text[edit.range.clone()]);
        comments.apply_edit(&edited, &undo).unwrap();
        let range = comments.get(&id).unwrap().range();
        assert_eq!(range, Some(passage), "seed {seed}, {edit:?}");
    }
}

#[test]
fn reattaching_after_random_outside_edits_is_right_or_detached() {
    let mut attached = 0;
    for seed in 0..600 {
        let mut random = Random(seed);
        let (old, mut comments, id, passage) = commented(&mut random).unwrap();
        let mut model = Model::new(&old, &passage);
        let mut new = old.clone();
        for _ in 0..1 + random.below(6) {
            let edit = random_edit(&mut random, &new);
            model.edit(&new, &edit);
            edit.apply_to(&mut new).unwrap();
        }
        comments.reattach(&old, &new).unwrap();
        let Some(found) = comments.get(&id).unwrap().range() else {
            continue;
        };
        attached += 1;
        let expected = model.passage();
        let overlaps = |e: &Range<usize>| e.start < found.end && found.start < e.end;
        assert!(
            expected.as_ref().is_some_and(overlaps),
            "seed {seed}: {found:?} {expected:?}"
        );
    }
    assert!(attached > 400, "only {attached} of 600 reattached");
}

// Small alphabets would make new words repeat the characters just outside the passage, and then no
// one could say where it ends.
fn random_word(random: &mut Random) -> String {
    let letters: Vec<char> = random
        .pick(&["abdeghiklmnoprstuvwy", "éèàüøñçłabdegor", "海山川空雨雪風花鳥月星朝夜春秋冬道町村家窓灯時計猫犬魚茶米紙筆本声歌色青赤白黒金銀銅石砂波岸港船旅"])
        .chars()
        .collect();
    let length = if letters[0] == '海' {
        3
    } else {
        4 + random.below(6)
    };
    (0..length)
        .map(|_| letters[random.below(letters.len())])
        .collect()
}

#[test]
fn close_matches_cover_exactly_the_edited_passage() {
    let (mut close, mut detached) = (0, 0);
    for seed in 0..800 {
        let mut random = Random(seed);
        let mut words: Vec<String> = (0..50).map(|_| random_word(&mut random)).collect();
        let (first, mut last) = (18, 24 + random.below(6));
        let old = words.join(" ");
        let range = |words: &[String], first: usize, last: usize| {
            let start = words[..first].iter().map(|w| w.len() + 1).sum::<usize>();
            start..start + words[first..=last].join(" ").len()
        };
        let (_folder, path) = file(&old);
        let mut comments = Comments::load(&Document::open(path).unwrap()).unwrap();
        let id = comments
            .add(&old, range(&words, first, last), "note")
            .unwrap();

        // Edit a word at the start, in the middle or at the end of the passage.
        let at = [first, first + 2, last][random.below(3)];
        match random.below(3) {
            0 => words[at] = random_word(&mut random),
            1 => {
                words.remove(at);
                last -= 1;
            }
            _ => {
                words.insert(at.max(first + 1), random_word(&mut random));
                last += 1;
            }
        }
        let new = words.join(" ");
        comments.reattach(&old, &new).unwrap();
        match comments.get(&id).unwrap().placement() {
            Placement::Attached { range: found, .. } => {
                let expected = range(&words, first, last);
                assert_eq!(new[found.clone()], new[expected.clone()], "seed {seed}");
                assert_eq!(*found, expected, "seed {seed}");
                close += 1;
            }
            Placement::Detached(_) => detached += 1,
        }
    }
    assert!(close > 720, "{close} attached, {detached} detached");
}
