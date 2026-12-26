//! The Spinel lane of `emit_and_run::attribute_column_type`.

use super::attribute_column_type_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_declared_attribute_type_replaces_the_columns_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
