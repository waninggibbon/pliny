# Native window test

A small Mac window in Swift with `NSTextView`, for [issue 47](https://github.com/waninggibbon/pliny/issues/47). It opens one draft and never saves it. It needs macOS 26 and Xcode's command line tools.

```sh
native-test/run.sh native-test/every-block.md            # builds, then opens the draft
native-test/run.sh native-test/every-block.md --faded    # starts with the symbols shown
```

`--keep-all-layout` makes TextKit keep the layout of the whole draft. The scroll bar then stays steady above 2,000 paragraphs, and long drafts get slower. It works with the self-test too.

Cmd+/ switches between hidden and faded symbols. A mismatch between the window and the draft is printed in the terminal as `RESYNC`.

## Self-test

```sh
native-test/run.sh --self-test native-test/every-block.md long-draft.md
```

Name parts to run only those: `checks`, `mouse`, `sweep`, `scroll`, `typing`, `autocorrect`. `scroll` and `typing` skip drafts under 5,000 words. `--out <folder>` saves pictures from `checks`.

Events go to the test's own windows. `mouse` brings its window to the front for a few seconds, and fails unless the Mac has been idle for a minute with the screen unlocked. No other part takes the keyboard. For times you can compare, turn off Low Power Mode, unlock the screen, keep the window uncovered and close other work. Low Power Mode doubles the times.

## Check by hand

Do each one with hidden symbols, then with faded ones. Watch the terminal for `RESYNC`.

1. Japanese input: compose, convert, pick a candidate, press Escape halfway. Repeat inside bold, in a list and in a table cell. The candidate window should be beside the text.
2. Hold down `e` and pick an accent. Then type Option+E, E.
3. Dictate two sentences, with one correction by voice.
4. On a new line type `We went to teh shop and teh park `. Both words should become `the`, and Undo should take back only the last change. On another line type `We went to teh shop and teh` and press Enter. TextEdit corrects the last word; this window doesn't. Then type `teh` inside backticks, which shouldn't be corrected.
5. Type quotes, `--` and one of your own text replacements.
6. Find with Cmd+F, then replace one match and all matches.
7. With VoiceOver, read a heading, a list, a link and a table, and move by letter, word and line. List markers are drawn and not in the text, so VoiceOver won't say them.
8. Drag a selection to another place, and drag text in from another app.
9. Right-click a selection. Nothing should offer to rewrite it. Check whether Translate offers to replace the text.
10. Drag the scroll bar through a long draft. In drafts of over 2,000 paragraphs its size changes.
11. Click, double-click and drag to select, in text and in table cells.
12. Pick Transformations > Make Upper Case for a selection with a link and bold in it. The markdown should stay.
13. Write for 20 minutes.
