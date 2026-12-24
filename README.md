# Pliny

Pliny is an open source markdown word processor with a writing tutor in it. The tutor reads your drafts and responds to them. It never writes for you.

It's in early development and there's nothing to use yet. [docs/scope.md](docs/scope.md) describes what it will do, and [docs/plan.md](docs/plan.md) the order it's being built in.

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

## Check your work

```sh
cargo xtask check
```

This runs every check a merge needs, and pull requests run it on Mac, Linux and Windows. The first run downloads and builds everything, so it takes a few minutes.

To see the editor in a window without the rest of Pliny:

```sh
cargo run --package pliny-editor --example window
```

## License

[MPL 2.0](LICENSE)
