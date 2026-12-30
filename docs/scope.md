# Pliny feature scope

Status: agreed 2026-12-22, updated 2026-12-30 to make Pliny a word processor on its own and the tutor a separate plugin. This covers what Pliny does. How it looks is in [design.md](design.md), how it's built is in [architecture.md](architecture.md), and the build order in detail is in [plan.md](plan.md). The tutor has [its own page](tutor.md).

## What it is

Pliny is a free, open source word processor for long and short writing. It keeps your work in ordinary markdown files, and it organizes, revises and exports anything from a blog post to a novel.

It's for people who want what Scrivener does for a long project, without paying for it or putting their writing in a format only one app reads. It doesn't try to match Scrivener feature for feature. v1 covers scenes in order, an outline, snapshots, research beside the draft, and export.

The first user is someone who writes essays, blog posts and the occasional short story. Novel-length projects have to work just as well.

v1 is for the Mac and the iPhone. Finished Linux and Windows versions come after it.

## No AI in the core

Pliny has no AI in it, and no setting that adds any. It needs no account and works offline.

The editor may do what people expect from any word processor, such as correcting a misspelling as you type. It never makes a writing choice for you, such as swapping an adjective for a stronger one.

Anything more is a [plugin](#plugins) you choose to install. The [tutor](tutor.md) is one, and it has a rule of its own: it never writes for you.

## Writing and organizing

**Files.** Pliny opens any folder of markdown. Your draft stays readable markdown, including footnotes and tables, and opening a file never changes it. When you edit, Pliny may tidy the markdown around the change, as other markdown editors do. It keeps its own data in a `.pliny/` folder beside your files, or in Pliny's app folder when the project is a git repo. The order of a project's sections and their synopses are in a small file beside the drafts, in a git repo too.

**The editor.** It works like a word processor in one continuous column. Markdown symbols are hidden by default. A setting shows them faded instead, and a shortcut switches between the two. Formatting is limited to what markdown can hold, so there is no underlining, centering or font change inside a draft. You choose fonts, alignment and page layout when you export. Font, size, line spacing, column width, light or dark, and the accent color are settings for the whole view and are never saved in a draft. Work saves automatically.

**In v1:**

- a project sidebar with drag-to-reorder
- tabs
- pieces split into sections, such as scenes and chapters, each its own file, that you can read and edit as one
- an outline of the project, with a short synopsis for each section
- notes and research beside the draft
- find and replace, spellcheck and smart quotes
- snapshots before big revisions
- word-count targets
- focus mode

**Comments.** There are three kinds, each labeled: yours, other people's, and notes from a plugin. Comments, highlights, plugin notes and research links live outside the markdown and attach to passages. If you edit a file in another app, Pliny reattaches what it can and lists what it can't.

**Checks.** Pliny can point out repeated words, sentence length and filler. The checks run on your device and stay hidden while you draft.

**Import.** Scrivener projects, docx, plain text, RTF and HTML. Importing creates new markdown files and leaves the original alone. Pliny lists anything in a Scrivener project that it couldn't bring over. Docx comments come in with their author and date.

**Export.** Docx, PDF, EPUB and HTML, for one piece or a whole project in order. Export is where you choose fonts, alignment, page size, and how chapters and scene breaks look. You choose which comments a docx includes, with plugin notes off by default. Pliny lists anything that won't carry over before it exports. A preview shows the real PDF pages. The editor isn't limited to what other formats can hold.

## The provenance record

Pliny keeps a private record of how each piece was written: every edit, when it was made, and whether it was typed, pasted or came from somewhere else. A writer can use it to show that they wrote something.

- **It's part of the core,** because a draft can't get a record of what was written before recording started, and a plugin could be missing or turned off.
- **It stays private.** It holds every sentence you deleted. Pliny never sends it anywhere. You decide whether to share it, and what's shown.
- **It claims only what it can support.** It can't fully prove who wrote something, because a person can retype text from anywhere.

0.5 keeps the record. Seeing and sharing it come later.

## Sessions, sync and publishing

**Sessions.** Pliny saves work in writing sessions. A session starts when you begin writing. It ends when you end it, when you start a new one, or after a period of inactivity. Each gets an automatic name, such as "Tuesday evening, phone", which you can change.

**Conflicts.** Pliny asks only when two sessions changed the same piece. It shows both versions and you pick one, such as "Keep session A". The other stays available as a snapshot. Pliny never merges prose without asking.

**Sync.** You choose your own cloud folder or git. There is no Pliny server.

Git is a [plugin](#plugins).

**Saving with git** is automatic once you turn it on for a project. It goes to a private drafts area that never touches your current branch or live site.

**Publishing with git** is deliberate. It puts the chosen piece and its images on the branch you picked as one clean commit. Pliny first checks that the frontmatter the site requires is filled in.

The first real test is an Astro blog, where posts are markdown files in a content folder, the frontmatter has required fields, and the filename becomes the URL.

## Phone

The phone app is a companion for the iPhone. 0.5 has first drafts, quick edits, reading, and your own comments to read. The rest arrives by v1, alongside the features it depends on.

| On the phone by v1 | Mac only in v1 |
| --- | --- |
| First drafts, offline included | Changing a project's structure |
| Quick edits | Community plugins |
| Reading drafts and documents | |
| Idea capture by text or voice | |
| Reading and replying to comments | |

## Plugins

Plugins add things that many writers don't need, and Pliny is complete without any. They can add commands, panels, margin notes, importers, exporters and checks.

- **The first two are git and the tutor.** They live outside the core and use the same interface other authors will get. That interface stays labeled experimental until both work well on it.
- **You turn each one on,** and grant what it can use, such as reading drafts or the network.
- **Plugins can't edit a draft.** They read copies. An importer creates new files. This may change after v1, if a plugin has a good reason that isn't writing for you.

## Build order

You should be able to use each stage before the next one starts.

1. **The editor, version 0.5.** Writing, projects, snapshots and your own comments on the Mac, and a writing app for the iPhone that opens the same cloud folder.
2. **Import and export.** From here Pliny can replace Scrivener for a writer who doesn't need everything in it.
3. **Plugins.** The interface, with git first and the tutor second.

The code is open from the start. The public v1 comes once import, export and the git plugin work. The tutor has its own versions and doesn't hold up v1.

## Not in v1

- finished Linux and Windows versions
- live collaboration
- a page view while writing
- custom themes, though the design leaves room for them
- right-to-left editing, though the text layout allows for it
- AI in the core, or Pliny accounts
- community plugins on the phone
- a corkboard, custom metadata, character and setting sheets
- `.doc` import
- AI-writing detection

## How we'll know it worked

- The maintainer has written and published at least five real posts with it.
- Someone has moved a real Scrivener project to Pliny and kept working on it there.
- A novel-length project has gone from first scene to an exported book.
- A few other writers still use it after a month.

## License

MPL 2.0 for now. Anyone who distributes changed versions of Pliny's own files must share those changes. Plugins can use any license. The project keeps control of the name, so a fork can't call itself Pliny. Revisit this before accepting outside contributions, because changing a license gets harder once other people own some of the code.

## Open question

Should the official plugin directory refuse plugins that generate prose? They can't put it in a draft, but they could show it beside one. The scope refused them while the tutor was part of Pliny. Decide before the directory opens.
