//! Checks what only a real window on a real Mac can show: how soon a typed letter appears, and
//! whether input methods and screen readers get what they ask for.
//!
//! ```sh
//! cargo run --release --package=pliny-editor --features=self-test --bin=self-test
//! ```
//!
//! It opens windows for about two minutes, and doesn't take the keyboard from the app in front.
//! Arguments choose a part of it: `own` or `editor-host`, `hidden` or `faded`, `input` or
//! `typing`, and `short`, `long` or `sections`.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "macos")]
#[path = "../sample/sample.rs"]
mod sample;

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    mac::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("the self-test only runs on a Mac")
}
