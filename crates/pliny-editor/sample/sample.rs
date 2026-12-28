#[cfg(target_os = "macos")]
use std::path::Path;
use std::{rc::Rc, sync::Arc};

use gpui::{App, Image, ImageFormat};
use pliny_editor::{Passage, PassageLook, Pictures};
#[cfg(target_os = "macos")]
use pliny_theme::tokens::fonts;

pub const DRAFT: &str = include_str!("draft.md");

#[cfg(target_os = "macos")]
pub fn register_fonts() -> gpui::Result<()> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pliny-theme/fonts");
    let mut files = fonts::FILES.iter();
    files.try_for_each(|file| pliny_editor::register_font(&folder.join(file.path)))
}

pub fn pictures(cx: &App) -> gpui::Result<Pictures> {
    let lamp = Image::from_bytes(ImageFormat::Png, include_bytes!("lamp.png").to_vec());
    let lamp = lamp.to_image_data(cx.svg_renderer())?;
    Ok(Rc::new(move |address| {
        (address == "lamp.png").then(|| Arc::clone(&lamp))
    }))
}

/// A tint and an underline that both wrap.
pub fn passages() -> Vec<Passage> {
    let passage = |words: &str, look| {
        let start = DRAFT.find(words)?;
        Some(Passage {
            section: 0,
            range: start..start + words.len(),
            look,
        })
    };
    let tint = passage(
        "the workshop looked up from the bench. She had **meant to label** the drawers",
        PassageLook::Tint,
    );
    let underline = passage(
        "nobody has sorted since the move, because everyone",
        PassageLook::Underline,
    );
    tint.into_iter().chain(underline).collect()
}
