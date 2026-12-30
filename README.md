# Pliny

Pliny is a free, open source word processor for long and short writing. It keeps your work in ordinary markdown files, and it has no AI in it.

It's in early development. On a Mac you can open a folder of markdown drafts and write in several at once, in tabs. It can't put scenes in order or export yet, and there's no app to download. [docs/scope.md](docs/scope.md) describes what it will do, and [docs/plan.md](docs/plan.md) the order it's being built in.

## Set up

Install [rustup](https://rustup.rs). It downloads the right version of Rust the first time you run `cargo` in this folder. Then follow the step for your system.

**Mac.** Install Xcode 26 or later from the App Store and open it once. Then install Apple's Metal toolchain, which compiles the shaders:

```sh
xcodebuild -downloadComponent MetalToolchain
```

**Linux.** Install a C compiler and the system libraries. On Ubuntu or Debian:

```sh
sudo apt-get install build-essential pkg-config libfontconfig-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev
```

**Windows.** Install the [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/) with the "Desktop development with C++" workload, which includes the Windows SDK.

## Start Pliny

After the setup above, run this in this folder:

```sh
cargo run --release --package pliny-app
```

The first build takes a few minutes. Quit Pliny with Cmd+Q. Stopping the command or closing its terminal ends it before it can save, so the last second or two of typing can be lost.

This works only on a Mac for now. On Linux and Windows you get an empty window.

Your drafts are ordinary files where you save them. Pliny keeps its own data in `~/Library/Application Support/Pliny`:

- `recovery/` has text that isn't in a file yet. Pliny offers it the next time it starts.
- `copies/` has older versions, such as each draft as it was when you opened it. You can read them in any text editor. Pliny never deletes one.

## Check your work

```sh
cargo xtask check
```

This runs every check a merge needs, and pull requests run it on a Mac. The first run downloads and builds everything, so it takes a few minutes.

To see the editor in a window without the rest of Pliny:

```sh
cargo run --package pliny-editor --example window
```

## Use the core from Swift

```sh
cargo xtask swift
```

This builds `pliny-ffi` in release mode for the Mac you're on, and puts the library, the Swift file and the C module it needs in `target/swift`. To compile a program with them:

```sh
swiftc -I target/swift target/swift/PlinyBridge.swift main.swift -L target/swift -lpliny_ffi
```

## License

[MPL 2.0](LICENSE). The fonts in `crates/pliny-theme/fonts/` have their own license, the SIL Open Font License, beside each one.
