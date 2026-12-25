use std::ops::Range;

use gpui::{
    Bounds, Context, EntityInputHandler, Pixels, Point, UTF16Selection, Window, point, px, size,
};
use pliny_doc::{Command, Position, Selection};

use crate::editor::Editor;

/// The text an input method sees: the draft from the start of the cursor's line, with unfinished
/// text in its place.
///
/// Input methods count UTF-16 units. Counting from the start of a long section would be slow, and
/// they only look near the cursor.
struct InputText<'a> {
    section: usize,
    /// Where the line starts in the section.
    start: usize,
    before: &'a str,
    /// The selected or unfinished text.
    middle: &'a str,
    after: &'a str,
}

impl InputText<'_> {
    /// Turns UTF-16 units into bytes. An offset past the end gives the end.
    fn bytes(&self, units: usize) -> usize {
        let mut left = units;
        let mut bytes = 0;
        for character in self.characters() {
            let Some(rest) = left.checked_sub(character.len_utf16()) else {
                break;
            };
            left = rest;
            bytes += character.len_utf8();
            if left == 0 {
                break;
            }
        }
        if units == 0 { 0 } else { bytes }
    }

    fn units(&self, bytes: usize) -> usize {
        let mut length = 0;
        let characters = self.characters().take_while(|character| {
            length += character.len_utf8();
            length <= bytes
        });
        characters.map(char::len_utf16).sum()
    }

    fn characters(&self) -> impl Iterator<Item = char> {
        let parts = [self.before, self.middle, self.after];
        parts.into_iter().flat_map(str::chars)
    }

    fn middle_units(&self) -> Range<usize> {
        let start = units(self.before);
        start..start + units(self.middle)
    }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Turns a range of UTF-16 units in a text into bytes.
fn range_in(text: &str, range: &Range<usize>) -> Range<usize> {
    let offset = |units: usize| {
        let mut left = units;
        let fits = |character: &char| match left.checked_sub(character.len_utf16()) {
            Some(rest) => {
                left = rest;
                true
            }
            None => false,
        };
        text.chars().take_while(fits).map(char::len_utf8).sum()
    };
    offset(range.start)..offset(range.end)
}

impl Editor {
    fn input_text(&self) -> InputText<'_> {
        let selection = self.viewpoint.selection();
        let section = selection.start().section;
        let text = self.section_text(section);
        let selected_start = selection.start().offset;
        let selected_end = if selection.end().section == section {
            selection.end().offset
        } else {
            text.len()
        };
        let before = text.get(..selected_start).unwrap_or_default();
        let start = before.rfind('\n').map_or(0, |at| at + 1);
        let selected = text.get(selected_start..selected_end).unwrap_or_default();
        let composition = self.composition.as_ref();
        InputText {
            section,
            start,
            before: before.get(start..).unwrap_or_default(),
            middle: composition.map_or(selected, |composition| &composition.text),
            after: text.get(selected_end..).unwrap_or_default(),
        }
    }

    /// Selects a range the input method wants to replace.
    fn select_units(&mut self, range: &Range<usize>, cx: &mut Context<Self>) {
        let text = self.input_text();
        let position = |units: usize| Position {
            section: text.section,
            offset: text.start + text.bytes(units),
        };
        let (anchor, head) = (position(range.start), position(range.end));
        self.select(Selection { anchor, head }, cx);
    }
}

impl EntityInputHandler for Editor {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.input_text();
        let mut start = 0;
        let mut found = String::new();
        let mut found_start = None;
        for character in text.characters() {
            if start >= range.end {
                break;
            }
            if start >= range.start {
                found_start.get_or_insert(start);
                found.push(character);
            }
            start += character.len_utf16();
        }
        let start = found_start?;
        *adjusted = Some(start..start + units(&found));
        Some(found)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let text = self.input_text();
        let middle = text.middle_units();
        let range = match &self.composition {
            Some(composition) => {
                let before = |bytes: usize| composition.text.get(..bytes).map_or(0, units);
                let selected = &composition.selected;
                middle.start + before(selected.start)..middle.start + before(selected.end)
            }
            None => middle,
        };
        let selection = self.viewpoint.selection();
        Some(UTF16Selection {
            range,
            reversed: selection.head < selection.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composition.as_ref()?;
        Some(self.input_text().middle_units())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.finish_composition(cx);
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.end_composition(cx).is_some() {
            if text.is_empty() {
                return;
            }
        } else if let Some(range) = range {
            self.select_units(&range, cx);
        }
        if !text.is_empty() {
            self.run_now(&Command::Type(text.into()), cx);
        } else if !self.viewpoint.selection().is_cursor() {
            self.run_now(&Command::Delete, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            self.end_composition(cx);
            return;
        }
        if self.composition.is_none() {
            if let Some(range) = range {
                self.select_units(&range, cx);
            }
            self.start_composition(cx);
        }
        if let Some(composition) = &mut self.composition {
            composition.text = text.into();
            composition.selected = match selected {
                Some(range) => range_in(text, &range),
                None => text.len()..text.len(),
            };
        }
        self.changed(cx);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let start = self.bounds_at(range.start)?;
        let end = self.bounds_at(range.end)?;
        let is_same_row = start.top() == end.top() && start.left() <= end.left();
        let width = if is_same_row {
            end.left() - start.left()
        } else {
            px(0.)
        };
        Some(Bounds::new(start.origin, size(width, start.size.height)))
    }

    fn character_index_for_point(
        &mut self,
        place: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let frame = self.frame.as_ref()?;
        let layout = self.layout.as_ref();
        let place = frame.place_at(layout, point(place.x, place.y))?;
        let (section, screen, into_unfinished) = frame.screen_position(place, layout)?;
        let offset = self.view(section)?.source_offset(screen)?;
        let text = self.input_text();
        if section != text.section {
            return None;
        }
        let bytes = offset.checked_sub(text.start)?;
        let middle_start = text.before.len();
        let bytes = if bytes > middle_start {
            bytes + self.composition.as_ref().map_or(0, |it| it.text.len())
        } else if into_unfinished > 0 {
            middle_start + into_unfinished
        } else {
            bytes
        };
        Some(text.units(bytes))
    }
}

impl Editor {
    /// Where the cursor would be at a number of UTF-16 units into the input text.
    fn bounds_at(&mut self, units: usize) -> Option<Bounds<Pixels>> {
        let text = self.input_text();
        let bytes = text.bytes(units);
        let (section, start) = (text.section, text.start);
        let middle_start = text.before.len();
        let unfinished = self.composition.as_ref().map_or(0, |it| it.text.len());
        let into_unfinished = bytes.saturating_sub(middle_start).min(unfinished);
        let position = Position {
            section,
            offset: start + bytes - into_unfinished,
        };
        let screen = self.screen_position(position)?;
        let frame = self.frame.as_ref()?;
        let layout = self.layout.as_ref();
        let is_after = into_unfinished == unfinished && bytes > middle_start + unfinished;
        let into = if is_after { 0 } else { into_unfinished };
        let place = frame.place(layout, section, screen, into, false)?;
        frame.cursor_bounds(layout, place, &self.tokens)
    }
}
