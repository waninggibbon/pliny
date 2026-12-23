// `--self-test`: works the editor through real key, mouse and input-method events, and checks what
// the page, the editor and the disk end up with. The native half is src-tauri/src/selftest.rs.
//
// Positions on screen are measured with DOM ranges rather than CodeMirror's own functions, so that
// CodeMirror isn't marking its own work.

import { redoDepth, undoDepth } from "@codemirror/commands";
import { invoke } from "@tauri-apps/api/core";
import type { App } from "./app.ts";
import { type Comment, type DocumentView, type Passage, sync } from "./bridge.ts";
import { commentField } from "./comments.ts";

type Status = "pass" | "fail" | "not_tested";
type Modifier = "shift" | "option" | "command" | "control";
type Replace = [number, number] | null;
type Input =
  | { type: "key"; code: number; characters: string; plain: string; modifiers: Modifier[] }
  | { type: "text"; text: string }
  | {
    type: "mouse";
    kind: "down" | "drag" | "up";
    x: number;
    y: number;
    clicks: number;
    modifiers: Modifier[];
  }
  | { type: "wheel"; lines: number }
  | { type: "marked"; text: string; caret: number; replace: Replace }
  | { type: "insert"; text: string; replace: Replace }
  | { type: "menu"; title: string };

interface Caret {
  offset: number;
  x: number;
  y: number;
  height: number;
}
interface Disk {
  text: string;
  is_original: boolean;
  comments: string | null;
}

const send = (...inputs: Input[]) => invoke<void>("selftest_input", { inputs });
const systemCaret = () => invoke<Caret>("selftest_caret");
const disk = () => invoke<Disk>("selftest_disk");
const writeOutside = (contents: string) => invoke<void>("selftest_write_outside", { contents });
const picture = (name: string) => invoke<void>("selftest_snapshot", { name });
const progress = (message: string) => invoke<void>("selftest_progress", { message });
const reopen = (other: [name: string, contents: string] | null = null) =>
  invoke<DocumentView>("selftest_switch", { other });

class NotTested extends Error {}

function check(condition: unknown, problem: string | (() => string)): asserts condition {
  if (!condition) throw new Error(typeof problem === "string" ? problem : problem());
}

function same<T>(actual: T, expected: T, what: string) {
  const [a, b] = [JSON.stringify(actual), JSON.stringify(expected)];
  check(a === b, `${what}: expected ${short(b)}, got ${short(a)}`);
}

const short = (text: string) => (text.length > 160 ? `${text.slice(0, 160)}…` : text);
const sleep = (ms: number) => new Promise<void>((done) => setTimeout(done, ms));
/** The next frame, or a quarter of a second if the page isn't being drawn. */
const frame = () =>
  new Promise<number>((done) => {
    requestAnimationFrame(done);
    setTimeout(() => done(performance.now()), 250);
  });

/** Waits for the window to have the keyboard, but never takes it from someone using this Mac. */
async function comeToFront(): Promise<boolean> {
  for (let tries = 0; tries < 10 && !document.hasFocus(); tries++) {
    await invoke<boolean>("selftest_front");
    await sleep(500);
  }
  return document.hasFocus();
}

async function until(condition: () => boolean | Promise<boolean>, what: string) {
  const start = performance.now();
  while (!(await condition())) {
    check(performance.now() - start < 2000, `timed out waiting for ${what}`);
    await frame();
  }
}

// ---- Keys and mouse ----

const KEYS = {
  left: [123, "\uf702"],
  right: [124, "\uf703"],
  down: [125, "\uf701"],
  up: [126, "\uf700"],
  enter: [36, "\r"],
  delete: [51, "\u007f"],
  a: [0, "a"],
  c: [8, "c"],
  e: [14, "e"],
  s: [1, "s"],
  v: [9, "v"],
  x: [7, "x"],
  z: [6, "z"],
} as const;

const key = (name: keyof typeof KEYS, ...modifiers: Modifier[]): Input => {
  const [code, plain] = KEYS[name];
  const characters = modifiers.includes("shift") ? plain.toUpperCase() : plain;
  return { type: "key", code, characters, plain: characters, modifiers };
};

/** Lets an event travel to WebKit's process, through CodeMirror, and on to the screen. */
async function settle() {
  await sleep(40);
  await frame();
  await frame();
}

async function press(name: keyof typeof KEYS, ...modifiers: Modifier[]) {
  await send(key(name, ...modifiers));
  await settle();
}

async function type(text: string) {
  await send({ type: "text", text });
  await sleep(text.length * 8);
  await settle();
}

/** Types at a person's speed. macOS corrects words differently when keys come faster than this. */
async function typeSlowly(text: string) {
  for (const letter of text) {
    await send({ type: "text", text: letter });
    await sleep(70);
  }
  await settle();
}

interface Point {
  x: number;
  y: number;
}
const mouse = (
  kind: "down" | "drag" | "up",
  { x, y }: Point,
  clicks = 1,
  modifiers: Modifier[] = [],
): Input => ({ type: "mouse", kind, x, y, clicks, modifiers });

async function click(at: Point, clicks = 1, ...modifiers: Modifier[]) {
  for (let count = 1; count <= clicks; count++) {
    await send(mouse("down", at, count, modifiers), mouse("up", at, count, modifiers));
  }
  await settle();
}

async function drag(from: Point, to: Point) {
  await send(mouse("down", from));
  await sleep(30);
  for (let step = 1; step <= 6; step++) {
    const part = (a: number, b: number) => a + ((b - a) * step) / 6;
    await send(mouse("drag", { x: part(from.x, to.x), y: part(from.y, to.y) }));
    await sleep(16);
  }
  await send(mouse("up", to));
  await settle();
}

// ---- The test ----

class Test {
  readonly app: App;

  constructor(app: App) {
    this.app = app;
  }

  get view() {
    return this.app.view;
  }
  get text() {
    return this.view.state.doc.toString();
  }
  get head() {
    return this.view.state.selection.main.head;
  }
  get selected() {
    const { from, to } = this.view.state.selection.main;
    return this.text.slice(from, to);
  }
  get comment() {
    const [comment] = this.view.state.field(commentField);
    if (!comment) throw new NotTested("this file has no comment");
    return comment;
  }
  get commented() {
    const { range } = this.comment;
    return range ? this.text.slice(range[0], range[1]) : null;
  }

  /** Starts from the untouched draft, or from another file. */
  async open(other: [name: string, contents: string] | null = null) {
    this.app.show(await reopen(other));
    this.view.focus();
    await settle();
  }

  /** Puts the cursor at `pos`, in the middle of the window. Only for setting up a check. */
  async place(pos: number, head = pos) {
    const { EditorView } = await import("@codemirror/view");
    for (let attempt = 0; attempt < 3; attempt++) {
      this.view.dispatch({
        selection: { anchor: pos, head },
        effects: EditorView.scrollIntoView(head, { y: "center" }),
      });
      await settle();
    }
  }

  /** Where the character at `pos` is on screen. */
  box(pos: number): DOMRect {
    const { node, offset } = this.view.domAtPos(pos, 1);
    let text: Node | null = node;
    let at = offset;
    if (node.nodeType !== Node.TEXT_NODE) {
      const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
      text = walker.nextNode();
      at = 0;
    } else if (offset === node.textContent?.length) {
      const walker = document.createTreeWalker(this.view.contentDOM, NodeFilter.SHOW_TEXT);
      walker.currentNode = node;
      text = walker.nextNode();
      at = 0;
    }
    check(text, `nothing is drawn at ${pos}`);
    const range = document.createRange();
    range.setStart(text, at);
    range.setEnd(text, at + 1);
    return range.getBoundingClientRect();
  }

  /** A point just inside the left edge of the character at `pos`. */
  before(pos: number): Point {
    const box = this.box(pos);
    return { x: box.left + box.width * 0.2, y: (box.top + box.bottom) / 2 };
  }

  /**
   * The caret as macOS sees it. At the end of a wrapped row, this can't tell whether the caret is
   * there or at the start of the next row. `rowStart` can.
   */
  async caret(): Promise<{ left: number; middle: number; top: number; bottom: number }> {
    check(getSelection()?.isCollapsed, "expected a caret, not a selection");
    const { x, y, height } = await systemCaret();
    return { left: x, middle: y + height / 2, top: y, bottom: y + height };
  }

  /** The start of the row that WebKit has the caret on. Moves the selection. */
  rowStart(): number {
    const selection = getSelection()!;
    selection.modify("extend", "backward", "lineboundary");
    return this.view.posAtDOM(selection.focusNode!, selection.focusOffset);
  }

  /** The vertical middle of every row of text now drawn, from top to bottom. */
  rows(): { middle: number; left: number; right: number; height: number }[] {
    const rows: { middle: number; left: number; right: number; height: number }[] = [];
    for (const line of this.view.contentDOM.querySelectorAll(".cm-line")) {
      const range = document.createRange();
      range.selectNodeContents(line);
      let rects = Array.from(range.getClientRects()).filter((rect) => rect.height > 0);
      if (rects.every((rect) => rect.width === 0)) {
        const { left, top, height } = line.getBoundingClientRect();
        rects = [new DOMRect(left, top, 0, height)];
      }
      for (const { top, bottom, left, right } of rects) {
        const middle = (top + bottom) / 2;
        const row = rows.at(-1);
        if (row && Math.abs(row.middle - middle) < 8) {
          row.left = Math.min(row.left, left);
          row.right = Math.max(row.right, right);
          row.height = Math.max(row.height, bottom - top);
        } else {
          rows.push({ middle, left, right, height: bottom - top });
        }
      }
    }
    return rows;
  }

  rowAt(y: number) {
    const rows = this.rows();
    const distance = (row: { middle: number }) => Math.abs(row.middle - y);
    const index = rows.reduce((best, row, i) => (distance(row) < distance(rows[best]!) ? i : best), 0);
    return { index, row: rows[index]! };
  }

  /** A heading of the given level that has a long paragraph above and below it. */
  heading(level: number, after = 0): { from: number; to: number } {
    const { doc } = this.view.state;
    for (let n = 4; n < doc.lines - 3; n++) {
      const line = doc.line(n);
      const prose = (number: number) => /^[^\s#>|*\-\d`!].{150}/.test(doc.line(number).text);
      if (
        line.from > after && line.text.startsWith(`${"#".repeat(level)} `) &&
        prose(n - 2) && prose(n + 2)
      ) {
        return line;
      }
    }
    throw new NotTested(`this file has no level ${level} heading between two long paragraphs`);
  }

  /** The start of the word closest to the middle of the draft, inside a long paragraph. */
  middle(): number {
    const { doc } = this.view.state;
    let line = doc.lineAt(doc.length / 2);
    while (!/^[A-Z].{300}/.test(line.text) && line.number < doc.lines) line = doc.line(line.number + 1);
    check(line.length > 300, "no long paragraph in the second half");
    return line.from + line.text.indexOf(" ", 200) + 1;
  }

  async save() {
    const before = await disk();
    await press("s", "command");
    await until(async () => !this.app.isEdited || (await disk()).text !== before.text, "the save");
  }
}

const checks: Record<string, (test: Test) => Promise<string>> = {
  async no_edit_save(t) {
    await press("s", "command");
    await sleep(50);
    check((await disk()).is_original, "the draft's bytes changed");

    // An edit that is undone again, so that the whole path runs with text that went through it.
    await t.place(t.middle());
    await type("x");
    await press("z", "command");
    await t.save();
    check((await disk()).is_original, "the draft's bytes changed after an edit and its undo");

    const awkward: Record<string, string> = {
      "crlf.md": "One\r\n\r\nTwo  \r\n",
      "mixed.md": "\ufeffOne\r\nTwo\n\nThree\rFour \t\r\n",
      "unfinished.md": "No final newline",
      "empty.md": "",
    };
    for (const [name, contents] of Object.entries(awkward)) {
      await t.open([name, contents]);
      await press("s", "command");
      await sleep(30);
      same((await disk()).text, contents, name);
      await type("x");
      await press("delete");
      await t.save();
      same((await disk()).text, contents, `${name} after typing and deleting`);
    }
    return "Cmd-S on the draft, then on CRLF, mixed endings with a BOM, no final newline, and an empty file; each again after an edit was taken back";
  },

  async one_word_edit(t) {
    const from = t.middle();
    const word = /^[\p{L}’']+/u.exec(t.text.slice(from))![0];
    await t.place(from - 100);
    await click(t.before(from + 1), 2);
    same(t.selected, word, "double click selected");
    await type("lantern");
    const expected = t.text;
    const { text: original } = await reopenText();
    same(expected, original.slice(0, from) + "lantern" + original.slice(from + word.length), "text");
    await t.save();
    same((await disk()).text === expected, true, "the file has only that change");

    await t.open(["crlf.md", "\ufeffOne two\r\nThree four\rFive\n"]);
    await click(t.before(4), 2);
    await type("cat");
    await t.save();
    same((await disk()).text, "\ufeffOne cat\r\nThree four\rFive\n", "CRLF file");
    return `double-clicked “${word}” in the middle of the draft, typed “lantern” over it, saved with Cmd-S; also in a file with a BOM and three kinds of line ending`;

    async function reopenText() {
      return { text: (await disk()).text };
    }
  },

  async mixed_size_cursor(t) {
    let steps = 0;
    let worst = 0;
    for (const level of [1, 2, 3, 4]) {
      let heading: { from: number; to: number };
      try {
        heading = level === 1 ? t.view.state.doc.lineAt(t.text.indexOf("\n# ") + 1) : t.heading(level);
      } catch (error) {
        if (error instanceof NotTested && level === 4) continue;
        throw error;
      }
      await t.place(heading.from + 6);
      // Clicking: each character of the heading, and of the rows either side.
      for (const pos of [heading.from, heading.from + 4, heading.to - 1, heading.to + 12]) {
        await click(t.before(pos));
        same(t.head, pos, `click in or near the level ${level} heading`);
        const [caret, box] = [await t.caret(), t.box(pos)];
        check(
          Math.abs(caret.left - box.left) < 2.5 && Math.abs(caret.middle - (box.top + box.bottom) / 2) < 6,
          `the caret is at ${caret.left},${caret.middle}, not ${box.left},${(box.top + box.bottom) / 2}`,
        );
      }
      // Down through the heading and back up, from a column part of the way along a row.
      const start = level > 1 ? heading.from - 60 : heading.to + 60;
      await click(t.before(start));
      const goal = (await t.caret()).left;
      const visited: number[] = [t.head];
      const walk = async (direction: "down" | "up", expected: 1 | -1) => {
        const from = t.rowAt((await t.caret()).middle).index;
        const scroll = t.view.scrollDOM.scrollTop;
        await press(direction);
        check(t.view.scrollDOM.scrollTop === scroll, "the test scrolled and lost its place");
        const { left, middle } = await t.caret();
        const { index, row } = t.rowAt(middle);
        same(index - from, expected, `${direction} by one row near the level ${level} heading`);
        // A short row can't reach the column, so there the cursor goes to its end.
        const target = Math.min(goal, row.right);
        const off = Math.abs(left - target);
        check(off < row.height * 0.6, `column drifted ${off.toFixed(1)}px near level ${level}`);
        if (goal < row.right) worst = Math.max(worst, off);
        steps++;
      };
      for (let i = 0; i < 6; i++) {
        await walk("down", 1);
        visited.push(t.head);
      }
      for (let i = 0; i < 6; i++) {
        visited.pop();
        await walk("up", -1);
        same(t.head, visited.at(-1), "going back up lands where it came from");
      }
      await press("right", "command");
      const row = t.rowAt(t.box(start).top + t.box(start).height / 2);
      const end = t.head;
      const last = t.box(end - 1);
      check(
        t.rowAt(last.top + last.height / 2).index === row.index && Math.abs(last.right - row.row.right) < 8,
        "Cmd-right didn't stop at its row's end",
      );
      const drawnOn = t.rowStart();
      await settle();
      await click(t.before(start));
      await press("left", "command");
      const first = t.box(t.head);
      same(t.rowAt(first.top + first.height / 2).index, row.index, "Cmd-left's row");
      check(Math.abs(first.left - row.row.left) < 2, "Cmd-left didn't reach the row's start");
      same(drawnOn, t.head, "after Cmd-right, the start of the row the caret is drawn on");
    }
    return `${steps} up and down moves across heading levels 1 to 4 and wrapped rows, each exactly one row; furthest from its column ${worst.toFixed(1)}px (nearest letter); clicks, Cmd-left and Cmd-right checked too. Caret positions are macOS's own, letters are measured in the DOM`;
  },

  async mixed_size_selection(t) {
    const heading = t.heading(2);
    const [from, to] = [heading.from - 90, heading.to + 120];
    await t.place(heading.from);
    await drag(t.before(from), t.before(to));
    same([t.view.state.selection.main.anchor, t.head], [from, to], "drag across the heading");
    const native = getSelection()!.toString().replace(/\n+/g, "\n");
    same(native, t.selected.replace(/\n+/g, "\n"), "WebKit's own selection");
    const rects = Array.from(getSelection()!.getRangeAt(0).getClientRects()).filter((r) => r.width > 0);
    const [first, last] = [rects[0]!, rects.at(-1)!];
    check(Math.abs(first.left - t.box(from).left) < 1.5, "the highlight starts in the wrong place");
    check(Math.abs(last.right - t.box(to).left) < 1.5, "the highlight ends in the wrong place");
    const heights = new Set(rects.map((rect) => Math.round(rect.height)));
    check(heights.size > 1, "expected rows of different heights");
    await picture("selection");

    // Backwards, then shift-click and shift-arrows.
    await drag(t.before(to), t.before(from));
    const { anchor, head } = t.view.state.selection.main;
    same([anchor, head], [to, from], "drag backwards");
    await click(t.before(heading.from + 5));
    await click(t.before(to), 1, "shift");
    same(t.selected, t.text.slice(heading.from + 5, to), "shift-click");
    await click(t.before(heading.from + 5));
    await press("down", "shift");
    await press("down", "shift");
    check(t.head > heading.to + 1, "shift-down didn't leave the heading");
    await press("up", "shift");
    await press("up", "shift");
    same(t.head, heading.from + 5, "shift-up came back");
    await press("right", "shift", "option");
    check(/^\S*$/.test(t.selected) && t.selected.length > 0, `shift-option-right took “${t.selected}”`);
    await click(t.before(heading.from + 5), 3);
    same(t.selected.trimEnd(), t.text.slice(heading.from, heading.to), "triple click");

    // Copy and paste, on a private pasteboard.
    await drag(t.before(from), t.before(to));
    const copied = t.selected;
    same([t.view.state.selection.main.anchor, t.head], [from, to], "drag before copying");
    await press("c", "command");
    await press("right");
    same(t.head, to, "right arrow collapses to the end");
    const length = t.text.length;
    await press("v", "command");
    await until(() => t.text.length !== length, "the paste");
    same(t.text.slice(to, to + copied.length), copied, "Cmd-C then Cmd-V");
    await press("z", "command");
    await t.place(from, to);
    await press("x", "command");
    await until(() => t.text.length < length, "the cut");
    await press("z", "command");
    same(t.text.length, length, "undoing the cut");

    await press("a", "command");
    same(t.selected.length, length, "Cmd-A");
    await t.place(0);
    await send({ type: "menu", title: "Select All" });
    await settle();
    same(t.selected.length, length, "Edit > Select All");
    return "drags both ways across a level 2 heading and wrapped rows, shift-click, shift-arrows, triple click, Cmd-A, cut, copy and paste; highlight edges measured to 1.5px";
  },

  async scroll_to_end(t) {
    const scroller = t.view.scrollDOM;
    await t.place(0);
    await press("up", "command");
    const start = performance.now();
    await press("down", "command");
    let still = 0;
    let previous = -1;
    while (still < 5 && performance.now() - start < 3000) {
      await frame();
      still = scroller.scrollTop === previous ? still + 1 : 0;
      previous = scroller.scrollTop;
    }
    same(t.head, t.text.length, "Cmd-down");
    const window = scroller.getBoundingClientRect();
    const caret = await t.caret();
    check(caret.top > window.top && caret.bottom < window.bottom, "the end isn't in view");
    const lines = t.view.contentDOM.querySelectorAll(".cm-line");
    const last = t.view.state.doc.line(t.view.state.doc.lines);
    same(lines[lines.length - 1]!.textContent, last.text, "the last line drawn");
    await picture("end");

    // Real wheel events, back up through half the draft: text must follow the wheel exactly.
    const moves: number[] = [];
    let blank = 0;
    let turns = 0;
    const goal = scroller.scrollTop / 2;
    while (scroller.scrollTop > goal && turns < 400) {
      const middle = window.top + window.height / 2;
      const line = document.elementFromPoint(window.left + window.width / 3, middle)?.closest(".cm-line");
      const y = line?.getBoundingClientRect().top;
      const top = scroller.scrollTop;
      await send({ type: "wheel", lines: 12 });
      await frame();
      await frame();
      turns++;
      if (!line || y === undefined) {
        blank++;
      } else if (line.isConnected) {
        moves.push(line.getBoundingClientRect().top - y);
      }
      if (turns === 5 && scroller.scrollTop === top) throw new Error("the wheel doesn't scroll");
    }
    same(blank, 0, "frames with nothing drawn in the middle");
    await press("up", "command");
    await until(() => scroller.scrollTop === 0, "Cmd-up to reach the top");
    same(t.head, 0, "Cmd-up");
    // Every turn of the wheel is the same, so the text should move the same distance each time.
    // (`scrollTop` itself does jump, because CodeMirror corrects it as it measures new lines.)
    const usual = moves.toSorted((a, b) => a - b)[Math.floor(moves.length / 2)]!;
    const worst = Math.max(...moves.map((moved) => Math.abs(moved - usual)));
    check(worst < 2, `one wheel turn moved the text ${worst.toFixed(1)}px more or less than usual`);
    return `Cmd-down, then ${turns} wheel turns back through half the draft with no blank frames; every turn moved the text ${usual.toFixed(0)}px, give or take ${worst.toFixed(1)}px; Cmd-up`;
  },

  async undo_redo(t) {
    const start = t.middle();
    const original = t.text;
    const versions: [string, number][] = [];
    const remember = () => versions.push([t.text, t.head]);
    await t.place(start);
    remember();
    await type("one ");
    remember();
    await sleep(600);
    await type("two ");
    remember();
    await press("left");
    await press("left");
    await type("x");
    remember();
    await press("s", "command");
    await type("y");
    remember();
    same(undoDepth(t.view.state), 4, "undo steps after a pause, a cursor move and a save");

    for (const [index, [text]] of versions.slice(0, -1).reverse().entries()) {
      await press("z", "command");
      same(t.text === text, true, `undo ${index + 1} restores the text`);
    }
    same(t.text === original, true, "undoing everything");
    same(t.head, start, "the cursor after undoing everything");
    for (const [text, head] of versions.slice(1)) {
      await press("z", "command", "shift");
      same(t.text === text, true, "redo restores the text");
      same(t.head, head, "redo restores the cursor");
    }

    // A replaced selection comes back selected.
    await t.place(start, start + 9);
    const selected = t.selected;
    await type("z");
    await press("z", "command");
    same(t.selected, selected, "undo restores the selection");

    const before = t.text;
    await type("menu");
    await send({ type: "menu", title: "Undo" });
    await settle();
    same(t.text === before, true, "Edit > Undo");
    await send({ type: "menu", title: "Redo" });
    await settle();
    same(t.text === before, false, "Edit > Redo");
    return "4 steps split by a pause, a cursor move and a save, undone and redone by keyboard, then from the Edit menu; text, cursor and selection restored";
  },

  async comment_inside_edits(t) {
    const [from, to] = attached(t);
    const passage = t.commented!;
    // Whole, correctly spelled words, so that autocorrect has nothing to change here. What it does
    // to a comment is `comment_autocorrect`'s job.
    const gap = passage.indexOf(" ") + 1;
    check(gap > 0, "the commented passage is a single word");
    const longer = `${passage.slice(0, gap)}very ${passage.slice(gap)}`;
    const depth = undoDepth(t.view.state);
    await t.place(from + gap);
    await type("very ");
    same(t.commented, longer, "typing inside");
    await picture("comment");
    await sleep(600); // A pause, so that deleting is an undo step of its own.
    for (const _ of "very ") await press("delete");
    same(t.commented, passage, "deleting inside");
    let sawLonger = false;
    while (undoDepth(t.view.state) > depth) {
      await press("z", "command");
      sawLonger ||= t.commented === longer;
    }
    check(sawLonger, "undo never brought the deleted word back");
    same(t.comment.range, [from, to], "after undo");

    // Trim one end, then undo. The passage must be whole again.
    await t.place(to - 6, to + 4);
    await type("q");
    check(t.commented === passage.slice(0, -6), `trimming left “${t.commented}”`);
    await press("z", "command");
    same(t.comment.range, [from, to], "after undoing a trim");

    // Delete it all. The comment moves to the list, and undo brings it back.
    await t.place(from - 2, to + 1);
    await press("delete");
    same(t.comment.range, null, "after deleting the passage");
    same(document.querySelectorAll(".note").length, 0, "margin notes");
    const list = document.getElementById("detached")!;
    check(!list.hidden && list.textContent!.includes(t.comment.body), "it isn't in the detached list");
    await picture("detached");
    await press("z", "command");
    same(t.comment.range, [from, to], "after undoing the deletion");
    check(list.hidden, "the detached list is still showing");
    await press("z", "command", "shift");
    same(t.comment.range, null, "after redo");
    await press("z", "command");

    // What the core has must agree, which shows in what it saves.
    await t.place(from + gap);
    await type("very ");
    await t.save();
    same(await savedPassage(), longer, "the saved passage");
    return "typing, deleting, trimming one end and deleting everything, each with undo and one with redo; the core saved the same passage that was on screen";
  },

  // Not in the spec's list. macOS replaces words by itself, just after they are typed.
  async comment_autocorrect(t) {
    const original = t.text;
    const [from, to] = attached(t);
    const passage = t.commented!;
    const gap = passage.indexOf(" ") + 1;
    check(gap > 0, "the commented passage is a single word");
    const depth = undoDepth(t.view.state);
    const seen: string[] = [];
    let inside = 0;

    const places: [where: string, pos: number, typed: string[]][] = [
      ["inside", from + gap, ["teh ", '"quoted" ', "one -- two "]],
      ["just before", from, ["teh "]],
      ["just after", to, [" teh "]],
    ];
    const agree = async (range: Passage, what: string) => {
      same(t.comment.range, range, `${what}, the comment`);
      same((await coreComments(t))[0]?.range, range, `${what}, the core's comment`);
    };
    for (const [where, pos, all] of places) {
      for (const typed of all) {
        await t.place(pos);
        await typeSlowly(typed);
        const added = () => t.text.slice(pos, t.text.length - (original.length - pos));
        for (let waits = 0; waits < 10 && added() === typed; waits++) await sleep(100);
        await settle();
        if (added() !== typed) {
          seen.push(`${typed.trim()} → ${added().trim()} ${where}`);
          if (where === "inside") inside++;
        }
        // The cursor must still be after the space, so that the next word goes in the right place.
        same(t.head, pos + added().length, `the cursor after “${typed}” ${where}`);
        const corrected = added();
        await typeSlowly("then ");
        const became = `${corrected}then `;

        // Only the new words may have changed, and the edges follow from where they went.
        const expected = original.slice(0, pos) + became + original.slice(pos);
        const edges: Passage = [
          where === "just before" ? from + became.length : from,
          where === "just after" ? to : to + became.length,
        ];
        same(t.text, expected, `“${typed}” ${where}, the text`);
        await agree(edges, `“${typed}” ${where}`);

        while (undoDepth(t.view.state) > depth) await press("z", "command");
        same(t.text, original, `undoing “${typed}” ${where}, the text`);
        await agree([from, to], `undoing “${typed}” ${where}`);
        while (redoDepth(t.view.state) > 0) await press("z", "command", "shift");
        same(t.text, expected, `redoing “${typed}” ${where}, the text`);
        await agree(edges, `redoing “${typed}” ${where}`);
        while (undoDepth(t.view.state) > depth) await press("z", "command");
      }
    }
    if (inside === 0) throw new NotTested("macOS corrected nothing inside the passage in this run");

    await t.place(from + gap);
    await typeSlowly("teh ");
    await sleep(500);
    await t.save();
    same(await savedPassage(), t.commented, "the saved passage");
    return `${seen.join(", ")}; the cursor stayed after the new text, the comment kept its edges, the core agreed, and undo and redo restored both`;
  },

  async comment_outside_edits(t) {
    const [from] = attached(t);
    const passage = t.commented!;
    await t.place(from);
    await type("so ");
    same(t.commented, passage, "typing just before it");
    await t.place(attached(t)[1]);
    await type("so ");
    same(t.commented, passage, "typing just after it");
    await t.place(0);
    await press("down", "command");
    await type("the end");
    await press("up", "command");
    await type("start ");
    await press("enter");
    same(t.commented, passage, "typing far away");

    await t.place(attached(t)[0]);
    const level = () => {
      const note = document.querySelector(".note")!.getBoundingClientRect();
      const row = t.box(attached(t)[0]);
      return note.top + 9.8 - (row.top + row.bottom) / 2;
    };
    check(Math.abs(level()) < 2, `the note is ${level().toFixed(1)}px from its passage's row`);
    await t.save();

    // Another program rewrites the file, then the writer takes that version.
    const outside = `New opening line.\n\n${t.text.replace(passage, `Honestly, ${passage}`)}`;
    await writeOutside(outside);
    await press("s", "command");
    await until(() => !document.getElementById("banner")!.hidden, "the changed-on-disk banner");
    const button = document.querySelector<HTMLElement>("#banner button")!.getBoundingClientRect();
    await click({ x: button.left + 20, y: button.top + button.height / 2 });
    await until(() => t.text === outside, "the reload");
    same(t.commented, passage, "after a change outside the app");
    return "typing at both edges, at both ends of the file, and a new line above; note level with its row; reattached after another program changed the file";
  },

  async composition(t) {
    const heading = t.heading(2);
    for (const [where, pos] of [["heading", heading.from + 6], ["paragraph", heading.to + 40]] as const) {
      await t.place(pos);
      const original = t.text;
      const depth = undoDepth(t.view.state);
      const { left } = await t.caret();
      for (const text of ["に", "にほ", "にほん", "日本"]) {
        await send({ type: "marked", text, caret: text.length, replace: null });
        await settle();
        same(t.text === original.slice(0, pos) + text + original.slice(pos), true, `composing ${text}`);
        check(t.view.compositionStarted, "CodeMirror doesn't know that text is being composed");
      }
      const candidates = await systemCaret();
      const row = t.box(pos);
      check(
        candidates.x > left - 3 && candidates.x < row.right + row.width * 2 &&
          candidates.y > row.top - 8 && candidates.y < row.bottom + 8,
        `the candidate window would be at ${candidates.x},${candidates.y}; the text is at ${row.left},${row.top}`,
      );
      if (where === "paragraph") await picture("composition");
      await send({ type: "insert", text: "日本", replace: null });
      await settle();
      same(t.text === original.slice(0, pos) + "日本" + original.slice(pos), true, `commit in the ${where}`);
      same(t.head, pos + 2, "the cursor after committing");
      await sleep(120);
      await type("a");
      same(t.text.slice(pos, pos + 3), "日本a", "typing straight after");
      await sleep(550);
      while (undoDepth(t.view.state) > depth) await press("z", "command");
      same(t.text === original, true, "undo");

      // Cancelled part-way, as Escape does.
      await send({ type: "marked", text: "か", caret: 1, replace: null });
      await settle();
      await send({ type: "marked", text: "", caret: 0, replace: null });
      await settle();
      same(t.text === original, true, "cancelling");
    }

    // A dead key: option-e, then e. Real key events, so it depends on the keyboard layout in use.
    await t.place(heading.to + 40);
    const pos = t.head;
    const before = t.text;
    await sleep(120);
    await send({ type: "key", code: 14, characters: "", plain: "e", modifiers: ["option"] });
    await settle();
    const half = t.text.slice(pos, pos + 1);
    await press("e");
    const accent = t.text.slice(pos, t.head);
    const layout = accent === "é" ? "" : ` (option-e, e gave “${accent}” by way of “${half}”)`;
    if (accent !== "é") {
      while (t.text !== before && undoDepth(t.view.state) > 0) await press("z", "command");
      await t.place(pos);
      await send({ type: "marked", text: "´", caret: 1, replace: null });
      await settle();
      await send({ type: "insert", text: "é", replace: null });
      await settle();
      same(t.text.slice(pos, t.head), "é", "a dead key played through the input-method interface");
    }

    // Press and hold: "e" is typed, then the accent menu replaces it.
    await sleep(120);
    await type("e");
    const { offset } = await systemCaret();
    await send({ type: "insert", text: "ê", replace: [offset - 1, offset] });
    await settle();
    same(t.text.slice(pos, pos + 2), "éê", "press and hold");
    return `Japanese composed, committed, undone and cancelled in a heading and a paragraph, with macOS's candidate position at the text; dead key${layout || " with real option-e, e"}; accent menu's replacement. Played through NSTextInputClient, not with a real input method switched on`;
  },

  async symbol_fade_no_shift(t) {
    const heading = t.heading(2);
    const { doc } = t.view.state;
    const targets: [name: string, pos: number][] = [["heading", heading.from + 5]];
    const bold = /\*\*[^*\n]{6,}\*\*/.exec(t.text);
    const italic = /(?<![*\w])\*[^*\n]{4,}\*(?![*\w])/.exec(t.text);
    const link = /(?<!!)\[[^\]^\n]+\]\([^)\n]+\)/.exec(t.text);
    const code = /```\w*\n/.exec(t.text);
    for (const [name, match] of Object.entries({ bold, italic, link, code })) {
      if (match) targets.push([name, match.index + 3]);
    }
    let measured = 0;
    for (const [name, pos] of targets) {
      const line = doc.lineAt(pos);
      const away = line.number > 2 ? doc.line(line.number - 1).from : doc.line(line.number + 1).from;
      await t.place(away);
      const from = doc.lineAt(Math.max(0, pos - 1500)).from;
      const to = doc.lineAt(Math.min(doc.length, pos + 1500)).to;
      const symbols = () =>
        Array.from(t.view.contentDOM.querySelectorAll(".symbol"))
          .filter((symbol) => {
            const at = t.view.posAtDOM(symbol);
            return at >= from && at < to;
          })
          .map((symbol) => getComputedStyle(symbol).color);
      const positions = () => {
        const all: number[] = [];
        for (let at = from; at < to; at++) {
          if (t.text[at] === "\n") continue;
          const { left, top, width } = t.box(at);
          all.push(left, top, width);
        }
        return all;
      };
      const [before, colors] = [positions(), symbols()];
      const scroll = t.view.scrollDOM.scrollTop;
      t.view.dispatch({ selection: { anchor: pos } });
      await settle();
      if (name === "bold") await picture("symbols");
      same(t.view.scrollDOM.scrollTop, scroll, "scroll position");
      const [after, newColors] = [positions(), symbols()];
      same(newColors.length, colors.length, `number of symbols near the ${name}`);
      check(newColors.some((color, i) => color !== colors[i]), `${name} symbols didn't change colour`);
      const moved = before.findIndex((value, i) => value !== after[i]);
      check(moved < 0 && before.length === after.length, `${name}: something moved by ${after[moved]! - before[moved]!}px`);
      measured += before.length / 3;
    }
    return `${targets.map(([name]) => name).join(", ")}: all ${measured} characters around them kept their exact positions while the symbols changed colour`;
  },

  async disk_conflict(t) {
    await t.place(t.middle());
    await type("mine ");
    const mine = t.text;
    const outside = "Someone else's version.\n";
    await writeOutside(outside);
    await press("s", "command");
    const banner = document.getElementById("banner")!;
    await until(() => !banner.hidden, "the banner");
    check(banner.textContent!.includes("changed outside"), `the banner says “${banner.textContent}”`);
    same((await disk()).text, outside, "the file after a refused save");
    same(t.text === mine, true, "the writer's text is still there");
    check(t.app.isEdited, "the draft must still count as unsaved");
    await picture("conflict");
    return "Cmd-S after another program changed the file: a banner said so, and neither version was lost";
  },
};

function attached(t: Test): Passage {
  const { range } = t.comment;
  check(range, "the comment is detached");
  return range;
}

/** What Rust has, once it has everything typed so far. Asks it directly, past our own copy. */
async function coreComments(t: Test): Promise<readonly Comment[]> {
  await t.app.sent();
  return sync([]);
}

/** The words of the first comment in the comments file. */
async function savedPassage(): Promise<string | undefined> {
  return JSON.parse((await disk()).comments ?? "{}").comments?.[0]?.quote;
}

/** How often WebKit draws while the page never stops asking for frames. */
async function refreshRate(): Promise<number> {
  await frame();
  const start = await frame();
  let end = start;
  for (let i = 0; i < 60; i++) end = await frame();
  return 60_000 / (end - start);
}

/** Tells Rust, which has the clock, how far each keystroke has got. */
function reportStrokes(t: Test): () => void {
  const probe = window.webkit?.messageHandlers?.probe;
  const onKey = () => {
    probe?.postMessage("keydown");
    // Asked for before CodeMirror asks for its own, so this runs first in the frame.
    requestAnimationFrame(() => probe?.postMessage("frame"));
  };
  // Runs after CodeMirror has read the browser's change and updated the page.
  let length = t.view.state.doc.length;
  const observer = new MutationObserver(() => {
    if (t.view.state.doc.length === length) return;
    length = t.view.state.doc.length;
    probe?.postMessage("updated");
  });
  document.addEventListener("keydown", onKey, true);
  observer.observe(t.view.contentDOM, { subtree: true, childList: true, characterData: true });
  return () => {
    document.removeEventListener("keydown", onKey, true);
    observer.disconnect();
  };
}

/** Shows on stderr what macOS changes as you type. It depends on this Mac's keyboard settings. */
async function reportSubstitutions(t: Test) {
  await t.open(["substitutions.md", ""]);
  for (const typed of ['"quoted" ', "it's ", "one -- two ", "teh cat ", "wait... ", "- item "]) {
    const before = t.text.length;
    await typeSlowly(typed);
    await sleep(300);
    const got = t.text.slice(before);
    await progress(`substitution: ${typed.trim()} ${got === typed ? "stays as typed" : `became ${got.trim()}`}`);
    await press("enter");
  }
}

export async function run(app: App) {
  const test = new Test(app);
  const results: { name: string; status: Status; detail: string }[] = [];
  const { quick, snapshots } = await invoke<{ quick: boolean; snapshots: boolean }>("selftest_start");
  let lostFocus = false;
  window.addEventListener("blur", () => {
    lostFocus = true;
  });
  if (snapshots) {
    await settle();
    await picture("start");
  }
  for (const [name, runCheck] of Object.entries(checks)) {
    let status: Status = "pass";
    let detail = "";
    // Someone using this Mac can take the keyboard away in the middle of a check. That says nothing
    // about the editor, so wait for a quiet moment and try once more.
    for (let attempt = 1; attempt <= 2; attempt++) {
      if (!(await comeToFront())) {
        status = "not_tested";
        detail = "the window couldn't have the keyboard: someone is using this Mac, or the screen is locked";
        break;
      }
      lostFocus = false;
      try {
        const slow = sleep(20_000).then(() => {
          throw new Error("took more than 20 seconds");
        });
        detail = await Promise.race([test.open().then(() => runCheck(test)), slow]);
        status = "pass";
      } catch (error) {
        status = error instanceof NotTested ? "not_tested" : "fail";
        detail = error instanceof Error ? error.message : String(error);
      }
      if (attempt === 2) detail += " (second try: the window lost focus during the first)";
      if (status !== "fail" || !lostFocus) break;
    }
    results.push({ name, status, detail });
    await progress(`${name}: ${status}: ${detail}`);
  }

  if (await comeToFront()) await reportSubstitutions(test);

  let typing: { problem?: string } | null = null;
  if (!quick) {
    await test.open();
    if (await comeToFront()) {
      await test.place(test.middle());
      const refreshHz = await refreshRate();
      const stop = reportStrokes(test);
      lostFocus = false;
      typing = await invoke<{ problem?: string }>("selftest_probe", { count: 300, refreshHz });
      stop();
      // WebKit and CodeMirror both treat a window without the keyboard differently.
      if (lostFocus || !document.hasFocus()) {
        typing.problem = [typing.problem, "the window lost focus while typing"].filter(Boolean).join("; ");
      }
    } else {
      await progress("typing: not measured, because the window couldn't have the keyboard");
    }
  }
  await invoke("selftest_finish", { checks: results, typing });
}
