//! `errors.add(:name, :invalid, message: "…")`: Rails keeps the type and shows the message in its text's place. The call
//! was left to an accumulator that has no `add`.

use super::errors_message_app::{SCRIPT, app};

#[test]
fn a_message_beside_a_type_replaces_its_text() {
    app().run_ruby(SCRIPT).assert_passes();
}

/// `strict:` raises in Rails and adds nothing, so the call keeps its error.
#[test]
fn a_strict_error_stays_reported() {
    let model = "class Parcel < ApplicationRecord\n  validate :told_why\n\n  def told_why\n    errors.add(:name, :invalid, message: \"bad\", strict: true)\n  end\nend\n";
    let (_, errors) = app().write("app/models/parcel.rb", model).emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("`strict:` raises the error")), "{errors:#?}");
}
