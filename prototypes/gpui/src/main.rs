//! Pliny's editor prototype on GPUI. See `README.md`.

mod a11y;
#[cfg(target_os = "macos")]
mod desktop;
mod editor;
mod layout;
mod markdown;
mod movement;
#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "ios")]
mod phone;
#[cfg(all(feature = "capture", target_os = "macos"))]
mod screenshot;
#[cfg(target_os = "macos")]
mod selftest;
mod timing;
mod undo;
mod utf16;
mod view;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    desktop::main()
}

#[cfg(target_os = "ios")]
fn main() {
    phone::main();
}
