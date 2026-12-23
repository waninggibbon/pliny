// The calls the page can make to Rust. The Rust side of each is in src-tauri/src/commands.rs.

import { Channel, invoke } from "@tauri-apps/api/core";

/** UTF-16 offsets, which is how CodeMirror counts. Rust converts them. */
export type Passage = readonly [from: number, to: number];

export interface Comment {
  readonly id: string;
  readonly body: string;
  readonly quote: string;
  /** Null when the comment is detached. */
  readonly range: Passage | null;
  readonly detached: "passage_deleted" | "not_found" | "ambiguous" | null;
}

export interface DocumentView {
  readonly name: string;
  readonly text: string;
  readonly comments: readonly Comment[];
}

/** Offsets are in the text as it was just before the step. */
export type Step =
  | { type: "edit"; from: number; to: number; insert: string }
  | { type: "place"; id: string; from: number; to: number };

export type SaveReply =
  | { type: "saved" }
  | { type: "conflict"; missing: boolean; comments_only: boolean };

export type PageEvent =
  | "undo"
  | "redo"
  | "select_all"
  | "save"
  | "close_requested"
  | "changed_on_disk";

export function connect(onEvent: (event: PageEvent) => void) {
  const page = new Channel<PageEvent>(onEvent);
  return invoke<{ document: DocumentView; self_test: boolean }>("connect", { page });
}

export const sync = (steps: readonly Step[]) => invoke<Comment[]>("sync", { steps });
export const save = (content: string) => invoke<SaveReply>("save", { content });
export const overwrite = (content: string) => invoke<SaveReply>("overwrite", { content });
export const reload = () => invoke<DocumentView>("reload");
export const setEdited = (edited: boolean) => invoke<void>("set_edited", { edited });
export const askAboutChanges = () => invoke<"save" | "discard" | "cancel">("ask_about_changes");
export const close = () => invoke<void>("close");
