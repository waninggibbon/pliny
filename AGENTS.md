# Working on Pliny

Pliny is a markdown word processor with a writing tutor, written in Rust with GPUI. Read the relevant doc before you change something it covers:

- [docs/scope.md](docs/scope.md): what Pliny does, and what it refuses to do
- [docs/architecture.md](docs/architecture.md): the crates, the document, files and testing
- [docs/design.md](docs/design.md): how it looks
- [docs/plan.md](docs/plan.md): the build order and the limits each stage has to meet

If a task conflicts with one of these, say so before you write the code. Don't add features or options nobody asked for.

## Comments

Write a comment only if it tells someone reading the code today something they can't see in the code itself. The default is no comment.

Good reasons to write one:

- a constraint from outside, such as a platform bug or a file format rule. Link the issue if there is one.
- an invariant the types don't enforce
- a choice that looks wrong but isn't, and why
- a doc comment that says what a signature can't, such as units, edge cases, or when it returns an error

Never write:

- **History.** What the code used to do, what you tried, what changed, or why the new version is better. That goes in the commit message.
- **Plans.** "For now", "until milestone 2", or a TODO. Finish it, or mention it when you report your work.
- **Restatements.** Anything the names, types or next line already say, including doc comments that repeat the function name.
- **Signposts.** Section banners, or labels for the steps of a function. If a function needs them, split it.
- **Notes to the reviewer.** Anything about the task, the request or the conversation.
- **Commented-out code.**

```rust
// Bad: history
// We tried caching the layout here, but it broke undo, so we rebuild it.

// Bad: restates the code
// Move the cursor to the end of the line
cursor.move_to(line.end());

// Good: a constraint you can't see from here
// CommonMark doesn't close bold after a space, so the space goes outside the symbols.
```

When you change code, fix or delete the comments around it that are no longer true. Before you finish, reread every comment in your diff and delete the ones that break these rules.

These rules cover every file with comments, including tests, scripts, Swift and `Cargo.toml`.

## Rust

- Put correctness and clarity ahead of speed, except where the plan sets a speed limit.
- Don't use `unwrap()`, `expect()` or anything else that can panic outside tests. Return errors with `?`. A panic in the core crashes the phone app and can lose writing.
- Check bounds before you index or slice. Slicing a string off a character boundary panics, and drafts contain emoji, accents and Japanese.
- Never drop an error with `let _ =`. Return it, handle it or log it. If it affects the writer's work, it has to reach the screen.
- Use whole words in names: `selection`, not `sel`.
- Add to an existing file unless you're writing a separate component. Avoid many small files.
- Name module files `src/some_module.rs`, never `src/some_module/mod.rs`.
- Name each library's root file after its crate, such as `src/pliny_doc.rs`, and set `path` under `[lib]` in `Cargo.toml`.
- When an async block needs clones, shadow them in a block around it so they live only as long as they're needed:

  ```rust
  executor.spawn({
      let document = document.clone();
      async move { document.save().await }
  });
  ```

## Pliny's own rules

- **Edit the way a word processor would.** An edit may rewrite the markdown symbols in the paragraphs, lists and tables it touches. Everything else keeps its exact bytes, and so does a file nobody edited, so never write a whole draft back out from a parsed tree. Every change goes through the one edit path in `pliny-doc`.
- **Keep GPUI types inside `pliny-editor` and `pliny-app`.** `pliny-doc` also stays free of files and async work.
- **Don't open project files directly from `pliny-core`.** Use the file access interface the app supplies, because iOS controls access to folders. The same goes for the clock, network and keychain.
- **Don't put literal colors, fonts or sizes in views.** Use a named token.
- **Don't upgrade GPUI or GPUI Kit as part of other work.** The versions are pinned together, and an upgrade is its own change.
- **Don't add anything that lets the tutor write or rewrite the user's prose,** including behind a setting.
- **Keep the maintainer's real writing out of the repo,** including in tests, fixtures and screenshots.

## Tests

- Start a bug fix with a test that fails. For editing behavior, make it a script that gives the text before, the command and the text after.
- Give every new command its own scripts.
- Tests never wait on real time or use the network. In GPUI tests, use `cx.background_executor().timer(duration)` for delays. `run_until_parked()` doesn't know about timers from other libraries, so it can return before they fire.
- Don't weaken or delete a failing test to make it pass. If the test is wrong, say why.

## GPUI

We use GPUI 0.3.0. Examples online may use a different version, so check names against the 0.3.0 source.

- Updating an entity that is already being updated panics. So does reading it through its handle. Inside an `update` closure, use the state and the `cx` it gives you, not the outer ones.
- Dropping a `Task` cancels it. Await it, store it in a field, or call `detach_and_log_err(cx)`. Plain `detach()` on a task that returns a `Result` hides the error.
- Dropping a `Subscription` ends it. Store it in a field on the entity that needs it.
- Call `cx.notify()` after changing state that affects what's drawn, or the view won't update.
- Two entities that hold an `Entity` handle to each other never get freed. Make one of them a `WeakEntity`.
- `cx.spawn` runs on the same thread that draws the window. Use `cx.background_spawn` for slow work such as parsing or spellcheck, then update the entity from the foreground. Check that the text hasn't changed since the work started.

## Commits and pull requests

- Start commit subjects and PR titles with a type: `feat:`, `fix:`, `docs:`, `refactor:`, `test:` or `chore:`. Use the imperative, lowercase after the colon, with no full stop.
- Use the body to say why. This is the place for what you tried and what you ruled out.
- Keep unrelated changes out. If you spot something else worth fixing, mention it.
- Report which checks you ran and which you didn't.

## Changing this file

Every agent session reads this file, so keep it short. Don't edit it during other work. If you find something that belongs here, suggest the wording under "Suggested AGENTS.md additions" in the PR description or your final message.

A new rule has to be:

1. something a person who knows the code would still get wrong
2. a problem that has come up more than once
3. specific enough to follow

Leave out descriptions of how the code is organized. They go out of date, and the code and `docs/` already cover it. A rule about one crate goes in that crate's own `AGENTS.md`.
