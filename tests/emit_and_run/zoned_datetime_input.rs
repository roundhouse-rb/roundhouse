//! `support/zoned_datetime_input_app.rs` on the Ruby target.

use super::zoned_datetime_input_app::{TEST, app};

#[test]
fn a_string_given_to_a_datetime_column_is_read_in_time_zone() {
    app().run_test(TEST).assert_passes();
}

/// A `t.time` column's String is read on 2000-01-01, not on today's date.
#[test]
fn only_a_datetime_columns_writers_read_the_zone() {
    let (tree, errors) = app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:?}");
    let model = std::fs::read_to_string(tree.join("app/models/event.rb")).expect("event model");
    assert!(model.contains("self.starts_at_raw = ActiveSupport.cast_db_time(value)"), "{model}");
    assert!(model.contains("self.opens_at_raw = ActiveSupport.format_db_clock(value)"), "{model}");
}
