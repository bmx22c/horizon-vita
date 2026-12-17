//! The window's words, each through [`tr`]: the English text is the key, as the launcher's
//! `crate::i18n` keeps it, so a translation table can come in here without touching the window.

/// `english` in the player's language (English for now).
pub fn tr(english: &'static str) -> &'static str {
    english
}

/// [`tr`], then each `{name}` replaced by its value.
pub fn trf(english: &'static str, args: &[(&str, &str)]) -> String {
    let mut text = tr(english).to_owned();
    for (name, value) in args {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}
