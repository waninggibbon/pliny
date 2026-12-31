# Pliny architecture

Status: decisions agreed 2026-12-23, updated 2026-12-30 to move git and the tutor out of the core. What Pliny does is in [scope.md](scope.md). The order we build it in is in [plan.md](plan.md).

This covers the parts that are expensive to change later. Items marked **(test)** depend on a test in the plan. The editor prototypes, their results and their workaround notes are in git history at `d4b15a3`.

## Shape

```text
Desktop app (GPUI)          Phone app (Swift)

pliny-app                   pliny-ffi (UniFFI)
  ├── pliny-editor            ├── pliny-core
  │     └── pliny-doc         └── pliny-doc
  └── pliny-core
        └── pliny-doc

pliny-cli runs pliny-core and pliny-doc with no window
pliny-theme is under pliny-core, pliny-editor and pliny-app
```

| Crate | Owns | Must not know about |
| --- | --- | --- |
| `pliny-doc` | text, edits, undo, markdown, view modes, commands, anchors | files, async work, any interface |
| `pliny-theme` | every color, font, size and spacing, and the choice of appearance and planet | any other crate, any interface |
| `pliny-core` | projects, pieces, comments, saving, recovery, settings. Later: snapshots, the provenance record, sessions | GPUI, Swift, any one plugin |
| `pliny-editor` | text layout, drawing, keyboard and input methods, screen reader text | projects, files, comments, plugins |
| `pliny-app` | window, tabs, sidebar, comment margin, menus, spellcheck and clipboard on each system | |
| `pliny-ffi` | the Swift interface to `pliny-core` and `pliny-doc` | GPUI |
| `pliny-cli` | running commands and test scripts from the command line, with no window | GPUI |

The editor draws ranges it is given, such as a spelling mark or a commented passage, without knowing what they mean. Zed's editor depends directly on its project, git and language-server code, and we want to avoid that.

**The editor could become its own library.** That would be `pliny-doc` plus `pliny-editor`. We keep the option open and don't publish it yet, because outside users would make every interface change harder while we're still learning what the editor needs. We look again after 0.5, if someone else wants to use it. Until then, two checks run on every change:

- both crates build without the rest of Pliny
- a small example window runs the editor with nothing but those two crates

## The document

**The markdown text is the document.** Everything else is worked out from it: blocks, styles, what's hidden. Editors that keep their own tree and write markdown back out tend to change text nobody touched. GitLab's and Milkdown's issue trackers have examples.

**A document is an ordered list of section texts.** A blog post has one. A piece made of sections has several, shown as one document. Every position names its section, a selection can cross sections, and undo covers the whole piece.

**All changes go through one path.** A change is a set of edits that apply together, tagged with where it came from: typing, a paste, a command, an automatic substitution, an input method, undo, or an outside change. This gives us:

- one undo step for "make these three paragraphs bold"
- an undo step of its own for an automatic substitution, so undo right after one gives back what was typed. Once the writer types on, it undoes along with that typing
- a single place to refuse draft edits from plugins
- the kind of every edit, which the [provenance record](#the-provenance-record) needs

**One undo takes back a run of typing, not one letter.** A run ends when the cursor moves, a new line starts, typing switches to deleting or back, another command runs, or the writer pauses. `pliny-doc` has no clock, so the app tells it about a pause.

**Deleting across a section break removes the text and keeps both sections.** Backspace at the start of a section does nothing, and so does forward delete at the end of one. Merging sections is a separate command.

**Enter uses the line ending the file already has.** A file with no line endings, or only lone carriage returns, gets a line feed. Right after a lone carriage return, a new line gets a carriage return and a line feed, because a line feed by itself would merge with it.

**View modes.** A view maps the source to the text on screen.

| Mode | On screen |
| --- | --- |
| Hidden (default) | Markdown symbols never appear |
| Faded | Symbols always appear, dimmed, and take up space |

A setting picks the default, and a shortcut switches the current tab. Both modes use the same code. Faded mode hides nothing. In either mode, text moves only when you change it.

**An edit does what a word processor or markdown editor would do. (test)** It can change anything those would change by themselves, in the block you edit or the ones around it: list numbers, blank lines, indentation, or which symbols mark a list or bold text. It's a bug if words get lost or changed when neither the writer nor an automatic substitution asked for it, or if a block turns into something the writer wouldn't expect, such as a nested item that leaves its list. The mistakes that are left are listed under Testing.

Pliny first works out what the touched blocks should be after the edit: their kinds, nesting, text and formatting. Then it tries ways to write them, from the smallest change on, and takes the first one that the parser reads as planned. Every other block has to keep its kind, place, text and formatting, but not its symbols or indentation:

1. only what was typed or deleted
2. the blocks' own symbols and indentation, written again
3. the plainest symbols for each kind of block, such as `#` for a heading that had a line under it

Each is tried without blank lines first, then with one above or below what changed. For text typed on a blank line it's the other way around, because that gets one on both sides. Within the text, only the formatting around the edit is written again, or that of the whole block if that isn't enough. It gets `**`, `*`, `~~` and backticks, whatever was there before. Characters that the parser takes for symbols by mistake get a backslash.

**If nothing gives the plan, formatting goes before words do.** Pliny first puts fences around any indented code beside the edit, because that moves without changing the list items near it, and closes any fence there that's still open. Then it tries again without the formatting and links in the blocks that change, and then lets those blocks become other kinds. In all of these no word is lost, no symbol shows and no other block changes. A deletion across blocks that still doesn't work is done in steps, first what's selected of code and raw source, then the rest without joining the first and last block. If that fails too, a deletion does nothing and says so, so the app can tell the writer. What you type always goes in.

**Markdown can't express all formatting.** For example, `**"one"**two` isn't bold. A formatting command that hits such a limit changes nothing and says so, even if only one of several sections has the problem. Typing always goes in. If it can't have the right formatting, punctuation loses some first, then the typed text, and then as few other letters as possible. A space between two words keeps the formatting that both have, unless that would take symbols inside a word that are only there for the space. For example, bold on the last two words of `*one two* three` gives `*one* ***two* three**`.

Rules that hidden mode needs:

- Typing takes the formatting of the character before the cursor. Links and inline code are exceptions, and typing at either end goes outside them. Typing over a selection takes the formatting of its first letter.
- Finishing `**word**` makes it bold. Undo right after brings the characters back, saved as `\*\*word\**`. A `*` that formats nothing stays as typed. The same goes for italic, strikethrough, inline code, links, images and character codes such as `&amp;`.
- **Code that an edit changes has fences.** If only indentation marked it, the edit writes the block with ``` around it, or with a longer fence if the code has one in it. The same goes for an edit that joins, splits or deletes part of such a block. Undo brings the indentation back. Code that no edit changes keeps its bytes. A line typed in code that would close the block stays text, because the block's own fence gets longer. In faded mode the indentation shows, so it stays.
- **Code stays in its list item, footnote or quote, and every line keeps the indentation it shows.** Many apps strip the spaces from blank lines, so when an edit joins a line to a blank one, the spaces that don't show go in too. Other blank lines stay as they are in the file.
- **Inline code ends at every line break and starts again after it.** Code in a draft can go on over one, until an edit changes that paragraph. A backtick typed on another line than its pair stays text.
- **Typing the symbols of a heading, list or quote and then a space at the start of a paragraph starts one.** The space does it, and one undo brings the symbols back as text. Anywhere else they stay text, and get a backslash where markdown needs one. Faded mode takes them as they are.
- Markdown doesn't allow bold to end in a space. When you type a space in bold text, the space goes after the closing symbols until the next letter arrives.
- If you turn bold on with nothing selected, the editor remembers it and writes nothing until you type. Moving the cursor cancels it.
- **Text typed on a blank line is a paragraph of its own,** in the quote or list item that the line is in. It gets a blank line above and below, also where markdown can do without one, such as beside a heading. Blank lines that are there already count. A heading, list or quote started there by typing its symbols gets the same, except beside a list that it joins. Between two items of a list, a paragraph splits the list. A paragraph in a list item has no blank line between it and the next item, as after Enter.
- **An empty line of a paragraph isn't a blank line, though the source can look the same.** Right after Shift+Enter in a paragraph, or after deleting all the text of one of its lines, what you type goes on in that paragraph. Right after Shift+Enter in a heading or at a scene break, it's a paragraph right below, without a blank line above it. The editor remembers what the line is, and never writes that to the file. Moving the cursor away or a change from outside makes it a blank line. Undo and redo remember it for the places they go back to, except that undoing a change from outside leaves a blank line.
- In faded mode what you type goes in where the cursor is, and nothing else in the source changes, with four exceptions. The first text in an empty list item gets a blank line below it if the next line would otherwise become part of that text. Deleting all the text of a nested item right below text puts a blank line above the item, as described under Tab. A space at the end of bold, italic or struck text goes after its symbols, as above. A letter typed after turning bold on gets symbols around it, or the ones right before the cursor move behind it. If that would take a backslash or change any other text, the letter goes in without them.
- What you type after deleting takes the formatting of the first letter you deleted. If you deleted only spaces, it takes the formatting of the character before the cursor.
- Markdown doesn't show a space at the start of a list item, heading or table cell. When deleting a word leaves one there, it stays in the file and shows again once there's text before it. If the space would change the block, such as by moving a nested list out of its item, it's written as `&#32;` until there's text before it.
- Deleting across blocks joins what's left into the first one, which stays what it is. If nothing is left on the first line, the last block stays what it is instead, and a numbered item takes the number of the first one that went. What was nested in an item that goes is then nested in the one that takes its place, or in nothing. In a quote, the rest of such an item leaves the list and stays in the quote.
- Lines the edit doesn't touch never join or leave a block, except that quotes that end up beside each other can become one.
- An empty item and the text below it are separate lines on screen, so typing in the item keeps them apart with a blank line. The same goes for a line that was part of the item's paragraph until Enter put the cursor in an empty item above it. If you've just deleted the text of the item's first line, typing puts it back in the paragraph.
- **Backspace at the start of a paragraph joins it to the text above in one press.** Delete at the end of one brings up the text below in the same way. The blank line between them goes too. If there are more, each press takes one out until one is left.
- Backspace on an empty paragraph takes it out and puts the cursor at the end of the text above. Delete takes it out and puts the cursor at the start of the text below. The text on its other side stays a paragraph of its own.
- If the cursor is on a blank line that has to stay, such as one above a list that starts at 2 or a heading of several lines, Backspace and Delete only move the cursor to the text above or below. A selection of nothing but that line stays as it is with both keys.
- **Backspace at the start of a block takes its whole marker off in one press.** The next press joins it to the text above.
  - A heading becomes a paragraph.
  - The text of a list item, task or footnote becomes a paragraph one level out, where the item was. Everything below it in the item moves out one level too. The numbers of other items stay as they are in the source. A numbered list that would join another one below it gets `)` after its numbers instead of `.`, or the other way around.
  - The first paragraph of a quote leaves that quote, one level, and the rest stays in it. A later one has no marker of its own, so it joins the paragraph above.
  - A later paragraph of a list item or footnote leaves it, along with what's below it there.
  - An empty item becomes an empty line. The next press takes that out too, and leaves no blank line in a list that had none between its items. The editor remembers that about the line until the cursor moves away. At the end of a list that's outside all the items that end there, because markdown can't have an empty line at the end of an item. Right below the empty first line of another item, its line goes, because markdown ends an item whose first two lines are empty.
- Backspace on an empty line in the middle of a quote or list item removes the line.
- Text never joins code, frontmatter, a table, a scene break, raw HTML or a link definition. Backspace and Delete beside one remove blank lines for as long as both blocks stay what they are, and then do nothing.
- **A selection with only one end in a code block or table takes in all of it.** So does one that goes from one such block to another, with both. It grows as soon as it's made, so the writer sees what the next command will change, and it keeps its direction. In a list item or quote, only the code or table counts, not what it's in. A selection within one block of code or one table stays as it is, and so does one that only touches the edge of it. Hiding the symbols again grows a selection made in faded mode, which has no such rule.
- A block that's selected whole, together with something else, goes away. All the text of one code block selected by itself leaves the block, empty. Deleting from the middle of frontmatter to text below it keeps its symbols. What a selection leaves of a line of raw HTML becomes text, with backslashes where it needs them.
- Typing next to a scene break or a link definition adds a blank line if that's what keeps it from changing. So does deleting all the text of the first list item right under a paragraph, and that blank line stays when you type in the item again. Text typed at a scene break goes on a new line below it.
- A link needs text other than spaces. Without any, the link goes away.
- A heading with a line under it needs text in a list item with a check box. Without any, it becomes an empty item.
- Only text can follow a check box. The text of a quote that Delete brings up to one leaves the quote, and a task that only has code left loses its check box.
- A footnote reference can't be right before a link, because markdown reads `[^1][link](a.md)` as one link. Deleting what's between them does nothing and says so.
- Deleting a footnote leaves the references to it as text, such as `[^1]`.
- Deleting a link definition that's still used makes text of the links that use it, such as `[this]`. A link that the same selection cuts through leaves only its letters, without brackets.
- A link such as `[this]` gets its label written out, as in `[this][this]`, when an edit puts another link right after it.
- An emptied table cell stays a cell. In a row without pipes, it gets them.

**Enter starts a paragraph or a list item, and Shift+Enter a line in the same one.** They are `edit.new_line` and `edit.line_break`. In ordinary text Enter does this in both view modes:

| Where | What Enter does |
| --- | --- |
| Paragraph | Splits it in two, with a blank line between |
| List item | Starts another item. It takes along everything in the item that's below the cursor, nested lists included. A new task isn't checked |
| Start of a list item | Adds an empty item above. In a task that one isn't checked, and the text keeps its check box |
| Empty list item | Leaves the list, one level at a time. If the item has a list in it, Enter adds another item instead |
| Quote | Starts a paragraph in the quote |
| Empty line in a quote | Leaves the quote, and takes its `>` off the blank lines right above and below. In the middle, that splits the quote in two |
| Footnote | Starts a paragraph in the footnote. On an empty one at its end, leaves the footnote |
| Heading | At the start, adds an empty paragraph above. Anywhere else, what's after the cursor becomes a paragraph |
| Table cell | Nothing. At the very end of the table it starts a line below, and at the very start it adds one above |
| Code, frontmatter, raw source | Adds a line ending. At the end of fenced code that ends with two empty lines, leaves the code, as described under the commands for code |

- **Markdown has no empty paragraphs.** While one is empty, it's an empty line with a blank line, or an end of the draft, on either side. Typing in it needs no other change. An empty list item can't have a blank line below it, because markdown would take the text there out of the item. So the blank line goes in along with the first text you type.
- **Backspace right after Enter or Shift+Enter takes it back exactly,** and so does one undo. After an Enter that makes a scene break or code of the symbols above it, or leaves code, Backspace does what the first undo does.
- **Over a selection,** both delete it and then do what they do at that place, in one undo step. In a table they only delete.
- Enter inside bold text, inline code or a link ends it there and starts it again in the new paragraph.
- After Enter past the symbols that end some bold text, which only faded mode can tell from before them, what you type is plain.
- Spaces right after the cursor stay at the end of the line above when the text goes into a new list item. In front of that text they would push out what's nested there. In a paragraph or quote they go along with the text.
- There's no blank line between a list item and the new one. The numbers in the source of the items below stay as they are, because markdown counts from the first one.

**In faded mode, Enter puts something in at the cursor and leaves the rest of the source as it is.** That's a blank line with the marks of the quote, item or footnote that the cursor is in, or the next item's marker. What's after the cursor then starts a line, and markdown reads it from there. So symbols after the cursor stay symbols, where hidden mode writes them as text with backslashes: Enter before `## Two` leaves a heading. If what's after the cursor starts with a list marker of its own, the line gets no second one. The rest of the source changes only where the table above says so: symbols go when you leave a list or quote, what's nested in an item goes along, and formatting that the cursor splits ends and starts again.

In these places, faded mode does something else. Hidden mode has no place for the cursor in some of them, and others are for typing tables and frontmatter by hand:

| Where | What Enter does |
| --- | --- |
| Inside symbols, such as between the two `*` of bold text or in a link's address, and inside an image or a character code | Adds a line ending |
| Right before the marker of a nested item or quote, or the symbols of a heading or table in one | The same as before its text: adds an empty item or paragraph above |
| Right before a scene break, an empty item or the symbols that open some code, in a quote or item | Adds an empty line above in the same quote or item. If they come right after a list marker, adds an empty item |
| Before the symbols that open other code or frontmatter, and inside the line under a table's headings | Adds a line ending |
| In code that only indentation marks | Adds a line with the same indentation |
| After the symbols that close some code or frontmatter | Starts a paragraph below, or another item if the code is in one |
| End of a table's row, or of a line outside code that starts with `\|` | Starts a line right below, with the quote marks or indentation that keep it in the same quote, item or footnote |
| Below a `---` on the draft's first line, or right after it, if nothing above the cursor closes it as frontmatter yet and there's no blank line in between | Adds a line ending |

The first line of a table typed without a pipe at its start looks like any other text, so it needs Shift+Enter.

In faded mode, Shift+Enter only adds a line ending. In hidden mode it does this:

| Where | What Shift+Enter does |
| --- | --- |
| Paragraph | Starts a line in it. On an empty line, adds another empty line |
| Quote, list item, footnote | Starts a line in it, with the quote marks or indentation that keep it there. Pressed twice, what you type next is a second paragraph in the same quote, item or footnote |
| Empty list item, and before the first text of an item that starts on the line below its marker | The same as Enter, because markdown ends an item whose first two lines are empty |
| Heading | Markdown can't have two lines in one. At the start, adds an empty line above. Anywhere else, what's after the cursor becomes a paragraph right below. With all its text selected, the heading stays, empty |
| Scene break | Starts a line below, in the same list item or quote |
| Table cell | The same as Enter |
| Code, frontmatter, raw source | Adds a line ending |

**Tab moves list items in and indents paragraphs, and Shift+Tab does the reverse.** They are `edit.indent` and `edit.outdent`, one undo step per press, in both view modes. An indent is an em space (U+2003) in front of the text, because markdown makes code of a tab or four spaces there. Where there's nothing to do, nothing changes, and the app doesn't say so.

| Where | Tab | Shift+Tab |
| --- | --- | --- |
| List item, with the cursor anywhere in it | Makes it the last item nested in the one above | Puts it right after the item it was nested in. The items below it at its old level are then nested in it |
| First item at its level | Nothing | The same |
| Item that isn't nested | As above | Nothing, also in a quote |
| Start of a paragraph, up to its first character that isn't an indent | Adds an indent | Takes one off |
| Later in a paragraph | Nothing, because a tab there shows as a space in the published post | Nothing |
| Blank line | Starts an indented paragraph, with a blank line above and below | Nothing |
| Empty line of a paragraph, right after Shift+Enter | Nothing | Nothing |
| Code, frontmatter, raw source | Types a tab, also over a selection. In front of raw source nothing, because it would make code of that | Nothing |
| Heading outside a list, table, scene break | Nothing | Nothing |

- **An item moves with everything in it.** One that joins a list gets the kind of marker and the indentation of that list. One that starts a list keeps its own kind, and a number starts at 1. So does what's left of a nested list whose first item moves out. A task keeps its check box, and other items don't get one.
- **An empty item that Tab nests right below text gets a blank line above it,** because markdown takes a marker without text there as more of that text, or as the line under a heading. The line goes along with the first text typed in the item, so it doesn't space out the list. Shift+Tab or Enter before that takes it out too, and so does Shift+Enter in hidden mode. The same goes for such a line that was in the draft already, unless other items of the list have blank lines between them. Deleting all the text of a nested item puts the line back, in both modes. An empty task needs no blank line.
- **A selection moves every item and indents every paragraph that it touches.** An item inside another one that moves goes along once. If one of the items in a list can't move, that whole list stays. A selection inside one paragraph counts only if it touches the start. Tab never deletes selected text outside code.
- If the item can't move because of code marked by indentation, that code gets fences. An item that starts with raw HTML or a link definition doesn't move.
- Backspace at the start of an indented paragraph takes one indent off, also with the cursor in front of it. In faded mode, after symbols such as `**` it takes one of those. Without any left, it does what it does in other paragraphs. If the text would then start a list or heading, it gets a backslash.
- Enter between an indent and its text does the same as at the very start of the paragraph, so the indent stays with the text. The next paragraph isn't indented.
- **An indent belongs to its paragraph.** It goes when the text joins what's above, or becomes a heading or list item. Bold can't start with an indent, so that stays outside the symbols.
- A line with only an indent is a paragraph and not a blank line, because markdown doesn't count an em space as one of its spaces.
- **In hidden mode, typing never makes code of a paragraph with spaces or a tab.** A tab typed as text does the same as the key at the start of a paragraph outside a list or on a blank line, and stays a tab elsewhere. The fourth space in a row at the start turns the four into one indent, which is as wide. In faded mode both stay as typed. Code that's in the draft already stays code.

**A paragraph is plain, a heading or a list item, and any of them can be in a quote.** The commands are `block.heading_1` to `block.heading_6`, `block.bulleted_list`, `block.numbered_list`, `block.task_list`, `block.quote` and `block.paragraph`. They change the paragraph with the cursor or every one in the selection, in both modes, as one undo step. If all of them already have what the command gives, it takes that off.

| Command | What it does |
| --- | --- |
| Heading | Makes a heading, and takes a list item out of its lists. Lines of one paragraph become one line, with a space between |
| List | Makes an item, without the heading if it was one. Several paragraphs become one list without blank lines. An item right below or above a list of the same kind joins it. In a list of the other kind, the whole list at that level changes |
| Task list | Gives the innermost item a check box, and keeps its marker. A paragraph that isn't in a list becomes a bulleted item with one. Taking it off takes the text out of all its lists, as for the other lists. A bulleted task doesn't count as a bulleted list, and the bulleted list command takes off only its box |
| Quote | Puts one quote around everything selected. In a list, that's the outermost items with all that's in them. Taking it off takes off the innermost quote. From the middle of a quote, that splits the quote in two |
| Paragraph | Takes off the heading, or takes the text out of all its lists. It leaves quotes alone |

- What's nested in an item that leaves its list stays a list, and moves out with it.
- The numbers in the source of items that were there already stay as they are.
- On an empty paragraph, the next thing typed is the heading, item or quote.
- Code, tables, frontmatter, raw source, scene breaks and link definitions can't change. A selection skips them. With nothing else selected, or if markdown can't write the result, the command changes nothing and says so.

In hidden mode, a space typed after one of these does the same as the command:

| Typed | Starts |
| --- | --- |
| `#` to `######` | A heading of that level |
| `-`, `*` or `+` | A bulleted list |
| `1.` or `1)` | A numbered list. Any other number stays text, so a paragraph can start with a year |
| `>` | A quote |
| `[ ]`, `[]` or `[x]` | A task, which is done after `[x]`. This also works at the start of a list item without a check box |

That works at the start of a paragraph that isn't a heading or in a list, with or without text after the cursor, and also after an indent. The indent goes, except that a quote keeps it in front of its text. If the symbols are alone on the paragraph's first line, only that line becomes the heading, item or quote, and the lines below stay a paragraph. That's what happens after deleting the text of that line. On a blank line above some text, they start a block of their own. At the start of a later line and in a footnote, the symbols stay text. The list gets the markers of the one it joins, or `-` and `1.`.

`block.toggle_done` ticks the check box of the task with the cursor, or of every task in the selection, and clears them all if they're all ticked. Only the character between the brackets changes, as one undo step, and the selection stays. A nested item without a box counts as the task around it. Where there's no task, it changes nothing and says so.

An indented empty line below a list item is part of that item, so text typed there stays in it. Without the indentation it's below the list, and spaces typed there don't move it into the item. If the text below the line is still in the item, so is the line.

**Links, footnotes, scene breaks and code go in by command.** Each is an undo step of its own, in both modes.

| Command | What it does |
| --- | --- |
| `format.link`, with the address | Makes the selection a link, without the spaces at its ends. Over several paragraphs, the ones that already go there or have no text stay as they are. Part of a link gets the new address, and the rest keeps the old one. With nothing selected, it gives the link at the cursor the address, or puts the address in as a link to itself. Over a definition, the link gets an address of its own |
| `format.unlink` | Takes the links off the selection, or off the link at the cursor, and keeps their text. An address between `<` and `>` stays a link |
| `insert.footnote` | Puts a reference after the selection, with the first number that no footnote in the section has, and its note at the end of the section. The cursor goes in the note |
| `insert.scene_break` | Puts `***` in place of the selection, as a paste of it would, or `---` in a list item whose symbol is a star. If that splits a paragraph, the cursor goes to the start of the text after it |
| `insert.code_block` | Puts code in place of the selection, as a paste would. The code holds the selected markdown as faded mode shows it, so images, addresses and footnote references stay, without empty lines at its end. The cursor goes to the end of the code. In faded mode, symbols beside the selection can start a list or quote once it's gone, or make something else of the code. Then nothing changes |

A link, a footnote or a block that markdown can't write there, such as in code or a table, changes nothing and says so.

In hidden mode, Enter at the end of a paragraph that's only `---`, `***` or `___` makes it a scene break, and one that's only ```` ``` ```` and a word makes it code in that language, with the cursor in it. `---` on the first line or in a list item becomes `***`, because more dashes below would make frontmatter of it, and in an item it would make a heading of the item above. One undo brings the symbols back as text. In faded mode the symbols are what they are.

In hidden mode, Enter at the end of fenced code that ends with two empty lines takes them out and starts an empty line below the code, as other editors do after a third Enter. Backspace in empty fenced code takes the code out and leaves an empty line, unless what's below in the same list item would leave the item.

**Pasted text is read as markdown.** The command is `edit.paste`, with the text as its argument, and works in both modes. Plain text is markdown without symbols, so there's no other command for it. A single line break stays one in the same paragraph, and a blank line starts a paragraph. The symbols in the text become formatting, and stay the ones that the text has unless markdown can't read them in the new place.

| Where | What a paste does |
| --- | --- |
| Empty draft | Gives exactly its text, frontmatter included. With some formatting turned on, a single paragraph gets that. In hidden mode, a lone `-`, `#`, `*`, `+`, `>` or `1.` gets a backslash, because it would vanish from the screen |
| Paragraph | The first pasted paragraph joins the text before the cursor, and the last one the text after it. Any other block stands on its own, with what's before and after the cursor as paragraphs, and with no empty ones |
| Blank line, empty paragraph | The pasted blocks take its place |
| List item, if the paste starts with an item, or is some text and then items | The items go in that list with its kind of marker, or keep their own if they're pasted over all of its items. Text at the start of the paste joins the text before the cursor. They go between the text before the cursor and an item with the text after it. In an empty item they take its place. They keep their nesting and check boxes. On a blank line between two paragraphs of an item, they're a list in that item. What comes after the items in the paste goes right below them, in what the list is in, and then the list goes on |
| List item, quote, footnote | Everything goes in it. A quote pasted in a quote joins that |
| Heading | The first pasted paragraph joins it, with spaces for line breaks. What's after the cursor becomes a paragraph, unless the paste is only one |
| Table cell, inline code | The text goes in on one line, with spaces for line breaks. Inline code pasted inside other inline code becomes part of that, and its backticks go. In a cell its formatting works, and a list marker is text. Several blocks pasted at the edge of inline code go beside it, as if it were other text |
| Code, frontmatter, raw source | The text goes in as it is, with the marks of the quote or item around it. A fence gets longer if the text would close it |

- **Line endings become the draft's.** Indentation that all lines of the text share goes, except in code. In an empty draft it goes only if every line has some.
- **Line breaks at the start and end of the text keep it apart from the text beside it.** They do what they would do in the middle of the paste: a blank line starts a paragraph, and a single line break stays one, or is a space in a heading, a table cell and inline code. The cursor goes after them. Several blank lines count as one. They're left out where the paragraph has no text on that side of the cursor, and beside a pasted heading, list, quote or code, which is apart from the text anyway. Code and an empty draft keep them all.
- A paste of only line breaks does the same if there's text on both sides of the cursor, and nothing otherwise.
- Text joins the formatting and the link around the cursor, as typing does, and keeps its own too. A link pasted in a link splits that one. Paragraphs in the middle of a paste have only their own formatting.
- Half a pair of symbols in the paste stays text in hidden mode. In faded mode it can pair with symbols in the draft. A `-`, `#` or `>` alone is text in both, except in an empty draft in faded mode.
- Code without a closing fence gets one. Code that's marked only by indentation gets fences where it would become part of a list.
- A list pasted above an indented one gets the same indentation, because the one below would nest in it otherwise.
- A paste that starts with a scene break takes the place of an empty item, because a scene break right after `-` would be one with it.
- **Over a selection,** a paste does what it does at the place where a letter typed over that would go. A paste of only spaces does what typing them does. In faded mode, items pasted over whole items leave the ones around them as they are.
- The cursor ends up after the last pasted character, and in faded mode also after the symbols that end the paste's own formatting and link. If the paste ends in a paragraph that joins the text at the cursor, what's typed next has the formatting that it would have had without the paste. If it ends in a block of its own, such as a list, heading, quote or code, what's typed next is plain.
- Frontmatter pasted in a draft that has some text is what markdown makes of it there, such as a scene break and a heading.
- **In faded mode, nothing in the source outside the paste changes,** apart from the symbols of formatting that the paste splits, which end and start again. The exceptions are where only other symbols can give the right blocks, and where text pasted in the same formatting would end that, such as a part of a bold word pasted back into it. Then it does what hidden mode does.
- **A paste is an undo step of its own, and its edits are always labelled as a paste.** If markdown can't write it in that place, nothing changes and the command says so. It never leaves out a part.

**Formatted text from another app becomes markdown first.** Cmd-V takes the HTML that Word, Google Docs and browsers put on the clipboard, or the RTF from Pages and TextEdit, which AppKit turns into HTML. `pliny-doc` makes markdown of it and pastes that with `edit.paste`, so everything above applies. Edit > Paste and Match Style, Cmd-Option-Shift-V, pastes the plain text instead. The conversion is in `pliny-doc` because it's about markdown and needs no system, so the phone can use it too. It reads the HTML with `html5ever`, Servo's parser, which reads broken HTML as browsers do.

- **What carries over:** paragraphs, line breaks, headings, bold, italic, strikethrough, inline code and code, links, bulleted, numbered and nested lists, check boxes, quotes, tables, scene breaks for rules, and footnotes from Word, Google Docs and pages whose notes link back to their references. Bold, italic and strikethrough count when styles give them, as Google Docs and Pages write them. Word's lists are paragraphs with their own styles, and become lists. Two lists in a row get other markers, because markdown would join them.
- **What's left out:** fonts, sizes and colors, scripts and styles, Word's comments and deleted text, the bold that Google Docs puts around everything, spaces that are only for layout, and empty paragraphs. Symbols in the text get backslashes so they stay text. A picture stays only if its address is on the web. Others are left out with their description kept as text, and the window says how many, because a draft can't keep pictures yet.
- **A cell gets one line,** with its paragraphs and items joined by spaces, and a table of one cell is its content. Lists and quotes nest at most eight deep, tables have at most 64 columns, and HTML nested more than 256 deep, longer than 16 MB, or whose tree would take more than 50 times its length in nodes and attributes is pasted as its plain text, and the window says why. These keep a small paste from making a huge one, and html5ever from taking minutes or gigabytes. Each step of the conversion takes time in proportion to the HTML, and the tests count the work rather than time it.
- **The plain text wins** only where the HTML has no formatting and shows source as a code editor does, with `white-space: pre` or a monospace font on its outer block. That's a copy from a markdown or code editor, which colors the symbols. Plain text that only looks like markdown, such as a `#` for a scene break in Word, takes the HTML's formatting, with its symbols kept as text.
- **In code, frontmatter and raw source the plain text goes in,** because a paste goes in as it is there, and the symbols and backslashes of markdown would stay in the text. That's decided by what a paste of the plain text does at that place, so inline code counts where the text becomes part of it, and at its edges only for a single line. A copy without plain text goes in as markdown everywhere.
- **Spaces at the ends are kept** where the copy was part of a paragraph, outside any block, so a word pasted after another stays apart from it.
- A link within the page is a footnote only if its note links back, it reads as a marker such as `1`, `[a]` or `†` or is raised, and its note has no heading. Pasted footnotes get the first free numbers, as `insert.footnote` does, when the paste lands.
- HTML or RTF longer than 32 KB becomes markdown away from the thread that draws the window. A 50,000-word page takes about 15 ms in a release build. The paste then lands where the selection was at Cmd-V, as one undo step, after the pastes before it. Text typed meanwhile comes after it, and the cursor stays where the writer left it. The document keeps the place with its text through every change, undo and redo made meanwhile, from the edits themselves and not from a comparison of the texts. If another app changes the text at the place, the paste is dropped and the window says so.
- Pliny's own copies have only plain text, because GPUI clears the clipboard before it writes.

**Copied text is markdown that stands on its own.** The clipboard gets one string, with line feeds between its lines, so other apps get readable text and a paste in Pliny keeps the formatting.

- In one block it's only the text: part of a bold phrase as bold, part of a link with its address, and text that would start a list or heading on its own with a backslash.
- Over several blocks, each has its marker, the first only if it's selected from its start. Items lose the indentation of the ones they're in.
- Over several sections it's the same, even if there's only one block from each, and a blank line goes between two sections. Code that has no closing symbols gets them, so the next section stays out of it. Indented code or an indented list that would become part of a list above it gets symbols of its own or loses the indentation. In hidden mode, an empty list item or heading isn't copied if nothing but blank lines is selected with it, because it would paste as text.
- A link that has its address from a definition gets it in the copy, unless the definition is copied too.
- A footnote reference stays one, such as `[^1]`, without its note. It works again when it's pasted in the same draft, and is text in one without that note.
- Raw HTML in a paragraph is copied as it is. Alone it can be a block, so a paste joins it to the text before the cursor on that line, and only without such text makes a block of it.
- Part of a table is its cells, with a tab between two of them and a line for each row.
- In faded mode, a selection that starts or ends inside some symbols, code or raw source is copied as it is.
- The copy of the text in one block is read back and compared with what's selected: the text, its formatting, links and footnotes. If it's not the same, the clipboard gets only the words. No draft in the tests gets there.

`edit.cut` deletes the selection as Backspace does, in an undo step of its own. The app puts the copy on the clipboard. A paste right after it gives the same draft, except in these cases, where no text is lost:

- The selection starts in the middle of a list item, quote or heading and ends in another kind of block, or it ends in the middle of one. The cut joins what's left to the block above, so after the paste that's a paragraph, item or heading of its own.
- The selection ends right above a nested item or on a blank line.
- A word pasted between two others in bold gets its own `**` inside the ones there. It looks the same.

**Deleting more than a character** is `edit.delete_word_before`, `edit.delete_word_after` and `edit.delete_to`, whose argument is a byte offset in the section. The editor finds the offset where a row starts, because only it knows the layout. Each does what selecting that text and pressing Backspace does, and is an undo step of its own. A word goes with the spaces and symbols between it and the cursor. Words are split by Unicode's rules, so Japanese goes a few characters at a time. At the edge of a block, a word command joins it to the next one as Backspace and Delete do.

**Unfinished text from an input method isn't in the draft,** so a save doesn't have it. Closing and quitting type it in first. When another app's change comes in, it stays at the cursor.

**Things Pliny doesn't understand** (raw HTML, math, components) show as a source block you can edit. Frontmatter shows as a collapsed Properties strip that opens to its plain text.

**Libraries.** `pulldown-cmark` for parsing and `ropey` 1.6 for storing text, both behind our own types. The command that makes a change, the view, the toolbar and the word count all read one parsed result, and so does work on another thread. A command can parse more than one way to write its edit before it picks one.

**Parsing after a change.** A section's blocks are in groups. A group starts at a block that's in no quote, list or other container, below a blank line. The parser has closed everything above such a place, so what's above and below it reads the same whether or not the other is there. After a change we parse from the group above it down to the first place below it where a group starts both before and after the change. A list or a quote is in one group however long it is, so a change in it parses all of it. The other groups stay as they are, and move along with the text. Each keeps what it looks like in the view too, so the view builds only the new ones.

Three things reach across groups. Links depend on every definition and references on every footnote, so the part is parsed with the ones from the rest of the section around it. If its own definitions or footnotes change, or the change could touch frontmatter, we parse the whole section. The parser also stops reading references once their addresses and titles add up to the length of the text or 100,000 bytes, whichever is larger. In a section that gets that far, every change parses the whole. If a change opens a fence or some raw HTML that takes in the rest of the draft, there is no place to stop, so that parses everything below it.

Tests make random edits and compare the result with that of parsing the whole text, block for block.

**No CRDT.** Pliny never merges prose, and changes made in other apps arrive as whole files, which a CRDT doesn't help with. We'd reconsider only if live collaboration entered the scope.

## Comments and anchors

A comment stores the quoted passage, some text on either side, and its position.

- **While you edit,** each change moves the comment's range. Text typed right at either edge stays outside.
- **After an outside change,** Pliny compares the old and new file, moves the ranges, then checks the quote. If that fails it looks for the exact quote, then a close match. If two places fit equally well, it doesn't guess and lists the comment as detached.
- **Matching uses the visible text,** so making a word bold doesn't detach its comment.

Notes from plugins will use the same anchors, with the plugin named as the author.

We rebuild the prototype's matching rules and their tests. We don't keep its approach to speed, which rebuilt whole-document data on every keystroke and searched the whole document for lookalikes on every save.

## The provenance record

The core keeps a record of how each piece was written. Its design comes in [milestone 2](plan.md#milestone-2-everything-a-draft-needs). These parts are fixed:

- **It's fed by the one edit path.** Every change already says whether it was typed, pasted, a command, a substitution, an input method, undo or an outside change. No other code reports edits.
- **`pliny-doc` stays free of clocks and files.** The core adds the time and writes the record.
- **It's private data,** because it holds deleted text. It never goes in a git repo, and a plugin can't read it without a permission of its own. The design settles whether it travels in a cloud folder with the drafts.
- **Recording never slows typing or blocks a save.** If it can't be written, Pliny says so, and the record shows the gap.
- **It follows text that moves** when sections are split, merged, renamed or put in another order.

## Files

**Drafts** stay ordinary `.md` files where you put them. A piece is one file, or a folder of section files with their order in a [file beside them](#files). Pliny keeps each file's line endings, byte order mark, permissions and extended attributes.

**Opening.** A file that isn't UTF-8 is refused, and Pliny never guesses at its text. Opening and closing a draft without changing it doesn't write the file.

**Saving.** Pliny saves a second after you pause, and Cmd-S saves right away. It doesn't write a file that already has the same text.

- **A save replaces the whole file in one step,** so a crash leaves the old draft or the new one. The new text is written in a temporary folder on the same disk, and nothing else appears beside the draft. Permissions, the group, tags and other extended attributes, access control lists and the creation date stay. If your account can't give a file to its old group, the file gets a new one, and nobody can do more with it than before. A link stays a link, and the file it leads to is saved. If the file has a second name through a hard link, that name keeps the old text.
- **Before it replaces the file, Pliny compares it with what it last saw there,** by its contents and not its date.
- **If a save fails, Pliny says why.** The text stays unsaved, and it tries again after the next pause and on Cmd-S. If the file is gone, only you can have it created again.
- **Closing a tab saves first,** and closing the window or quitting does that for every tab. If a draft can't be saved, Pliny goes to its tab and asks. Closing anyway keeps the text as a copy. No tab goes before all of them are ready, so Cancel at any question leaves every draft open.
- **The window always has a tab.** Closing the only one puts an empty draft in its place. Only closing the window or quitting ends Pliny.
- **Pliny can't refuse when the system quits it,** at a logout or from the Dock. It writes recovery copies of all open drafts before anything else, and then the saves share 200 ms. A copy goes again if its save works.
- **A file is open in one tab at most,** also through a link, or after a rename that only changes capitals or how accents are stored. Opening it again goes to that tab, and another draft can't be saved as that file. The disk decides which names are the same, so `post.md` and `Post.md` can be two files on one that tells them apart. Two hard links are two files, because the first save separates them.
- **A new file gets `.md`** unless its name already ends like a text file, with `.md`, `.markdown`, `.mdown`, `.mkd`, `.mdx`, `.txt` or `.text`. Any other ending can be part of the title, such as "Why I left Next.js". If there's already a file with the longer name, Pliny asks.
- **You can keep typing while a file panel is open,** and saving to the draft's own file goes on. If a command has to wait for the panel, the bottom line says so.

**Recovery.** A crash loses at most two seconds of writing. It can lose more only if another app replaces what Pliny just saved, and Pliny crashes before it has looked at the file again. While there's unsaved text, Pliny starts a recovery copy 1.5 seconds after the first change that the last one doesn't have. That leaves half a second for writing it. There's also one before every save. They go away once the text is in the file.

- Each recovery copy is a new file with a checksum, and the one before goes only when the new one is complete. After a crash, the newest good one counts.
- It holds the draft's path, the text, and a hash of what the file had when Pliny last saw it. That tells whether the file changed since.
- After a crash, Pliny offers the text if the file doesn't have it already. That includes new drafts and ones whose file is gone. If you don't want it, it becomes a copy.
- With text of several drafts, Pliny asks about one after another. Recovered text goes in the tab that has its file, if there is one.
- If a recovery copy can't be written or read, Pliny says so.

**Changes by other apps.** Pliny looks at the files of all open drafts when its window becomes active, and at a file before each save. With nothing unsaved, it first copies the text you had and the new one, and then takes in the new one as an edit that undo can take back. If it can't write those copies, it keeps your text and says why.

If both changed, it asks, and saves nothing until you answer. The recovery copies go on. The version you don't keep becomes a copy. If the other app replaces or deletes its own text before you answer, Pliny has no copy of the earlier one. Pliny also asks if the file was gone and comes back with other text, or if it isn't UTF-8 any more. You can't take in a file that isn't UTF-8, but if you keep your own text, the file's exact bytes become a copy.

**Copies.** Pliny keeps one of each draft as it was when you opened it, until snapshots arrive in [milestone 3](plan.md#milestone-3-projects-and-long-work). It also keeps one of any text that it takes out of the document or the file for another, and of what another app or a recovery brings in, because undo history doesn't last. If such a copy can't be written, nothing is replaced. There's one exception: if the copy from opening can't be written, saving goes on, because your new words matter more. Pliny keeps saying so, and tries again at every save. Copies are ordinary `.md` files, so you can find them in Finder without Pliny. It never deletes one, and it doesn't make one that's the same as the last.

**Pliny's own data:**

```text
<project>/.pliny/                  projects outside git
<app folder>/projects/<id>/        projects inside a git repo, same layout
  project.json                     project id and format version
  changes/                         renames, moves
  files/<file-id>/                 comments, and later sessions
  settings/<number>.settings       whether smart quotes and text replacement are off

<app folder>/
  lock                             held by the Pliny that's open
  plugins/<id>/                    what a plugin keeps for itself
  recovery/<id> <number>.recovery  unsaved text of one draft, the highest number is the newest
  copies/<folder>, <draft> <hash of its path>/
    <draft> <number> (<why>).md    such as "post 3 (when opened).md"
  settings/<number>.settings       the highest number is the newest
  tabs/<number>.tabs               the open tabs, saved the same way
  fonts/<family>/                  Pliny's own fonts, safe to delete
  index.sqlite                     search and the rest of the window's state, safe to delete
```

- **Only one Pliny can be open.** A second one would take the first one's recovery copies for text from a crash, so it says that Pliny is open and quits. The system ends the lock when Pliny quits or is killed.
- **Settings are written as a new file each time,** with a checksum, and older ones go after that. If the newest is damaged or from a newer Pliny, the last good one counts, or else the defaults. Pliny says so and keeps the file it couldn't read. The window's size and position are saved with them, half a second after it stops moving. So are the theme, everything that the View button opens, the folders in the sidebar in their order, and whether the sidebar is hidden. A file from when the sidebar had one folder still loads.
- **Open tabs have files of their own beside the settings,** because they change all the time, and an older Pliny that can't read them should still have its settings. They hold the path of each draft, its view mode, and where the selection and the page were. They never hold text, and a new draft without a file comes back only through its recovery copy. Pliny writes them at most every two seconds and when it closes. If a file can't be opened again, Pliny says so, opens the others and forgets that tab.
- **Only your own account can read what's in the app folder.** A new draft's copies are in `copies/Untitled <hash of its id>/`.
- **Git projects keep only the project's structure in the repo.** Comments, the provenance record, settings and plugin data stay out. `git clean` can delete an ignored `.pliny/` folder, and an employer's repo must never hold data about you. If a project becomes a git repo later, Pliny moves the data out and says so.
- **What reaches your other devices.** A cloud folder carries `.pliny/` along with the drafts. Data in the app folder, including what plugins keep, stays on one device until the git plugin adds the private drafts repo, which can carry it. Recovery files and the index never leave the device.
- **Synced files are written once and never changed.** Each comment, reply, edit or deletion is a new small file with a unique name and a checksum. Two devices never rewrite the same file, and Pliny skips a half-synced one and tries again later. It writes a comment's new anchor only when the passage changed, at most once per stretch of writing.
- **Each draft file has a random id,** kept with its last path and a hash of its contents. If another app renames a file, Pliny matches the hash, then close similarity, then asks.

**A project's structure goes in a file beside its drafts,** in a git repo or not. It's one small, readable file with the order of sections and their synopses, so a novel's order comes along when its repo is cloned. Pliny creates it only when you first arrange something, never for opening a folder. The design at the start of [milestone 3](plan.md#milestone-3-projects-and-long-work) settles its name and format, and what happens when two devices change it at once.

**The app supplies file access.** `pliny-core` reaches files through one interface. For a draft it can read, replace if unchanged, and create if there's nothing yet. It can give a draft or a folder another name in the folder that it's in, and never replaces what has that name, also if that appears at the same moment. A name in other capitals is the same file on a disk that ignores them, and a link gets the name itself. It can create one empty folder inside a folder that's there. That never creates the folders above it, and fails if anything has the name, also a file or a link. It also says whether two paths lead to the same one. It lists one folder at a time, in the system's order of names, without links and what the system hides. In the app folder it can list, read, create and remove. Projects will add moving and deleting. An error says whether the file is gone, read-only, not permitted, changed elsewhere, there already or not text, or whether the disk is full. The iPhone will add "not downloaded yet". iOS controls access to folders, so the core can't open project files directly. Desktop, iPhone and tests each provide their own version. The same goes for the keychain, network and clock.

**A draft's saving state has no clock or threads either.** The app tells it the time and that the text changed. It answers with a piece of work when something is due, and the app runs that in the background while you type on. Only one runs at a time for each draft.

## Desktop app

**GPUI 0.3.0, pinned.** On the Mac, 95% of keystrokes reached the display within 3.4 ms in our GPUI prototype and 25.7 ms in the Tauri one. GPUI is pre-1.0 and has 53 breaking changes waiting for its next release, so we upgrade on purpose. GPUI types stay inside `pliny-editor` and `pliny-app`.

**We tried Apple's text view on the Mac, and stayed with GPUI.** On 2026-12-28 we tested a small Swift window with `NSTextView` over `pliny-doc`. Hidden mode worked, but it took 22 workarounds, and 11 of them rely on behaviour that Apple doesn't document. Tables were the most fragile. In ordinary paragraphs of a 10,000-word draft, 95% of keystrokes took 11 to 14 ms, over the 8 ms limit. GPUI took 3 to 5 ms, though its number leaves out the graphics chip's work. Staying means that we build spellcheck, smart quotes, find and the right-click menu ourselves. The results are in [issue 47](https://github.com/waninggibbon/pliny/issues/47), and the window is in git history at `ae06411`.

**The choice has a checkpoint** in [milestone 2](plan.md#milestone-2-everything-a-draft-needs). If our own text features turn out fragile there, we test Electron before we build the screens for projects. We haven't tested it. It brings its own browser engine, so it wouldn't have the differences between systems that Tauri has.

**GPUI Kit for the window,** wrapped in our own controls: sidebar tree, menus, dialogs, settings, text fields. It requires one exact GPUI version, so it decides when we can upgrade.

**Text layout is our own, behind one interface.** It takes blocks and a width, and returns where to draw each letter, cursor and selection. We compared it with GPUI Kit's `editor_host`, which typed as fast and saved about 240 lines, but left us working out where its rows are and unable to fix what it draws. The interface never assumes that later text is further right, so Arabic and Hebrew can come after v1. The long column lays out only what's on screen or near it.

**Tabs from the start.** A window has one or two panes side by side, and each pane has tabs. A tab is a view of something: a draft now, a PDF preview or a session comparison later. Two tabs on the same draft share one document, so an edit shows in both. Each tab keeps its own cursor, scroll position and view mode. A new tab starts in the mode that was last chosen in any tab. Open tabs come back after a restart. In one pane, a draft has one tab.

**An open draft works without its tab.** It has the text, the editor, the undo history and everything about saving, so it goes on by itself while another tab shows. The window has the tabs, asks the questions, and draws what's around the text.

**Focus mode never changes the editor's size.** The tools lie in front of the page and fade there, and the editor draws text past its own edges where they were. So the text can't move when they come or go.

**The sidebar reads its folders, and changes nothing in them but names and new, empty folders.** It asks the window for a rename, because that's about the drafts in tabs. It creates a folder itself, away from the thread that draws the window, shows it where the field was, and then looks through the folder around it again for the order. It opens drafts the same way as File > Open. It looks through a folder when it's added, and through all of them when the window becomes active, and after a draft gets a new file or its tab closes. Nothing watches them in between. Each folder is looked through by itself, so a slow one doesn't hold up the others.

- **What it lists:** files that end in `.md`, `.markdown`, `.mdown`, `.mkd` or `.mdx`, in a listed folder and the folders inside it, and every one of those folders, also without drafts. `list_drafts` returns one flat list of folders, each with the drafts right inside it. The listed folder is first, and every other one comes after the folder that it's in and before the next one beside that, so the sidebar makes the tree from the order and the paths. A folder that can't be read is in the list with the reason and nothing in it. It leaves out hidden files and folders, `node_modules`, `bower_components`, `__pycache__`, and folders with a `CACHEDIR.TAG`, which build tools put in what they can make again. It doesn't leave out folders by names like `build`, because a writer's folder can have that name.
- **It never follows links,** so it can't leave the folder or go in circles.
- **In each listed folder it stops at 5,000 drafts, 5,000 folders, or 100,000 files and folders of any kind,** and says so. It starts with the folders nearest to the top, so the deepest ones are missing.
- **Names come first, and then the word counts.** All of it happens away from the thread that draws the window. A file is read again only if its number on the disk, its size or the time of its last change is different. A file that isn't text, can't be read or is only in the cloud has no count.
- **An open draft shows the count of its text,** also before that's saved.
- **It draws again only when something in it changes,** so typing doesn't cost more with a large folder.

**Each folder in the sidebar is a project.** A draft belongs to the folder that it's in, and follows that folder's settings. A draft in none of them has no project.

**A rename takes along everything that had the old path.** It runs away from the thread that draws the window, and the field for the name stays until it's done.

- **It waits until no draft in it reads or writes its file.** Then those drafts wait in turn, so no save goes to the old path and autosave can't create the old file again. A file that's still being opened is waited for, and one that's opened in the folder meanwhile opens after the rename.
- **An open draft keeps its text, its unsaved changes, its undo history and its place.** Only its path changes. The file has the same contents under its new name, so the next save finds what it expects and no warning shows.
- **Recovery copies get the new path,** those of open drafts and those from before a crash that haven't been answered. A copy can only be written again after the rename. A crash between the two offers the text for the old path and says that the file is gone, and nothing is lost.
- **The tabs are saved right away,** not two seconds later, so that Pliny opens the right files again.
- **A listed folder is remembered under its new path.** Its settings go with it in `.pliny`, and the ones of a git project move to the new path's place in the app folder.
- **A name that a draft in another tab has is taken,** also if that draft's file is gone, so that two tabs never have one file.
- **Copies stay where they are,** under the name the draft had when they were made.
- **The sidebar gives its rows the new name at once** and keeps which folders are closed, at any depth, and the word counts it has. Then it looks through the folder again for the order.
- **If some of this fails after the rename itself worked,** the bottom line says so. A draft whose recovery copy couldn't be written tries again.

**Themes later, tokens now.** Every color, font, size and spacing comes from a named token in one file, `crates/pliny-theme/src/tokens.rs`. It's a list of Rust constants, so a value that's missing or misspelled stops the build and nothing can fail when Pliny opens. Tests compare the colors with [design.md](design.md#planet-colors) and check their contrast. No view contains a literal color. 0.5 ships a light and a dark theme with accent colors from a planet the user picks, plus settings for font, size, line spacing and column width. The reading fonts are a list in that file too, with a name, a font family and column widths for each. The font files are built into that crate. macOS finds all the weights of a variable font only if it's registered from a file, so Pliny writes the fonts to its app folder and registers them from there, for itself only, before the window opens. If that fails, Pliny says so and the text shows in a font from the system. Each planet is a fixed set of colors in that file, listed in [design.md](design.md#planet-colors). Custom themes can follow without touching the views.

**The planets are drawn from data in the repo,** in `crates/pliny-theme/src/planets.rs`. It gives a color for each drawn pixel. `pliny-app` makes a picture of that in the screen's own pixels, because GPUI blurs a picture that it has to stretch. It keeps each icon, and the last large planet, so typing never draws one again.

**Commands have names.** Menus, shortcuts and the selection bar all run commands by id, such as `format.bold`. Shortcuts live in a data file. Panels register by id too. Plugins will use the same lists.

**What GPUI doesn't provide, we build:**

| Need | Approach |
| --- | --- |
| Spellcheck | System checker on Mac. After v1, the system checker on Windows, and `spellbook` on Linux with an English dictionary included |
| Smart quotes, text replacement | System settings on Mac. After v1, our own rules on Linux and Windows. Saved in the file, with a switch to turn them off per project |
| Pasting formatted text | Our own clipboard layer for HTML and RTF, converted to markdown, as [the document](#the-document) says |
| Right-click menu, find and replace | Ours |
| Checks for repeated words, sentence length and filler | Ours. The Harper grammar checker doesn't cover these the way the scope describes |

`pliny-doc` marks which ranges are prose, so spelling and quotes never touch frontmatter, code or link addresses. Checks run in the background, and Pliny drops results for text that has since changed.

**Known GPUI gaps on the Mac.** VoiceOver focus stops at the window ([gpui#201](https://github.com/zed-industries/gpui/issues/201)), and GPUI can't refuse to quit. The prototype worked around both.

## Phone app

Swift over the same Rust core, connected with UniFFI. GPUI on iOS needed 11 workarounds to match Apple's text editing, and VoiceOver couldn't reach its controls.

**Apple's text view holds the live text on the phone. (test)** Autocorrect, dictation and input methods change it directly, and the core follows. That puts these rules on the core from day one:

- It accepts edits that already happened, and says so if they're based on old text.
- It can take a whole new text and work out what changed, as a recovery path.
- It describes styles as data ("heading 2", "commented"), never as fonts or colors.
- It converts to and from the UTF-16 positions Apple uses.
- Calls made per keystroke are small and never touch files.
- Expected failures are typed errors. A Rust panic would crash the app.
- Slow work can be cancelled, and is safe to repeat after iOS kills the app.

`pliny-ffi` gives a text view one string: the visible text of the current mode, with a line feed between blocks and U+2028 for a line break inside one. Every position it takes or returns is a UTF-16 offset in that string. After a command it says which part of the string and which blocks to replace, so a key press doesn't copy the draft. It keeps the real selection, because several places in the source can look like one on screen.

The phone starts in faded mode, because hiding symbols in Apple's text view is harder.

## After 0.5

**Sessions.** One file per session, holding the full text and which sessions it follows. Two sessions conflict when neither follows the other. Comparing only their starting versions would miss a session that synced halfway.

**Git,** as a plugin. `git2` for automatic drafts in a private repo, which you turn on per project. Publishing uses your installed git, so signing and large files work, and builds the commit without touching your files, staged changes or current branch.

**Import and export.** Rust libraries inside the core: `ooxmlsdk` to read docx, `docx-rs` to write it, `typst` for PDF. The libraries for EPUB and for Scrivener projects aren't chosen. The PDF preview shows the real pages. Reading messy Word files is the main risk, so we try 10 to 20 real ones before committing.

### Plugins

**The core never depends on a plugin.** Pliny builds, passes its tests and is complete with none installed. Git and the tutor live outside the core crates and use the same interface as anyone else's plugin. If one of them needs something, the interface gets it for everybody.

- **They get read-only copies of drafts and plain data,** never GPUI objects, and build their screens from panels and controls Pliny provides.
- **The app grants each capability:** reading drafts, margin notes, panels, commands, project files, background work, the network, the keychain, and private storage.
- **None of them edits a draft.** If a plugin such as git changes a file, Pliny treats that as a change by another app.
- **A plugin that fails can't take Pliny or unsaved text with it.**

Community plugins were going to be JavaScript or TypeScript, with official ones in Rust and built in. One interface for both means choosing how plugins run again. That's listed below.

## Testing

Every change has to show that it didn't break anything, starting with the first line of `pliny-doc`. One command runs every check a merge needs, on your machine or the build machines.

**Everything you can do has a named command.** Menus, shortcuts, plugins and tests all use the same ones, so a test does what a person does. `pliny-cli` runs them on a file and prints the result.

**Most tests are short scripts.** Each gives the text before, a command, and the text after. `⟦ ⟧` marks the selection.

```text
bold part of a list item

- one
- t⟦wo⟧
> format.bold
- one
- t**⟦wo⟧**
> edit.undo
- one
- t⟦wo⟧
```

A script starts with a title and a blank line. Another command can follow the text after, and starts from that text.

| In a script | Means |
| --- | --- |
| `⟦⟧` | the cursor |
| `⟧wo⟦` | a selection made backwards, with the cursor at `⟧` |
| `⟨section⟩` on its own line | a break between two sections |
| `⟨script⟩` on its own line | the start of another script in the same file |
| `⟨cr⟩` at the end of a line | the carriage return of a Windows line ending |
| `⟨U+200D⟩` | any character, by its code |
| `> edit.type "hello"` | five separate key presses |
| `> edit.paste "one⟨U+000A⟩two"` | a paste of two lines |
| `> test.type_at_once "'t"` | one key press that types all of the text, as a dead key or dictation does |
| `> test.select` | the same text follows, with what the writer selects now. In hidden mode, more can end up selected, and the text after the next command shows it |
| `> test.copied "**one**"` | nothing changes. This is what a copy of the selection gives |
| `> test.pause` | the writer pauses |
| `> test.refused` | nothing changes. The command before it, a deletion, some formatting or a paste, said that it can't be done |
| `> test.paste_html "one→<b>one</b>"` | a paste of what another app copied with this HTML, as Cmd-V does. The plain text of the copy comes before the arrow, and without an arrow there is none. An arrow in the HTML is written `&rarr;` |
| `> test.change "outside"` | the text turns into the one that follows, in one change. The quotes can also hold `command`, `substitution` or `input method` |
| `> test.quotes "“”‘’"` | from now on, typing in prose puts in these quotes for straight ones: double and then single, each opening and then closing. Quotes longer than a character go between `\|`, as in `"« \| »\|‹ \| ›"` |
| `> test.replacement "omw→On my way!"` | from now on, the text after the arrow takes the place of the shortcut before it, once a word or a line ends after that in prose, whatever its capitals |

- **Only a dotted name after `> ` is a command,** with or without quoted text after it. Any other `>` line is a markdown quote in the draft. A quote that looks exactly like a command is written with a character code, such as `⟨U+003E⟩ edit.undo`. An unknown command is an error.
- **Script brackets in a draft need character codes too.**
- **The line break before a command, a section break or a script break belongs to the script.** A draft that ends in a line break shows an empty line there.

**Pastes from other apps have fixtures.** `crates/pliny-doc/tests/html` has small HTML files made to look like what Word for Mac, Google Docs, Pages, a blog and Wikipedia put on the clipboard, each beside the markdown it has to give. They have none of the maintainer's writing. A test also feeds the converter random bytes and changed copies of them, and checks that it finishes soon with a text of bounded length.

**Every edit has to work at every place in a fixed set of drafts.** They're in `crates/pliny-cli/tests/drafts`. Each is a few lines long and has one or two features beside plain paragraphs, or something the editor itself leaves behind, such as an empty list item. A folder there is one draft of several sections. `pliny-cli sweep` goes through all of it in both view modes:

- At every place where the cursor can go: a letter, a space, Enter, Shift+Enter, Backspace, Delete, both word deletions, Tab, Shift+Tab, each kind of formatting followed by a letter, a heading, both lists, a quote and a plain paragraph. After each of those, each of them again.
- At the start of every paragraph and on every empty line: `#`, `-`, `1.` and `>`, each typed with a space after it. After each, all of the above.
- After each of the first eight, the cursor moves to every other place in the same block and the ones right above and below, and each of the eight runs there.
- At every place, and over every selection that isn't backwards, nine pastes: a word, a sentence with bold and a link, a line break, a paragraph with blank lines around it, two paragraphs with a link in the last, a heading with a paragraph, a nested list, a quote and code.
- Over every selection: a letter, Enter, Shift+Enter, Backspace, Delete, a cut, Tab, Shift+Tab, each kind of formatting and each of the block commands above. Backwards, a letter, bold and a bulleted list.

After each sequence, undo has to lead back to the exact text and selection, and redo to the text before that. `sweep --part` does one edit at every place, and one over every selection that starts or ends at the edge of a block. In faded mode it also types a letter and then Enter in front of every line. That's what `cargo xtask check` runs. Each failure is cut down to the shortest script that repeats it, and prints with a count of the others that come down to the same one.

`pliny-cli scripts` runs a file or folder of scripts. `pliny-cli random --seed 1 --count 100000` runs more random edits than the check does. `--text` picks the kind of draft: `hard` mixes symbols and unusual characters in any order, and `prose` and `japanese` are ordinary sentences with some formatting, images, lists, tables, code, quotes, footnotes and now and then raw HTML. Those two use the different markers and indentation that other apps write. What's selected in them can run backwards, and in hidden mode it starts and ends where a click could put the cursor, which includes places inside code and tables.

**Every command in a script, a random edit or the sweep is also checked for plain mistakes.** The check compares the text before and after, and fails for these and nothing else:

- **Words that get lost, changed or moved,** or two words away from the edit that become one, or one that becomes two. In hidden mode, everything on screen has to stay the same apart from what's selected and typed, so this also finds symbols that nobody typed. In faded mode the check looks only at letters and digits, because what's typed there can turn any symbol into something else.
- **A cursor in the wrong place after typing, Enter or a deletion.** The text before the cursor has to be what was before the edit, plus what was typed.
- **A letter or digit that changes more than the text it's typed in.** The kind of its block, the block's place in a list or quote, and all other blocks have to stay the same. In hidden mode so do the spaces around it. In faded mode the symbols of the other blocks have to stay too, also when a letter is deleted. That leaves out letters in symbols, code, raw source and tables, which can change what's around them there. In hidden mode, a letter on a blank line has to be a paragraph of its own in the same quote or item, unless the editor remembers the line as part of a paragraph.
- **In hidden mode, any other edit that changes a block it doesn't touch:** its kind, its place in a list, quote or footnote, or where its links and images go. What's below the edit in the same list item can move out of that item along with it. A typed space or tab can't make code of text either.
- **In hidden mode, code that loses or gains spaces or line breaks** other than the ones selected and typed. The cursor also has to stay in the code it was in, unless that has no text left.
- **Enter in faded mode that changes the source away from the cursor,** apart from the symbols that go when it leaves a list or quote, the indentation of what goes along with an item, and a blank line below. It can't add a backslash, fences or a second list marker either, and what's after the cursor has to start a line.
- **Enter in faded mode that changes the kind of a block above or below, or its place in a list, quote or footnote,** unless it leaves a list or quote. The blocks below aren't compared if a marker, fence or other symbols of a block come right after the cursor, because those can take them in.
- **Enter in faded mode that gives another text or cursor than in hidden mode,** where hidden mode follows those rules too. The same goes for the blocks that a letter typed in the new paragraph gives.
- **Enter that leaves a quote but not its `>` on the blank lines beside the cursor.**
- **Typed symbols that turn into formatting and change another block.**
- **Tab or Shift+Tab that does something else than the table above says.** The items that move have to end up exactly one level in or out, and the paragraphs with one indent more or less. All other blocks keep their kind and place, no item is added, a new nested list starts at 1, and the same letters stay selected. The same goes for a tab typed as text where it indents.
- **A block command, or a heading, list or quote started by typing, that gives something else than was asked.** Every selected paragraph with text has to become what was asked.
- **A block command or typed symbol that changes more than blocks.** Every letter stays in order with its formatting, no block joins another or splits, and links go where they went. Items keep their check boxes and whether they're done. Blocks that aren't selected keep their kind, and their place unless a selected one is in the same list. What's nested in an item that leaves its list moves out with it. The same letters stay selected.
- **A paste that isn't there once, whole and in order,** with the cursor right after it. Every other word has to stay. The blocks have to be the ones that markdown makes of the paste alone, joined to the ones around the cursor as the table above says, and all others keep their kind and place. Line breaks at its ends have to keep it apart from the words beside it. The draft's own text keeps its formatting and links, and the paste brings its own. In hidden mode, a pasted paragraph also has the formatting that a typed letter would get. What's typed after a paste has that too, or is plain where the paste ends in a block of its own, and in faded mode it adds no symbols that it can do without. In faded mode, the cursor also has to be after the symbols that end the paste's own formatting and link. New items in a numbered list have the right numbers. Over a selection, all of that is compared with the draft after a deletion. In faded mode the blocks have to be the ones that hidden mode gives, unless symbols beside the cursor start a block of their own.
  - **Not compared:** the formatting and links of a paste that's on screen as its source, as in code.
  - In faded mode and in table cells, neither the draft's formatting and links nor the paste's are compared if the paste has symbols or brackets that are text, or if the paragraph at the cursor had `*`, `_` or `~` that are text before the paste, one of those on each side of the cursor, or `****`. The edit can change which ones markdown pairs. In faded mode, what's typed next isn't compared in such a paragraph either, and neither is its formatting where the paste leaves symbols that are text. Elsewhere, the draft's plain text can still gain formatting or a link, and its other text can change as it does when a letter is typed there.
  - In faded mode, nothing but what's typed next is compared if the cursor is inside some symbols or an empty link, if the symbols beside it start a block of their own, or if a pasted paragraph gives the same source as typing it.
- **A link or Remove Link that changes more than where the selected text goes.** Every letter keeps its formatting, the blocks keep their kind and place, and only the selected text can get the new address or lose its link. At a cursor, a new link adds only the address as its own text.
- **Check Task that changes more than the boxes,** or moves the selection. Only spaces and `x` inside the boxes can change, and no box comes or goes.
- **A scene break, code or footnote put in that isn't what a paste of its markdown gives,** or code that doesn't hold the selected text. Code made of a selection takes its markdown, and goes over the spaces up to any text after the selection on its line. A footnote has to come with a new note at the end and one reference to it, and leave every other letter, link address and image as it was.
- **A deletion of a word or part of a row that isn't the same as selecting that and pressing Backspace.**
- **A cut and a paste of it that lose a letter,** or in hidden mode move one. A cut of a part of one line also has to come back with the same text, blocks, formatting, links, images and footnotes. The formatting isn't compared if the cut had symbols in it and changed how the rest looks, because a paste doesn't undo that. In faded mode that's only compared if the cut left everything else as it was, because it can take half a pair of symbols, and not if it took the symbols that a list item, quote or heading starts with.
- **A copy over several sections that has other blocks than the selection.** The kinds, the lists and quotes they're in, whether items are done, and the text of code have to be the same. That isn't compared if the selection starts or ends in a table, or in faded mode inside some symbols, code or raw source.
- **Formatting that changes any of the text or blocks,** and a command that says no but changes something.
- **An undo or redo that doesn't give back the exact text and selection.**
- **A crash or an error,** or a command that runs for more than five seconds, which could be one that never ends.

It doesn't look at which symbols, blank lines and backslashes the source has, whether formatting ended up exactly where it should, on which side of a space the cursor is, the cursor and selection after formatting, blocks that change in faded mode after Shift+Enter, after Enter in the places where that's meant to differ from hidden mode, or after typing or deleting anything but a letter or digit, or whether a command that said no could have worked. Those are up to the scripts.

In hidden mode, after an edit that touches raw source, frontmatter or a link definition, changes which footnotes there are, or makes raw source of a paragraph, only the words have to stay. Symbols, blocks and the place of the cursor can change, because what's left of the source can mean something else.

**Some edits still go wrong.** The ones that the check finds are listed in `crates/pliny-cli/tests/known-bugs.txt`. Each is a short script whose title says what goes wrong and what should happen, and whose last text is what the editor gives now. The sweep and the random edits that `cargo xtask check` runs pass only if every failure comes down to a script on the list, and every script on it still fails the same way. So a new bug fails the check, and so does a fixed one that's still listed. `pliny-cli sweep --known <file>` goes over the whole sweep the same way.

- In code whose lines are indented less than its symbols, Enter before a space takes out the space. So does deleting what's before the space at the start of a line.
- In code in a quote without a space after its `>`, Enter before a space takes out the space.
- Enter in a list item doesn't always start another one if the item's text goes on with a raw HTML tag on a line of its own. In faded mode, that tag can end up outside the item.
- Enter in a paragraph or list item only adds a line ending if the text has inline code or a link that starts with a line break. In faded mode, Enter at the start of such a link at the top of a draft adds one line above it instead of two.
- In faded mode, Enter in a list item with extra spaces after its marker takes in code below that's indented less than the item's text.
- In faded mode, Enter right before code or a scene break in a list item takes it out of the item if there's nothing else on the marker's line.
- In faded mode, Enter in a list item can change what's below in the item if its text goes on without indentation, or if an empty quote is right below it.
- In faded mode, a letter typed in a table's headings can make a table of lines in a quote if only the line below has a `>`.
- Deleting from above a list item to the empty first line of a quote in it takes the rest of the quote out of the list, and so does typing over that.
- In faded mode, Enter on an empty item right above an empty line of a quote takes that line out.
- Deleting what's between two pieces of code that are marked only by indentation can indent the lower one further.
- Shift+Tab does nothing on an empty item if the one below has extra spaces after its marker, and right below its text a marker that counts as more of that text.
- Editing the line that closes a code block can open the block again when that line has spaces before its symbols.
- Undoing formatting right after it's finished, beside a link with only a space for its text, leaves the link out until the next undo.
- Beside a space written as `&#32;` below a list item, Backspace can bring the next paragraph into the item.
- Tab does nothing in the last of three empty nested items whose markers are at uneven distances.
- Tab over an empty footnote and the paragraph right below it moves the paragraph into the footnote.
- In faded mode, Enter after an unfinished code block in frontmatter without an end adds two lines.
- Text typed on the blank line below an unfinished HTML comment goes in the comment.
- Deleting all the text before an HTML comment in a paragraph makes raw source of the line, without the formatting it had. Blocks pasted right before such a comment are refused.
- A paste is refused right after a check box at the end of a draft without a space after it, unless it's a paragraph without blank lines around it. The same goes for some places in empty items with something indented below them, and in quotes in items with extra spaces. Over the end of a link whose text is on two lines, blocks are refused.
- A list pasted at the start of an item whose text is on the line below its marker is nested in that item.
- In faded mode, blocks pasted in the label of one of two references without a space between them can make the first a link of its own.
- A line break pasted at the start of frontmatter ends it, as Enter does there.
- In faded mode, text typed after a paste beside several bold or italic symbols in a row can have other formatting than without the paste.
- In faded mode, a letter typed before a space at the start of a paragraph in a list item loses formatting that's turned on, also right after a paste that ends there.
- In faded mode, a paragraph with a space before it and a blank line after it, pasted before the text of a list item, takes that text out of the item.
- In faded mode, blocks pasted after a full-width space in bold or italic text leave the text before it without its formatting.
- In faded mode, blocks pasted over all of a paragraph's text between two `~~` go in there as text.
- Text typed after pasting a space over a space, or a line break over a line break, right after bold text is plain instead of bold.
- In faded mode, line breaks at the ends of a paste can get lost at the edge of inline code, and break up indented code that starts an item.

Long runs of random edits still find rare ones that aren't listed.

A bug fix starts with a script that fails. The scripts also describe how the editor behaves, and anyone can read them without knowing Rust.

| Level | What it catches | When it runs |
| --- | --- | --- |
| Scripts on `pliny-doc` | wrong text, cursor or undo | every change |
| Every edit at every place in the fixed drafts | lost words, stray symbols, blocks that change and broken undo, in ordinary drafts and without luck | one edit at each place on every change, all of it with `pliny-cli sweep` |
| Random edits on `pliny-doc` | lost words, stray symbols, blocks that change, broken undo, lost comments. A failure prints a script that repeats it | every change, longer overnight |
| `pliny-core` with pretend files and a pretend clock | lost work after a crash, a half-synced file, a file changed elsewhere | every change |
| `pliny-app` with real files in temporary folders | permissions, tags or links lost in a save, a draft half-written when the process is killed | every change, on a Mac |
| `pliny-editor` and `pliny-app` in GPUI's simulated windows | wrong layout, clicks, tabs and shortcuts. Screenshots compared for a few key screens | every change |
| The iPhone app in the simulator | the phone and the core holding different text, an unreachable folder, a file that hasn't downloaded | every change |
| Self-test in the real app | input methods, VoiceOver, speed | on a real Mac before each merge, on a real iPhone before each release |

- **Real files as test data.** A set of difficult markdown files must always open and save back byte-for-byte.
- **Writing sessions with a crash at every step.** The tests for `pliny-core` play a session and crash before, in the middle of and after each file operation. Then they open the draft again and check that nothing typed more than two seconds earlier is lost, and no other app's text either. They do the same with random sessions, where file operations also fail.
- **Tests never wait on real time or the network.** The app supplies files, clock and network to the core, so tests can supply their own and get the same result every run.
- **Speed is tracked,** and a merge that slows typing past its limit fails. Shared build machines are too uneven for this, which is why it runs on a real Mac.
- **What still needs a person:** dictation, a real screen reader, and whether it feels good to write in.

## Using Zed

Zed's editor is GPL and Pliny is MPL 2.0. Read it for ideas about architecture and implementation, and never copy or translate its code. GPUI and `gpui_sum_tree` are Apache 2.0 and fine to use. Check the license of any other Zed crate first.

## Not decided

- Android
- iPad. 0.5 is designed for the iPhone
- whether 0.5 goes to other people, and how
- the oldest macOS and iOS versions we support
- whether GPUI is good enough on Linux. We check on a real machine before Linux work starts, after v1, because a virtual one won't show graphics or keyboard problems. If GPUI fails there, we reopen the desktop choice then
- how plugins run. The choices are JavaScript in an engine we include, WebAssembly, and a separate process. Decide with the git plugin, which would rather be Rust
- plugins on iOS. Apple restricts apps that download code, so they may have to be built into the iPhone app or stay on the Mac. Check Apple's current rules before the plugin design
- whether git comes with Pliny or is installed separately
- how to sign in to GitHub, before the git plugin
- how to prune provenance, session and comment files as they pile up. The provenance record's design covers its own
