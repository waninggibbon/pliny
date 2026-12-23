// The open draft: edits, saves, reloads and closing.

import { isolateHistory, redo, selectAll, undo } from "@codemirror/commands";
import { forceParsing } from "@codemirror/language";
import type { Text } from "@codemirror/state";
import { EditorView, type ViewUpdate } from "@codemirror/view";
import * as rust from "./bridge.ts";
import { commentField, setComments } from "./comments.ts";
import { createState } from "./editor.ts";
import { Follower, fromRust } from "./follow.ts";
import { showDetached } from "./notes.ts";

/** How long opening a draft may wait for it to be parsed. A 10,000-word draft takes about 15 ms. */
const PARSE_LIMIT_MS = 100;

/** Drafts up to this many characters are drawn whole. That's about 100,000 words. */
const DRAW_WHOLE = 600_000;

interface Elements {
  readonly editor: HTMLElement;
  readonly banner: HTMLElement;
  readonly detached: HTMLElement;
}

export class App {
  readonly view: EditorView;
  private readonly elements: Elements;
  private readonly nonce: string;
  private readonly follower: Follower;
  private name = "";
  private saved: Text;
  private edited = false;
  private saving: Promise<boolean> | null = null;

  constructor(document: rust.DocumentView, elements: Elements, nonce: string) {
    this.elements = elements;
    this.nonce = nonce;
    this.follower = new Follower(
      () => this.view,
      () => this.checkEdited(),
      (error) => this.say(`Something went wrong while following your edits: ${error}`),
    );
    // The view needs its real state from the start. CodeMirror adds its stylesheet when the view is
    // made, and the page's security policy blocks it for good if the nonce isn't there yet.
    this.view = new EditorView({ parent: elements.editor, state: this.stateFor(document) });
    this.saved = this.view.state.doc;
    this.name = document.name;
    this.opened(document);
  }

  private opened(document: rust.DocumentView) {
    // Left to itself, CodeMirror parses the first 3,000 characters now and the rest within half a
    // second. Jumping to the end before then would show plain text that changes size as you look.
    const { length } = this.view.state.doc;
    forceParsing(this.view, length, PARSE_LIMIT_MS);
    if (length <= DRAW_WHOLE) drawWhole(this.view);
    showDetached(this.elements.detached, document.comments);
  }

  private stateFor(document: rust.DocumentView) {
    return createState(document, this.nonce, (update) => this.updated(update));
  }

  /** Starts afresh with another document. Only the self-test needs this. */
  show(document: rust.DocumentView) {
    this.follower.reset();
    this.name = document.name;
    this.view.setState(this.stateFor(document));
    this.saved = this.view.state.doc;
    this.checkEdited();
    this.say(null);
    this.opened(document);
  }

  handle(event: rust.PageEvent) {
    switch (event) {
      case "undo":
        return void undo(this.view);
      case "redo":
        return void redo(this.view);
      case "select_all":
        return void selectAll(this.view);
      case "save":
        return void this.save();
      case "close_requested":
        return void this.close();
      case "changed_on_disk":
        return this.sayChanged(false);
    }
  }

  /** Resolves when Rust has every edit made so far. */
  sent(): Promise<void> {
    return this.follower.flush();
  }

  get isEdited() {
    return !this.view.state.doc.eq(this.saved);
  }

  /** Saves, and returns whether everything is now on disk. */
  async save(write = rust.save): Promise<boolean> {
    while (this.saving) await this.saving;
    this.saving = this.write(write).finally(() => {
      this.saving = null;
    });
    return this.saving;
  }

  private async write(write: typeof rust.save): Promise<boolean> {
    // A save ends the current undo step.
    this.view.dispatch({ annotations: isolateHistory.of("full") });
    await this.sent();
    const { doc } = this.view.state;
    try {
      const reply = await write(doc.toString());
      if (reply.type === "conflict" && !reply.comments_only) {
        this.sayChanged(reply.missing);
        return false;
      }
      this.saved = doc;
      this.checkEdited();
      if (reply.type === "conflict") {
        this.say("Your draft is saved, but its comments changed outside Pliny, so they weren't.");
        return false;
      }
      this.say(null);
      return true;
    } catch (error) {
      this.say(`Your draft isn't saved. ${error}`);
      return false;
    }
  }

  private async close() {
    await this.sent();
    if (this.isEdited) {
      const answer = await rust.askAboutChanges();
      if (answer === "cancel") return;
      if (answer === "save" && !(await this.save())) return;
    }
    await rust.close();
  }

  /** Takes the version on disk. It counts as one edit, so undo gets the writer's version back. */
  private async reload() {
    await this.sent();
    try {
      const { text, comments } = await rust.reload();
      const { state } = this.view;
      const replaced = difference(state.doc.toString(), text);
      this.view.dispatch({
        changes: replaced,
        effects: setComments.of(comments),
        annotations: isolateHistory.of("full"),
        userEvent: fromRust,
      });
      this.saved = this.view.state.doc;
      this.checkEdited();
      this.say(null);
    } catch (error) {
      this.say(`Couldn't reload ${this.name}. ${error}`);
    }
    this.view.focus();
  }

  private updated(update: ViewUpdate) {
    this.follower.record(update);
    const comments = update.state.field(commentField);
    if (comments !== update.startState.field(commentField)) {
      const count = (all: readonly rust.Comment[]) => all.filter((c) => !c.range).length;
      if (count(comments) > 0 || count(update.startState.field(commentField)) > 0) {
        showDetached(this.elements.detached, comments);
      }
    }
  }

  private checkEdited() {
    if (this.isEdited === this.edited) return;
    this.edited = !this.edited;
    void rust.setEdited(this.edited);
  }

  private sayChanged(missing: boolean) {
    if (missing) {
      this.say(`${this.name} was moved or deleted. Your version isn't saved.`);
      return;
    }
    const yours = this.isEdited ? " Your version isn't saved." : "";
    this.say(`${this.name} changed outside Pliny.${yours}`, [
      ["Use the version on disk", () => void this.reload()],
      ["Overwrite it with yours", () => void this.save(rust.overwrite)],
    ]);
  }

  private say(message: string | null, actions: [label: string, run: () => void][] = []) {
    const { banner } = this.elements;
    banner.hidden = message === null;
    const buttons = actions.map(([label, run]) => {
      const button = document.createElement("button");
      button.textContent = label;
      button.addEventListener("click", run);
      return button;
    });
    banner.replaceChildren(message ?? "", ...buttons);
  }
}

/**
 * Draws the whole draft instead of only the lines near the screen.
 *
 * CodeMirror guesses the height of lines it hasn't drawn. With mixed text sizes the guesses are
 * poor, and scrolling up through them made the page jump by up to 230 px. VoiceOver also can't read
 * lines that aren't there. There is no public setting for this, so we hold down the switch that
 * CodeMirror uses while printing. It's internal, which is one reason the version is pinned.
 */
function drawWhole(view: EditorView) {
  (view as unknown as { viewState: { printing: boolean } }).viewState.printing = true;
  view.requestMeasure();
}

/** The one replacement that turns `before` into `after`, so that the cursor can stay put. */
export function difference(before: string, after: string) {
  const shorter = Math.min(before.length, after.length);
  let from = 0;
  while (from < shorter && before[from] === after[from]) from++;
  let same = 0;
  while (same < shorter - from && before.at(-1 - same) === after.at(-1 - same)) same++;
  // Don't cut a character such as an emoji in half.
  const half = (text: string, pos: number) => /[\udc00-\udfff]/.test(text[pos] ?? "");
  if (half(before, from) || half(after, from)) from--;
  if (half(before, before.length - same) || half(after, after.length - same)) same--;
  return { from, to: before.length - same, insert: after.slice(from, after.length - same) };
}
