//! The Spinel lane of `emit_and_run::column_attribute_default`.

use super::column_attribute_default_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_column_attribute_default_seeds_new_records_of_the_model_and_its_subclass_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
