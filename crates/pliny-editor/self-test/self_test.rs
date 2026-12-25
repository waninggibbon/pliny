//! Checks what only a real window on a real Mac can show: how soon a typed letter appears, and
//! whether input methods and screen readers get what they ask for.
//!
//! ```sh
//! cargo run --release --package=pliny-editor --features=self-test --bin=self-test
//! ```
//!
//! It opens windows for about three minutes, and doesn't take the keyboard from the app in front.
//! The screen has to be unlocked, and nothing may cover the windows. The end says how much
//! passed.
//!
//! A letter's time starts just before the window gets the key event. It's compared with the limits
//! when GPUI hands the frame to macOS. The time until it's on the screen is shown too, and depends
//! on when the screen next changes. If macOS doesn't confirm that for every letter, the result is
//! NOT TESTED.
//!
//! Arguments choose a part of it: `own` or `editor-host`, `hidden` or `faded`, `input` or
//! `typing`, and `short`, `mixed`, `long` or `sections`.

#![cfg_attr(test, allow(clippy::disallowed_macros))]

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
