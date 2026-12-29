use objc2::{AnyThread as _, rc::autoreleasepool, runtime::AnyObject};
use objc2_app_kit::{
    NSAttributedStringAppKitDocumentFormats as _, NSAttributedStringDocumentFormats as _,
    NSDocumentTypeDocumentAttribute, NSHTMLTextDocumentType, NSPasteboard, NSPasteboardTypeHTML,
    NSPasteboardTypeRTF,
};
use objc2_foundation::{NSAttributedString, NSData, NSDictionary, NSRange};

/// The formatted copy that another app puts on the clipboard beside the plain text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Formatted {
    Html(String),
    Rtf(Vec<u8>),
}

/// What's on the clipboard beyond the plain text, which GPUI reads.
pub(crate) trait Clipboard {
    /// The formatted copy that came with this plain text, if there is one.
    fn formatted(&self, plain_text: &str) -> Option<Formatted>;
}

/// The Mac's general pasteboard. Pliny's own copies have only plain text, because GPUI clears the
/// pasteboard before it writes.
pub(crate) struct MacClipboard;

impl Clipboard for MacClipboard {
    fn formatted(&self, _: &str) -> Option<Formatted> {
        autoreleasepool(|_| {
            let pasteboard = NSPasteboard::generalPasteboard();
            // SAFETY: AppKit defines these constants before any code runs.
            let (html, rtf) = unsafe { (NSPasteboardTypeHTML, NSPasteboardTypeRTF) };
            if let Some(html) = pasteboard.stringForType(html) {
                return Some(Formatted::Html(html.to_string()));
            }
            let rtf = pasteboard.dataForType(rtf)?;
            Some(Formatted::Rtf(rtf.to_vec()))
        })
    }
}

/// The formatted text as HTML, which AppKit writes from RTF for apps such as Pages and TextEdit.
pub(crate) fn html_of(formatted: Formatted) -> Option<String> {
    match formatted {
        Formatted::Html(html) => Some(html),
        Formatted::Rtf(rtf) => html_of_rtf(&rtf),
    }
}

/// AppKit reads RTF and writes HTML on any thread, so this can run away from the one that draws.
/// It reads HTML only on that thread, which is one reason markdown isn't made through AppKit.
fn html_of_rtf(rtf: &[u8]) -> Option<String> {
    autoreleasepool(|_| {
        let data = NSData::with_bytes(rtf);
        // SAFETY: there are no document attributes to read back.
        let text = unsafe {
            NSAttributedString::initWithRTF_documentAttributes(
                NSAttributedString::alloc(),
                &data,
                None,
            )
        }?;
        let range = NSRange::new(0, text.length());
        // SAFETY: AppKit defines these constants before any code runs.
        let (key, html) = unsafe { (NSDocumentTypeDocumentAttribute, NSHTMLTextDocumentType) };
        let html: &AnyObject = html.as_ref();
        let attributes = NSDictionary::from_slices(&[key], &[html]);
        // SAFETY: the dictionary holds a document type, as the method expects.
        let html = unsafe { text.dataFromRange_documentAttributes_error(range, &attributes) };
        match html {
            Ok(html) => Some(String::from_utf8_lossy(&html.to_vec()).into_owned()),
            Err(error) => {
                eprintln!("AppKit couldn't write HTML for a paste of RTF: {error:?}");
                None
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtf_becomes_html() {
        let rtf =
            br"{\rtf1\ansi{\fonttbl\f0 Helvetica;}\f0 Plain \b bold\b0  and \i italic\i0 .\par}";
        let html = html_of(Formatted::Rtf(rtf.to_vec())).unwrap();
        let pasted = pliny_doc::paste_from_html(&html, "", "");
        assert_eq!(pasted.text, "Plain **bold** and *italic*.");
    }
}
