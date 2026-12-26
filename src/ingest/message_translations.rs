//! `validates :name, presence: { message: I18n.t("errors.taken") }`: Rails evaluates the call as the class loads, so every
//! error of the rule has the default locale's text. Written into the validation once the locale files are read, as a
//! String `message:` is.

use crate::app::App;
use crate::dialect::{ModelBodyItem, ValidationRule};

pub(super) fn write_messages(app: &mut App) {
    let catalog = app.i18n.clone();
    for item in app.models.iter_mut().flat_map(|m| &mut m.body) {
        let ModelBodyItem::Validation { validation, span, .. } = item else { continue };
        let Some(key) = validation.message_translation.take() else { continue };
        let text = catalog.lookup(&key).map_or_else(|| format!("Translation missing: {}.{key}", catalog.locale), str::to_string);
        // What the rule fills in; another name would stay as it is written, as an unread option does.
        let filled = |name: &str| matches!(name, "value" | "attribute" | "model");
        let known = crate::i18n::pieces(&text).is_ok_and(|p| p.iter().all(|p| !matches!(p, crate::i18n::Piece::Name(n) if !filled(n))));
        if !known {
            let mut gap = crate::diagnostic::Diagnostic::unsupported(
                *span,
                None,
                format!("validates :{}, message:", validation.attribute),
                format!("the translation `{key}` names a value the rule does not fill in; the rule runs with its default message"),
            );
            gap.severity = crate::diagnostic::Severity::Warning;
            super::prism::push(gap);
            continue;
        }
        match validation.rules.as_mut_slice() {
            [ValidationRule::Length { message, .. }] => *message = Some(text),
            _ => validation.message = Some(text),
        }
    }
}
