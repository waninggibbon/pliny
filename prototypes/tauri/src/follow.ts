// Keeps Rust's copy of the draft in step with CodeMirror's.
//
// Only the changes are sent, never the whole draft, and only after the frame that shows them has
// been drawn. While one message is on its way, later changes wait and go together in the next.

import { type EditorState, Transaction, type TransactionSpec } from "@codemirror/state";
import type { EditorView, ViewUpdate } from "@codemirror/view";
import * as rust from "./bridge.ts";
import { changesOf, commentField, restoreComment, setComments } from "./comments.ts";

/** Marks a transaction that brings in text Rust already has. */
export const fromRust = "pliny.rust";

export class Follower {
  private steps: rust.Step[] = [];
  private sending: Promise<void> | null = null;
  private scheduled = false;
  private readonly view: () => EditorView;
  private readonly afterSync: () => void;
  private readonly onError: (error: unknown) => void;

  constructor(
    view: () => EditorView,
    afterSync: () => void,
    onError: (error: unknown) => void,
  ) {
    this.view = view;
    this.afterSync = afterSync;
    this.onError = onError;
  }

  record(update: ViewUpdate) {
    for (const tr of update.transactions) {
      if (tr.docChanged && !tr.isUserEvent(fromRust)) this.steps.push(...stepsOf(tr));
    }
    if (this.steps.length > 0 && !this.scheduled) {
      this.scheduled = true;
      requestAnimationFrame(() => setTimeout(() => void this.flush()));
    }
  }

  /** Forgets anything unsent, because Rust has just been given or has just sent the whole text. */
  reset() {
    this.steps = [];
  }

  /** Sends everything so far and waits until Rust has it. */
  async flush(): Promise<void> {
    this.scheduled = false;
    while (this.sending) await this.sending;
    if (this.steps.length > 0) {
      const steps = this.steps;
      this.steps = [];
      this.sending = this.send(steps);
      await this.sending;
      this.sending = null;
    }
    this.afterSync();
  }

  private async send(steps: rust.Step[]) {
    try {
      const comments = await rust.sync(steps);
      // Changes made since then have moved things on. The next answer will cover them.
      if (this.steps.length === 0) this.settle(comments);
    } catch (error) {
      // Saving compares the two texts and repairs this.
      this.onError(error);
    }
  }

  private settle(comments: readonly rust.Comment[]) {
    const view = this.view();
    const correction = settle(view.state, comments);
    if (correction && !view.composing) view.dispatch(correction);
  }
}

export function stepsOf(tr: Transaction): rust.Step[] {
  const steps: rust.Step[] = changesOf(tr).map((change) => ({ type: "edit", ...change }));
  for (const effect of tr.effects) {
    if (effect.is(restoreComment) && effect.value.range) {
      const [from, to] = effect.value.range;
      steps.push({ type: "place", id: effect.value.id, from, to });
    }
  }
  return steps;
}

/** The transaction that turns our prediction into the core's answer, or null if we had it right. */
export function settle(
  state: EditorState,
  comments: readonly rust.Comment[],
): TransactionSpec | null {
  const place = ({ id, range, detached }: rust.Comment) => [id, range, detached];
  const ours = state.field(commentField);
  if (JSON.stringify(ours.map(place)) === JSON.stringify(comments.map(place))) return null;
  return {
    effects: setComments.of(comments),
    annotations: Transaction.addToHistory.of(false),
  };
}
