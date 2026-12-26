use std::{rc::Rc, sync::Arc};

use gpui::{App, Image, ImageFormat};
use pliny_editor::{Passage, PassageLook, Pictures};

pub const DRAFT: &str = include_str!("draft.md");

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
