//! The native half of `emit_and_run::attribute_api_attribute_names`.

use super::attribute_api_names_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_attribute_name_is_one_of_the_records_attributes_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
