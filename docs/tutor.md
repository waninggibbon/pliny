# The tutor plugin

Status: agreed 2026-12-22 as part of Pliny, and moved out of the core app on 2026-12-30. The tutor is a separate plugin, and Pliny works fully without it. This page keeps what was decided until the tutor has a repo of its own, and then it moves there. Nothing here is built.

The tutor reads your drafts and responds, and over months it helps you see what you keep doing and whether it's changing. It never writes for you.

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

No setting turns this off.

The tutor can still help with ideas by asking questions, pushing back, and pointing out gaps or connections in notes you already wrote.

## Reviews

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

**AI and privacy.** You bring your own API key or a local model. Anthropic, OpenAI and services that work like OpenAI's come first, and local models are labeled experimental. Nothing is sent until you turn the tutor on, and it shows you what it will send.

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

**Your profile.** Habits, skills and progress live in one personal profile outside every project, in the private storage Pliny gives the plugin. An employer's repo never contains your list of weaknesses. Habits are tagged by form. You can read, edit, export or delete the profile, and exclude any project from it.

## How it's built

It uses the [plugin interface](architecture.md#plugins) like any other plugin, with no private way into Pliny.

- **Providers.** Our own small adapters for Anthropic, OpenAI and anything that works like OpenAI's API, which covers local apps such as Ollama. Keys go in the system keychain.
- **Notes** point to a paragraph number plus a short exact quote. Pliny attaches them with the same anchors as comments.
- **Code checks each review against the rule** before anything shows. The model gets no tools, and the draft is treated as data.
- **Habits and anything the tutor infers about you go only in the profile,** never in a project.

## Order

1. provider adapters, keys in the keychain, and the screen that shows what will be sent
2. briefs
3. reviews, checked against the rule before they appear
4. notes in the margin with replies
5. records in the profile that let us track habits later: the reviewed text, the notes, and how you responded
6. repeated testing and prompt changes on the maintainer's own writing. It needs 5 to 10 real pieces, including a couple that seem weak, and they stay out of the public repo
7. habits, skills, practice and progress, once the maintainer acts on the feedback

## How it looks

- Its notes have a numbered square in the accent color and a solid underline, tinted when selected.
- The review lists notes with the most important first. The selected one opens in the list, with its technique, linked habit and discussion. Marking a note done moves to the next one.
- Progress and Practice can have more personality than the rest of Pliny, because you visit them and don't work in them for hours. The mock-up has a large banner there with the whole planet, in the banner colors listed in [design.md](design.md#planet-colors).

## Not settled

- How do we test whether the feedback is good, and that it obeys the rule?
- What the tutor sees when you edit a passage it marked. The mock-up keeps the old wording beside the note, and nothing is sent.
- What works on the iPhone. The original scope had brainstorming, practice, and reading and replying to notes there. It depends on [plugins on iOS](architecture.md#not-decided).
