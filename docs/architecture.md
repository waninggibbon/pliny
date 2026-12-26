# Pliny architecture

Status: decisions agreed 2026-12-23, updated 2026-12-24 for the 0.5 release and to focus v1 on the Mac and iPhone. What Pliny does is in [scope.md](scope.md). The order we build it in is in [plan.md](plan.md).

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
```

| Crate | Owns | Must not know about |
| --- | --- | --- |
| `pliny-doc` | text, edits, undo, markdown, view modes, commands, anchors | files, async work, any interface |
| `pliny-core` | projects, pieces, comments, saving, recovery, settings. Later: sessions, git, tutor, profile | GPUI, Swift |
| `pliny-editor` | text layout, drawing, keyboard and input methods, screen reader text | projects, files, comments, the tutor |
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

**All changes go through one path.** A change is a set of edits that apply together, tagged with where it came from: typing, a command, an automatic substitution, an input method, undo, or an outside change. This gives us:

- one undo step for "make these three paragraphs bold"
- a separate undo step for each automatic substitution
- a single place to refuse draft edits from plugins and the tutor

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

Each is tried without blank lines first, then with one above or below what changed. Within the text, only the formatting around the edit is written again, or that of the whole block if that isn't enough. It gets `**`, `*`, `~~` and backticks, whatever was there before. Characters that the parser takes for symbols by mistake get a backslash.

**If nothing gives the plan, formatting goes before words do.** Pliny first puts fences around any indented code beside the edit, because that moves without changing the list items near it, and closes any fence there that's still open. Then it tries again without the formatting and links in the blocks that change, and then lets those blocks become other kinds. In all of these no word is lost, no symbol shows and no other block changes. A deletion across blocks that still doesn't work is done in steps, first what's selected of code and raw source, then the rest without joining the first and last block. If that fails too, a deletion does nothing and says so, so the app can tell the writer. What you type always goes in.

**Markdown can't express all formatting.** For example, `**"one"**two` isn't bold. A formatting command that hits such a limit changes nothing and says so, even if only one of several sections has the problem. Typing always goes in. If it can't have the right formatting, punctuation loses some first, then the typed text, and then as few other letters as possible. A space between two words keeps the formatting that both have, unless that would take symbols inside a word that are only there for the space. For example, bold on the last two words of `*one two* three` gives `*one* ***two* three**`.

Rules that hidden mode needs:

- Typing takes the formatting of the character before the cursor. Links and inline code are exceptions, and typing at either end goes outside them. Typing over a selection takes the formatting of its first letter.
- Finishing `**word**` makes it bold. Undo right after brings the characters back, saved as `\*\*word\**`. A `*` that formats nothing stays as typed. The same goes for italic, strikethrough, inline code, links, images and character codes such as `&amp;`.
- **Code that an edit changes has fences.** If only indentation marked it, the edit writes the block with ``` around it, or with a longer fence if the code has one in it. The same goes for an edit that joins, splits or deletes part of such a block. Undo brings the indentation back. Code that no edit changes keeps its bytes. A line typed in code that would close the block stays text, because the block's own fence gets longer. In faded mode the indentation shows, so it stays.
- **Inline code ends at every line break and starts again after it.** Code in a draft can go on over one, until an edit changes that paragraph. A backtick typed on another line than its pair stays text.
- Symbols that would start a list, heading or quote stay text when typed, and get a backslash. Faded mode takes them as they are.
- Markdown doesn't allow bold to end in a space. When you type a space in bold text, the space goes after the closing symbols until the next letter arrives.
- If you turn bold on with nothing selected, the editor remembers it and writes nothing until you type. Moving the cursor cancels it.
- In faded mode what you type goes in where the cursor is, and nothing else in the source changes, with two exceptions. A space at the end of bold, italic or struck text goes after its symbols, as above. A letter typed after turning bold on gets symbols around it, or the ones right before the cursor move behind it. If that would take a backslash or change any other text, the letter goes in without them.
- What you type after deleting takes the formatting of the first letter you deleted. If you deleted only spaces, it takes the formatting of the character before the cursor.
- Markdown doesn't show a space at the start of a list item, heading or table cell. When deleting a word leaves one there, it stays in the file and shows again once there's text before it. If the space would change the block, such as by moving a nested list out of its item, it's written as `&#32;` until there's text before it.
- Deleting across blocks joins what's left into the first one, which stays what it is. If nothing is left on the first line, the last block stays what it is instead, and a numbered item takes the number of the first one that went. What was nested in an item that goes is then nested in the one that takes its place, or in nothing.
- Lines the edit doesn't touch never join or leave a block, except that text typed on a blank line can join the text beside it, and quotes that end up beside each other can become one.
- An empty item and the text below it are separate lines on screen, so typing in the item keeps them apart with a blank line. The same goes for a line that was part of the item's paragraph until Enter put the cursor in an empty item above it.
- If a blank line has to stay, such as one above a list that starts at 2 or a heading of several lines, Backspace and Delete beside it join the text above and below instead. If those can't be joined, only the cursor moves. The same goes for a selection of nothing but that line, which both keys leave as it is.
- **Backspace at the start of a block takes its whole marker off in one press.** The next press joins it to the text above.
  - A heading becomes a paragraph.
  - The text of a list item, task or footnote becomes a paragraph one level out, where the item was. Everything below it in the item moves out one level too. The numbers of other items stay as they are in the source. A numbered list that would join another one below it gets `)` after its numbers instead of `.`, or the other way around.
  - The first paragraph of a quote leaves that quote, one level, and the rest stays in it. A later one has no marker of its own, so it joins the paragraph above.
  - A later paragraph of a list item or footnote leaves it, along with what's below it there.
  - An empty item becomes an empty line. At the end of a list that's outside all the items that end there, because markdown can't have an empty line at the end of an item. Right below the empty first line of another item, its line goes, because markdown ends an item whose first two lines are empty.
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

**Enter starts a paragraph or a list item, and Shift+Enter a line in the same one.** They are `edit.new_line` and `edit.line_break`. In hidden mode, Enter does this:

| Where | What Enter does |
| --- | --- |
| Paragraph | Splits it in two, with a blank line between |
| List item | Starts another item. It takes along everything in the item that's below the cursor, nested lists included. A new task isn't checked |
| Start of a list item | Adds an empty item above. In a task that one isn't checked, and the text keeps its check box |
| Empty list item | Leaves the list, one level at a time. If the item has a list in it, Enter adds another item instead |
| Quote | Starts a paragraph in the quote |
| Empty line in a quote | Leaves the quote. In the middle, that splits the quote in two |
| Footnote | Starts a paragraph in the footnote. On an empty one at its end, leaves the footnote |
| Heading | At the start, adds an empty paragraph above. Anywhere else, what's after the cursor becomes a paragraph |
| Table cell | Nothing. At the very end of the table it starts a line below, and at the very start it adds one above |
| Code, frontmatter, raw source | Adds a line ending |

- **Markdown has no empty paragraphs.** While one is empty, it's an empty line with a blank line, or an end of the draft, on either side. Typing in it needs no other change.
- **Backspace right after Enter or Shift+Enter takes it back exactly,** and so does one undo.
- **Over a selection,** both delete it and then do what they do at that place, in one undo step. In a table they only delete.
- Enter inside bold text, inline code or a link ends it there and starts it again in the new paragraph.
- There's no blank line between a list item and the new one. The numbers in the source of the items below stay as they are, because markdown counts from the first one.

In hidden mode, Shift+Enter does this:

| Where | What Shift+Enter does |
| --- | --- |
| Paragraph | Starts a line in it. On an empty line, adds another empty line |
| Quote, list item, footnote | Starts a line in it, with the quote marks or indentation that keep it there. Pressed twice, what you type next is a second paragraph in the same quote, item or footnote |
| Empty list item, and before the first text of an item that starts on the line below its marker | The same as Enter, because markdown ends an item whose first two lines are empty |
| Heading | Markdown can't have two lines in one. At the start, adds an empty line above. Anywhere else, what's after the cursor becomes a paragraph right below. With all its text selected, the heading stays, empty |
| Scene break | Starts a line below, in the same list item or quote |
| Table cell | The same as Enter |
| Code, frontmatter, raw source | Adds a line ending |

An indented empty line below a list item is part of that item, so text typed there stays in it. Without the indentation it's below the list, and spaces typed there don't move it into the item.

In faded mode Enter adds one line ending, and starts the new line with the quote marks and list marker of the one before it. A number goes up by one. On a line that has nothing but such symbols, Enter removes the last of them. Shift+Enter only adds the line ending.

**Things Pliny doesn't understand** (raw HTML, math, components) show as a source block you can edit. Frontmatter shows as a collapsed Properties strip that opens to its plain text.

**Libraries.** `pulldown-cmark` for parsing and `ropey` 1.6 for storing text, both behind our own types. At first we parse a whole section after each change. If a 150,000-word project misses the speed limit, we parse only the blocks around the edit, and tests compare that with a full parse.

**No CRDT.** Pliny never merges prose, and changes made in other apps arrive as whole files, which a CRDT doesn't help with. We'd reconsider only if live collaboration entered the scope.

## Comments and anchors

A comment stores the quoted passage, some text on either side, and its position.

- **While you edit,** each change moves the comment's range. Text typed right at either edge stays outside.
- **After an outside change,** Pliny compares the old and new file, moves the ranges, then checks the quote. If that fails it looks for the exact quote, then a close match. If two places fit equally well, it doesn't guess and lists the comment as detached.
- **Matching uses the visible text,** so making a word bold doesn't detach its comment.

Tutor notes will use the same anchors, with the author marked as the tutor.

We rebuild the prototype's matching rules and their tests. We don't keep its approach to speed, which rebuilt whole-document data on every keystroke and searched the whole document for lookalikes on every save.

## Files

**Drafts** stay ordinary `.md` files where you put them. A piece is one file, or a folder of section files whose order Pliny stores in its own data. Pliny keeps each file's line endings, byte order mark, permissions and extended attributes.

**Saving.** Pliny saves about a second after you pause, and Cmd-S saves right away. While you type without pausing, it writes a recovery copy every two seconds to its app folder. It also keeps a copy from when you opened the file, until snapshots arrive with blog publishing. If the file changed on disk and you have no unsaved text, it reloads. If both changed, it asks and keeps both.

**Pliny's own data:**

```text
<project>/.pliny/                  projects outside git
<app folder>/projects/<id>/        projects inside a git repo, same layout
  project.json                     project id and format version
  changes/                         section order, renames, moves
  files/<file-id>/                 comments, and later sessions

<app folder>/
  profile/                         habits, skills, progress
  recovery/
  index.sqlite                     search and window state, safe to delete
```

- **Git projects keep nothing of ours in the repo.** `git clean` can delete an ignored `.pliny/` folder, and an employer's repo must never hold your data. If a project becomes a git repo later, Pliny moves the data out and says so.
- **What reaches your other devices.** A cloud folder carries `.pliny/` along with the drafts. Data in the app folder, including the profile, stays on one device until blog publishing adds the private drafts repo, which can carry it. Recovery files and the index never leave the device.
- **Synced files are written once and never changed.** Each comment, reply, edit or deletion is a new small file with a unique name and a checksum. Two devices never rewrite the same file, and Pliny skips a half-synced one and tries again later. It writes a comment's new anchor only when the passage changed, at most once per stretch of writing.
- **Each draft file has a random id,** kept with its last path and a hash of its contents. If another app renames a file, Pliny matches the hash, then close similarity, then asks.
- **Habits and anything the tutor infers about you go only in the profile,** never in a project.

**The app supplies file access.** `pliny-core` asks for project files through one interface: list, read, write if unchanged, create, move, delete and watch. It expects answers like "not downloaded yet", "permission lost" and "changed elsewhere". iOS controls access to folders, so the core can't open project files directly. Desktop, iPhone and tests each provide their own version. The same goes for the keychain, network and clock.

## Desktop app

**GPUI 0.3.0, pinned.** On the Mac, 95% of keystrokes reached the display within 3.4 ms in our GPUI prototype and 25.7 ms in the Tauri one. GPUI is pre-1.0 and has 53 breaking changes waiting for its next release, so we upgrade on purpose. GPUI types stay inside `pliny-editor` and `pliny-app`.

**GPUI Kit for the window,** wrapped in our own controls: sidebar tree, menus, dialogs, settings, text fields. It requires one exact GPUI version, so it decides when we can upgrade.

**Text layout is our own, behind one interface.** It takes blocks and a width, and returns where to draw each letter, cursor and selection. We compared it with GPUI Kit's `editor_host`, which typed as fast and saved about 240 lines, but left us working out where its rows are and unable to fix what it draws. The interface never assumes that later text is further right, so Arabic and Hebrew can come after v1. The long column lays out only what's on screen or near it.

**Tabs from the start.** A window has one or two panes side by side, and each pane has tabs. A tab is a view of something: a draft now, a PDF preview or a session comparison later. Two tabs on the same draft share one document, so an edit shows in both. Each tab keeps its own cursor, scroll position and view mode. Open tabs come back after a restart.

**Themes later, tokens now.** Every color, font, size and spacing comes from a named token in a data file. No view contains a literal color. 0.5 ships a light and a dark theme with an accent color the user picks, plus settings for font, size, line spacing and column width. Pliny works out every accent shade from one hue and one strength, as described in [design.md](design.md#color). Custom themes can follow without touching the views.

**Commands have names.** Menus, shortcuts and the selection bar all run commands by id, such as `format.bold`. Shortcuts live in a data file. Panels register by id too. Plugins will use the same lists.

**What GPUI doesn't provide, we build:**

| Need | Approach |
| --- | --- |
| Spellcheck | System checker on Mac. After v1, the system checker on Windows, and `spellbook` on Linux with an English dictionary included |
| Smart quotes, text replacement | System settings on Mac. After v1, our own rules on Linux and Windows. Saved in the file, with a switch to turn them off per project |
| Pasting formatted text | Our own clipboard layer for HTML and RTF, converted to markdown |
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

The phone starts in faded mode, because hiding symbols in Apple's text view is harder.

## After 0.5

**Tutor.** Our own small adapters for Anthropic, OpenAI and anything that works like OpenAI's API, which covers local apps such as Ollama. Local models are labeled experimental. Keys go in the system keychain. A note points to a paragraph number plus a short exact quote. Code checks each review against the scope's rule before anything shows. The tutor gets no tools, and treats the draft as data.

**Sessions.** One file per session, holding the full text and which sessions it follows. Two sessions conflict when neither follows the other. Comparing only their starting versions would miss a session that synced halfway.

**Git.** `git2` for automatic drafts in a private repo, which you turn on per project. Publishing uses your installed git, so signing and large files work, and builds the commit without touching your files, staged changes or current branch.

**Import and export.** Rust libraries inside the core: `ooxmlsdk` to read docx, `docx-rs` to write it, `typst` for PDF. The PDF preview shows the real pages. Reading messy Word files is the main risk, so we try 10 to 20 real ones before committing.

**Plugins.** Community plugins are JavaScript or TypeScript and build their interface from panels and controls Pliny provides. They get read-only copies of drafts and plain data, never GPUI objects. The app grants each capability, and none of them edits a draft. Official plugins, git included, are Rust and built in.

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
| `> test.select` | the same text follows, with what the writer selects now. In hidden mode, more can end up selected, and the text after the next command shows it |
| `> test.pause` | the writer pauses |
| `> test.refused` | nothing changes. The command before it, a deletion or some formatting, said that it can't be done |
| `> test.change "outside"` | the text turns into the one that follows, in one change. The quotes can also hold `command`, `substitution` or `input method` |

- **Only a dotted name after `> ` is a command,** with or without quoted text after it. Any other `>` line is a markdown quote in the draft. A quote that looks exactly like a command is written with a character code, such as `⟨U+003E⟩ edit.undo`. An unknown command is an error.
- **Script brackets in a draft need character codes too.**
- **The line break before a command, a section break or a script break belongs to the script.** A draft that ends in a line break shows an empty line there.

**Every edit has to work at every place in a fixed set of drafts.** They're in `crates/pliny-cli/tests/drafts`. Each is a few lines long and has one or two features beside plain paragraphs, or something the editor itself leaves behind, such as an empty list item. A folder there is one draft of several sections. `pliny-cli sweep` goes through all of it in both view modes:

- At every place where the cursor can go: a letter, a space, Enter, Shift+Enter, Backspace, Delete, and each kind of formatting followed by a letter. After each of those, each of them again.
- After each of the first six, the cursor moves to every other place in the same block and the ones right above and below, and each of the six runs there.
- Over every selection: a letter, Enter, Shift+Enter, Backspace, Delete and each kind of formatting. Backwards, a letter and bold.

After each sequence, undo has to lead back to the exact text and selection, and redo to the text before that. `sweep --part` does one edit at every place, and one over every selection that starts or ends at the edge of a block. That's what `cargo xtask check` runs. Each failure is cut down to the shortest script that repeats it, and prints with a count of the others that come down to the same one.

`pliny-cli scripts` runs a file or folder of scripts. `pliny-cli random --seed 1 --count 100000` runs more random edits than the check does. `--text` picks the kind of draft: `hard` mixes symbols and unusual characters in any order, and `prose` and `japanese` are ordinary sentences with some formatting, images, lists, tables, code, quotes, footnotes and now and then raw HTML. Those two use the different markers and indentation that other apps write. What's selected in them can run backwards, and in hidden mode it starts and ends where a click could put the cursor, which includes places inside code and tables.

**Every command in a script or random edit is also checked against what the writer should see.** In hidden mode, no selection may hold only part of a code block or table and something outside it. The check works out the intended words, formatting and blocks from the screen before the command, and parses the result. It fails if a symbol shows up that wasn't there or typed, if a block the edit doesn't touch changes its kind, place, text or formatting, or if a backslash or blank line is added that isn't needed. In the blocks that the edit touches, it doesn't matter which symbols and indentation they have. The source of every other block has to stay exactly the same. Only one that's now in another list item, or right below the edit, can get other indentation, fences around its code and backslashes. A table has to keep its alignment, and a list that the edit doesn't touch or join has to keep the number it starts at. For Enter it works out the new lines from the screen too, and types a letter to see which block it lands in. When some formatting is missing, or a command says no, the check looks for markdown that would have worked by trying symbols in many places. That search doesn't share code with the editor, and finding a better answer is a failure. It gives up after 3,000 tries, so a pass isn't proof for a long stretch of mixed formatting.

The check lets the screen differ from what the writer asked for only in these cases:

- **Faded mode.** The writer edits the source itself, so it has to change only as typed, except for the two cases above and Enter.
- **A tab or four spaces at the start of a paragraph.** Typing them, or the first letter after them, turns it into code, as in other markdown editors.
- **Frontmatter and raw source.** What's typed there is source, and can end the block. If only part of some raw source is deleted, the rest of it can turn into any kind of block, but its characters and the spaces between them have to stay, and it can't get new symbols. The text and blocks around it have to stay as they are.
- **Formatting markdown can't express,** if the search finds nothing better. Punctuation, then the typed text, then other letters can lose some. So can a space, if the only better way has more formatting that ends inside a word and starts again. Spaces at the start or end of some formatting can have it or not.

**Some edits still go wrong.** The ones found in ordinary drafts are listed in `crates/pliny-cli/tests/known-bugs.txt`. Each is a short script whose title gives the cause and what should happen, and whose last text is what the editor gives now. The sweep and the random edits pass only if every failure comes down to a script on the list, and every script on it still fails the same way. So a new bug fails the check, and so does a fixed one that's still listed. The check also fails if the known bugs hit more or fewer places, or other seeds. `pliny-cli sweep --known <file>` goes over the whole sweep. It fails for a new bug too, but only prints how many places the known ones hit.

None of them loses words or breaks undo. In ordinary drafts:

- Spaces typed on a blank line right below a list item bring the line into the item.
- In a footnote that starts with a list, Enter can leave the footnote, or start a paragraph where it should start an item. Backspace sometimes does nothing there.
- Enter in front of raw HTML, such as `one⟦⟧<b>`, only gives a line break if there's more text after the tag. After a selection that takes part of some raw HTML, the rest of it can turn into formatted text.
- Beside a space written as `&#32;`, Enter can give one blank line too many or too few.
- Text typed under a nested item that's indented with a tab can end up in the nested item.
- In a list item or footnote, deleting part of a link definition, or up to the start of another one, can put backslashes in what's left, so links that use it break. Enter in a definition there can add spaces.
- Editing the marker of a footnote that starts with a definition can turn the paragraphs below it into code.
- In a table row with more cells than the header, an edit can move text to another cell.
- Next to loose `*` characters, a deletion can change the formatting of a space or letter beside it.
- Spaces typed at the start of text in a quote can turn it into code without fences.
- In faded mode, a space typed right before closing symbols can end the formatting, a format turned on inside a raw HTML tag is lost, and Enter in a quote inside a list can give the new line the wrong symbols.

The check accepts two more, so they aren't in the file:

- Deleting all of a definition's address makes text of the definition as soon as you type a new one, and its links break. In `[this]: ab⟦⟧`, that's Backspace twice and then a letter.
- Enter on the last line of raw HTML before its closing tag, such as after `hi` in `<div>`, `hi` and `</div>`, gives a line that's outside the HTML once you type in it.

A few entries are places where the check asks for too much, and say so. Drafts of random symbols can still go wrong in ways that aren't listed.

A bug fix starts with a script that fails. The scripts also describe how the editor behaves, and anyone can read them without knowing Rust.

| Level | What it catches | When it runs |
| --- | --- | --- |
| Scripts on `pliny-doc` | wrong text, cursor or undo | every change |
| Every edit at every place in the fixed drafts | the same, in ordinary drafts and without luck | one edit at each place on every change, all of it with `pliny-cli sweep` |
| Random edits on `pliny-doc` | changed bytes, broken undo, lost comments. A failure prints a script that repeats it | every change, longer overnight |
| `pliny-core` with pretend files and a pretend clock | lost work after a crash, a half-synced file, a file changed elsewhere | every change |
| `pliny-editor` and `pliny-app` in GPUI's simulated windows | wrong layout, clicks, tabs and shortcuts. Screenshots compared for a few key screens | every change |
| The iPhone app in the simulator | the phone and the core holding different text, an unreachable folder, a file that hasn't downloaded | every change |
| Self-test in the real app | input methods, VoiceOver, speed | on a real Mac before each merge, on a real iPhone before each release |

- **Real files as test data.** A set of difficult markdown files must always open and save back byte-for-byte.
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
- how to sign in to GitHub, before blog publishing
- how to prune session and comment files as they pile up, before blog publishing
