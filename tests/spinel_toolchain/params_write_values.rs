//! The native half of `emit_and_run::params_write_values`.

use super::params_write_values_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_write_into_permitted_params_stores_any_value_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("params write values passed"), "{}", run.stdout);
}
