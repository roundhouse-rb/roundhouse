//! The Spinel lane of `emit_and_run::module_conditional_constant`.

use super::module_conditional_constant_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_conditional_constant_defines_its_module_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
