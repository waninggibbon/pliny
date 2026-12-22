# Editor prototypes

Status: planned, not started. Written 2026-12-22.

## Question

Can GPUI give us a prose editor good enough to write in every day, on a Mac and an iPhone? If not, can Tauri?

We build the same small editor twice and judge both with the tests below. Both are throwaway. Only the shared core might survive.

## What each prototype does

- opens one markdown file and saves it
- shows headings larger than body text
- fades markdown symbols until the cursor reaches them
- shows one margin comment attached to a passage

It has no sidebar, settings, AI, git or plugins.

## What we build

| | GPUI | Tauri |
| --- | --- | --- |
| Version | gpui 0.3.0, pinned | latest stable 2.x |
| Editor | our own text layout, written for this | CodeMirror 6 |
| Shared | a small Rust core that loads, saves and re-attaches comments | the same core |

GPUI Kit's editor can't be used as it is. Its scrolling math assumes one line height for the whole document, so large headings don't fit. We can still borrow from its touch selection, spellcheck and text wrapping code. Writing our own layout is the biggest job here and the most likely to fail.

## Tests

Both prototypes open the same 10,000-word draft, with headings, lists, links, footnotes, a table and an image.

**Must pass**

| Test | Pass means | Mac | iPhone |
| --- | --- | --- | --- |
| Open and save with no edits | The file is byte-for-byte identical | yes | yes |
| Edit one word | Only that word changes in the file | yes | yes |
| Typing speed | 95% of keystrokes appear within 16 ms, in the middle of the draft | yes | yes |
| Moving and selecting | Cursor, selection and scrolling stay correct across mixed text sizes | yes | yes |
| Undo | Undo and redo restore the text and cursor | yes | yes |
| Comment | It stays on its passage after edits inside and outside the app | yes | yes |
| Accented and Japanese input | Half-typed characters show and commit correctly | yes | yes |
| Autocorrect | System suggestions work | | yes |
| Dictation | Spoken text lands at the cursor | yes | yes |
| Touch selection | Handles, magnifier and the edit menu feel normal | | yes |
| Screen reader | VoiceOver reads the text and follows the cursor | yes | yes |
| Writing feel | The maintainer writes for 20 minutes and would do it again | yes | yes |

**Record, but don't fail on:** startup time, memory, app size, and how much code each editor took.

Claude can run the file, speed, undo and comment tests, and check layout on the Mac and in the simulator. Autocorrect, dictation, touch, VoiceOver and writing feel need the maintainer on a real iPhone. The simulator doesn't count as a pass for those.

## Order

1. Shared core, test draft and automated file tests
2. GPUI on the Mac
3. Tauri on the Mac
4. Both on the iPhone
5. Results and a decision, recorded in [architecture.md](architecture.md)

## How we decide

| Result | Decision |
| --- | --- |
| GPUI passes on both | GPUI everywhere |
| GPUI passes on the Mac only | GPUI on desktop. Build native phone screens, unless Tauri's phone version is clearly good enough |
| GPUI fails on the Mac, Tauri passes | Tauri, but only after the Linux check |
| Both pass | GPUI, for Rust throughout and the same drawing on every system |
| Both fail | Stop and look at native Mac and phone apps over the Rust core |

A failure that has an open fix in GPUI counts as a fail for now, with a note to check again.

## What this won't tell us

**Linux.** It's where Tauri has been least consistent, and this round has no Linux machine to test on. Before the decision is final, both prototypes should run on a distro where Tauri has caused trouble.

**Android.** GPUI has no official backend yet, so it isn't part of this round.
