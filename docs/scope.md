# Pliny feature scope

Status: agreed 2026-12-22, updated 2026-12-23 with decisions from technical planning and 2026-12-24 to make the editor its own release, 0.5, and to focus v1 on the Mac and iPhone. This covers what Pliny does. How it looks is in [design.md](design.md), how it's built is in [architecture.md](architecture.md), and the build order in detail is in [plan.md](plan.md).

## What it is

Pliny is an open source writing app with a tutor in it. You write, the tutor reads and responds, and over months it helps you see what you keep doing and whether it's changing. It never writes for you.

It has more structure than Obsidian and fewer opinions about your process than Scrivener. The tutor is the reason to use it. The editor and organizer need to be solid and pleasant, but v1 doesn't try to match either app feature for feature.

The first user is someone who writes essays, blog posts and the occasional short story, and wants to get better at it. Dedicated support for novels, email and design docs comes soon after v1.

v1 is for the Mac and the iPhone. Finished Linux and Windows versions come after it.

## The rule

The tutor may:

- ask questions about your draft
- name a problem and the technique that addresses it
- demonstrate that technique on an unrelated example sentence

The tutor may not:

- edit your draft
- show you a rewritten version of your own sentence
- supply your thesis, plot, outline or title

It may say that a passage isn't earning its place, or that a word is wrong and why. It never supplies the replacement. Correct spellings come from the ordinary spellchecker, not the tutor.

No setting turns this off. The official plugin directory rejects any plugin that generates prose into a draft.

This rule is about the tutor. The editor may do what people expect from any word processor, such as correcting a misspelling as you type. It never makes a writing choice for you, such as swapping an adjective for a stronger one.

The tutor can still help with ideas by asking questions, pushing back, and pointing out gaps or connections in notes you already wrote.

## Writing and organizing

**Files.** Pliny opens any folder of markdown. Your draft stays readable markdown, including footnotes and tables, and opening a file never changes it. When you edit a paragraph, list or table, Pliny may rewrite the markdown symbols in it. The rest of the file stays exactly as it was. It keeps its own data in a `.pliny/` folder beside your files, or in Pliny's app folder when the project is a git repo.

**The editor.** It works like a word processor in one continuous column. Markdown symbols are hidden by default. A setting shows them faded instead, and a shortcut switches between the two. Formatting is limited to what markdown can hold. Font, size, line spacing, column width, light or dark, and the accent color are settings for the whole view and are never saved in a draft. Work saves automatically.

**In v1:**

- a project sidebar with drag-to-reorder
- tabs
- pieces split into sections, each its own file, that you can read and edit as one
- notes and research beside the draft
- find and replace, spellcheck and smart quotes
- snapshots before big revisions
- word-count targets
- focus mode

**Comments.** There are three kinds, each labeled: yours, other people's, and the tutor's. Comments, highlights, tutor notes and research links live outside the markdown and attach to passages. If you edit a file in another app, Pliny reattaches what it can and lists what it can't.

**Import.** Docx, plain text, RTF and HTML. Importing creates a new markdown file and leaves the original alone. Docx comments come in with their author and date.

**Export.** Docx, PDF and HTML. You choose which comments a docx includes, with tutor notes off by default. Pliny lists anything that won't carry over before it exports. A preview shows the real PDF pages. The editor isn't limited to what other formats can hold.

## The tutor

**Briefs.** Each piece can have a short, optional brief covering its form, audience, purpose and what you want to work on. If it's blank, the tutor asks one or two questions before its first review.

**Reviews.** The tutor speaks only when you ask. A review leaves a few notes in the margin, tied to specific passages, with the most important first. You can reply to a note to discuss it.

**Settings.** You can change the defaults for any piece.

| Setting | What it controls |
| --- | --- |
| Tone | Gentle to blunt |
| Amount | Notes per review |
| Level | Structure, paragraphs, sentences or proofreading |
| Focus | The habits and skills you're working on |
| Explanation | A brief pointer or a fuller lesson |

**AI and privacy.** You bring your own API key or a local model. Anthropic, OpenAI and services that work like OpenAI's come first, and local models are labeled experimental. Pliny sends nothing until you turn the tutor on, and it shows you what it will send. Without AI you still get the full editor and on-device checks for things like repeated words, sentence length and filler. Those checks stay hidden while you draft.

## Getting better over time

**Habits** are patterns to reduce. The tutor proposes one only after seeing it across several pieces, and it links to examples. You mark each one "work on this", "that's my style" or "wrong". The tutor stops raising anything you marked as style.

**Skills** are abilities to build, such as better metaphors. You choose these yourself.

**Starting out.** A new user can do either, both or neither of these:

- list what they'd like to improve
- let the tutor read past writing they select and propose starting habits

Anything you list is active right away. You don't have to wait for the tutor to find evidence.

**Practice.** The tutor sets a prompt, you write, and it responds under the same rules as a review. Practice can be standalone, such as a metaphor exercise unrelated to your current work, or built on a passage you've already written. It lives outside your projects, and you can move a piece into one. Practice counts toward skills but not habit trends.

**Progress.** There is no overall score, and Pliny only ever compares you with yourself. It shows:

- how often each active habit appears over time, compared across similar pieces
- dated examples of your own work side by side for each skill
- what you changed between drafts after feedback
- an occasional written reflection that quotes an old piece and a new one

**Your profile.** Habits, skills and progress live in one personal profile outside every project, so an employer's repo never contains your list of weaknesses. Habits are tagged by form. You can read, edit, export or delete the profile, and exclude any project from it.

## Sessions, sync and publishing

**Sessions.** Pliny saves work in writing sessions. A session starts when you begin writing. It ends when you end it, when you start a new one, or after a period of inactivity. Each gets an automatic name, such as "Tuesday evening, phone", which you can change.

**Conflicts.** Pliny asks only when two sessions changed the same piece. It shows both versions and you pick one, such as "Keep session A". The other stays available as a snapshot. Pliny never merges prose without asking.

**Sync.** You choose your own cloud folder or git. There is no Pliny server.

**Saving with git** is automatic once you turn it on for a project. It goes to a private drafts area that never touches your current branch or live site.

**Publishing with git** is deliberate. It puts the chosen piece and its images on the branch you picked as one clean commit. Pliny first checks that the frontmatter the site requires is filled in.

The first real test is an Astro blog, where posts are markdown files in a content folder, the frontmatter has required fields, and the filename becomes the URL.

## Phone

The phone app is a companion for the iPhone. 0.5 has first drafts, quick edits, reading, and your own comments to read. The rest arrives by v1, alongside the features it depends on.

| On the phone by v1 | Mac only in v1 |
| --- | --- |
| First drafts, offline included | Full draft reviews |
| Quick edits | Community plugins |
| Reading drafts and documents | |
| Idea capture by text or voice | |
| Optional brainstorming with the tutor | |
| Practice | |
| Reading and replying to existing notes | |

## Plugins

Plugins can add commands, panels, importers, exporters and checks. Git is an official plugin that ships with the app on desktop and phone, and it uses the same API other authors will get. That API stays labeled experimental until two or three plugins have tested it.

## Build order

You should be able to use each stage before the next one starts.

1. **The editor, version 0.5.** Writing, organizing and your own comments on the Mac, and a writing app for the iPhone that opens the same cloud folder. No tutor yet.
2. **The tutor.** Briefs, and reviews with margin notes.
3. **Blog publishing.** Sessions, snapshots and the git plugin.
4. **Learning over time.** Profile, habits, skills, progress and practice.
5. **Reach.** Import and export with comments, idea capture on the phone, and the experimental plugin API.

The code is open from the start, and the public v1 comes after the last stage. If the tutor's feedback isn't useful, fix that before starting blog publishing.

## Not in v1

- finished Linux and Windows versions
- live collaboration
- a page view while writing
- custom themes, though the design leaves room for them
- right-to-left editing, though the text layout allows for it
- hosted AI or Pliny accounts
- community plugins on the phone
- corkboard, custom metadata outliner, character and setting sheets
- book-format export
- `.doc` import
- courses, badges or leaderboards
- AI-writing detection

Streaks are undecided. They may make v1.

## How we'll know it worked

- The maintainer has written and published at least five real posts with it.
- One habit has measurably improved, and one skill shows a visible difference.
- A few other writers still use it after a month.

## License

MPL 2.0 for now. Anyone who distributes changed versions of Pliny's own files must share those changes. Plugins can use any license. The project keeps control of the name, so a fork that writes for people can't call itself Pliny. Revisit this before accepting outside contributions, because changing a license gets harder once other people own some of the code.

## Open question

How do we test whether the tutor's feedback is good, and that it obeys the rule? We'll work this out while building the tutor, using the maintainer's own writing.
