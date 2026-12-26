//! The Ruby lane of `support/human_attribute_name_locale_app.rs`.

use super::human_attribute_name_locale_app::{LOCALES, OVERRIDDEN, locales, overridden};

#[test]
fn a_requested_locale_and_a_default_are_read() {
    let run = locales().run_ruby(LOCALES);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), "locales passed", "{}", run.stdout);
}

#[test]
fn an_inherited_human_attribute_name_answers() {
    let run = overridden().run_ruby(OVERRIDDEN);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), "override passed", "{}", run.stdout);
}
