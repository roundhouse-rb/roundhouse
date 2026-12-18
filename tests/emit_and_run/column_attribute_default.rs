//! `attribute :column, default: v` over a table column: a new record that
//! names no value starts at it (a lambda run with the class as `self`), on a
//! model and on its STI subclass, and a record read back keeps its row.

use super::column_attribute_default_app::{SCRIPT, app};

#[test]
fn a_column_attribute_default_seeds_new_records_of_the_model_and_its_subclass() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
