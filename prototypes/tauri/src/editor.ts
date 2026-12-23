// Puts CodeMirror together as a prose editor.

import { history, historyKeymap, insertNewline, insertTab, standardKeymap } from "@codemirror/commands";
import { EditorState, type Extension } from "@codemirror/state";
import { dropCursor, EditorView, keymap, type ViewUpdate } from "@codemirror/view";
import type { DocumentView } from "./bridge.ts";
import { commentTracking } from "./comments.ts";
import { markdown } from "./markdown.ts";
import { notes } from "./notes.ts";
import { doubleClick, wordKeys } from "./words.ts";

/** Everything about the editor that doesn't need a window. */
export function behavior(comments: DocumentView["comments"]): Extension {
  return [
    markdown(),
    commentTracking(comments),
    // Undo steps end after a pause of this long, a cursor move, or a save.
    history({ newGroupDelay: 500 }),
    keymap.of([
      ...wordKeys,
      { key: "Enter", run: insertNewline, shift: insertNewline },
      { key: "Tab", run: insertTab },
      // CodeMirror's `defaultKeymap` adds code-editing keys on top of these, such as option-up to
      // move a line. A writer would expect option-up to move the cursor.
      ...standardKeymap,
      ...historyKeymap,
    ]),
  ];
}

export function createState(
  document: DocumentView,
  nonce: string,
  onUpdate: (update: ViewUpdate) => void,
): EditorState {
  return EditorState.create({
    doc: document.text,
    extensions: [
      behavior(document.comments),
      notes,
      EditorView.lineWrapping,
      doubleClick,
      dropCursor(),
      EditorView.cspNonce.of(nonce),
      // Keeps a little of the text around the cursor in view. The top one is the space above the
      // first line, so that moving to the start of the draft shows it too.
      EditorView.scrollMargins.of(() => ({ top: 64, bottom: 64 })),
      // CodeMirror turns all of these off by default, because it expects code.
      EditorView.contentAttributes.of({
        "aria-label": document.name,
        spellcheck: "true",
        autocorrect: "on",
        autocapitalize: "sentences",
      }),
      EditorView.updateListener.of(onUpdate),
    ],
  });
}
