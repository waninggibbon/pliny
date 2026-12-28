use std::{
    ops::Range,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use crate::{
    block_list::BlockList,
    markdown::{self, Block, Contents, Definition, Reading, Surroundings},
};

/// How many texts an edit can try before the first of them has to be parsed again.
const TRIED: usize = 8;

/// One section's text and the blocks in it. Everything that reads a draft shares this.
#[derive(Debug)]
pub(crate) struct Parsed {
    pub text: String,
    pub blocks: BlockList<Block>,
    /// Where the frontmatter ends, or 0 if there's none.
    base: usize,
    /// The definitions that the links use, in order.
    definitions: Arc<Vec<Definition>>,
    /// Where each of them is.
    definition_places: Vec<Range<usize>>,
    /// What edits have made of this text, with the latest last.
    tried: Mutex<Vec<Arc<Self>>>,
}

impl Parsed {
    pub fn new(text: String) -> Arc<Self> {
        let base = markdown::frontmatter(&text).map_or(0, |frontmatter| frontmatter.end);
        let whole = Surroundings::default();
        let reading = markdown::read(&text, 0..text.len(), base, &whole).unwrap_or_default();
        let (definitions, definition_places) = reading.definitions.into_iter().unzip();
        let groups = reading.groups.into_iter();
        let groups = groups.map(|group| (group.start, Arc::new(group)));
        Arc::new(Self {
            blocks: groups.collect(),
            text,
            base,
            definitions: Arc::new(definitions),
            definition_places,
            tried: Mutex::default(),
        })
    }

    /// The same as [`Parsed::new`] for a text that differs from this one. It reads only the groups
    /// of blocks around the difference, and takes the others from here.
    ///
    /// The part that it reads starts a group above the difference, since a line can go on with what
    /// is above it once its own indentation or the blank line before it is different. The part ends
    /// at the first place after the difference where a group starts both here and in the new text.
    /// What's below that place is the same text, read from the same state.
    ///
    /// Returns `None` if it can't tell that the rest stays the same.
    fn with_difference(&self, text: &str) -> Option<Self> {
        let (start, end) = difference(&self.text, text);
        let by = text.len().wrapping_sub(self.text.len());
        let is_frontmatter_same = if self.base > 0 {
            start > self.base
        } else {
            !markdown::can_have_frontmatter(text)
        };
        let referred: usize = self.about().map(|about| about.referred).sum();
        let is_cut_short = referred >= markdown::most_referred(self.text.len() - self.base);
        if !is_frontmatter_same || is_cut_short {
            return None;
        }

        let first = self.blocks.group_at(start).saturating_sub(1);
        let part_start = self.blocks.group_start(first)?;
        let last = self.blocks.group_at(end);
        let mut more = 2;
        let (reading, part, (count, same)) = loop {
            let part_end = self.blocks.group_start(last + more);
            let part = part_start..part_end.unwrap_or(self.text.len());
            let reading = self.read_part(text, first..last + more, &part, by);
            let found = reading.and_then(|reading| {
                let mut starts = reading.groups.iter().map(|group| group.start).enumerate();
                let same = starts.find_map(|(index, start)| {
                    let before = start.wrapping_sub(by);
                    let same = self.blocks.group_at(before);
                    let is_same = index > 0
                        && (end..part.end).contains(&before)
                        && self.blocks.group_start(same) == Some(before);
                    is_same.then_some((index, same))
                });
                let whole = (reading.groups.len(), self.blocks.groups().len());
                let same = same.or(part_end.is_none().then_some(whole));
                Some((reading, part, same?))
            });
            match found {
                Some(found) => break found,
                None if part_end.is_none() => return None,
                None => more *= 8,
            }
        };

        let new: Vec<_> = reading.groups.into_iter().take(count).collect();
        let gone = self.about().take(same).skip(first);
        let gone = gone.flat_map(|about| &about.footnotes);
        if !gone.eq(new.iter().flat_map(|group| &group.about.footnotes)) {
            return None;
        }
        let new = new.into_iter().map(|group| (group.start, Arc::new(group)));
        let blocks = self.blocks.with_groups(first..same, new, by);
        let own = self.definitions_in(&part);
        let definition_places = self.definition_places.iter().enumerate();
        let definition_places = definition_places.map(|(index, place)| {
            let new = index.checked_sub(own.start);
            let new = new.and_then(|index| reading.definitions.get(index));
            match new {
                Some((_, place)) => place.clone(),
                None if index < own.start => place.clone(),
                None => markdown::moved(place, by),
            }
        });
        let parsed = Self {
            text: text.into(),
            blocks,
            base: self.base,
            definitions: Arc::clone(&self.definitions),
            definition_places: definition_places.collect(),
            tried: Mutex::default(),
        };
        let referred: usize = parsed.about().map(|about| about.referred).sum();
        let is_cut_short = referred >= markdown::most_referred(text.len() - self.base);
        (!is_cut_short).then_some(parsed)
    }

    /// Reads what's now in place of a part of this text. Returns `None` if that has other
    /// definitions than the part did, since every link in the section can depend on them.
    fn read_part(
        &self,
        text: &str,
        groups: Range<usize>,
        part: &Range<usize>,
        by: usize,
    ) -> Option<Reading> {
        let own_definitions = self.definitions_in(part);
        let above = self.about().take(groups.start);
        let outside = above.chain(self.about().skip(groups.end));
        let footnotes = outside.flat_map(|about| &about.footnotes);
        let surroundings = Surroundings {
            definitions: &self.definitions,
            own_definitions: own_definitions.clone(),
            footnotes: footnotes.map(String::as_str).collect(),
        };
        let part = part.start..part.end.wrapping_add(by);
        let reading = markdown::read(text, part, self.base, &surroundings)?;
        let own = self.definitions.get(own_definitions)?.iter();
        let is_same = own.eq(reading.definitions.iter().map(|(definition, _)| definition));
        is_same.then_some(reading)
    }

    fn about(&self) -> impl Iterator<Item = &Contents> {
        self.blocks.groups().map(|(_, group)| &group.about)
    }

    fn definitions_in(&self, part: &Range<usize>) -> Range<usize> {
        let places = &self.definition_places;
        let before = |offset: usize| places.partition_point(|place| place.start < offset);
        before(part.start)..before(part.end)
    }

    pub fn has_footnotes(&self) -> bool {
        self.about().any(|about| !about.footnotes.is_empty())
    }

    /// Where a definition is, by its index.
    pub fn definition(&self, index: usize) -> Option<&Range<usize>> {
        self.definition_places.get(index)
    }

    /// Whether this has a definition for the links with a label.
    pub fn defines(&self, label: &str) -> bool {
        let mut definitions = self.definitions.iter();
        definitions.any(|definition| definition.label == label)
            || !self.definitions.is_empty() && markdown::defines(&self.text, label)
    }

    /// The block at a position. Where two table cells meet, it's the first.
    pub fn block_at(&self, offset: usize) -> usize {
        self.blocks
            .partition_point(|block| block.source.end < offset)
            .min(self.blocks.len().saturating_sub(1))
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
            None => match self.with_difference(&text) {
                Some(parsed) => Arc::new(parsed),
                None => Self::new(text),
            },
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

/// Where two texts stop being the same, and where in the first one they go on being the same up to
/// their ends. Neither has to be between two characters.
fn difference(before: &str, after: &str) -> (usize, usize) {
    const CHUNK: usize = 64;
    let (before, after) = (before.as_bytes(), after.as_bytes());
    let is_same = |(before, after): &(&[u8; CHUNK], &[u8; CHUNK])| before == after;
    let chunks = before.as_chunks().0.iter().zip(after.as_chunks().0);
    let start = chunks.take_while(is_same).count() * CHUNK;
    let bytes = before.iter().zip(after).skip(start);
    let start = start + bytes.take_while(|(before, after)| before == after).count();

    let most = before.len().min(after.len()) - start;
    let chunks = before.as_rchunks().1.iter().rev();
    let chunks = chunks.zip(after.as_rchunks().1.iter().rev());
    let chunks = chunks.take(most / CHUNK).take_while(is_same).count();
    let below = chunks * CHUNK;
    let bytes = before.iter().rev().zip(after.iter().rev()).skip(below);
    let bytes = bytes.take(most - below);
    let below = below + bytes.take_while(|(before, after)| before == after).count();
    (start, before.len() - below)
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
    use fastrand::Rng;

    use super::*;
    use crate::{
        Command, Document, Outcome, Position, Selection, View, ViewMode, Viewpoint, Words,
        markdown::PARSED, view::tests::PIECES,
    };

    /// What reaches further than its own block, and blocks that can end early.
    const FAR_REACHING: &[&str] = &[
        "\n\n",
        "\n\n",
        "\n\n",
        "\n\n",
        "a\n\n",
        "a\n\n",
        "word\r\n\r\n",
        "\n\n- a\n\n- b\n\n",
        "\n\n1. a\n\n   b\n\n",
        "\n\n> a\n>\n> b\n\n",
        "\n\n```\n",
        "\n```\n\n",
        "\n\n~~~ a\n\n",
        "\n\n    a\n\n",
        "\n\n   ",
        "\n>\n",
        "[a]",
        "[A][]",
        "[b c][ B ]",
        "![x][a]",
        "\n\n[a]: u\n",
        "\n\n[A]: v 'w'\n\n",
        "\n\n[b]: <0>\n",
        "\n\n[c]: 1 \"\n",
        "\n\n> [b]: x\n\n",
        "\n\n- [c]: y\n\n",
        "[c]",
        "[^1]",
        "[^A]",
        "\n\n[^1]: a\n\n",
        "\n\n[^a]: b\n\n    c\n\n",
        "\n\n<div>\n\n",
        "\n\n<pre>\n\n",
        "</pre>",
        "\n\n<!--\n\n",
        "-->",
        "<?",
        "?>",
        "<!A",
        "<![CDATA[",
        "]]>",
        "\n\n| a | b |\n|-|-|\n| c | d |\n",
        "\n===\n",
        "\n---\n",
        "---\n",
        "---\na: b\n---\n",
        "...\n",
        "$$",
        "{",
        "}",
        "\\\n",
        "\u{b}",
        "\u{c}\n",
        "\u{2028}",
    ];

    /// The text above an edit, what it takes out, what it puts in, and the text below it.
    type Edited = [String; 4];

    fn texts([above, before, after, below]: &Edited) -> [String; 2] {
        [before, after].map(|text| format!("{above}{text}{below}"))
    }

    /// The shortest edit like some other that still fails.
    fn shortest(mut edited: Edited) -> Edited {
        let fails = |edited: &Edited| {
            let [before, after] = texts(edited);
            mismatch(&Parsed::new(before).with_text(after)).is_some()
        };
        let shorter = |edited: &Edited| {
            let lengths = [64, 16, 4, 1].into_iter();
            let mut ways = lengths.flat_map(|length| (0..4).map(move |part| (length, part)));
            ways.find_map(|(length, part)| {
                let characters: Vec<char> = edited[part].chars().collect();
                (0..characters.len()).step_by(length).find_map(|start| {
                    let end = (start + length).min(characters.len());
                    let left = characters[..start].iter().chain(&characters[end..]);
                    let mut shorter = edited.clone();
                    shorter[part] = left.collect();
                    fails(&shorter).then_some(shorter)
                })
            })
        };
        while let Some(found) = shorter(&edited) {
            edited = found;
        }
        edited
    }

    /// What's different if the text is parsed as a whole.
    fn mismatch(parsed: &Parsed) -> Option<String> {
        let whole = Parsed::new(parsed.text.clone());
        let blocks = parsed.blocks.iter().zip(&whole.blocks);
        let mut blocks = blocks.filter(|(block, expected)| block != expected);
        if let Some((block, expected)) = blocks.next() {
            return Some(format!("{block:#?}\nshould be\n{expected:#?}"));
        }
        let rest = |parsed: &Parsed| {
            let groups = parsed.blocks.groups();
            let groups = groups.map(|(start, group)| {
                let about = &group.about;
                (start, about.footnotes.clone(), about.referred)
            });
            (
                parsed.blocks.len(),
                parsed.base,
                parsed.definitions.clone(),
                parsed.definition_places.clone(),
                groups.collect::<Vec<_>>(),
            )
        };
        let (actual, expected) = (rest(parsed), rest(&whole));
        (actual != expected).then(|| format!("{actual:#?}\nshould be\n{expected:#?}"))
    }

    fn markdown(rng: &mut Rng, most: usize) -> String {
        let count = rng.usize(0..=most);
        let pieces = (0..count).map(|_| {
            let pieces = if rng.bool() { FAR_REACHING } else { PIECES };
            *rng.choice(pieces).unwrap()
        });
        pieces.collect()
    }

    #[track_caller]
    fn check_change(before: &str, after: &str) {
        let parsed = Parsed::new(before.into()).with_text(after.into());
        assert_eq!(mismatch(&parsed), None, "{before:?} to {after:?}");
    }

    #[test]
    fn a_change_can_reach_far() {
        check_change("[^a]:\n\n    [^1]:", "[^a]: \n\n    [^1]:");
        check_change(
            "[a]\n\nb\n\nc\n\n[\\\n]: d\n[a]: e",
            "f[a]\n\nb\n\nc\n\n[\\\n]: d\n[a]: e",
        );
        check_change("a\n\n[b]\n\n[b]: c", "a\n\n[B]: 0\n\n[b]\n\n[b]: c");
        check_change("---\na: b\n--\n\nc\n\nd", "---\na: b\n---\n\nc\n\nd");
        check_change("a\n\n``\n\nb\n\nc\n\nd", "a\n\n```\n\nb\n\nc\n\nd");
    }

    #[test]
    fn references_stop_working_once_there_are_too_many() {
        let start = ["[a]: ", &"b".repeat(30_000), "\n\nc\n\nd\n\ne\n\n"].concat();
        let few = [&start, "[a]\n\nf\n\ng\n\n[a]\n\n[a]\n\n"].concat();
        let many = [&few, "[a]\n\n[a]\n\n"].concat();
        let changes = [
            [few.clone(), many.clone()],
            [few.replace('f', "[a][a]"), few.replace('f', "[a]")],
            [many.replace('c', "cc"), many.replace('c', "[a]")],
            [many.clone(), many.replace("e\n\n[a]", "e\n\n")],
        ];
        for [before, after] in &changes {
            check_change(before, after);
            check_change(after, before);
        }
    }

    #[test]
    fn a_change_gives_the_same_blocks_as_a_new_text() {
        let first = std::env::var("SEED").map_or(0, |seed| seed.parse().unwrap());
        let count = std::env::var("DRAFTS").map_or(3000, |count| count.parse().unwrap());
        let mut shared = 0;
        for seed in first..first + count {
            let mut rng = Rng::with_seed(seed);
            let mut parsed = Parsed::new(markdown(&mut rng, 60));
            assert_eq!(mismatch(&parsed), None, "seed {seed}");
            for _ in 0..12 {
                let text = &parsed.text;
                let places = text.char_indices().map(|(offset, _)| offset);
                let places: Vec<usize> = places.chain([text.len()]).collect();
                let start = rng.usize(0..places.len());
                let most = if rng.u8(..) < 25 { 60 } else { 3 };
                let end = (start + rng.usize(0..=most)).min(places.len() - 1);
                let (start, end) = (places[start], places[end]);
                let edited = [
                    text[..start].into(),
                    text[start..end].into(),
                    markdown(&mut rng, 2),
                    text[end..].into(),
                ];
                let [_, after] = texts(&edited);
                let changed = parsed.with_text(after);
                if mismatch(&changed).is_some() {
                    let shortest = shortest(edited);
                    let [before, after] = texts(&shortest);
                    let changed = Parsed::new(before).with_text(after);
                    let mismatch = mismatch(&changed).unwrap_or_default();
                    panic!("seed {seed} fails, for example with {shortest:?}:\n{mismatch}");
                }
                shared += usize::from(changed.blocks.shared_with(&parsed.blocks) != (0, 0));
                parsed = changed;
            }
        }
        let edits = usize::try_from(count).unwrap() * 12;
        println!("{shared} of {edits} edits kept some blocks");
        assert!(
            shared > edits / 3,
            "only {shared} of {edits} kept any blocks"
        );
    }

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
    fn a_key_in_ordinary_text_leaves_the_other_blocks_of_a_view() {
        let draft = PARAGRAPH.repeat(40);
        for mode in [ViewMode::Hidden, ViewMode::Faded] {
            let mut document = Document::new([draft.as_str()]);
            let cursor = Selection::cursor(Position {
                section: 0,
                offset: draft.len() / 2,
            });
            let mut viewpoint = Viewpoint::new(&document, cursor, mode);
            let before = View::new(&document, 0, mode).unwrap();
            let typed = Command::Type("a".into());
            let outcome = typed.run(&mut document, &mut viewpoint);
            assert_eq!(outcome, Ok(Outcome::Done));
            let after = View::new(&document, 0, mode).unwrap();
            let (above, below) = after.blocks().shared_with(before.blocks());
            let count = before.blocks().len();
            assert!(above + below + 10 > count, "{above} and {below} of {count}");
        }
    }

    #[test]
    fn a_key_in_ordinary_text_parses_only_what_is_around_it() {
        let draft = PARAGRAPH.repeat(40);
        let offset = PARAGRAPH.len() * 20 + "The ja".len();
        let typed = |text: &str| Command::Type(text.into());
        let keys = [
            typed("a"),
            typed(" "),
            typed("*"),
            Command::Backspace,
            Command::NewLine,
        ];
        for command in keys {
            for mode in [ViewMode::Hidden, ViewMode::Faded] {
                let count = full_parses(&draft, offset, mode, &command);
                assert_eq!(count, 0, "{command:?} {mode:?}");
            }
        }
    }
}
