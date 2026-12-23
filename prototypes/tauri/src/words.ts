// Word and paragraph movement that behaves like the rest of the Mac.
//
// CodeMirror's own word commands are made for code: they stop between "don" and "t", and treat a
// Japanese sentence as one word. These use the system's word rules through Intl.Segmenter.

import {
  type ChangeSpec,
  EditorSelection,
  type EditorState,
  type SelectionRange,
  type Text,
} from "@codemirror/state";
import { type Command, EditorView, type KeyBinding } from "@codemirror/view";

const segmenter = new Intl.Segmenter(undefined, { granularity: "word" });

interface Span {
  from: number;
  to: number;
  isWord: boolean;
}

/** The words, gaps and punctuation of the line at `pos`. */
function spans(doc: Text, pos: number): Span[] {
  const line = doc.lineAt(pos);
  return Array.from(segmenter.segment(line.text), ({ segment, index, isWordLike }) => {
    let from = line.from + index;
    let to = from + segment.length;
    // Underscores count as letters, but here they are more likely `_emphasis_`.
    if (isWordLike) {
      from += /^_*/.exec(segment)![0].length;
      if (from < to) to -= /_*$/.exec(segment)![0].length;
    }
    return { from, to, isWord: Boolean(isWordLike) && from < to };
  });
}

/** What a double click at `pos` selects. `side` says which side of `pos` was clicked. */
export function wordAt(doc: Text, pos: number, side: number): { from: number; to: number } {
  const all = spans(doc, pos);
  const touching = all.filter((span) => span.from <= pos && span.to >= pos);
  const clicked = side < 0 ? touching[0] : touching.at(-1);
  const best = clicked?.isWord ? clicked : (touching.find((span) => span.isWord) ?? clicked);
  return best ?? { from: pos, to: pos };
}

/** Where option-right goes from `pos`: the end of this word or the next. */
export function nextWordEnd(doc: Text, pos: number): number {
  for (let at = pos; ; ) {
    const word = spans(doc, at).find((span) => span.isWord && span.to > pos);
    if (word) return word.to;
    const line = doc.lineAt(at);
    if (line.to === doc.length) return doc.length;
    at = line.to + 1;
  }
}

/** Where option-left goes from `pos`: the start of this word or the one before. */
export function previousWordStart(doc: Text, pos: number): number {
  for (let at = pos; ; ) {
    const word = spans(doc, at).findLast((span) => span.isWord && span.from < pos);
    if (word) return word.from;
    const line = doc.lineAt(at);
    if (line.from === 0) return 0;
    at = line.from - 1;
  }
}

/** Where option-up goes: the start of this paragraph, or of the one before if already there. */
export function paragraphStart(doc: Text, pos: number): number {
  const line = doc.lineAt(pos);
  if (pos > line.from || line.number === 1) return line.from;
  return doc.line(line.number - 1).from;
}

/** Where option-down goes: the end of this paragraph, or of the next if already there. */
export function paragraphEnd(doc: Text, pos: number): number {
  const line = doc.lineAt(pos);
  if (pos < line.to || line.number === doc.lines) return line.to;
  return doc.line(line.number + 1).to;
}

type Motion = (doc: Text, pos: number) => number;

function select(state: EditorState, range: SelectionRange) {
  return state.update({
    selection: EditorSelection.create([range]),
    scrollIntoView: true,
    userEvent: "select",
  });
}

function move(motion: Motion): Command {
  return ({ state, dispatch }) => {
    dispatch(select(state, EditorSelection.cursor(motion(state.doc, state.selection.main.head))));
    return true;
  };
}

function extend(motion: Motion): Command {
  return ({ state, dispatch }) => {
    const { anchor, head } = state.selection.main;
    dispatch(select(state, EditorSelection.range(anchor, motion(state.doc, head))));
    return true;
  };
}

function erase(motion: Motion, direction: "backward" | "forward"): Command {
  return ({ state, dispatch }) => {
    const { empty, from, to, head } = state.selection.main;
    const target = motion(state.doc, head);
    const changes: ChangeSpec = empty
      ? { from: Math.min(head, target), to: Math.max(head, target) }
      : { from, to };
    if (changes.from === changes.to) return true;
    dispatch(state.update({ changes, scrollIntoView: true, userEvent: `delete.${direction}` }));
    return true;
  };
}

export const wordKeys: KeyBinding[] = [
  { key: "Alt-ArrowRight", run: move(nextWordEnd), shift: extend(nextWordEnd) },
  { key: "Alt-ArrowLeft", run: move(previousWordStart), shift: extend(previousWordStart) },
  { key: "Alt-ArrowUp", run: move(paragraphStart), shift: extend(paragraphStart) },
  { key: "Alt-ArrowDown", run: move(paragraphEnd), shift: extend(paragraphEnd) },
  { key: "Alt-Backspace", run: erase(previousWordStart, "backward") },
  { key: "Alt-Delete", run: erase(nextWordEnd, "forward") },
];

/** Double click selects a word, and dragging on from there selects whole words. */
export const doubleClick = EditorView.mouseSelectionStyle.of((view, down) => {
  if (down.button !== 0 || down.detail !== 2 || down.shiftKey) return null;
  const wordUnder = (event: MouseEvent) => {
    const at = view.posAndSideAtCoords({ x: event.clientX, y: event.clientY }, false);
    return wordAt(view.state.doc, at.pos, at.assoc);
  };
  let first = wordUnder(down);
  return {
    update(update) {
      if (!update.docChanged) return;
      const { changes } = update;
      first = { from: changes.mapPos(first.from), to: changes.mapPos(first.to) };
    },
    get(event) {
      const word = wordUnder(event);
      const range = word.from < first.from
        ? EditorSelection.range(first.to, word.from)
        : EditorSelection.range(first.from, Math.max(first.to, word.to));
      return EditorSelection.create([range]);
    },
  };
});
