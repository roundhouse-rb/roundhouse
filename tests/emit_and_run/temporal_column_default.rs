//! The Ruby lane of `support/temporal_column_default_app.rs`.

use super::temporal_column_default_app::{SCRIPT, app};

#[test]
fn a_date_or_time_columns_default_is_a_new_records_value() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("temporal defaults passed"), "{}", run.stdout);
}
