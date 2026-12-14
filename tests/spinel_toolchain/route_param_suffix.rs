//! The Spinel lane of `emit_and_run::route_param_suffix`.

use super::route_param_suffix_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_param_followed_by_a_literal_binds_the_param_alone_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
