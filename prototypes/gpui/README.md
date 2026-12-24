# Pliny editor prototype, GPUI version

A throwaway editor for one markdown file, built to find out whether Pliny can use GPUI. It runs on macOS and in the iPhone simulator; see [iPhone](#iphone) for the second. The requirements are in `../SPEC.md` and the tests are in `../../docs/editor-prototypes.md`.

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

## Self-test on the Mac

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

## iPhone

This needs Xcode with an iOS simulator, and `rustup target add aarch64-apple-ios-sim`. It has only run on the iPhone 17 Pro simulator with iOS 26.5. Nothing here is set up for a real phone.

```sh
ios/build-simulator.sh
xcrun simctl install booted target/aarch64-apple-ios-sim/release/Pliny.app
xcrun simctl launch booted dev.pliny.prototype
xcrun simctl launch booted dev.pliny.prototype --find "superglue"
xcrun simctl launch --console-pty booted dev.pliny.prototype --self-test
```

`booted` means whichever simulator is running. Use its UDID if there are several.

The first launch copies the bundled draft and its comments to the app's Documents folder. Edits and saves go to that copy, which stays there when you install a new build. To start again from the original, delete the app.

`--find` opens the draft with the cursor at some words. With `SIMCTL_CHILD_PLINY_TRACE=1` set and `--console-pty`, the app prints UIKit's text interactions and menu commands, and GPUI's log.

`--self-test` works on a temporary copy, prints JSON and closes the app. It calls the methods that UIKit calls on GPUI's text input view, so it covers neither touches nor the on-screen keyboard. The typing times come from a simulator on a Mac, so they don't predict a phone's.

### How it works

- `phone/native.rs` finds GPUI's hidden text input view and adds Apple's `UITextInteraction` to it. That draws the cursor, selection, handles, magnifier and edit menu.
- GPUI draws the text and handles scrolling. `view/phone.rs` lays out the page, keeps the cursor above the keyboard and shows the note under the text when the cursor is in a commented passage.
- `phone/cursor_menu.rs` opens a menu with Paste on the cursor when UIKit doesn't.
- `phone/selftest.rs` has the automated checks.

### Working around GPUI 0.3.0

All of these depend on how GPUI or UIKit works inside, so an update to either could break them without a compile error.

- `fonts.rs` replaces `CTFontCopyTraits` for this binary. Without it, GPUI panics at launch on iOS 26.5, because it doesn't accept the booleans that CoreText returns there for zero.
- GPUI's `textInputView` returns the parent view, which leaves Apple's selection asleep. We make it return the view itself, and make that view reach from the top of the window to the bottom of the text, with a mask that hides handles outside the text. It has to start at the top of the window because UIKit keeps a dragged handle within the view's height and ignores where its bounds start.
- `equality.rs` adds `isEqual:` and `hash` to GPUI's text positions and ranges. Without them, one autocorrection froze this draft for about six seconds and underlined it to the end.
- `tokenizer.rs` tells UIKit where wrapped rows end. Without it, a tap past the end of a line puts the cursor in the next paragraph.
- We wrap `setSelectedTextRange:` so the keyboard hears about a touch before and after it moves the selection. Otherwise it suggests words for the old place. UIKit can move the cursor again just after the touch ends, so for 50 ms after a touch we still treat a move as part of it.
- GPUI's view has no `cut:`, `copy:`, `paste:`, `select:` or `selectAll:`, so we add them for the edit menu.
- A drag on a handle also scrolled the page a little. We delay touches for UIKit's handle gesture, which we find by a name Apple doesn't document.
- UIKit doesn't know that GPUI scrolled, so we ask it to redraw the selection and close the menu.
- The blue line under a corrected word stayed on the screen while the text scrolled. We move it with the text. It is in a view that we find by its undocumented class name.
- Tapping the cursor a second time should open a menu with Paste, but beside a word UIKit looks for other spellings first and opens nothing. We wait 0.45 seconds and then open our own `UIEditMenuInteraction` menu. We know that UIKit is opening one when it asks whether the text can take a paste.
- UIKit leaves scrolling under a dragged handle to a scroll view, which GPUI doesn't have. We listen to the same handle gesture and scroll while the finger is near the top or bottom.

### Limits on the iPhone

- Misspelled words get no red marks, and the edit menu has no "Replace…".
- Dragging a handle to the edge scrolls at one speed, about 600 points a second. Apple's text view goes over four times as fast.
- The menu that a second tap on the cursor opens comes about half a second late. The first tap that brings up the keyboard doesn't count if it is at the end of a wrapped row.
- The menu doesn't come back after scrolling, and doesn't appear after Select or Select All. With the cursor after "it.", Select picks only the full stop.
- The selection trails the text by about a frame during a fast scroll.
- Cutting a word leaves both spaces around it. iOS normally removes one.
- VoiceOver can't reach the buttons or the note, because GPUI has no accessibility tree on iOS.

## How the editor works

- `markdown.rs` parses the whole document with pulldown-cmark after every edit and gives each line a block type, styled spans and fading symbols.
- `layout.rs` wraps lines and answers every question about positions. It works with one GPUI `LineLayout` per run of a single font and size, because GPUI gives a line only one size. It keeps the layout of lines that didn't change, and measures lines off screen in short bursts after the first frame.
- `movement.rs` and `undo.rs` hold cursor movement and undo steps.
- `editor.rs` joins those to the core's files and comments. It doesn't depend on a window, so most tests use it directly.
- `view.rs` draws the editor and connects keys, mouse, input methods and menus.
- `a11y.rs` describes the text to VoiceOver, one run per row on screen.
- `native.rs` has the Objective-C calls for the Mac.
- `desktop.rs` starts the Mac app, and `phone.rs` starts the iPhone one.

Colors go in at paint time and never reach the text shaper. GPUI splits a shaped run when its color changes, which moves letters, and fading symbols must not do that.

Undo stores each comment's range and doesn't copy `Comments`. A copy from before a save still expects the old comments file, so saving it reports a conflict. `a_copy_of_comments_from_before_a_save_cannot_be_saved` shows this.

## Working around GPUI on the Mac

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
