//! The native half of `emit_and_run::params_symbol_keys`.

use super::params_symbol_keys_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_controllers_params_are_found_by_symbol_keys_natively() {
    app().run_spin_test(TEST).assert_passes();
}
