use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    ops::Range,
    sync::LazyLock,
};

use crate::{
    inline::{Atom, AtomKind, Inline},
    markdown::{self, Format, Formats},
};

/// More symbols than this never go between two characters: enough to end three formats and start
/// three others.
const MOST_RUNS: usize = 4;
const MOST_STARS: u8 = 6;

/// Some atoms with the markdown symbols that format them.
pub(crate) struct Placed {
    /// The formats each atom gets. They differ from the ones wanted only if markdown can't give it
    /// those, or if it's a space.
    pub formats: Vec<Formats>,
    /// What goes before each atom, and then what goes after the last.
    pub gaps: Vec<String>,
    pub loss: Loss,
}

/// How much formatting is wrong. The least important part comes last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Loss {
    pub letters: u32,
    pub typed: u32,
    pub punctuation: u32,
}

impl Atom {
    /// What it is in markdown inside code, which shows a backslash or an entity as it is.
    pub fn code_text(&self, is_in_table: bool) -> &str {
        if self.is_break() {
            &self.text
        } else if is_in_table && self.shown == "|" {
            // A cell ends at a pipe without a backslash, even in code.
            "\\|"
        } else {
            &self.shown
        }
    }
}

/// Finds the shortest symbols that give some atoms their formatting.
///
/// If markdown can't say all of it, the characters that lose something are as few as possible.
/// Punctuation goes first, then the atoms in `typed`, and other letters only if nothing else works.
/// With `is_exact`, it returns `None` instead. What's outside the range has to be plain.
///
/// It follows the rules `pulldown-cmark` pairs symbols by, one character at a time, and tries the
/// cheapest way so far first.
pub(crate) fn place(
    inline: &Inline,
    atoms: &Range<usize>,
    typed: &Range<usize>,
    is_exact: bool,
    found: &mut Found,
) -> Option<Placed> {
    let steps = steps(inline, atoms, typed);
    let key = (steps, is_exact);
    if !found.0.contains_key(&key) {
        let way = find(&key.0, is_exact);
        found.0.insert(key.clone(), way);
    }
    let (path, loss) = found.0.get(&key)?.as_ref()?;
    Some(write(inline, atoms, &key.0, path, *loss))
}

/// The best way through some steps, or `None` if there isn't one.
type Way = Option<(Vec<Visit>, Loss)>;

/// The ways found so far, by the steps and whether they had to be exact.
#[derive(Default)]
pub(crate) struct Found(HashMap<(Vec<Step>, bool), Way>);

fn find(steps: &[Step], is_exact: bool) -> Way {
    let mut visits = vec![Visit {
        cost: Cost::default(),
        step: 0,
        state: State::default(),
        previous: 0,
        runs: &[],
    }];
    let mut queue = BinaryHeap::from([Reverse((Cost::default(), 0))]);
    let mut seen = HashSet::new();
    while let Some(Reverse((_, index))) = queue.pop() {
        let visit = *visits.get(index)?;
        if !seen.insert((visit.step, visit.state)) {
            continue;
        }
        let Some(step) = steps.get(visit.step) else {
            return Some((path(&visits, index), visit.cost.loss));
        };
        let mut visit_next = |cost, state, runs| {
            queue.push(Reverse((cost, visits.len())));
            visits.push(Visit {
                cost,
                step: visit.step + 1,
                state,
                previous: index,
                runs,
            });
        };
        match step {
            Step::Symbols(sides) => {
                for runs in RUNS.iter() {
                    if let Some((cost, state)) = visit.state.with_runs(runs, sides) {
                        visit_next(visit.cost.plus(&cost), state, runs);
                    }
                }
            }
            Step::OpenLink(_) => visit_next(visit.cost, visit.state.open_link(), &[]),
            Step::CloseLink(_) => {
                if let Some(state) = visit.state.close_link() {
                    visit_next(visit.cost, state, &[]);
                }
            }
            Step::Atom(letter) => {
                let state = State {
                    is_in_code: letter.is_code,
                    ..visit.state
                };
                if let Some(cost) = letter.cost(visit.state.formats())
                    && (!is_exact || cost.loss == Loss::default())
                {
                    visit_next(visit.cost.plus(&cost), state, &[]);
                }
            }
        }
    }
    None
}

/// From the most important to the least. Each counts only if the ones before it are equal.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Cost {
    loss: Loss,
    /// Formats that end and start again inside a word.
    split_words: u32,
    /// Spaces that lose formatting that they're in the middle of.
    lost_spaces: u32,
    wrong_spaces: u32,
    symbols: u32,
    /// Counts symbols that aren't in their usual order, which is strikethrough outside bold and
    /// italic, and all of them outside links.
    disorder: u32,
}

impl Cost {
    fn plus(&self, other: &Self) -> Self {
        Self {
            loss: Loss {
                letters: self.loss.letters + other.loss.letters,
                typed: self.loss.typed + other.loss.typed,
                punctuation: self.loss.punctuation + other.loss.punctuation,
            },
            split_words: self.split_words + other.split_words,
            lost_spaces: self.lost_spaces + other.lost_spaces,
            wrong_spaces: self.wrong_spaces + other.wrong_spaces,
            symbols: self.symbols + other.symbols,
            disorder: self.disorder + other.disorder,
        }
    }
}

/// Some of the same symbol in a row.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Run {
    is_tilde: bool,
    length: u8,
}

impl Run {
    fn text(self) -> String {
        let symbol = if self.is_tilde { "~" } else { "*" };
        symbol.repeat(self.length.into())
    }
}

/// Every group of symbols that can go in one place, starting with none.
static RUNS: LazyLock<Vec<Vec<Run>>> = LazyLock::new(|| {
    let tilde = Run {
        is_tilde: true,
        length: 2,
    };
    let stars = (1..=MOST_STARS).map(|length| Run {
        is_tilde: false,
        length,
    });
    let choices: Vec<Run> = stars.chain([tilde]).collect();
    let mut every: Vec<Vec<Run>> = vec![Vec::new()];
    let mut longest = every.clone();
    for _ in 0..MOST_RUNS {
        let longer = longest.iter().flat_map(|runs| {
            let last = runs.last().map(|last| last.is_tilde);
            let choices = choices.iter();
            let choices = choices.filter(move |run| Some(run.is_tilde) != last);
            choices.map(|run| runs.iter().copied().chain([*run]).collect())
        });
        longest = longer.collect();
        every.extend(longest.iter().cloned());
    }
    every
});

/// What the parser looks at on either side of some symbols.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Beside {
    Space,
    Letter,
    Punctuation,
    Tilde,
}

impl Beside {
    fn new(character: Option<char>) -> Self {
        match character {
            None => Self::Space,
            Some(character) if character.is_whitespace() => Self::Space,
            Some('~') => Self::Tilde,
            Some(character) if markdown::is_punctuation(character) => Self::Punctuation,
            Some(_) => Self::Letter,
        }
    }

    fn of_run(run: Run) -> Self {
        if run.is_tilde {
            Self::Tilde
        } else {
            Self::Punctuation
        }
    }
}

fn can_open(run: Run, before: Beside, after: Beside) -> bool {
    after != Beside::Space && (run.is_tilde || after == Beside::Letter || before != Beside::Letter)
}

fn can_close(run: Run, before: Beside, after: Beside) -> bool {
    before != Beside::Space
        && (before == Beside::Letter
            || after != Beside::Letter
            || run.is_tilde && before == Beside::Tilde)
}

/// Symbols that nothing has closed yet.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Opener {
    is_tilde: bool,
    /// How many symbols of the run are still open.
    left: u8,
    /// The length of the whole run divided by three, which is all the parser's rule needs.
    remainder: u8,
    can_close: bool,
}

impl Opener {
    fn formats(self) -> Formats {
        let formats = Formats::default();
        match (self.is_tilde, self.left) {
            (true, _) => formats.with(Format::Strikethrough),
            (false, 1) => formats.with(Format::Italic),
            (false, 2) => formats.with(Format::Bold),
            (false, _) => formats.with(Format::Bold).with(Format::Italic),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct State {
    /// From the outside in. There are only three formats to open.
    openers: [Option<Opener>; 3],
    /// How many of them are outside the link it's in.
    outside_link: Option<u8>,
    is_in_code: bool,
}

impl State {
    fn count(&self) -> usize {
        self.openers.iter().flatten().count()
    }

    fn formats(&self) -> Formats {
        self.formats_of(self.count())
    }

    fn formats_of(&self, outer: usize) -> Formats {
        let openers = self.openers.iter().flatten().take(outer);
        openers.fold(Formats::default(), |formats, opener| {
            formats.union(opener.formats())
        })
    }

    fn open_link(self) -> Self {
        Self {
            outside_link: u8::try_from(self.count()).ok(),
            is_in_code: false,
            ..self
        }
    }

    fn close_link(self) -> Option<Self> {
        let is_closed = self.outside_link.map(usize::from) == Some(self.count());
        is_closed.then_some(Self {
            outside_link: None,
            is_in_code: false,
            ..self
        })
    }

    fn with_runs(self, runs: &[Run], sides: &Sides) -> Option<(Cost, Self)> {
        if sides.must_be_closed && runs.is_empty() && self.count() > 0 {
            return None;
        }
        let stays_in_code = runs.is_empty() && sides.starts_code;
        let mut before = if self.is_in_code && !stays_in_code {
            Beside::Punctuation
        } else {
            sides.before
        };
        let mut state = Self {
            is_in_code: self.is_in_code && stays_in_code,
            ..self
        };
        let mut cost = Cost::default();
        let mut opens_stars = false;
        let mut kept = self.formats();
        for (index, run) in runs.iter().enumerate() {
            let after = runs.get(index + 1).map(|run| Beside::of_run(*run));
            let is_open;
            (state, is_open) = state.with_run(*run, before, after.unwrap_or(sides.after))?;
            before = Beside::of_run(*run);
            kept = kept.intersection(state.formats_of(state.count() - usize::from(is_open)));
            cost.symbols += u32::from(run.length);
            let is_unusual =
                is_open && (state.outside_link.is_some() || run.is_tilde && opens_stars);
            cost.disorder += u32::from(is_unusual);
            opens_stars |= is_open && !run.is_tilde;
        }
        if sides.before != Beside::Space && sides.after != Beside::Space {
            let split = self
                .formats()
                .intersection(state.formats())
                .without_all(kept);
            cost.split_words = split.count();
        }
        (!sides.must_be_closed || state.count() == 0).then_some((cost, state))
    }

    /// Reads a run the way the parser does. Returns `None` if some of it, or some symbols before
    /// it, would end up as text. Also says whether the run opens something.
    fn with_run(mut self, run: Run, before: Beside, after: Beside) -> Option<(Self, bool)> {
        let can_open = can_open(run, before, after);
        let can_close = can_close(run, before, after);
        let remainder = run.length % 3;
        let first = self.outside_link.map_or(0, usize::from);
        let mut left = run.length;
        while can_close && left > 0 {
            let is_match = |opener: &Opener| {
                opener.is_tilde == run.is_tilde
                    && (run.is_tilde
                        || !can_open && !opener.can_close
                        || !(remainder + opener.remainder).is_multiple_of(3)
                        || remainder == 0)
            };
            let inside = self.openers.iter_mut().flatten().skip(first);
            let mut inside = inside.collect::<Vec<_>>();
            let Some(index) = inside.iter().rposition(|opener| is_match(opener)) else {
                break;
            };
            let is_innermost = index + 1 == inside.len();
            let opener = inside.pop().filter(|_| is_innermost)?;
            let closed = left.min(opener.left);
            if opener.left == 2 && closed == 1 {
                return None;
            }
            left -= closed;
            opener.left -= closed;
            if opener.left == 0 {
                let last = self
                    .openers
                    .iter_mut()
                    .rev()
                    .find(|opener| opener.is_some());
                *last? = None;
            }
        }
        if left == 0 {
            return Some((self, false));
        }
        let opener = Opener {
            is_tilde: run.is_tilde,
            left,
            remainder,
            can_close,
        };
        if !can_open || left > 3 || self.formats().intersection(opener.formats()).count() > 0 {
            return None;
        }
        *self.openers.iter_mut().find(|opener| opener.is_none())? = Some(opener);
        Some((self, true))
    }
}

/// What is around a place that symbols can go.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Sides {
    before: Beside,
    after: Beside,
    /// Whether the next character is code, which gets symbols of its own if it follows any others.
    starts_code: bool,
    must_be_closed: bool,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Letter {
    wanted: Formats,
    /// What the characters on either side should have. Only their formatting can spread to this.
    beside: Formats,
    is_code: bool,
    is_space: bool,
    /// The formats that a space is in the middle of.
    inside: Formats,
    is_typed: bool,
    is_punctuation: bool,
    must_be_plain: bool,
}

impl Letter {
    /// Returns `None` if this can't be in the middle of formatted text.
    fn cost(&self, formats: Formats) -> Option<Cost> {
        if self.must_be_plain {
            return (formats == Formats::default()).then(Cost::default);
        }
        let missing = self.wanted.without_all(formats).count();
        let extra = formats.without_all(self.wanted).count();
        let wrong = missing + extra;
        if !self.is_space && formats.without_all(self.wanted.union(self.beside)).count() > 0 {
            return None;
        }
        let mut cost = Cost::default();
        if self.is_space {
            cost.wrong_spaces = wrong;
            cost.lost_spaces = self.inside.without_all(formats).count();
        } else if self.is_punctuation && extra == 0 {
            cost.loss.punctuation = wrong;
        } else if self.is_typed {
            cost.loss.typed = wrong;
        } else {
            cost.loss.letters = wrong;
        }
        Some(cost)
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Step {
    Symbols(Sides),
    OpenLink(usize),
    CloseLink(usize),
    Atom(Letter),
}

fn steps(inline: &Inline, atoms: &Range<usize>, typed: &Range<usize>) -> Vec<Step> {
    let character_after = |index: usize| -> Option<char> {
        let atom = inline.atoms.get(index)?;
        if atom.kind == AtomKind::BlockBreak {
            None
        } else if is_code(inline, index) {
            Some('`')
        } else {
            atom.text.chars().next()
        }
    };
    let character_before = |index: usize| -> Option<char> {
        let atom = inline.atoms.get(index.checked_sub(1)?)?;
        // The symbols that start a line, such as a quote's, don't count.
        (!atom.is_break()).then(|| atom.text.chars().next_back())?
    };
    let link_of = |index: usize| {
        let atom = inline.atoms.get(index);
        atom.filter(|_| !inline.ends_paragraph(index))?.link
    };
    let link_side = |link: usize, is_open: bool| {
        let link = inline.links.get(link);
        link.and_then(|link| {
            if is_open {
                link.open.chars().next()
            } else {
                link.close.chars().next()
            }
        })
    };
    let formats_at = |index: Option<usize>| {
        let atom = index.and_then(|index| inline.atoms.get(index));
        atom.map_or(Formats::default(), |atom| atom.formats)
    };
    let is_address = |link: usize| inline.links.get(link).is_some_and(|link| link.is_address);
    let joined = inline.is_joined();
    let can_change = can_change(inline, atoms, typed);
    let mut steps = Vec::new();
    let push_symbols = |steps: &mut Vec<Step>, before, after, code: Option<usize>, is_last| {
        steps.push(Step::Symbols(Sides {
            before: Beside::new(before),
            after: Beside::new(after),
            starts_code: code.is_some_and(|index| is_code(inline, index)),
            must_be_closed: is_last,
        }));
    };
    let mut link = None;
    for index in atoms.start..=atoms.end {
        let is_end = index == atoms.end;
        let next = if is_end { None } else { link_of(index) };
        let mut before = character_before(index);
        if next != link {
            if let Some(link) = link {
                if !is_address(link) {
                    push_symbols(&mut steps, before, link_side(link, false), None, false);
                }
                steps.push(Step::CloseLink(link));
                before = Some(')');
            }
            if let Some(next) = next {
                push_symbols(&mut steps, before, link_side(next, true), None, false);
                steps.push(Step::OpenLink(next));
                before = Some('[');
            }
            link = next;
        }
        let is_joined = !is_end && index > atoms.start && joined.get(index) == Some(&true);
        let is_changing = can_change.get(index - atoms.start) == Some(&true);
        if !is_joined && is_changing && !next.is_some_and(is_address) {
            push_symbols(
                &mut steps,
                before,
                character_after(index),
                Some(index),
                is_end,
            );
        }
        if is_end {
            break;
        }
        let Some(atom) = inline.atoms.get(index) else {
            break;
        };
        steps.push(Step::Atom(Letter {
            wanted: atom.formats.without(Format::Code),
            beside: formats_at(index.checked_sub(1)).union(formats_at(index.checked_add(1))),
            is_code: is_code(inline, index),
            is_space: atom.is_space(),
            inside: inline.formats_inside(index).without(Format::Code),
            is_typed: typed.contains(&index),
            is_punctuation: atom.is_punctuation(),
            must_be_plain: inline.ends_paragraph(index),
        }));
    }
    steps
}

/// Whether symbols may go before each atom, and after the last. Formatting that can't start or end
/// where it should can do so on the other side of the spaces, the punctuation or the letter there,
/// or at a line break inside it.
/// Long text would take too long if every place could have symbols.
fn can_change(inline: &Inline, atoms: &Range<usize>, typed: &Range<usize>) -> Vec<bool> {
    let formats = |index: usize| {
        let atom = inline.atoms.get(index).filter(|_| atoms.contains(&index));
        let atom = atom.filter(|_| !inline.ends_paragraph(index));
        atom.map_or((Formats::default(), None), |atom| (atom.formats, atom.link))
    };
    let is_letter = |index: usize| {
        let atom = inline.atoms.get(index);
        atom.is_some_and(|atom| !atom.is_space() && !atom.is_punctuation())
    };
    let is_change = |index: usize| {
        index == atoms.start
            || index == atoms.end
            || index == typed.start
            || index == typed.end
            || formats(index - 1) != formats(index)
    };
    let mut can_change = vec![false; atoms.len() + 1];
    let mut mark = |places: &mut dyn Iterator<Item = (usize, usize)>| {
        let mut letters_since = None;
        for (place, passed) in places {
            if is_change(place) {
                letters_since = Some(0);
            } else if is_letter(passed) {
                letters_since = letters_since.map(|letters| letters + 1);
            }
            if letters_since.is_some_and(|letters| letters < 2)
                && let Some(can_change) = can_change.get_mut(place - atoms.start)
            {
                *can_change = true;
            }
        }
    };
    mark(&mut (atoms.start..=atoms.end).map(|place| (place, place.saturating_sub(1))));
    mark(&mut (atoms.start..=atoms.end).rev().map(|place| (place, place)));
    for (place, atom) in inline.atoms.iter().enumerate().skip(atoms.start) {
        if atom.is_break() && atom.formats != Formats::default() {
            let beside = can_change.iter_mut().skip(place - atoms.start).take(2);
            beside.for_each(|can_change| *can_change = true);
        }
    }
    can_change
}

fn is_code(inline: &Inline, index: usize) -> bool {
    let atom = inline.atoms.get(index);
    atom.is_some_and(Atom::is_code)
}

#[derive(Clone, Copy)]
struct Visit {
    cost: Cost,
    step: usize,
    state: State,
    /// Which visit led here, and with which symbols.
    previous: usize,
    runs: &'static [Run],
}

/// The visits that lead to the last one, without the first, which has done no step.
fn path(visits: &[Visit], last: usize) -> Vec<Visit> {
    let mut path = Vec::new();
    let mut index = last;
    while let Some(visit) = visits.get(index).filter(|visit| visit.step > 0) {
        path.push(*visit);
        index = visit.previous;
    }
    path.reverse();
    path
}

fn write(
    inline: &Inline,
    atoms: &Range<usize>,
    steps: &[Step],
    path: &[Visit],
    loss: Loss,
) -> Placed {
    let mut formats = Vec::with_capacity(atoms.len());
    let mut code: Vec<Range<usize>> = Vec::new();
    let mut follows_code = false;
    for (step, visit) in steps.iter().zip(path) {
        let Step::Atom(letter) = step else {
            follows_code = visit.state.is_in_code;
            continue;
        };
        let index = atoms.start + formats.len();
        match code.last_mut() {
            Some(code) if letter.is_code && follows_code => code.end = index + 1,
            _ if letter.is_code => code.push(index..index + 1),
            _ => {}
        }
        follows_code = letter.is_code;
        let given = visit.state.formats();
        formats.push(if letter.is_code {
            given.with(Format::Code)
        } else {
            given
        });
    }

    let fences: Vec<(Range<usize>, [String; 2])> = code
        .into_iter()
        .map(|code| (code.clone(), code_symbols(inline, &code)))
        .collect();
    let fence = |index: usize, is_open: bool| {
        let mut fences = fences.iter();
        let found = fences.find(|(code, _)| index == if is_open { code.start } else { code.end });
        found.map_or("", |(_, [open, close])| if is_open { open } else { close })
    };
    let mut gaps = Vec::with_capacity(atoms.len() + 1);
    let mut gap = String::from(fence(atoms.start, false));
    let mut label = String::new();
    let mut index = atoms.start;
    for (place, (step, visit)) in steps.iter().zip(path).enumerate() {
        match step {
            Step::Symbols(_) => {
                let symbols: String = visit.runs.iter().map(|run| run.text()).collect();
                gap.push_str(&symbols);
                label.push_str(&symbols);
            }
            Step::OpenLink(link) => {
                gap.push_str(inline.links.get(*link).map_or("", |link| &link.open));
                label.clear();
            }
            Step::CloseLink(link) => {
                let Some(link) = inline.links.get(*link) else {
                    continue;
                };
                let mut rest = steps.iter().skip(place + 1);
                let next = rest.find(|step| !matches!(step, Step::Symbols(_)));
                let is_beside_link = matches!(next, Some(Step::OpenLink(_)));
                // The text of a link such as `[this]` is what finds its address, unless another
                // link follows right after.
                if link.close == "]" && is_beside_link
                    || matches!(link.close.as_str(), "]" | "][]") && label != link.label
                {
                    gap.push_str(&format!("][{}]", link.label));
                } else {
                    gap.push_str(&link.close);
                }
            }
            Step::Atom(_) => {
                let open = fence(index, true);
                gap.push_str(open);
                label.push_str(open);
                if let Some(atom) = inline.atoms.get(index) {
                    label.push_str(&atom.text);
                }
                index += 1;
                gaps.push(std::mem::take(&mut gap));
                let close = fence(index, false);
                gap.push_str(close);
                label.push_str(close);
            }
        }
    }
    gaps.push(gap);
    Placed {
        formats,
        gaps,
        loss,
    }
}

/// The backticks around some code, and a space inside them if it needs one.
fn code_symbols(inline: &Inline, atoms: &Range<usize>) -> [String; 2] {
    let code: String = inline
        .atoms
        .iter()
        .skip(atoms.start)
        .take(atoms.len())
        .map(|atom| atom.code_text(inline.is_in_table))
        .collect();
    let runs = code.split(|character| character != '`');
    let lengths: Vec<usize> = runs.map(str::len).collect();
    let length = (1..).find(|length| !lengths.contains(length)).unwrap_or(1);
    let ticks = "`".repeat(length);
    let would_lose_spaces =
        code.starts_with(' ') && code.ends_with(' ') && !code.trim_matches(' ').is_empty();
    let padding = if would_lose_spaces || code.starts_with('`') || code.ends_with('`') {
        " "
    } else {
        ""
    };
    [format!("{ticks}{padding}"), format!("{padding}{ticks}")]
}
