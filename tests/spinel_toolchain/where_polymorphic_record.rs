//! `where_polymorphic_record_app` in the Spinel binary.

use super::where_polymorphic_record_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn where_polymorphic_record_compares_its_polymorphic_name() {
    let run = where_polymorphic_record_app::app().run_spinel_with_db(where_polymorphic_record_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
