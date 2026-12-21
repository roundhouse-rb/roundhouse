//! The Spinel lane of `emit_and_run::class_variable_beside_class_attribute`, without the `define_method` loop over
//! literal Symbols, which Spinel's emit reports as runtime-defined.

use super::class_variable_beside_class_attribute_app::app_without_loop;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_class_variable_beside_a_class_attribute_runs_natively() {
    let (app, script) = app_without_loop();
    app.run_spinel_with_db(script).assert_passes();
}
