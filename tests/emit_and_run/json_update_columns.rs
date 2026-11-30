//! `update_columns` of a json column changed in place forgets the change:
//! the written value becomes the original, so the record is not
//! `changed?` and a later `update!` doesn't write it again;
//! `clear_attribute_changes` forgets an in-place change the same way, as
//! Rails' `forget_change` does. The expected values are ActiveRecord 8.1.4's answers.

use super::json_update_columns_app::*;

#[test]
fn update_columns_forgets_an_in_place_change() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
