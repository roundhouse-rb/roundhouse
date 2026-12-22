//! The native half of `support/inserted_rows_result_app.rs`.

use super::inserted_rows_result_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn insert_all_answers_the_inserted_rows_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("inserted rows passed"), "{}", run.stdout);
}
