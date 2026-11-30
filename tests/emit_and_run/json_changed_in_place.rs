//! A json column changed in place is a change to save: a read alone is no
//! change (the original is the value the row gave it, even when its JSON
//! text is not what `serialize` writes; that half passes on `main`), a
//! mutation of the Hash it answered makes the record `changed?`, and
//! `save!` writes it, as Rails asks the type's `changed_in_place?` with
//! the row's value.
//! The expected values are ActiveRecord 8.1.4's answers.

use super::json_changed_in_place_app::*;

#[test]
fn json_changed_in_place_is_saved() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
