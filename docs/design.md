# Pliny design direction

Status: direction chosen 2026-12-24 after comparing nine mock-ups. What Pliny does is in [scope.md](scope.md), and how it's built is in [architecture.md](architecture.md).

Three things are decided:

- Pliny looks and works like a clean, modern word processor.
- Dark mode is black and grayscale, with no tint.
- The accent color is the user's choice.

The rest of this page describes how the chosen mock-up does it. Treat that as the starting point for building, and change it when using the real app shows something better.

## Principles

- **Someone who knows Word or Google Docs can find everything without help.** Someone who knows the shortcuts never needs the mouse.
- **Tools are quiet until needed.** Common ones stay visible. The rest are one or two steps away, with plain names.
- **Revising with the notes open is the main job.** You can edit the draft while a review is showing, and notes never push the text around.
- **One color.** The interface is grey. The accent marks the tutor and the main action, and nothing else competes with it.
- **Progress and Practice can have more personality.** You visit them, and don't work in them for hours.

## The window

| Area | What's in it |
| --- | --- |
| Sidebar | Drafts with their sections and word counts, published pieces, notes and research. Progress and Practice sit at the bottom. |
| Top row | Tabs, search, focus mode, View, Export |
| Toolbar | Paragraph style, bold, italic, strikethrough, link, lists, Insert, Comment, undo and redo |
| Draft | One continuous column. Note markers sit in the right margin. |
| Side panel | Review, Comments, Checks, Outline or Snapshots, one at a time. "Ask for a review" is always above it. |
| Bottom row | Word count and target, sentence lengths, session name, saved state, the last problem |

This is the v1 window. 0.5 has no Progress, Practice, Export, Review, Checks, Snapshots, session name or "Ask for a review", and shows nothing in their place.

The sidebar and side panel both collapse. Research opens in a second pane beside the draft, and the sidebar closes to make room when the window is narrow.

**If another app changed the draft's file too,** a bar above the draft asks which text to keep. It never stops the writer from typing. F6 goes to its buttons and back.

**The toolbar holds only what markdown can store.** View settings are kept apart from it, under a line that says they change how the text looks and not the file.

**Selecting text** shows a small bar with bold, italic, link and Comment.

**Focus mode** hides everything but the text. Moving the mouse, Tab or a modifier key brings the tools back, and typing hides them again. Esc leaves.

**Search** finds commands, pieces and settings in one list. It covers the quick open in the plan.

## Notes and comments

The three kinds of comment differ in shape, label and line, never in color alone:

| Kind | Marker | In the text |
| --- | --- | --- |
| Tutor | Numbered square, in the accent color | Solid underline, tinted when selected |
| Yours | Open circle, grey | Dashed grey underline |
| Other people's | Filled grey circle with the person's initial | Dotted grey underline |

- The review lists notes with the most important first. The selected one opens in the list, with its technique, linked habit and discussion.
- Selecting a note scrolls to its passage, and selecting a passage opens its note.
- A note stays attached while you rewrite its passage, and can show what the passage used to say.
- Marking a note done moves to the next one.
- J and K move between notes when you aren't typing.

## Checks

Checks run on the device and stay hidden until you open them. They cover sentence length, words repeated close together, and softening words. Selecting a result selects it in the draft. They say what is there and never suggest a replacement.

Sentence length can also show as a strip of bars above the text.

## Color

**Greys.** Every neutral is a pure grey with no tint, so any accent sits on it equally well.

| Used for | Light | Dark |
| --- | --- | --- |
| Writing area | `#ffffff` | `#0b0b0b` |
| Sidebar and side panel | `#f5f5f5` | `#171717` |
| Open note, menus, controls | `#ffffff` | `#232323` |
| Text, secondary, tertiary | `#1a1a1a` `#525252` `#646464` | `#dadada` `#b2b2b2` `#999999` |
| Lines, faint to strong | `#e4e4e4` `#d1d1d1` `#8a8a8a` | `#2a2a2a` `#3d3d3d` `#747474` |

In dark mode the writing area is the darkest part of the window, and tools get lighter the closer they are to you. Text is off-white, because pure white on black is tiring to read for an hour.

**Accent.** The user picks one of eight presets or any hue on a slider. Every shade comes from that one hue and one strength, with separate recipes for light and dark, so a new accent needs no hand-tuning. The formulas are at the end of this page.

| Preset | Hue | Strength |
| --- | --- | --- |
| Mulberry | 352 | 0.85 |
| Brick | 32 | 0.9 |
| Marigold | 84 | 1 |
| Moss | 137 | 0.72 |
| Spruce | 182 | 0.75 |
| Harbour | 248 | 0.9 |
| Damson | 300 | 0.6 |
| Graphite | none | 0 |

A custom hue uses a strength of 0.85.

- The accent colors the tutor, the main action, the cursor, selected text, and the large bands in Progress and Practice.
- Yellows and limes get bright fills with dark text in light mode, because a dark yellow looks brown.
- Graphite has no color, so it shows whether the interface works without any.
- Find highlights are grey, and the current match is inverted, so they never look like a tutor passage.
- Text needs a contrast of at least 4.5:1 and markers at least 3:1, for every preset and across the slider, in both themes. This should be an automatic test.

**Appearance** is Light, Dark or Match system.

## Type

- **Interface:** Schibsted Grotesk
- **Reading:** Literata by default, Atkinson Hyperlegible Next for clarity, or Courier Prime for a typewriter feel
- **Draft text:** 19 px with a line height of 1.62, in a column of about 65 characters. Size, line spacing and column width are view settings.

All four are open fonts, which the app would include. Check each license before shipping.

## Phone

The phone uses the same greys, accent and reading faces. It has three main screens: drafting, reading a note with its passage above it, and catching an idea by typing or speaking. 0.5 has drafting, and uses the note screen for your own comments. Tutor notes and idea capture come later.

## Not settled

- **Which accent is the default.** The mock-up uses mulberry.
- **What the tutor sees when you edit a passage it marked.** The mock-up keeps the old wording beside the note, and nothing is sent.
- **Outline, sentence lengths and command search** came from the mock-up and aren't in the plan's milestones yet.

## Accent formulas

These are copied from the mock-up, because the mock-ups aren't kept in this repo. Colors are OKLCH: lightness, color amount, hue. `--most` is the most color a hue can hold on screen. `--plain` is 1 when there's no color, so Graphite differs from the greys by lightness instead. `--lift` is 1 for yellow and lime.

Light:

```css
  --most: calc(.124 + .048 * cos((var(--hue) - 333) * 1deg) + .019 * cos((2 * var(--hue) + 80) * 1deg));
  --plain: max(0, 1 - var(--strength) * 10);
  --lift: calc(clamp(0, (38.5 - max(var(--hue) - 97, 97 - var(--hue))) * 999, 1) * (1 - var(--plain)));
  --c: calc(var(--strength) * var(--most));
  --accent: oklch(calc(.48 - .17 * var(--plain)) var(--c) var(--hue));
  --accent-2: oklch(calc(.4 - .17 * var(--plain)) calc(var(--c) * .82) var(--hue));
  --accent-line: oklch(calc(.61 - .1 * var(--plain)) calc(var(--c) * .85) var(--hue));
  --accent-tint: oklch(calc(.952 - .02 * var(--plain)) calc(var(--c) * (.17 + .43 * var(--lift))) var(--hue));
  --fill: oklch(calc(.48 - .17 * var(--plain) + .35 * var(--lift)) calc(var(--c) * (1 + .72 * var(--lift))) var(--hue));
  --fill-2: oklch(calc(.4 - .17 * var(--plain) + .38 * var(--lift)) calc(var(--c) * (.82 + .78 * var(--lift))) var(--hue));
  --on-accent: oklch(calc(1 - .85 * var(--lift)) 0 0);
  --sel: oklch(calc(.875 - .03 * var(--plain)) calc(var(--c) * (.38 + .4 * var(--lift))) var(--hue));
  --deep: oklch(calc(.3 - .04 * var(--plain) + .55 * var(--lift)) calc(var(--c) * (.56 + .94 * var(--lift))) var(--hue));
  --deep-ink: oklch(calc(.9 - .53 * var(--lift)) calc(var(--c) * (.22 + .5 * var(--lift))) var(--hue)); --deep-hi: oklch(calc(1 - .83 * var(--lift)) 0 0);
```

Dark, where `--plain`, `--lift` and `--c` are the same as above:

```css
  --most: calc(.125 - .025 * cos((var(--hue) - 308) * 1deg) - .012 * cos((2 * var(--hue) - 117) * 1deg));
  --accent: oklch(calc(.8 + .13 * var(--plain)) var(--c) var(--hue));
  --accent-2: oklch(calc(.87 + .1 * var(--plain)) calc(var(--c) * .62) var(--hue));
  --accent-line: oklch(calc(.58 + .06 * var(--plain)) calc(var(--c) * .75) var(--hue));
  --accent-tint: oklch(calc(.27 + .02 * var(--plain)) calc(var(--c) * (.42 - .17 * var(--lift))) var(--hue));
  --fill: oklch(calc(.78 + .15 * var(--plain) + .06 * var(--lift)) var(--c) var(--hue));
  --fill-2: oklch(calc(.85 + .13 * var(--plain) + .04 * var(--lift)) calc(var(--c) * .7) var(--hue));
  --on-accent: oklch(.18 calc(var(--c) * .2) var(--hue));
  --sel: oklch(calc(.37 - .01 * var(--plain)) calc(var(--c) * (.62 - .2 * var(--lift))) var(--hue));
  --deep: oklch(.24 calc(var(--c) * (.42 - .17 * var(--lift))) var(--hue)); --deep-ink: oklch(.84 calc(var(--c) * .3) var(--hue)); --deep-hi: oklch(.95 calc(var(--c) * .1) var(--hue));
```
