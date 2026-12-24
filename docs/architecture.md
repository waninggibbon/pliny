# Pliny architecture

Status: GPUI on desktop and native iPhone screens decided 2026-12-23, after the [editor prototypes](editor-prototypes.md). A Linux check of GPUI is still to do. What Pliny does is in [scope.md](scope.md).

## Shape

```text
Desktop app (GPUI)     Phone app (native)             Command line
         └──────────────────────┼──────────────────────┘
                         Pliny core (Rust)
    drafts · comments · sessions · sync · git · tutor · profile
```

The core is a Rust library that never depends on an interface. If GPUI fails somewhere, we replace that app and keep the core.

## Agreed

**Rust core, GPUI on desktop.** GPUI draws everything itself, so the app doesn't depend on each system's web view. Past experience shipping Tauri is that quality varies by system, with Linux the least consistent. GPUI is pre-1.0 and its releases can break our code, so we pin the version and upgrade on purpose. The Mac prototypes [support this choice](editor-prototypes.md#mac-results), including the tests by hand.

**Native iPhone screens.** The iPhone app is Swift over the same Rust core. GPUI came close in the [iPhone simulator](editor-prototypes.md#iphone-results), but VoiceOver can't reach its controls, and matching Apple's text editing took 11 workarounds that an update could break. The cost is a second editor to maintain. Files, comments, sessions, sync and the tutor stay in Rust. No native version exists yet, so the phone stage starts with a small test of one. Android isn't decided yet.

**Plugins.** Community plugins are JavaScript or TypeScript and build their interface from panels and controls Pliny provides. The app grants each capability, and it never offers one that edits a draft. Official plugins, git included, are Rust and built into the app. Obsidian plugins won't carry over, and authors get less visual freedom than HTML and CSS would give them.

**Zed's editor is off limits.** It's GPL, which conflicts with releasing Pliny under MPL 2.0.

## Leaning, not final

These don't depend on the interface. We'll settle them after the prototypes.

- **Comments** store the quoted passage, a little text on either side, and the position. Pliny tries the position, then the exact quote, then a close match. Anything left goes in a "detached" list.
- **Pliny's data** for a project lives in a `.pliny/` folder at the project root and stays out of published commits.
- **Sessions** use Pliny's own format. Each is a new file that one device writes, recording the version it started from. Two sessions that started from the same version of a piece conflict. Git and cloud folders only carry these files.
- **Git drafts** go to one private repo that holds drafts from every project plus the profile. Drafts stay private when a site's repo is public, and saving can't trigger a deploy.
- **The tutor** gets tested as a command-line script before it has an interface. It needs 5 to 10 real pieces of writing.
- **Platforms** start with Mac and iPhone. The rest follow before the public v1.
