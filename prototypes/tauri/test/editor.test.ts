import assert from "node:assert/strict";
import { test } from "node:test";
import { isolateHistory, redo, undo } from "@codemirror/commands";
import { EditorSelection, EditorState, type TransactionSpec } from "@codemirror/state";
import { difference } from "../src/app.ts";
import type { Comment } from "../src/bridge.ts";
import { commentField, movePassage } from "../src/comments.ts";
import { behavior } from "../src/editor.ts";
import { settle, stepsOf } from "../src/follow.ts";
import { decorate, parseAll } from "../src/markdown.ts";
import { stack } from "../src/notes.ts";
import { nextWordEnd, paragraphEnd, paragraphStart, previousWordStart, wordAt } from "../src/words.ts";

const comment = (from: number, to: number): Comment => ({
  id: "c1",
  body: "A note",
  quote: "",
  range: [from, to],
  detached: null,
});

/** A state that can be changed in place, which is what CodeMirror's commands expect. */
function open(doc: string, comments: Comment[] = []) {
  const editor = {
    state: EditorState.create({ doc, extensions: behavior(comments) }),
    dispatch: (tr: { state: EditorState }) => {
      editor.state = tr.state;
    },
    edit: (spec: TransactionSpec) => editor.dispatch(editor.state.update(spec)),
    get text() {
      return editor.state.doc.toString();
    },
    get range() {
      return editor.state.field(commentField)[0]!.range;
    },
  };
  return editor;
}

test("a passage moves by the core's rules", () => {
  const move = (from: number, to: number, insert = "") => movePassage([10, 20], { from, to, insert });
  assert.deepEqual(move(0, 2, "abc"), [11, 21], "before");
  assert.deepEqual(move(30, 31), [10, 20], "after");
  assert.deepEqual(move(10, 10, "x"), [11, 21], "typed at the start stays outside");
  assert.deepEqual(move(20, 20, "x"), [10, 20], "typed at the end stays outside");
  assert.deepEqual(move(12, 14, "x"), [10, 19], "inside");
  assert.deepEqual(move(5, 12, "xy"), [7, 15], "trims the start");
  assert.deepEqual(move(18, 25, "xy"), [10, 18], "trims the end");
  assert.equal(move(10, 20, "new"), null, "replaced");
  assert.equal(move(5, 25), null, "deleted");
});

test("undo and redo restore the text, selection and comment", () => {
  const editor = open("one two three four", [comment(4, 13)]);
  editor.edit({ selection: EditorSelection.range(2, 16) });
  editor.edit({ changes: { from: 2, to: 16 }, userEvent: "delete.selection" });
  assert.equal(editor.range, null);
  assert.equal(editor.state.field(commentField)[0]!.detached, "passage_deleted");
  undo(editor);
  assert.equal(editor.text, "one two three four");
  assert.deepEqual(editor.range, [4, 13]);
  const { from, to } = editor.state.selection.main;
  assert.deepEqual([from, to], [2, 16]);
  redo(editor);
  assert.equal(editor.range, null);
  undo(editor);
  assert.deepEqual(editor.range, [4, 13]);
});

test("undo restores a trimmed passage", () => {
  const editor = open("one two three four", [comment(4, 13)]);
  editor.edit({ changes: { from: 2, to: 6 } });
  assert.deepEqual(editor.range, [2, 9]);
  undo(editor);
  assert.deepEqual(editor.range, [4, 13]);
});

test("autocorrect keeps a comment's edges, and undo restores them", () => {
  const editor = open("A printer broke.", [comment(0, 16)]);
  editor.edit({ changes: { from: 2, insert: "teh " }, userEvent: "input.type" });
  editor.edit({ changes: { from: 2, to: 5, insert: "the" }, userEvent: "input.type" });
  assert.equal(editor.text, "A the printer broke.");
  assert.deepEqual(editor.range, [0, 20]);
  while (undo(editor));
  assert.equal(editor.text, "A printer broke.");
  assert.deepEqual(editor.range, [0, 16]);
  while (redo(editor));
  assert.deepEqual(editor.range, [0, 20]);
});

test("a save and a cursor move split undo", () => {
  const editor = open("");
  const type = (insert: string) => {
    const at = editor.state.selection.main.head;
    editor.edit({ changes: { from: at, insert }, selection: { anchor: at + 1 }, userEvent: "input.type" });
  };
  type("a");
  type("b");
  editor.edit({ annotations: isolateHistory.of("full") });
  type("c");
  editor.edit({ selection: { anchor: 0 }, userEvent: "select" });
  type("d");
  assert.equal(editor.text, "dabc");
  undo(editor);
  assert.equal(editor.text, "abc");
  undo(editor);
  assert.equal(editor.text, "ab");
  undo(editor);
  assert.equal(editor.text, "");
});

test("steps go to the core from last to first", () => {
  const { state } = open("abcdef");
  const tr = state.update({ changes: [{ from: 1, insert: "X" }, { from: 4, to: 5 }] });
  assert.deepEqual(stepsOf(tr), [
    { type: "edit", from: 4, to: 5, insert: "" },
    { type: "edit", from: 1, to: 1, insert: "X" },
  ]);
});

test("the core's answer only replaces a different prediction, and undo doesn't bring ours back", () => {
  const editor = open("one two three", [comment(4, 7)]);
  assert.equal(settle(editor.state, [comment(4, 7)]), null);
  editor.edit({ changes: { from: 0, insert: "x" } });
  editor.edit(settle(editor.state, [comment(0, 3)])!);
  assert.deepEqual(editor.range, [0, 3]);
  undo(editor);
  assert.equal(editor.text, "one two three");
});

test("a reload is one small change that never splits a character", () => {
  assert.deepEqual(difference("one two three", "one 2 three"), { from: 4, to: 7, insert: "2" });
  assert.deepEqual(difference("same", "same"), { from: 4, to: 4, insert: "" });
  assert.deepEqual(difference("aa", "aaa"), { from: 2, to: 2, insert: "a" });
  const [before, after] = ["a🙂b", "a🙃b"];
  const { from, to, insert } = difference(before, after);
  assert.deepEqual([from, to, insert], [1, 3, "🙃"]);
});

test("word movement follows the Mac, not code", () => {
  const { doc } = open("I don't, _really_.\n\n日本語を書く").state;
  assert.equal(nextWordEnd(doc, 2), 7, "don't is one word");
  assert.equal(nextWordEnd(doc, 7), 16, "stops before the underscore");
  assert.equal(previousWordStart(doc, 9), 2);
  assert.equal(nextWordEnd(doc, 18), 23, "日本語 is a word in the next paragraph");
  const { from, to } = wordAt(doc, 4, 1);
  assert.deepEqual([from, to], [2, 7]);
});

test("paragraph movement stops at each end", () => {
  const { doc } = open("first\nsecond\nthird").state;
  assert.equal(paragraphStart(doc, 8), 6);
  assert.equal(paragraphStart(doc, 6), 0);
  assert.equal(paragraphStart(doc, 0), 0);
  assert.equal(paragraphEnd(doc, 8), 12);
  assert.equal(paragraphEnd(doc, 12), 18);
});

/** Each styled stretch of `doc` as `class: text`, with the cursor at `cursor`. */
function styles(doc: string, cursor = doc.length) {
  const state = EditorState.create({ doc, selection: { anchor: cursor }, extensions: behavior([]) });
  parseAll(state);
  return decorate(state, 0, doc.length).flatMap(({ from, to, value }) =>
    from === to ? [] : [`${value.spec.class}: ${doc.slice(from, to)}`],
  );
}

test("symbols fade unless the cursor is in their construct", () => {
  const doc = "# Title\n\nSome **bold** text";
  const faded = (cursor: number) => styles(doc, cursor).filter((style) => style.startsWith("symbol:"));
  assert.deepEqual(faded(doc.length), ["symbol: #", "symbol: **", "symbol: **"]);
  assert.deepEqual(faded(3), ["symbol: **", "symbol: **"]);
  assert.deepEqual(faded(17), ["symbol: #"]);
});

test("front matter isn't a heading, and [sic] isn't a link", () => {
  const all = styles("---\ntitle: A\n---\n\nHe wrote it [sic] twice\n\nend");
  assert.ok(!all.some((style) => /heading|h[1-6]|link/.test(style)), all.join("\n"));
});

test("notes that would overlap are pushed down", () => {
  assert.deepEqual(
    stack([
      { top: 10, height: 40 },
      { top: 20, height: 40 },
      { top: 300, height: 40 },
    ]),
    [10, 62, 300],
  );
});
