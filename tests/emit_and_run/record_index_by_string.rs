//! `record_index_by_string_app` on CRuby.

use super::record_index_by_string_app;

#[test]
fn a_string_names_the_attribute() {
    let run = record_index_by_string_app::app().run_ruby(record_index_by_string_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(record_index_by_string_app::EXPECTED), "{}", run.stdout);
}
