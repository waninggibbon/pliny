# Pliny build plan

Status: written 2026-12-23 from agreed decisions, updated 2026-12-24 to make the editor its own release and to focus v1 on the Mac and iPhone. The design is in [architecture.md](architecture.md).

| Version | What it is |
| --- | --- |
| **0.5** | The text editor, on Mac and iPhone. No tutor and no AI. |
| **v1** | The tutor, blog publishing, learning over time, and wider reach |

Both are for the Mac and the iPhone. Finished Linux and Windows versions come after v1.

This page plans 0.5 in detail. Tutor work starts once 0.5 is finished and the maintainer writes in it daily.

## What 0.5 leaves out

- the tutor, briefs, reviews and on-device writing checks
- sessions, snapshots, and saving or publishing with git
- habits, skills, practice and progress
- import and export, beyond pasting from other apps
- plugins
- finished Linux and Windows versions. Pull requests don't check them, so either one can stop building without anyone noticing.

Unfinished features don't appear in the app, not even as disabled buttons.

## What "feels great" means

0.5 isn't finished until all of these hold. The typing and scrolling limits are for the Mac. The iPhone test measures both on a real phone and sets the phone's limits. The rest apply to both.

| Check | Limit |
| --- | --- |
| Typing in a 10,000-word draft | 95% of keystrokes appear within 8 ms |
| Typing in a 150,000-word project | 95% within 16 ms |
| Scrolling | Keeps up with a 120 Hz display |
| Text position | Never shifts unless you changed the text |
| Crash | Loses at most two seconds of writing |
| Opening and saving with no edits | Byte-for-byte identical |
| Writing feel | The maintainer writes in it for a week and wants to keep going |

## How the work runs

- **Checks grow with the code.** Every pull request adds the tests for what it changes, and nothing merges until every check passes. No milestone has a "write the tests" step.
- **This page says what we're building and when it's done.** GitHub issues track progress, with one GitHub milestone for the setup and tests and one for each milestone below. An issue covers one pull request and names the checks it adds.
- **We write issues only for the current step,** because the three tests may change what follows.
- **One change to `pliny-doc` at a time.** Nearly everything there goes through the same edit path. Work in separate crates can overlap.

## First, the project and its checks

Before any feature code:

- the crates, with the dependency rules from [the architecture](architecture.md#shape) checked automatically
- one command that runs every check a merge needs: formatting, lints, tests, dependency rules and licenses. The lints reject code that can panic, as [AGENTS.md](../AGENTS.md) requires
- the same command on a Mac for every pull request
- an empty GPUI window that opens in a test
- a check that `pliny-doc` and `pliny-editor` build and run without the rest of Pliny

**Done when** a deliberate mistake of each kind fails the command and the pull request, and `main` accepts only changes that pass.

## Then, three tests

Each answers one question before we build on the answer. The layout test needs the view modes from the editing test, then runs alongside the rest of it. The iPhone test uses the result of the editing test.

### 1. Editing: can hidden markdown work?

Build the text, edits, undo, view modes and commands in `pliny-doc`, with no window. Build `pliny-cli` and the [test scripts](architecture.md#testing) alongside it, and write each hard case as a script before the code that handles it:

- Enter, Backspace and Tab in nested lists, quotes and headings
- bold across three paragraphs where one is already partly bold
- typing at both ends of bold text, a link and inline code
- spaces at the end of bold text
- finishing `**word**`, then undoing it
- editing one table cell, and adding a column
- pasting formatted text into the middle of a list
- a selection that crosses two sections

**Passes if** every script passes, and so does every command at every place in a fixed set of ordinary drafts, over every selection, and one after another. No failure loses or changes words, and undo always gives back the exact text. Each failure is a bug, so it's fixed or goes on a [list of known bugs](../crates/pliny-cli/tests/known-bugs.txt) that the maintainer accepts. Random commands help find more bugs, but there's no failure rate to meet. Changes that a word processor or markdown editor would make by itself aren't failures, and neither is a misspelled word that autocorrect fixes while it's on.

**If it fails** because special cases keep multiplying, we stop and decide whether faded mode becomes the default, with typing saved exactly as typed.

**Also measure** parsing, commands and undo on 150,000 words, both as one file and as 40 sections. These measurements stay on as the first speed checks.

### 2. Layout: our own, or GPUI Kit's `editor_host`?

Build the same small window twice over the same document. Show headings, a list, a table, an image and a footnote, in both view modes.

**Compare** typing speed, cursor movement up and down across mixed sizes, selection across blocks, Japanese input, what VoiceOver reads, what right-to-left text would need, and how much code we'd own. `editor_host` says it isn't a complete way to move the cursor, so we count what we'd have to add.

**Use `editor_host` if** it meets the speed limits and works in both modes without changing its code. Otherwise we write our own, starting from what the prototype taught us.

The typing and input method measurements become the self-test that runs on a real Mac before each merge.

### 3. iPhone: does the core's interface suit Apple's text view?

Put Apple's text view over `pliny-doc` on a real iPhone, with a 10,000-word draft and a 50,000-word one, in faded mode with one comment. Try autocorrect, predictive text, Japanese input, dictation, undo, and tapping right after a fast scroll. Open the draft from iCloud Drive, edit it on the Mac while the phone has it open, and see what the phone is told.

**Passes if** the phone and the core always hold the same text, the comment stays on its passage, and neither device's edits disappear.

**If it fails,** we change the core's interface now, while little depends on it. This needs the maintainer's iPhone.

The Swift interface from this test stays in the repo. It builds and runs its tests on every change from then on, so desktop work can't break the phone unnoticed.

## Building 0.5

Milestones 1 to 3 are on the Mac, milestone 4 is the iPhone app, milestone 5 returns to the Mac, and milestone 6 covers both. Each milestone ends with something you can use and its tests passing. Every new feature arrives with its command, its scripts and, if it draws something new, a screenshot test.

### Milestone 1: a window you can write in

- tabs, opening files, and restoring tabs after a restart
- hidden and faded modes with the shortcut to switch
- headings, bold, italic, strikethrough, inline code
- autosave, recovery after a crash, and changes made by other apps
- light and dark themes and the accent color, all from tokens
- the self-test and speed checks, moved from the layout test's window to the real app

**Done when** a real post can be opened, edited and saved, only the edited words change in the file, and killing the app mid-sentence loses at most two seconds.

### Milestone 2: everything a draft needs

- lists, quotes, links, images, footnotes, scene breaks, code blocks
- tables that display properly, edited as source for now
- the Properties strip, and source blocks for anything Pliny doesn't understand
- the selection bar, right-click menu and shortcuts like `# ` and `- `
- spellcheck, smart quotes and text replacement
- pasting from Word, Google Docs and web pages
- find and replace

**Done when** every markdown file in the maintainer's blog opens, displays sensibly and saves back unchanged.

### Milestone 3: a place to work

- project sidebar with drag to reorder, quick open, back and forward
- a second pane beside the draft for notes and research
- your own comments in the margin, and the detached list
- word count
- settings for font, size, line spacing, column width and default view mode

**Done when** the maintainer moves their daily writing into Pliny. From here on, problems found while writing come before new features.

### Milestone 4: the iPhone app

- opening a folder from the Files app, including iCloud Drive, and creating drafts in it
- writing offline
- Apple's text view over the shared core, in faded mode, with autocorrect, dictation and the system spellchecker
- formatting buttons above the keyboard, running the same commands as the Mac
- autosave and recovery after iOS closes the app
- clear messages when a file hasn't downloaded, the folder can't be reached, or another device changed the draft
- reading your own comments, which stay on their passages as you edit
- light and dark themes, the accent color and the reading fonts
- VoiceOver and larger text sizes

There's no Pliny sync. The cloud folder carries drafts between devices. If both devices changed a draft, Pliny asks and keeps both versions. A project inside a git repo stays on the Mac until the drafts repo arrives with blog publishing.

**Done when** the maintainer starts a piece on the phone with no connection and finishes it on the Mac, with nothing lost and no untouched text changed.

### Milestone 5: longer work

- pieces made of sections: reorder, split, merge
- table editing: move between cells, add and remove rows and columns
- focus mode
- word targets

These are Mac features. The iPhone opens sections one at a time.

**Done when** a 150,000-word project in 40 sections meets the speed limits and sections survive being renamed in Finder.

### Milestone 6: finish 0.5

A week of real writing across the Mac and the iPhone, fixing what gets in the way. No new features.

**Done when** every check in [the table above](#what-feels-great-means) passes, and Pliny still builds and passes its tests on Linux and Windows.

## After 0.5, on the way to v1

Each of these gets its own plan when we reach it.

### The tutor

The tutor comes first, and its detailed plan gets written during milestone 6. The outline:

1. provider adapters, keys in the keychain, and the screen that shows what will be sent
2. briefs
3. reviews, checked against the scope's rule before they appear
4. notes in the margin with replies, using the same anchors as comments
5. reading and replying to notes on the iPhone
6. records in the profile that let us track habits later: the reviewed text, the notes, and how you responded
7. on-device checks for repeated words, sentence length and filler, which work without AI
8. repeated testing and prompt changes on the maintainer's own writing

It needs 5 to 10 real pieces, including a couple that seem weak. They stay out of the public repo.

**Before blog publishing starts,** the feedback has to be useful enough that the maintainer acts on it.

### Blog publishing

Sessions, snapshots, the drafts repo, publishing to a branch, Properties as form fields, `.mdx` files, GitHub sign-in. The drafts repo also brings git projects to the iPhone.

### Learning over time

Habits, skills, practice and progress, built from the records the tutor has kept. Practice works on the iPhone too.

### Reach

Import and export with the PDF preview, idea capture and brainstorming on the iPhone, and the experimental plugin interface.

## Biggest risks

| Risk | What we do about it |
| --- | --- |
| Hidden markdown needs endless special cases | The editing test, with a fallback if it fails |
| GPUI changes break us, or GPUI Kit holds back an upgrade | Pinned versions, both kept out of the core |
| GPUI is poor on Linux | v1 doesn't need Linux. We try a real Linux machine before any Linux work starts |
| We rebuild a lot that system text views give for free | Milestone 2 covers only what daily writing needs |
| A change breaks something nobody notices | Test scripts and random edits on every change, from the editing test onward |
| The phone forces changes to the core | The iPhone test, before the desktop app depends on it. After that, the Swift interface is tested on every change |
| Edits on two devices collide, before sessions exist to sort them out | Pliny keeps both versions and asks. The iPhone test tries this with iCloud Drive |
| 0.5 keeps growing and the tutor never starts | The milestones are the whole list. New ideas wait until after the tutor |
