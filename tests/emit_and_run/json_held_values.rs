//! A JSON attribute's reads answer one value per record, as Rails keeps one per attribute: an Array changed in place
//! inside a json column, a `serialize …, coder: JSON` column or a `store` is a change `save` writes, on an insert as on
//! an update; `reload` drops an unsaved one, and a value the attribute has since replaced is not written. The
//! expected values are ActiveRecord 8.1.4's answers.

use super::json_held_values_app::*;

#[test]
fn json_values_changed_in_place_are_saved() {
    let run = app(true).run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
