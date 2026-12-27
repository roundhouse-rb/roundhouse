//! The Spinel half of `support/foreign_type_app.rs`.

use super::foreign_type_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_type_column_of_another_name_is_read_and_written_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("foreign type passed"), "{}", run.stdout);
}
