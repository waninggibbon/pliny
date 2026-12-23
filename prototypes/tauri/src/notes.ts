// The comments beside the text, level with their passages, and the list of detached ones.

import { ViewPlugin, type EditorView, type ViewUpdate } from "@codemirror/view";
import type { Comment } from "./bridge.ts";
import { commentField } from "./comments.ts";

const BETWEEN_NOTES = 12;

/** Keeps notes level with their passages, but pushes one down if it would cover the one above. */
export function stack(notes: readonly { top: number; height: number }[]): number[] {
  let free = Number.NEGATIVE_INFINITY;
  return notes.map(({ top, height }) => {
    const placed = Math.max(top, free);
    free = placed + height + BETWEEN_NOTES;
    return placed;
  });
}

/** The notes sit inside CodeMirror's scroller, so WebKit scrolls them with the text. */
class Notes {
  private readonly column = document.createElement("aside");
  private readonly elements = new Map<string, HTMLElement>();
  private readonly view: EditorView;

  constructor(view: EditorView) {
    this.view = view;
    this.column.className = "notes";
    this.column.setAttribute("aria-label", "Comments");
    view.scrollDOM.append(this.column);
    this.sync();
  }

  update(update: ViewUpdate) {
    const before = update.startState.field(commentField);
    if (update.state.field(commentField) !== before) this.sync();
    else if (update.geometryChanged) this.place();
  }

  destroy() {
    this.column.remove();
  }

  private sync() {
    const attached = this.attached();
    for (const { id, body } of attached) {
      let note = this.elements.get(id);
      if (!note) {
        note = document.createElement("div");
        note.className = "note";
        note.setAttribute("role", "note");
        this.elements.set(id, note);
        this.column.append(note);
      }
      if (note.textContent !== body) note.textContent = body;
    }
    for (const [id, note] of this.elements) {
      if (attached.some((comment) => comment.id === id)) continue;
      note.remove();
      this.elements.delete(id);
    }
    this.place();
  }

  private attached() {
    return this.view.state
      .field(commentField)
      .flatMap(({ id, body, range }) => (range ? [{ id, body, from: range[0] }] : []))
      .sort((a, b) => a.from - b.from);
  }

  private place() {
    this.view.requestMeasure({
      key: this,
      read: (view) => {
        const origin = view.scrollDOM.getBoundingClientRect().top - view.scrollDOM.scrollTop;
        const notes = this.attached().flatMap(({ id, from }) => {
          const note = this.elements.get(id);
          if (!note) return [];
          // CodeMirror only draws the lines near the screen. For the rest it knows roughly where
          // they are, which is enough for a note that is off screen too.
          const { viewport } = view;
          const drawn = from >= viewport.from && from <= viewport.to ? view.coordsAtPos(from, 1) : null;
          const row = drawn ?? {
            top: view.lineBlockAt(from).top + view.documentTop,
            bottom: view.lineBlockAt(from).top + view.documentTop + view.defaultLineHeight,
          };
          const firstRow = Number.parseFloat(getComputedStyle(note).lineHeight);
          const top = (row.top + row.bottom - firstRow) / 2 - origin;
          return [{ note, top, height: note.offsetHeight }];
        });
        return { notes, tops: stack(notes) };
      },
      write: ({ notes, tops }) => {
        notes.forEach(({ note }, index) => {
          const top = `${tops[index]}px`;
          if (note.style.top !== top) note.style.top = top;
        });
      },
    });
  }
}

export const notes = ViewPlugin.fromClass(Notes);

const reasons: Record<NonNullable<Comment["detached"]>, string> = {
  passage_deleted: "Its passage was deleted.",
  not_found: "Its passage isn't in the file any more.",
  ambiguous: "Its passage could be in more than one place.",
};

/** Lists the comments that have lost their passages, in the corner of the window. */
export function showDetached(element: HTMLElement, comments: readonly Comment[]) {
  const detached = comments.filter((comment) => !comment.range);
  element.hidden = detached.length === 0;
  const heading = document.createElement("h2");
  heading.textContent = detached.length === 1 ? "Detached comment" : "Detached comments";
  const list = document.createElement("ul");
  for (const { body, quote, detached: reason } of detached) {
    const item = document.createElement("li");
    const passage = document.createElement("q");
    passage.textContent = quote.length > 80 ? `${quote.slice(0, 80)}…` : quote;
    item.append(body, passage, reason ? reasons[reason] : "");
    list.append(item);
  }
  element.replaceChildren(heading, list);
}
