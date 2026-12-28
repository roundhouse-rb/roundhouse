//! `record_index_by_string_app` in the Spinel binary.

use super::record_index_by_string_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_string_names_the_attribute() {
    let run = record_index_by_string_app::app().run_spinel_with_db(record_index_by_string_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(record_index_by_string_app::EXPECTED), "{}", run.stdout);
}
