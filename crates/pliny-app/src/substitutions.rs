use objc2_app_kit::NSSpellChecker;
use objc2_foundation::{NSLocale, NSString};
use pliny_doc::{Quotes, Substitutions, TextReplacement};

/// The system's settings for what typing puts in place of some keys.
pub(crate) trait SystemSubstitutions {
    /// Reads the settings as they are now. That can take a few milliseconds, so it isn't for every
    /// key press.
    fn read(&self) -> Substitutions;
}

/// The Mac's own settings, which System Settings > Keyboard changes: whether smart quotes are on,
/// the quotes of the writer's language, and the text replacements if they're on.
///
/// AppKit doesn't say that `NSSpellChecker` can be used from other threads, so this reads it on the
/// thread that draws the window.
pub(crate) struct MacSubstitutions;

impl SystemSubstitutions for MacSubstitutions {
    fn read(&self) -> Substitutions {
        let checker = NSSpellChecker::sharedSpellChecker();
        let quotes = if NSSpellChecker::isAutomaticQuoteSubstitutionEnabled() {
            Some(quotes(&checker))
        } else {
            None
        };
        let mut replacements = Vec::new();
        if NSSpellChecker::isAutomaticTextReplacementEnabled() {
            let dictionary = checker.userReplacementsDictionary();
            let (shortcuts, texts) = dictionary.to_vecs();
            for (shortcut, text) in shortcuts.iter().zip(&texts) {
                replacements.push(TextReplacement {
                    shortcut: shortcut.to_string(),
                    text: text.to_string(),
                });
            }
        }
        replacements.sort_by(|one, other| one.shortcut.cmp(&other.shortcut));
        Substitutions {
            quotes,
            replacements,
        }
    }
}

/// The quotes that the writer chose for their first language, or else those of their region.
fn quotes(checker: &NSSpellChecker) -> Quotes {
    let languages = NSLocale::preferredLanguages();
    let language = languages
        .firstObject()
        .unwrap_or_else(|| NSString::from_str("en"));
    let chosen: Vec<String> = checker
        .userQuotesArrayForLanguage(&language)
        .iter()
        .map(|quote| quote.to_string())
        .collect();
    if let Ok([double_open, double_close, single_open, single_close]) =
        <[String; 4]>::try_from(chosen)
    {
        return Quotes {
            double_open,
            double_close,
            single_open,
            single_close,
        };
    }
    let locale = NSLocale::currentLocale();
    Quotes {
        double_open: locale.quotationBeginDelimiter().to_string(),
        double_close: locale.quotationEndDelimiter().to_string(),
        single_open: locale.alternateQuotationBeginDelimiter().to_string(),
        single_close: locale.alternateQuotationEndDelimiter().to_string(),
    }
}
