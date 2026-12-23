# Pliny on Tauri: editor prototype

A throwaway Mac editor that helps decide between Tauri and GPUI. [../SPEC.md](../SPEC.md) says what it must do. It uses Tauri 2.13.1, CodeMirror 6 and TypeScript, and does its file and comment work through [../core](../core).

## Build and run

You need Rust 1.100.1 and Node 22. Run these from this folder.

```sh
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
npm ci
npx tauri build --bundles app

APP="target/release/bundle/macos/Pliny Tauri.app/Contents/MacOS/pliny-tauri"
"$APP" path/to/file.md
"$APP" --self-test ../fixtures/draft-10k.md
```

Without a path, the app shows an open dialog.

Checks:

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
npm run check && npm test
```

## The self-test

It runs in the real window, on a copy of the file in a temporary folder. The JSON goes to stdout. Progress, timing details, memory per process and what macOS substitutes as you type go to stderr.

Leave the Mac alone while it runs, for up to two minutes, and keep the screen from locking. The window needs the keyboard. If someone is using the Mac, the test doesn't take the keyboard from them, and reports checks as `not_tested`. It ignores the real mouse, and it doesn't touch your clipboard.

Turn off Low Power Mode before measuring. It halves the rate at which WebKit draws, and the test warns about it. If `typing.problem` is there, the measurement isn't valid: for example, the window lost focus.

`comment_autocorrect` is an extra check that isn't in the spec. It needs macOS to correct a word while it runs, and reports `not_tested` if that doesn't happen.

| Variable | Effect |
| --- | --- |
| `PLINY_QUICK=1` | Skips the typing measurement |
| `PLINY_SNAPSHOTS=folder` | Saves pictures of the window |
| `PLINY_WEBKIT_60FPS=1` | Keeps WebKit's default drawing rate. Works outside the self-test too |

Keys and clicks are real `NSEvent`s put in the app's own queue, so no permission is needed. Text from input methods is played through `NSTextInputClient`, the interface that real input methods use, but no input method is switched on.

### Where the typing timestamps are taken

All of them use one clock, `Instant`, in the app's own process. WebKit rounds the clocks that a page can read to 1 ms.

1. **Received (the start):** AppKit takes the key event from the app's queue, before any view sees it. This is an `NSEvent` local monitor. Time in the keyboard, the system and the queue isn't included.
2. **Key down:** the page's `keydown` handler runs and posts a message to the app.
3. **Updated:** a `MutationObserver` sees the letter in the page and posts a message.
4. **Frame:** the page's next `requestAnimationFrame` runs and posts a message.
5. **Presented (the end):** WebKit calls `_doAfterNextPresentationUpdate:`, asked for at step 2, and we flush the Core Animation transaction. By then the frame is painted and handed to the system. The time until the screen lights up isn't included.

A key counts only if its steps happened in that order, so the painted frame must have the letter in it. `p50_ms`, `p95_ms` and `max_ms` are from 1 to 5. `work_p95_ms` leaves out the wait for a frame: 1 to 3, plus 4 to 5.

`refresh_hz` is how often WebKit draws while the page asks for frames nonstop, measured just before typing. `display_hz` is what the display can do. Typing isn't nonstop: when the page is still, WebKit draws a key's frame at once, but if another frame is waiting for the display, the key's frame waits for the next refresh.

Keys come every 100 ms plus 0 to 16.7 ms. Without that offset, every key would land at the same point in a frame.

### Startup and memory

`startup_ms` runs from the kernel's start time for the process to step 5 for the first frame with text.

`memory_mb` adds the physical footprint, the number Activity Monitor shows, of the app and WebKit's three helpers. launchd starts the helpers, so they aren't children of the app and look like any other app's. WebKit itself says which ones are ours, through `_webProcessIdentifier`, `_gpuProcessIdentifier` and `_networkProcessIdentifier`. Memory is read at the end of the run, after the tests have used the app hard.

## How it works

**Comments.** CodeMirror predicts and the core decides. The highlight has to move in the same frame as the text, so CodeMirror moves it at once by the core's rules. The change goes to the core after the frame is drawn, and the core's answer replaces the prediction if they differ. Undo is the exception: CodeMirror's history stores exactly where each comment was and tells the core.

**Text.** Only changes are sent while typing. Saving sends the whole text, and Rust compares it with its own copy first.

**Drawing.** CodeMirror normally draws only the lines near the screen and guesses the height of the rest. With mixed text sizes that made scrolling up jump by as much as 230 px. This prototype draws the whole draft instead, up to 600,000 characters. That costs about 2.5 ms a key.

**Selection and cursor** are WebKit's own.

**Permissions.** The page can call eight commands and nothing else in Tauri. The self-test's commands are added only when it runs. The content security policy blocks everything that isn't part of the app.

## Private parts it relies on

| What | Why | Risk |
| --- | --- | --- |
| WebKit's `_features` and `_setEnabled:forFeature:` | Drawing faster than 60 frames a second | Apple could change it, and the App Store could reject it |
| CodeMirror's `viewState.printing` | Drawing the whole draft | An update could break it, so versions are pinned |
| Adding `applicationShouldTerminate:` to tao's app delegate | Asking about unsaved work when you quit from the Dock or log out | tao could add its own |
| Several `_` methods in `selftest.rs` | Measuring | Self-test only |

## Known problems

- macOS changes what you type, by default: straight quotes become curly, `--` becomes a dash and `teh` becomes `the`. That follows the keyboard settings in System Settings. Pliny would need its own switch, because `--` and quotes mean something in front matter and code.
- After an autocorrection, macOS's animation can leave a ghost of the word on screen for a moment if you delete the text at once.
- VoiceOver, dictation and a real Japanese input method haven't been tried.
- Choosing a file in the open dialog, and pressing the buttons in the "save changes?" dialog, haven't been tried by a test.
- Drafts over 600,000 characters go back to drawing only the visible part, with the scrolling problem above.
- At launch without a path, the dialog library prints a warning about "async dialog". The dialog still appears.
