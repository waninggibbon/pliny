# Pliny editor prototype, GPUI version

A throwaway editor for one markdown file, built to find out whether Pliny can use GPUI. The requirements are in `../SPEC.md` and the tests are in `../../docs/editor-prototypes.md`.

## Build and run

Rust 1.100 and Apple's Metal toolchain are needed. Start with `export PATH="/opt/homebrew/opt/rustup/bin:$PATH"` if `cargo` isn't found, then run these from this folder.

```sh
cargo build --release
target/release/pliny-gpui path/to/file.md      # without a path, it asks for a file
target/release/pliny-gpui --self-test ../fixtures/draft-10k.md
target/release/pliny-gpui --startup ../fixtures/draft-10k.md
target/release/pliny-gpui --repeat mixed_size_selection,undo_redo 20 ../fixtures/draft-10k.md
cargo test
```

`--features runtime_shaders` compiles the shaders at launch instead, for a Mac without the Metal toolchain.

`cargo run --features capture -- --screenshots FILE.md FOLDER` saves pictures of the window in eight states. GPUI renders them itself, so macOS doesn't ask for screen recording permission.

## Self-test

The self-test copies the file and its comments to a temporary folder, opens a real window and sends it AppKit events with `[NSWindow sendEvent:]`. These follow the path a real key or click takes inside the app. It calls the same methods an input method calls. JSON goes to stdout and progress to stderr. A run takes about 65 seconds.

Leave the window in front with the screen on while it runs. While the display sleeps macOS asks for no frames, so the timings and dead keys come back as not tested.

Keep your hands off the mouse and keyboard too. The self-test's own events skip `NSApplication`, so an event monitor there sees only real ones. If a click, scroll or key reaches the app during a check, that check comes back as not tested, and its detail says what arrived and how the check would have ended. Interrupted timings keep their numbers but gain a `not_tested` entry. Moving the pointer doesn't count, because the editor ignores it.

AppKit keeps clicks within about 3 points of the window's left, right and bottom edges, in case they start a resize. It can send one on half a second later. The self-test stays away from those edges, and a check fails if a click doesn't reach the editor at once or if the editor hears one that the check didn't send.

`--repeat` runs the named checks over and over to look for failures that come and go. It stops after 25 seconds or when someone uses the Mac.

The JSON has four entries beyond the spec.

- `accessibility` asks the questions VoiceOver asks, from inside the app.
- `typing_with_screen_reader` repeats the typing test with 100 keys while GPUI describes every frame for screen readers.
- `quit_asks_about_unsaved_changes` asks the app to quit the way the Dock does.
- `typing` also says which build ran and whether the window was in front.

### Where the times come from

- A key is **received** on the line before `[NSWindow sendEvent:]`. Time spent in the keyboard, in macOS's window server or in the app's event queue isn't included.
- The text element notes the time and an edit number each time it paints. The first paint with this key's edit number or a later one tells us which frame shows the character.
- A frame is **handed over** at `present_end` in GPUI's profiler. By then GPUI has encoded the frame, called `presentDrawable:` and committed the command buffer to Metal. The GPU's work and the wait for the panel come after that, so the light changes later than these numbers say.
- `p50_ms`, `p95_ms` and `max_ms` run from received to handed over.
- `work_p95_ms` adds the time in the key event, GPUI's draw and GPUI's present, and leaves out any wait between them. Present can include a wait for a free drawable, which GPUI doesn't report separately.
- `startup_ms` runs from the process start time that the kernel reports to `present_end` of the first frame that painted text.
- `memory_mb` is the process's physical footprint, the number Activity Monitor shows, taken after the first typing test. There is only one process.

## How it works

- `markdown.rs` parses the whole document with pulldown-cmark after every edit and gives each line a block type, styled spans and fading symbols.
- `layout.rs` wraps lines and answers every question about positions. It works with one GPUI `LineLayout` per run of a single font and size, because GPUI gives a line only one size. It keeps the layout of lines that didn't change, and measures lines off screen in short bursts after the first frame.
- `movement.rs` and `undo.rs` hold cursor movement and undo steps.
- `editor.rs` joins those to the core's files and comments. It doesn't depend on a window, so most tests use it directly.
- `view.rs` draws the editor and connects keys, mouse, input methods and menus.
- `a11y.rs` describes the text to VoiceOver, one run per row on screen.
- `native.rs` has the Objective-C calls.

Colors go in at paint time and never reach the text shaper. GPUI splits a shaped run when its color changes, which moves letters, and fading symbols must not do that.

Undo stores each comment's range and doesn't copy `Comments`. A copy from before a save still expects the old comments file, so saving it reports a conflict. `a_copy_of_comments_from_before_a_save_cannot_be_saved` shows this.

## Working around GPUI

- VoiceOver's focus stops at the window ([gpui#201](https://github.com/zed-industries/gpui/issues/201)). `native::fix_accessibility_focus` adds the missing method to GPUI's view class.
- GPUI has no way to refuse to quit. Quitting from the Dock would drop unsaved text, so `native::ask_before_quitting` adds `applicationShouldTerminate:` to its app delegate.

## Limits

- Text runs left to right only. Arabic and Hebrew will show wrong cursor positions.
- Double-clicking Japanese or Chinese uses Unicode's word rules, which don't know words in those languages.
- macOS text replacements, spelling and grammar marks don't work ([gpui#712](https://github.com/zed-industries/gpui/issues/712) covers replacements).
- Every edit reparses the whole document, and every frame rebuilds the whole description when a screen reader is on. Both grow with the draft.
- If you undo past a save that removed every Windows line ending, the endings come back as Unix ones. The core copies endings from the last saved text.
- Dragging selected text, printing, find and the right-click menu are missing.

## Sources

GPUI's `input.rs` example (Apache 2.0, zed-industries/gpui) shaped `TextElement` and the `EntityInputHandler` methods in `view.rs`. The idea of one accessibility run per row comes from `a11y_text.rs` in GPUI Kit (Apache 2.0, longbridge/gpui-kit). No code came from Zed's editor.
