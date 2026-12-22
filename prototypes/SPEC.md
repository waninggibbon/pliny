# Prototype spec

Both prototypes follow this, so that they can be compared fairly. The goals, tests and decision rules are in [../docs/editor-prototypes.md](../docs/editor-prototypes.md). This round is Mac only, but don't choose anything that rules out iPhone.

## Scope

Open one markdown file, edit it, save it, and show comments beside it. No sidebar, settings, AI, git, plugins or dark mode. Tables, images and code blocks show as styled source text.

## Look

| Item | Value |
| --- | --- |
| Window | 1200 x 850 points, resizable |
| Text column | 680 points wide, wrapped, scrolls with the notes |
| Body | Charter, 18 points, line height 1.6 |
| Headings 1 to 4 | 34, 27, 22 and 19 points, bold, line height 1.3 |
| Code and tables | Menlo, 15 points |
| Page, text | `#FBFAF7`, `#22211F` |
| Commented passage | `#F6E3B4` background |
| Margin note | right of the column, level with its passage, 14 point system font |

Bold and italic text look bold and italic. Links are underlined.

**Markdown symbols** always take up their space. They draw at 35% opacity, and at full opacity while the cursor is inside their construct (the bold phrase, the link, the heading line). The text must not shift when they change.

## Behavior

- Usage: `<app> path/to/file.md`. With no path, show an open dialog.
- All file and comment work goes through `prototypes/core`. Don't change the core. Report problems with it instead.
- Standard Mac editing: click, double and triple click, drag, shift-click, arrows with option and command, shift to extend, cut, copy, paste, select all, undo, redo, Cmd-S to save.
- Up and down keep their horizontal position across lines of different sizes and across wrapped lines.
- Typing pauses, cursor moves and saves split undo steps. Undo restores the text, the selection and the comment.
- Input methods work: accents by dead key and press-and-hold, and Japanese composition with its underlined text and the candidate window at the cursor.
- Dictation inserts at the cursor. VoiceOver can read the text and follow the cursor.
- Unsaved changes show in the title. Closing with unsaved changes asks first. If the file changed on disk, say so and don't overwrite it.
- Detached comments show in a short list, not in the margin.

## Self-test

`<app> --self-test path/to/file.md` opens a real window, runs the checks through the same code that handles real input, prints one JSON object to stdout and exits. It works on a temporary copy, never the given file. The exit code is 1 if any check fails.

```json
{
  "app": "gpui",
  "checks": [{ "name": "no_edit_save", "status": "pass", "detail": "" }],
  "typing": { "samples": 300, "p50_ms": 0, "p95_ms": 0, "max_ms": 0, "work_p95_ms": 0, "refresh_hz": 0 },
  "startup_ms": 0,
  "memory_mb": 0
}
```

`status` is `pass`, `fail` or `not_tested`. Use `not_tested` for anything the test can't really exercise, and say why in `detail`. Never report a pass for a check that only partly ran.

Check names: `no_edit_save`, `one_word_edit`, `mixed_size_cursor`, `mixed_size_selection`, `scroll_to_end`, `undo_redo`, `comment_inside_edits`, `comment_outside_edits`, `composition`, `symbol_fade_no_shift`, `disk_conflict`.

**Typing measurement.** Release build, in the middle of the 10,000-word draft, 300 single characters at 10 per second.

- `p50_ms`, `p95_ms`, `max_ms`: from the app receiving the key to the frame that contains the character being handed to the system for display.
- `work_p95_ms`: the part of that spent working, without waiting for the display to refresh.
- Explain in the README exactly where each timestamp is taken.

`startup_ms` runs from process start to the first frame showing text. `memory_mb` covers every process the app uses, including web view helpers.
