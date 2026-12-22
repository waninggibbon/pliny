//! Adds a comment to a phrase in a markdown file. Made the seeded comment in `../fixtures`:
//!
//! ```sh
//! cargo run --example add_comment -- FILE "phrase" "comment"
//! ```

use std::error::Error;

use pliny_proto_core::{Comments, Document};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [file, phrase, body] = args.as_slice() else {
        return Err("usage: add_comment FILE PHRASE COMMENT".into());
    };
    let document = Document::open(file)?;
    let text = document.text();
    let start = text.find(phrase).ok_or("the phrase isn't in the file")?;
    if text.matches(phrase.as_str()).count() > 1 {
        return Err("the phrase appears more than once".into());
    }
    let mut comments = Comments::load(&document)?;
    let id = comments.add(text, start..start + phrase.len(), body.as_str())?;
    comments.save(text)?;
    println!("added {id} to {}", document.comments_path().display());
    Ok(())
}
