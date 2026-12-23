// Parses markdown and styles it as source text. Every character stays in place: a symbol is only
// ever recoloured, never hidden or replaced.

import {
  defineLanguageFacet,
  ensureSyntaxTree,
  Language,
  languageDataProp,
  syntaxTree,
} from "@codemirror/language";
import type { EditorState, Extension, Range } from "@codemirror/state";
import { Decoration, type DecorationSet, ViewPlugin, type ViewUpdate } from "@codemirror/view";
import type { SyntaxNodeRef } from "@lezer/common";
import { GFM, type MarkdownConfig, parser } from "@lezer/markdown";

/** Without this, the closing `---` turns the front matter's last line into a large heading. */
const frontMatter: MarkdownConfig = {
  defineNodes: [{ name: "FrontMatter", block: true }, "FrontMatterMark"],
  parseBlock: [
    {
      name: "FrontMatter",
      before: "HorizontalRule",
      parse(cx, line) {
        if (cx.lineStart !== 0 || line.text.trimEnd() !== "---") return false;
        const marks = [cx.elt("FrontMatterMark", 0, line.text.length)];
        while (cx.nextLine()) {
          if (line.text.trimEnd() !== "---") continue;
          const end = cx.lineStart + line.text.length;
          marks.push(cx.elt("FrontMatterMark", cx.lineStart, end));
          cx.nextLine();
          cx.addElement(cx.elt("FrontMatter", 0, end, marks));
          return true;
        }
        // Not closed yet, so style only what the writer has so far.
        const end = cx.prevLineEnd();
        cx.addElement(cx.elt("FrontMatter", 0, end, marks));
        return true;
      },
    },
  ],
};

/** `[^1]`, which would otherwise parse as a link. */
const footnotes: MarkdownConfig = {
  defineNodes: ["Footnote", "FootnoteMark"],
  parseInline: [
    {
      name: "Footnote",
      before: "Link",
      parse(cx, next, pos) {
        if (next !== 91 /* [ */ || cx.char(pos + 1) !== 94 /* ^ */) return -1;
        const match = /^\[\^[^\]\s]+\]/.exec(cx.slice(pos, cx.end));
        if (!match) return -1;
        const end = pos + match[0].length;
        return cx.addElement(
          cx.elt("Footnote", pos, end, [
            cx.elt("FootnoteMark", pos, pos + 2),
            cx.elt("FootnoteMark", end - 1, end),
          ]),
        );
      },
    },
  ],
};

const data = defineLanguageFacet();
const language = new Language(
  data,
  parser.configure([
    GFM,
    frontMatter,
    footnotes,
    { props: [languageDataProp.add((type) => (type.isTop ? data : undefined))] },
  ]),
  [],
  "markdown",
);

const line = (name: string) => Decoration.line({ class: name });
const mark = (name: string) => Decoration.mark({ class: name });

const headings = [1, 2, 3, 4].map((level) => line(`h${level}`));
const monoLine = line("mono");
const styles: Record<string, Decoration> = {
  StrongEmphasis: mark("strong"),
  Emphasis: mark("emphasis"),
  Strikethrough: mark("struck"),
  InlineCode: mark("mono"),
};
const link = mark("link");
const faded = mark("symbol");
const near = mark("symbol near");

/** Symbols that belong to the construct around them, such as a bold phrase or a link. */
const inConstruct = new Set([
  "EmphasisMark",
  "StrikethroughMark",
  "LinkMark",
  "LinkTitle",
  "LinkLabel",
  "CodeMark",
  "CodeInfo",
  "TableDelimiter",
  "FootnoteMark",
  "FrontMatterMark",
]);
/** Symbols whose construct is the line they are on. */
const onLine = new Set(["HeaderMark", "ListMark", "QuoteMark", "TaskMarker", "HorizontalRule"]);

/** Works out the styling for the part of the document between `from` and `to`. */
export function decorate(state: EditorState, from: number, to: number): Range<Decoration>[] {
  const found: Range<Decoration>[] = [];
  const { doc, selection } = state;

  const isNear = (start: number, end: number) =>
    selection.ranges.some((range) => range.from <= end && range.to >= start);
  const symbol = (node: { from: number; to: number }, start: number, end: number) => {
    if (node.to > node.from) {
      found.push((isNear(start, end) ? near : faded).range(node.from, node.to));
    }
  };
  const eachLine = (node: SyntaxNodeRef, decoration: Decoration) => {
    let pos = Math.max(node.from, from);
    const end = Math.min(node.to, to);
    while (pos <= end) {
      const at = doc.lineAt(pos);
      found.push(decoration.range(at.from));
      pos = at.to + 1;
    }
  };

  syntaxTree(state).iterate({
    from,
    to,
    enter(node) {
      const { name } = node;
      const heading = /^(?:ATX|Setext)Heading(\d)$/.exec(name);
      const style = styles[name];
      if (heading) {
        eachLine(node, headings[Math.min(Number(heading[1]), 4) - 1] as Decoration);
      } else if (style) {
        found.push(style.range(node.from, node.to));
      } else if (name === "FencedCode" || name === "CodeBlock") {
        eachLine(node, monoLine);
      } else if (name === "Table" || name === "FrontMatter") {
        eachLine(node, monoLine);
      } else if (name === "Link") {
        const text = linkText(node);
        if (text) found.push(link.range(text.from, text.to));
      } else if (name === "URL") {
        // The address of a link is one of its symbols. A bare address is the link.
        const parent = node.node.parent;
        if (parent && /^(Link|Image|LinkReference)$/.test(parent.name)) {
          symbol(node, parent.from, parent.to);
        } else {
          found.push(link.range(node.from, node.to));
        }
      } else if (name === "Escape") {
        symbol({ from: node.from, to: node.from + 1 }, node.from, node.to);
      } else if (inConstruct.has(name)) {
        const parent = node.node.parent;
        // `[sic]` parses as a link without an address. Its brackets are just brackets.
        if (parent?.name === "Link" && !linkText(parent)) return;
        const construct = parent?.name === "TableHeader" || parent?.name === "TableRow"
          ? parent.parent
          : parent;
        if (construct) symbol(node, construct.from, construct.to);
      } else if (onLine.has(name)) {
        const parent = node.node.parent;
        const setext = parent?.name.startsWith("Setext");
        const at = doc.lineAt(node.from);
        symbol(node, setext ? parent!.from : at.from, at.to);
      }
      return undefined;
    },
  });
  return found;
}

/** The words of a link, or null if it has no address or label and so isn't really a link. */
function linkText(ref: SyntaxNodeRef): { from: number; to: number } | null {
  const node = ref.node;
  if (!node.getChild("URL") && !node.getChild("LinkLabel")) return null;
  const [open, close] = node.getChildren("LinkMark");
  return open && close && open.to < close.from ? { from: open.to, to: close.from } : null;
}

const styling = ViewPlugin.fromClass(
  class {
    decorations: DecorationSet;

    constructor(view: { state: EditorState; visibleRanges: readonly { from: number; to: number }[] }) {
      this.decorations = this.build(view);
    }

    update(update: ViewUpdate) {
      if (
        update.docChanged ||
        update.viewportChanged ||
        update.selectionSet ||
        syntaxTree(update.startState) !== syntaxTree(update.state)
      ) {
        this.decorations = this.build(update.view);
      }
    }

    build(view: { state: EditorState; visibleRanges: readonly { from: number; to: number }[] }) {
      return Decoration.set(
        view.visibleRanges.flatMap(({ from, to }) => decorate(view.state, from, to)),
        true,
      );
    }
  },
  { decorations: (plugin) => plugin.decorations },
);

export function markdown(): Extension {
  return [language, styling];
}

/** Parses the whole document now. For tests. */
export function parseAll(state: EditorState) {
  return ensureSyntaxTree(state, state.doc.length, 5000);
}
