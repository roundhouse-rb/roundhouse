//! The Spinel lane of `emit_and_run::ivar_yield_helper`.

use super::ivar_yield_helper_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_helper_that_sets_an_ivar_around_yield_is_seen_by_the_block_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
