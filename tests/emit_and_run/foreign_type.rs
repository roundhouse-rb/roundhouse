//! The Ruby half of `support/foreign_type_app.rs`.

use roundhouse::project::BuildTarget;

use super::foreign_type_app::{SCRIPT, app};

#[test]
fn a_type_column_of_another_name_is_read_and_written() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("foreign type passed"), "{}", run.stdout);
}

#[test]
fn a_type_column_named_on_the_other_side_is_reported() {
    let errors = app()
        .write("app/models/person.rb", "class Person < ApplicationRecord\n  has_many :notes, as: :author, foreign_key: \"owner_id\", foreign_type: \"owner_kind\"\nend\n")
        .emit(BuildTarget::Ruby)
        .1;
    assert!(errors.iter().any(|e| e.contains("foreign_type:")), "{errors:#?}");
}
