// Where the comments are, while the writer types.
//
// CodeMirror predicts and the core decides. The highlight has to move in the same frame as the
// text, so this file moves the ranges at once, with the core's rules. Each change also goes to the
// core just after the frame is drawn (see follow.ts), and its answer replaces the prediction. They
// only differ when the core knows better: for example, it recognises a passage that was cut and
// pasted back.
//
// Undo is the exception. The core can only guess that a passage has come back, but CodeMirror's
// history can store exactly where it was, so there we tell the core.

import { invertedEffects } from "@codemirror/commands";
import {
  type ChangeDesc,
  type Extension,
  StateEffect,
  StateField,
  type Transaction,
} from "@codemirror/state";
import { Decoration, EditorView } from "@codemirror/view";
import type { Comment, Passage } from "./bridge.ts";

/** Replaces every comment with what the core says. */
export const setComments = StateEffect.define<readonly Comment[]>();

interface Restore {
  readonly id: string;
  readonly range: Passage | null;
}

/** Undo or redo puts a comment back where it was. */
export const restoreComment = StateEffect.define<Restore>({
  map({ id, range }, changes: ChangeDesc) {
    if (!range) return { id, range };
    const from = changes.mapPos(range[0], 1);
    const to = changes.mapPos(range[1], -1);
    return { id, range: from < to ? [from, to] : null };
  },
});

export interface Change {
  readonly from: number;
  readonly to: number;
  readonly insert: string;
}

/** A transaction's changes from last to first, so that every offset fits the text it's used on. */
export function changesOf(tr: Transaction): Change[] {
  const changes: Change[] = [];
  tr.changes.iterChanges((from, to, _fromB, _toB, inserted) => {
    changes.push({ from, to, insert: inserted.toString() });
  }, true);
  return changes.reverse();
}

/** The core's rules for how an edit moves a passage. Null means nothing of it is left. */
export function movePassage([start, end]: Passage, { from, to, insert }: Change): Passage | null {
  const shift = (pos: number) => pos - to + from + insert.length;
  if (to <= start) return [shift(start), shift(end)];
  if (from >= end) return [start, end];
  if (from <= start && to >= end) return null;
  return [from < start ? shift(to) : start, to > end ? from : shift(end)];
}

function moveComment(comment: Comment, changes: readonly Change[]): Comment {
  let { range } = comment;
  if (!range) return comment;
  for (const change of changes) {
    range = movePassage(range, change);
    if (!range) return { ...comment, range, detached: "passage_deleted" };
  }
  return { ...comment, range };
}

export const commentField = StateField.define<readonly Comment[]>({
  create: () => [],
  update(comments, tr) {
    if (tr.docChanged) {
      const changes = changesOf(tr);
      comments = comments.map((comment) => moveComment(comment, changes));
    }
    for (const effect of tr.effects) {
      if (effect.is(setComments)) comments = effect.value;
      if (effect.is(restoreComment)) {
        const { id, range } = effect.value;
        if (!range) continue;
        comments = comments.map((c) => (c.id === id ? { ...c, range, detached: null } : c));
      }
    }
    return comments;
  },
  provide: (field) =>
    EditorView.decorations.from(field, (comments) =>
      Decoration.set(
        comments.flatMap(({ range }) => (range ? [highlight.range(range[0], range[1])] : [])),
        true,
      )),
});

const highlight = Decoration.mark({ class: "commented" });

/** Remembers each passage that a change cuts into, so that undo restores it exactly. */
const rememberForUndo = invertedEffects.of((tr) => {
  if (!tr.docChanged) return [];
  const changes = changesOf(tr);
  const restored = new Set(
    tr.effects.flatMap((effect) => (effect.is(restoreComment) ? [effect.value.id] : [])),
  );
  return tr.startState.field(commentField).flatMap(({ id, range }) => {
    const cut = range && changes.some(({ from, to }) => from < to && from < range[1] && to > range[0]);
    return cut || restored.has(id) ? [restoreComment.of({ id, range })] : [];
  });
});

export function commentTracking(comments: readonly Comment[]): Extension {
  return [commentField.init(() => comments), rememberForUndo];
}
