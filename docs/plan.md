# Pliny build plan

Status: written 2026-12-23 from agreed decisions, updated 2026-12-24 to make the editor its own release and to focus v1 on the Mac and iPhone, 2026-12-26 to build everyday writing before fixing rare cases, and 2026-12-28 to say which parts of the window came early. The design is in [architecture.md](architecture.md).

| Version | What it is |
| --- | --- |
| **0.5** | The text editor, on Mac and iPhone. No tutor and no AI. |
| **v1** | The tutor, blog publishing, learning over time, and wider reach |

Both are for the Mac and the iPhone. Finished Linux and Windows versions come after v1.

This page plans 0.5 in detail. Tutor work starts once 0.5 is finished and the maintainer writes in it daily.

## What 0.5 leaves out

- the tutor, briefs, reviews and on-device writing checks
- sessions, snapshots, and saving or publishing with git
- showing or sharing the record of how a piece was written. 0.5 only keeps it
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

- **Everyday writing comes first.** We build what a writer does in most sessions before we fix rare cases. A [known bug](../crates/pliny-cli/tests/known-bugs.txt) waits until someone hits it while writing, unless it loses words, breaks undo or crashes.
- **Scripts say what an edit should do.** The checks that run over many drafts don't work out the right answer a second time. They look for lost words, broken undo, crashes and clearly wrong structure.
- **Checks grow with the code.** Every pull request adds the tests for what it changes, and nothing merges until every check passes. No milestone has a "write the tests" step.
- **This page says what we're building and when it's done.** GitHub issues track progress, with one GitHub milestone for the setup and tests and one for each milestone below. An issue covers one pull request and names the checks it adds.
- **We write issues only for the current milestone,** because writing in Pliny may change what follows.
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

Each answers one question before we build on the answer. The iPhone test starts once Enter and pasting from milestone 1 work, and runs alongside the window.

### 1. Editing: can hidden markdown work?

**Yes, well enough to build on.** Text, edits, undo, view modes and commands work in `pliny-doc` with no window. That covers typing, Enter, Backspace, Delete, selections and inline formatting in lists, quotes, headings, tables, code and footnotes. In ordinary drafts we know of no edit that loses words or breaks undo. The bugs that are left are on the list of known bugs.

The test never covered starting a heading, list or quote with symbols hidden, and all of it ran from the command line. Milestone 1 adds both the commands and a window, and the maintainer's own writing gives the final answer.

**If it fails** because special cases keep getting in the writer's way, we stop and decide whether faded mode becomes the default.

What the test left out moves to the milestones. Tab in lists and pasting are in milestone 1. Table columns, formatting across sections, and speed on 150,000 words are in milestone 5.

### 2. Layout: our own, or GPUI Kit's `editor_host`?

**Our own.** We built the same small window twice over the same document, in both view modes. Both typed equally fast in ordinary drafts, and the cursor, selection and Japanese input worked in both with the same code. `editor_host` would have saved about 240 lines, but it doesn't say where its rows are, and what it draws wrong isn't ours to fix. The comparison is in [pull request 17](https://github.com/waninggibbon/pliny/pull/17).

Two faults in our own are left. A table that's too wide splits words, and a very long paragraph is slow to draw. Milestone 5 fixes both, or sooner if someone hits them.

When letters reach the screen hasn't been measured, and neither has VoiceOver itself. The self-test from this comparison measures the first, on a real Mac before each merge.

### 3. iPhone: does the core's interface suit Apple's text view?

Put Apple's text view over `pliny-doc` on a real iPhone, with a 10,000-word draft and a 50,000-word one, in faded mode with one comment. Write a few paragraphs and a list from nothing. Try autocorrect, predictive text, Japanese input, dictation, pasting, undo, and tapping right after a fast scroll. See whether typing, dictation and pasting can be told apart. Open the draft from iCloud Drive, edit it on the Mac while the phone has it open, and see what the phone is told.

**Passes if** the phone and the core always hold the same text, the comment stays on its passage, and neither device's edits disappear.

**If it fails,** we change the core's interface now, while little depends on it. This needs the maintainer's iPhone.

The Swift interface from this test stays in the repo. It builds and runs its tests on every change from then on, so desktop work can't break the phone unnoticed.

## Building 0.5

Milestones 1 to 3 are on the Mac, milestone 4 is the iPhone app, milestone 5 returns to the Mac, and milestone 6 covers both. Each milestone ends with something you can use and its tests passing. Every new feature arrives with its command, its scripts and, if it draws something new, a screenshot test.

### Milestone 1: a window you can write in

The basics come first, in `pliny-doc`:

1. a simpler check, so that new editing behavior is written once
2. headings, lists and quotes, by command and by typing `# `, `- `, `1. ` or `> `
3. Enter in faded mode that starts a real paragraph, because the phone uses that mode
4. Tab that indents the first line of a paragraph, moves list items in and out, and never turns a paragraph into code
5. pasting markdown and plain text, labelled as a paste

Saving is in `pliny-core`, so it can overlap with those:

6. opening files, autosave, recovery after a crash, and changes made by other apps

Then the window, in our own layout:

7. one draft that opens, saves and recovers, with the commands above, cut, copy and paste, and the shortcut to switch modes
8. tabs, and restoring them after a restart
9. light and dark themes and the accent color, all from tokens
10. the self-test and speed checks, moved from the layout test's window to the real app

The maintainer starts writing in it at step 7. What gets in the way there comes before steps 8 to 10.

Steps 8 and 9 are built. The maintainer asked for the rest of the window at the same time, so parts of milestones 2, 3 and 5 are built too. Each of those says which.

**Done when** the maintainer has written a real post in it from an empty file to the finished draft, and killing the app mid-sentence loses at most two seconds.

**Then we design the writing record,** which lets a writer show how a piece was written. The design settles what it records, where that's kept, and what it can honestly claim. It can't fully prove who wrote something, because a person can retype text from anywhere. It holds every sentence the writer deleted, so it stays private unless they share it.

### Milestone 2: everything a draft needs

- the writing record, kept with no screen for it yet: every edit, when it was made, and whether it was typed, pasted or came from somewhere else. This comes first, because a draft can't get a record of what was written before
- spellcheck, smart quotes and text replacement
- find and replace
- links, images, footnotes, scene breaks, code blocks and tasks, by command or by typing
- tables that display properly, with cells you can edit
- the Properties strip, and source blocks for anything Pliny doesn't understand
- the selection bar and right-click menu
- pasting from Word, Google Docs and web pages

The selection bar is built, with bold and italic. The rest is left.

**Checkpoint: is GPUI still the right choice?** Spellcheck, smart quotes and find come right after the writing record, because they show whether we can build what Apple's text view gives for free. If they turn out fragile, or bugs in them keep interrupting the maintainer's writing, we stop and test Electron before any of the tutor's screens are built. The reasons are in [the architecture](architecture.md#desktop-app).

**Done when** every markdown file in the maintainer's blog opens, displays sensibly and saves back unchanged.

### Milestone 3: a place to work

- project sidebar with drag to reorder, quick open, back and forward
- a second pane beside the draft for notes and research
- your own comments in the margin, and the detached list
- word count
- settings for font, size, line spacing, column width and default view mode

The sidebar, word count and settings are built. Drag to reorder, quick open, back and forward, the second pane and comments are left.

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
- table editing: move between cells, add and remove rows and columns, and scroll a table that's too wide
- bold, italic, strikethrough and inline code over a selection that crosses sections
- speed on 150,000 words. Typing in one file that long takes about 8 ms, within the 16 ms limit. A paragraph of 1,000 words is still slow in any draft, about 15 ms in hidden mode and 9 ms in faded mode, over the 8 ms limit for 10,000 words. Draw only the rows on screen, and stop working on the whole paragraph for each letter
- focus mode
- word targets

Focus mode is built. The rest is left.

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

### The writing record

A view of how a piece was written, and a way to share it where the writer chooses what's shown. It comes with or after sessions and snapshots, which keep earlier versions of a piece too.

### Learning over time

Habits, skills, practice and progress, built from the records the tutor has kept. Practice works on the iPhone too.

### Reach

Import and export with the PDF preview, idea capture and brainstorming on the iPhone, and the experimental plugin interface.

## Biggest risks

| Risk | What we do about it |
| --- | --- |
| Hidden markdown needs endless special cases | The maintainer writes in it from milestone 1, with faded mode as the fallback |
| Rare cases take the time that everyday writing needs | Known bugs wait until someone hits them while writing |
| GPUI changes break us, or GPUI Kit holds back an upgrade | Pinned versions, both kept out of the core |
| GPUI is poor on Linux | v1 doesn't need Linux. We try a real Linux machine before any Linux work starts |
| We rebuild a lot that system text views give for free | Milestone 2 covers only what daily writing needs, and has a checkpoint for GPUI |
| A change breaks something nobody notices | Test scripts and random edits on every change |
| The phone forces changes to the core | The iPhone test, before the desktop app depends on it. After that, the Swift interface is tested on every change |
| Edits on two devices collide, before sessions exist to sort them out | Pliny keeps both versions and asks. The iPhone test tries this with iCloud Drive |
| 0.5 keeps growing and the tutor never starts | The milestones are the whole list. New ideas wait until after the tutor. The writing record is the one exception, and 0.5 only keeps it |
