//! The Spinel lane of `emit_and_run::delegate_block`.

use super::delegate_block_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_delegated_enumerable_method_takes_the_callers_block_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
