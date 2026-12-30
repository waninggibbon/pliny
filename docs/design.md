# Pliny design direction

Status: direction chosen 2026-12-24 after comparing nine mock-ups. Planet colors added 2026-12-27. What Pliny does is in [scope.md](scope.md), and how it's built is in [architecture.md](architecture.md).

Four things are decided:

- Pliny looks and works like a clean, modern word processor.
- Dark mode is black and grayscale, with no tint.
- The accent color is the user's choice, from a set of planets. Earth is the default.
- Pixel-art planets are the one decorative touch. The rest of the window is plain.

The rest of this page describes how the chosen mock-up does it. Treat that as the starting point for building, and change it when using the real app shows something better.

## Principles

- **Someone who knows Word or Google Docs can find everything without help.** Someone who knows the shortcuts never needs the mouse.
- **Tools are quiet until needed.** Common ones stay visible. The rest are one or two steps away, with plain names.
- **Revising with the notes open is the main job.** You can edit the draft while a review is showing, and notes never push the text around.
- **Color is for the planet and the people.** The interface is grey in light and dark. The accent marks the tutor and the main action, and the writer's color marks the cursor and selection. Only Terra uses two different colors for these.
- **Progress and Practice can have more personality.** You visit them, and don't work in them for hours.

## The window

| Area | What's in it |
| --- | --- |
| Sidebar | Drafts with their sections and word counts, published pieces, notes and research. Progress and Practice sit near the bottom, with the planet rising below them. |
| Top row | Tabs, search, focus mode, View, Export |
| Toolbar | Paragraph style, bold, italic, strikethrough, link, lists, Insert, Comment, undo and redo |
| Draft | One continuous column. Note markers sit in the right margin. |
| Side panel | Review, Comments, Checks, Outline or Snapshots, one at a time. "Ask for a review" is always above it. |
| Bottom row | Word count and target, sentence lengths, session name, saved state, the last problem |

This is the v1 window. 0.5 has no Progress, Practice, Export, Review, Checks, Snapshots, session name or "Ask for a review", and shows nothing in their place.

The sidebar and side panel both collapse. Research opens in a second pane beside the draft, and the sidebar closes to make room when the window is narrow.

**The sidebar lists folders.** The Add Folder… button below the list puts one below the others, and so does File > Add Folder…. The panel it opens can make a new one. Each folder has a row with its name, then its own drafts, and then the folders right inside it, sorted by name as in Finder. Each of those opens to its own drafts and then its folders in the same way, to any depth, one step further in for each. A folder shows also when it's empty or only holds folders, and an empty one has no arrow. Every folder is open until you close it. Closing one hides everything in it, and opening it brings back what was open inside. That isn't kept when Pliny quits. A button on the folder's row takes it out of the sidebar and leaves its files and open tabs alone. It shows under the mouse and on the highlighted row, where Delete does the same. No draft shows twice. Adding a folder that's listed, or one inside a listed folder, only opens the folders around it and goes to its row, and a folder around listed ones takes their place. The draft that shows is bold and can take two lines, and the others end in an ellipsis. If it's in none of the folders, it's above the list. Without a folder that can be read, the button is above the list instead, and larger. If a folder can't be read, it says why below its name, and the others still show.

**The arrow keys move through the rows as through a tree.** Up and Down go over the rows that show. Right opens a closed folder or draft, and on an open one goes to the first row in it. Left closes an open one, and on anything else goes to the row that it's in. Screen readers get each row's depth and whether it's open.

**A folder is made in the sidebar.** The row of a folder that can be read has a New Folder button with the plus, under the mouse and on the highlighted row, where ⇧⌘N does the same. It opens the folder and puts a row with an empty field below the folder's drafts, above its folders. Enter makes the folder there and highlights it, and then it goes where its name puts it. Esc makes nothing, and so does leaving the field without a name. Leaving it with a name that can be one makes the folder. The rules for a name are the ones for renaming, and the field says the same things below it. The icon set has no folder, so the button has the plus that New draft and Add Folder… have too.

**A draft or a folder gets another name in the sidebar.** A button on its row puts a field in place of the name, with all of the name selected. So does F2 on the highlighted row, and File > Rename… for the draft that shows, which opens the sidebar if it's hidden. The button shows under the mouse and on the highlighted row, and takes no room from the other names. A draft's field leaves out the markdown ending, which the draft keeps unless you type one. A folder's field has its own name at any depth, and what's open or closed inside it stays so. Enter renames, and Esc puts the old name back. Leaving the field renames too, as in Finder, if the name is new and can be one. Otherwise it only closes. A click somewhere else in the sidebar does its own work first, and then the field closes. Going to another app leaves it open. After Enter or Esc the keys go to the rows again, with the row highlighted wherever its name puts it now. A name can't be empty, have a slash in it, start with a dot or belong to something else in the folder. The field then stays open and says why below it. A draft without a file can't be renamed, and neither can a section.

**The draft that shows has its sections below it,** one for each heading, and "Opening" for the text before the first. If the first heading has nothing before it and no other heading is on its level or above, it's the draft's title and doesn't get a section. Its words count in "Opening". A draft with only one part shows none. A small square in the writer's color marks the section with the cursor. A click goes to the start of a section.

**The sidebar is beside the draft only if that leaves the draft 480 px.** In a narrower window it's closed. Its button then lays it over the text until you choose something, click outside it or press Esc. That doesn't change whether it's open in a wide window.

**If another app changed the draft's file too,** a bar above the draft asks which text to keep. It never stops the writer from typing. F6 goes from the text to its buttons, then to the toolbar, to the sidebar if it shows, to the View button, and back to the text. From a sidebar that lies over the text it goes straight back.

**Tabs** show the file name without `.md`. Two drafts with the same name also show their folders. New always opens another tab with an empty draft, called Untitled, Untitled 2 and so on. Opening a file from a draft that nobody has done anything in takes its place. The tab in front is filled and has a close button, and the others get one under the mouse. A draft that isn't safe, or that another app changed too, has a warning sign on its tab, and the tooltip says why. Tabs get narrower before a menu with all of them appears beside them. If two don't fit beside that menu, only the tab in front shows, and the Focus and View buttons are icons. The rest of the row always has space to move the window by.

**The View button opens every setting for how the text looks:** font, size, line spacing, column width, markdown symbols, appearance and planet. A line at the top says that they don't change the file. Each one applies at once, and the row that the cursor is on, or else the first row on screen, stays where it is. Tab goes from one setting to the next, the arrows choose, and Esc goes back to the text.

**The toolbar holds only what markdown can store.** View settings are kept apart from it, behind the View button. The style button says Heading 1 for a heading in a quote, and Quote for a list in one. Lists have buttons of their own.

**Selecting text** shows a small bar with bold, italic, link and Comment.

**Focus mode** hides everything but the text. The Focus button and the View menu turn it on and off, and Esc leaves. The sidebar goes, so the column moves to the middle of the window. Nothing else moves the text, and the row with the cursor stays at the same height. While the tools are hidden, text shows in their place.

- **Moving the mouse, F6 or changing tabs brings the tools back.** So does holding Command, Control or Option by itself for a moment. A shortcut doesn't, and neither does Shift, or a mouse that shakes a little.
- **Tab only indents,** as it does outside focus mode. A writer in a list presses it often, and the tools would keep flashing.
- **Typing hides the tools,** wherever the mouse is. They also go after a few seconds. An open menu, the mouse over the tools, a tool with the keyboard focus or a screen reader keeps them there until the writer types.
- **They fade,** unless the Mac's Reduce Motion setting is on.
- **A problem or a conflict always shows,** also while the writer types. The tabs and their warning signs are hidden, so the bottom row also names other drafts with a problem.
- **Showing the sidebar leaves focus mode.**
- **Pliny never opens in focus mode.** A window with only text in it wouldn't say how to get the rest back. Focus mode is separate from the Mac's full screen.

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

Buttons that are on, pressed or under the mouse get a sheer black in light mode and a sheer white in dark mode, over whatever they're on.

In dark mode the writing area is the darkest part of the window, and tools get lighter the closer they are to you. Text is off-white, because pure white on black is tiring to read for an hour.

**Planets.** The user picks one of eight. Each has its own set of colors for light and dark, listed at the end of this page. There is no custom color.

| Planet | Color |
| --- | --- |
| Terra | Blue and green |
| Mars | Rusty red |
| Jupiter | Orange |
| Saturn | Gold |
| Uranus | Pale cyan |
| Neptune | Deep blue |
| Pluto | Rose |
| Luna | None |

- The accent colors the tutor, the main action, and the large banners in Progress and Practice.
- The writer's color is for the cursor, selected text and the marker beside the current section.
- On Terra the accent is blue, for sea, and the writer's color is green, for land. A Sea or Land setting swaps them. Every other planet uses one hue for both.
- Jupiter, Saturn and Uranus get bright fills with dark text in light mode, because darker versions look brown or dull.
- Luna has no color, so it shows whether the interface works without any.
- Find highlights are grey, and the current match is inverted, so they never look like a tutor passage.
- Text needs a contrast of at least 4.5:1 and markers at least 3:1, for every planet in both themes. This should be an automatic test.

**Spelling.** A misspelled word has a wavy red line under it, `#ff3b30` in light mode and `#ff453a` in dark, with every planet. These are the Mac's own reds.

**Appearance** is Light, Dark or Match system.

## Pixel planets

| Where | What it does |
| --- | --- |
| Top of the sidebar | Shows the chosen planet. Clicking it opens the planet picker. |
| Planet picker | One icon for each planet, with its name |
| Foot of the sidebar | The top of the planet, brightest at its edge and darker below. It's hidden when the window is 720 px high or less, so it never crowds the list of drafts. It turns slowly, once in six minutes, while Pliny's window is in front. With the Mac's Reduce Motion setting on it stands still. |
| Beside the word count | Fills from a crescent to a full planet as the draft nears its word target. The count is always written next to it. |
| Progress and Practice | The whole planet, large, on the banner |

- Icons are drawn on a 16 by 16 grid. Large planets use bigger pixels and dithered shading.
- Every drawn pixel covers a whole number of screen pixels, so edges stay sharp.
- In light mode the planet at the foot of the sidebar has a thin darker edge, because pale planets fade into the grey. Pale pixels at the edge of an icon are darker there too.
- Every drawn pixel covers a whole number of the screen's pixels, so that none of them blurs.
- The planets are decoration to a screen reader. The button and the word count carry the meaning.

## Type

- **Interface:** Schibsted Grotesk
- **Reading:** Source Serif 4 by default, Atkinson Hyperlegible Next for clarity, or Courier Prime for a typewriter feel
- **Draft text:** 19 px with a line height of 1.62, in a column of about 65 characters. Size, line spacing and column width are view settings. The size goes from 15 to 26 px, and headings, quotes and code grow with it. The other two have three steps each. The columns hold about 55, 65 and 75 characters in every font, so each font has its own widths.

All four are open fonts under the SIL Open Font License, built into the app from `crates/pliny-theme/fonts/`.

Source Serif comes as five files with fixed shapes, the ones that Adobe draws for small text ("SmText"). Its variable font has shapes that change with the size of the text, as Literata's does. GPUI 0.3.0 draws a new letter in such a font about 50 times slower, which puts typing over its limit and stops the window for a third of a second at each change of size. The five files are regular, semibold, bold, italic and bold italic. Italic words in a level 1 or 2 heading show in bold italic, because there is no semibold italic among them.

The draft never joins letters such as "fi" into one shape, because the cursor has no place inside it.

## Phone

The phone uses the same greys, accent and reading faces. It has three main screens: drafting, reading a note with its passage above it, and catching an idea by typing or speaking. 0.5 has drafting, and uses the note screen for your own comments. Tutor notes and idea capture come later.

## Not settled

- **Focus mode on the planet's surface.** A mock-up put the planet's horizon along the bottom in focus mode, with the tools in a bar over it. It isn't part of the chosen direction for now.
- **What the tutor sees when you edit a passage it marked.** The mock-up keeps the old wording beside the note, and nothing is sent.
- **Outline, sentence lengths and command search** came from the mock-up and aren't in the plan's milestones yet.

## Planet colors

These are copied from the mock-up, because the mock-ups aren't kept in this repo. "Text", "Line", "Tint" and "Fill" are the accent. "Cursor" also colors the marker beside the current section. "Banner" is the large area in Progress and Practice.

### Light

| Planet | Text | Strong text | Line | Tint | Fill | Fill, hover | On fill |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Terra, sea | `#0067a9` | `#095083` | `#268bd9` | `#e3f0fd` | `#0067a9` | `#00538a` | `#ffffff` |
| Terra, land | `#00783b` | `#0a5d2e` | `#299e57` | `#dff5e4` | `#007137` | `#005a2b` | `#ffffff` |
| Mars | `#ae300c` | `#87270e` | `#df4f2b` | `#fceae5` | `#c63810` | `#a52d0b` | `#ffffff` |
| Jupiter | `#90511e` | `#703f1a` | `#bc713a` | `#fbebe1` | `#f49248` | `#da7d34` | `#141414` |
| Saturn | `#796017` | `#5e4a15` | `#a08234` | `#fbedcd` | `#fbca47` | `#e1b435` | `#141414` |
| Uranus | `#2a6e7a` | `#22555f` | `#4793a1` | `#daf4fa` | `#57d1e7` | `#4cb9cd` | `#141414` |
| Neptune | `#2949ea` | `#1a2ec8` | `#5b7fe5` | `#e9eefb` | `#2137e8` | `#1725c2` | `#ffffff` |
| Pluto | `#ab275c` | `#852147` | `#dd457d` | `#fbe9ed` | `#c32d69` | `#a22456` | `#ffffff` |
| Luna | `#2e2e2e` | `#242424` | `#696969` | `#e8e8e8` | `#262626` | `#161616` | `#ffffff` |

| Planet | Cursor | Selection | Banner | Banner text | Banner strong text |
| --- | --- | --- | --- | --- | --- |
| Terra, sea | `#00a149` | `#b8eec2` | `#004f89` | `#d2e0ef` | `#ffffff` |
| Terra, land | `#008be2` | `#d2e0ed` | `#00542b` | `#b1f0c4` | `#ffffff` |
| Mars | `#c63810` | `#edd9d4` | `#a2280a` | `#eed9d3` | `#ffffff` |
| Jupiter | `#c16e2c` | `#ebdad0` | `#e49753` | `#492e17` | `#141414` |
| Saturn | `#a38123` | `#ebddba` | `#f0cd74` | `#403415` | `#141414` |
| Uranus | `#3b94a4` | `#c8e4ea` | `#81d3e2` | `#1d3b40` | `#141414` |
| Neptune | `#2137e8` | `#d8deeb` | `#1825a0` | `#d8deec` | `#ffffff` |
| Pluto | `#c32d69` | `#ebd8dd` | `#7d1947` | `#edd8de` | `#ffffff` |
| Luna | `#262626` | `#d1d1d1` | `#262626` | `#dedede` | `#ffffff` |

### Dark

| Planet | Text | Strong text | Line | Tint | Fill | Fill, hover | On fill |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Terra, sea | `#87c1f5` | `#b8d8f7` | `#2e85cb` | `#102b41` | `#5db2fb` | `#9acaf6` | `#141414` |
| Terra, land | `#4bda80` | `#63f696` | `#319656` | `#12301c` | `#25cb6d` | `#4fe586` | `#141414` |
| Mars | `#f3a38f` | `#f5c8bd` | `#d25030` | `#441a10` | `#f8866a` | `#f5b1a0` | `#141414` |
| Jupiter | `#eea97a` | `#f2cbb2` | `#b16d3c` | `#392313` | `#f1944f` | `#f0b68f` | `#141414` |
| Saturn | `#dcb654` | `#f3d07a` | `#987d37` | `#312812` | `#f8cb52` | `#f8dfa2` | `#141414` |
| Uranus | `#6ccbde` | `#9ce1f0` | `#488c99` | `#182d31` | `#5fd0e5` | `#85deef` | `#141414` |
| Neptune | `#a4baed` | `#c7d4f2` | `#5679de` | `#102160` | `#8ca9f0` | `#b1c4f0` | `#141414` |
| Pluto | `#eea1b6` | `#f2c7d1` | `#cf4778` | `#431826` | `#f183a4` | `#f0afc0` | `#141414` |
| Luna | `#e4e4e4` | `#eeeeee` | `#8c8c8c` | `#2e2e2e` | `#e4e4e4` | `#eeeeee` | `#141414` |

| Planet | Cursor | Selection | Banner | Banner text | Banner strong text |
| --- | --- | --- | --- | --- | --- |
| Terra, sea | `#34c264` | `#1e4e2b` | `#0a2843` | `#b6cde5` | `#ffffff` |
| Terra, land | `#53abf6` | `#1c4568` | `#0b2e19` | `#92dfab` | `#ffffff` |
| Mars | `#f47e61` | `#6c2c1c` | `#44150a` | `#e5c1b9` | `#ffffff` |
| Jupiter | `#e58b48` | `#5b3921` | `#36210e` | `#e2c4ad` | `#ffffff` |
| Saturn | `#c4a041` | `#4e411f` | `#2f250d` | `#e0c890` | `#ffffff` |
| Uranus | `#58b4c6` | `#27484f` | `#132b2f` | `#9ed6e0` | `#ffffff` |
| Neptune | `#85a2eb` | `#1c3499` | `#0e1b62` | `#c1cae1` | `#ffffff` |
| Pluto | `#ed7b9d` | `#6b283e` | `#421326` | `#e2c0ca` | `#ffffff` |
| Luna | `#d4d4d4` | `#424242` | `#262626` | `#cacaca` | `#ffffff` |
