//! The native half of `emit_and_run::human_attribute_name_locale`.

use super::human_attribute_name_locale_app::{LOCALES, OVERRIDDEN, locales, overridden};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_requested_locale_and_a_default_are_read_natively() {
    let run = locales().run_spinel(LOCALES);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), "locales passed", "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_inherited_human_attribute_name_answers_natively() {
    let run = overridden().run_spinel(OVERRIDDEN);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), "override passed", "{}", run.stdout);
}
